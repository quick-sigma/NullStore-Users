//! Almacén de usuarios, sesiones, carrito y órdenes.
//!
//! La API depende de `UserStore`, no de `InMemoryStore`. La implementación en
//! memoria permite que el contrato HTTP se pruebe sin tocar la rqlite
//! compartida. El adaptador rqlite (crate::rqlite) implementa el mismo
//! trait sin cambiar los handlers, y debe ser atómico en las operaciones
//! marcadas como tales (incremento de carrito, reserva de rate limit,
//! reclamo de idempotencia y consumo de paso TOTP).

use std::{
    collections::HashMap,
    sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use async_trait::async_trait;

use crate::models::{
    AuditEvent, Cart, CartItem, EmailTokenRecord, LoginAttempt, Order, OrderItem,
    RecoveryRequestRecord, Session, SessionKind, User, UserKind, UserStatus,
};

/// Error del almacén.
#[derive(Debug)]
pub enum StoreError {
    DuplicateEmail,
    NotFound,
    Conflict(&'static str),
    InvalidToken,
    Internal(String),
}

/// Datos para crear una cuenta.
pub struct NewUser {
    pub public_id: String,
    pub email: String,
    pub password_hash: String,
    pub display_name: String,
    pub kind: UserKind,
    pub status: UserStatus,
    pub roles: Vec<String>,
    pub created_at: u64,
}

/// Datos para crear una sesión.
pub struct NewSession {
    pub user_id: u64,
    pub token_hash: String,
    pub csrf_hash: String,
    pub kind: SessionKind,
    pub created_at: u64,
    pub last_seen_at: u64,
    pub idle_expires_at: u64,
    pub expires_at: u64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

/// Datos para crear un token de email.
pub struct NewEmailToken {
    pub user_id: u64,
    pub kind: String,
    pub token_hash: String,
    pub expires_at: u64,
    pub created_at: u64,
}

/// Token de email aun sin usuario asignado (para crearlo en la misma
/// transaccion que el alta de la cuenta).
pub struct PendingEmailToken {
    pub kind: String,
    pub token_hash: String,
    pub expires_at: u64,
    pub created_at: u64,
}

/// Datos para crear una orden.
pub struct NewOrder {
    pub public_id: String,
    pub user_id: Option<u64>,
    pub contact_email: String,
    pub subtotal_clp: i64,
    pub shipping_clp: i64,
    pub total_clp: i64,
    pub tracking_token_hash: String,
    pub shipping_address_json: String,
    pub metadata: String,
    pub created_at: u64,
    pub items: Vec<NewOrderItem>,
    /// Auditoria a persistir en la misma transaccion que la orden.
    pub audit: Option<AuditEvent>,
}

/// Ítem de una orden nueva.
pub struct NewOrderItem {
    pub product_id: u64,
    pub variant_id: Option<u64>,
    pub sku: String,
    pub name: String,
    pub unit_price_clp: i64,
    pub qty: u32,
    pub attrs_json: String,
}

/// Datos para crear una solicitud de recuperación.
pub struct NewRecoveryRequest {
    pub user_id: u64,
    /// Llave maestra concreta. Si es None, el almacén resuelve la llave
    /// vigente del usuario (la tabla recovery_request exige NOT NULL).
    pub recovery_key_id: Option<u64>,
    pub status: String,
    pub requested_at: u64,
    pub execute_after: u64,
    pub metadata: serde_json::Value,
}

/// Límite para el incremento atómico de un ítem del carrito.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CartLimit {
    /// Falla con conflicto si la cantidad resultante supera el máximo (stock).
    Max(u32),
    /// Capa la cantidad resultante al máximo (merge con tope de stock).
    Cap(u32),
}

/// Secreto TOTP de un usuario y último paso ya consumido (anti-replay).
#[derive(Clone, Debug)]
pub struct TotpSecretRecord {
    pub secret: Vec<u8>,
    pub last_used_step: Option<u64>,
}

/// Desafio MFA pendiente, persistido para permitir mas de una replica.
#[derive(Clone, Debug)]
pub struct MfaChallengeRecord {
    pub challenge_id: String,
    pub user_id: u64,
    pub expires_at: u64,
    pub attempts: u32,
}

/// Reserva de intento de login: fila tentativa que se libera al completar
/// el login con exito (finalize_login) y queda como fallo si no.
#[derive(Clone, Debug)]
pub struct LoginAttemptReservation {
    pub id: u64,
    pub key: String,
    pub ip: String,
    pub created_at: u64,
}

/// Valor centinela guardado mientras el dueño de una clave de
/// idempotencia todavía está creando el recurso. Nunca se devuelve al cliente.
pub fn idempotency_pending_value() -> serde_json::Value {
    serde_json::json!({ "__idempotency_pending": true })
}

/// Verdadero si el valor es el centinela de idempotencia pendiente.
pub fn is_idempotency_pending(value: &serde_json::Value) -> bool {
    value
        .get("__idempotency_pending")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// Frontera de persistencia usada por los handlers.
#[async_trait]
pub trait UserStore: Send + Sync {
    async fn find_user_by_email(&self, email: &str) -> Option<User>;
    async fn find_user(&self, id: u64) -> Option<User>;
    async fn find_user_with_role(&self, role: &str) -> Option<User>;
    async fn create_user(&self, user: NewUser) -> Result<User, StoreError>;
    async fn update_user_password(
        &self,
        user_id: u64,
        password_hash: &str,
        now: u64,
    ) -> Result<(), StoreError>;
    async fn mark_login(&self, user_id: u64, now: u64) -> Result<(), StoreError>;
    async fn set_user_status(
        &self,
        user_id: u64,
        status: UserStatus,
        now: u64,
    ) -> Result<(), StoreError>;
    async fn set_user_roles(
        &self,
        user_id: u64,
        roles: Vec<String>,
        now: u64,
    ) -> Result<(), StoreError>;

    async fn create_session(&self, session: NewSession) -> Result<Session, StoreError>;
    async fn find_session_by_hash(&self, token_hash: &str) -> Option<Session>;
    async fn find_session(&self, id: u64) -> Option<Session>;
    async fn touch_session(
        &self,
        id: u64,
        now: u64,
        idle_expires_at: u64,
    ) -> Result<(), StoreError>;
    async fn update_session_csrf(&self, id: u64, csrf_hash: &str) -> Result<(), StoreError>;
    async fn set_session_mfa(&self, id: u64, now: u64) -> Result<(), StoreError>;
    async fn set_session_step_up(&self, id: u64, now: u64) -> Result<(), StoreError>;
    async fn revoke_session(&self, id: u64, now: u64) -> Result<(), StoreError>;
    async fn revoke_all_sessions(&self, user_id: u64, now: u64) -> Result<(), StoreError>;
    async fn list_sessions(&self, user_id: u64) -> Vec<Session>;

    async fn create_email_token(&self, token: NewEmailToken) -> Result<(), StoreError>;
    async fn consume_email_token(
        &self,
        kind: &str,
        token_hash: &str,
        now: u64,
    ) -> Result<u64, StoreError>;

    async fn cart_for_user(&self, user_id: u64, now: u64) -> Result<Cart, StoreError>;
    async fn cart_items(&self, cart_id: u64) -> Vec<CartItem>;
    async fn find_cart_item(&self, item_id: u64) -> Option<CartItem>;
    async fn find_cart_item_by_sku(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
    ) -> Option<CartItem>;
    async fn set_cart_item_qty(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
        qty: u32,
        now: u64,
    ) -> Result<CartItem, StoreError>;
    async fn delete_cart_item(&self, item_id: u64) -> Result<(), StoreError>;

    async fn create_order(&self, order: NewOrder) -> Result<Order, StoreError>;
    async fn find_order(&self, public_id: &str) -> Option<Order>;
    async fn find_order_by_tracking_hash(&self, hash: &str) -> Option<Order>;

    async fn record_login_attempt(&self, attempt: LoginAttempt);
    async fn failed_login_attempts(&self, key: &str, ip: &str, since: u64) -> usize;

    async fn record_audit(&self, event: AuditEvent);
    async fn create_recovery_request(
        &self,
        request: NewRecoveryRequest,
    ) -> Result<RecoveryRequestRecord, StoreError>;

    async fn get_idempotency(&self, key: &str) -> Option<serde_json::Value>;
    async fn save_idempotency(&self, key: &str, value: serde_json::Value);

    /// Incremento atómico de un ítem del carrito. La lectura de la cantidad
    /// actual, el cálculo y la escritura ocurren en una sola operación del
    /// almacén: dos peticiones concurrentes nunca pierden cantidades.
    /// Devuelve el ítem ya actualizado.
    async fn increment_cart_item(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
        delta: u32,
        limit: CartLimit,
        now: u64,
    ) -> Result<CartItem, StoreError> {
        let current = self
            .find_cart_item_by_sku(cart_id, product_id, variant_id)
            .await
            .map_or(0, |item| item.qty);
        let desired = current.saturating_add(delta);
        let final_qty = match limit {
            CartLimit::Max(max) => {
                if desired > max {
                    return Err(StoreError::Conflict("insufficient_stock"));
                }
                desired
            }
            CartLimit::Cap(cap) => desired.min(cap),
        };
        if final_qty == 0 {
            return Err(StoreError::Conflict("invalid_quantity"));
        }
        self.set_cart_item_qty(cart_id, product_id, variant_id, final_qty, now)
            .await
    }

    /// Reserva atómica de un intento de login: si los fallos en la ventana
    /// (desde el último éxito) ya llegaron al límite, devuelve false sin
    /// registrar; si no, registra el fallo tentativo y devuelve true.
    /// El handler registra el éxito después, lo que reinicia el conteo.
    async fn try_reserve_login_attempt(
        &self,
        key: &str,
        ip: &str,
        now: u64,
        limit: usize,
        since: u64,
    ) -> bool {
        if self.failed_login_attempts(key, ip, since).await >= limit {
            return false;
        }
        self.record_login_attempt(LoginAttempt {
            id: 0,
            key: key.to_owned(),
            ip: ip.to_owned(),
            success: false,
            created_at: now,
        })
        .await;
        true
    }

    /// Reclama una clave de idempotencia de forma atómica. Solo el primer
    /// llamante recibe true; los demás deben esperar con
    /// claim_or_wait_idempotency. Sin reclamo, un check-then-act
    /// permitiría duplicados bajo concurrencia (check-then-act).
    async fn claim_idempotency(&self, key: &str) -> bool {
        if self.get_idempotency(key).await.is_some() {
            return false;
        }
        self.save_idempotency(key, idempotency_pending_value())
            .await;
        true
    }

    /// Libera una clave reclamada que no llegó a completarse (error del
    /// creador), para que un reintento posterior pueda reclamarla.
    async fn release_idempotency(&self, _key: &str) {}

    /// Secreto TOTP del usuario, si tiene uno configurado.
    async fn find_totp_secret(&self, _user_id: u64) -> Option<TotpSecretRecord> {
        None
    }

    /// Configura (o rota) el secreto TOTP de un usuario.
    async fn set_user_totp_secret(
        &self,
        _user_id: u64,
        _secret: &[u8],
        _now: u64,
    ) -> Result<(), StoreError> {
        Err(StoreError::Internal(
            "totp no soportado por este almacén".to_owned(),
        ))
    }

    /// Consume atómicamente un paso TOTP: devuelve true solo si el paso es
    /// mayor que el último consumido. Un código repetido devuelve false.
    async fn mark_totp_step_used(&self, _user_id: u64, _step: u64) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// Alta de cuenta + token de verificacion + auditoria como una unidad.
    /// Por defecto es secuencial; las implementaciones reales lo hacen en
    /// una sola transaccion / bajo un unico lock.
    async fn create_user_with_verify_token(
        &self,
        user: NewUser,
        token: Option<PendingEmailToken>,
        audit: Option<AuditEvent>,
    ) -> Result<User, StoreError> {
        let created = self.create_user(user).await?;
        if let Some(token) = token {
            self.create_email_token(NewEmailToken {
                user_id: created.id,
                kind: token.kind,
                token_hash: token.token_hash,
                expires_at: token.expires_at,
                created_at: token.created_at,
            })
            .await?;
        }
        if let Some(mut audit) = audit {
            if audit.actor_user_id.is_none() {
                audit.actor_user_id = Some(created.id);
            }
            self.record_audit(audit).await;
        }
        Ok(created)
    }

    /// Cierra un login exitoso: intento exitoso + ultima conexion +
    /// auditoria. Por defecto secuencial; las reales usan una transaccion.
    async fn finalize_login(
        &self,
        reservation: Option<LoginAttemptReservation>,
        success_attempt: Option<LoginAttempt>,
        mark_login_user: Option<u64>,
        now: u64,
        audit: Option<AuditEvent>,
    ) -> Result<(), StoreError> {
        if let Some(reservation) = &reservation {
            self.release_login_reservation(reservation).await;
        }
        if let Some(attempt) = success_attempt {
            self.record_login_attempt(attempt).await;
        }
        if let Some(user_id) = mark_login_user {
            self.mark_login(user_id, now).await?;
        }
        if let Some(event) = audit {
            self.record_audit(event).await;
        }
        Ok(())
    }

    /// Touch de sesion + rotacion CSRF en una sola escritura.
    async fn touch_session_csrf(
        &self,
        id: u64,
        now: u64,
        idle_expires_at: u64,
        csrf_hash: &str,
    ) -> Result<(), StoreError> {
        self.touch_session(id, now, idle_expires_at).await?;
        self.update_session_csrf(id, csrf_hash).await
    }

    /// Reserva un cupo de intento de login (fila tentativa). Devuelve la
    /// reserva si hay cupo; None si los fallos en ventana llegaron al limite.
    async fn reserve_login_attempt(
        &self,
        key: &str,
        ip: &str,
        now: u64,
        limit: usize,
        since: u64,
    ) -> Option<LoginAttemptReservation> {
        if self.failed_login_attempts(key, ip, since).await >= limit {
            return None;
        }
        self.record_login_attempt(LoginAttempt {
            id: 0,
            key: key.to_owned(),
            ip: ip.to_owned(),
            success: false,
            created_at: now,
        })
        .await;
        Some(LoginAttemptReservation {
            id: 0,
            key: key.to_owned(),
            ip: ip.to_owned(),
            created_at: now,
        })
    }

    /// Libera una reserva (al completar el login con exito).
    async fn release_login_reservation(&self, _reservation: &LoginAttemptReservation) {}

    async fn create_mfa_challenge(
        &self,
        _challenge_id: &str,
        _user_id: u64,
        _expires_at: u64,
        _now: u64,
    ) -> Result<(), StoreError> {
        Err(StoreError::Internal(
            "challenges MFA no soportados por este almacén".to_owned(),
        ))
    }

    async fn get_mfa_challenge(
        &self,
        _challenge_id: &str,
        _now: u64,
    ) -> Option<MfaChallengeRecord> {
        None
    }

    async fn remove_mfa_challenge(&self, _challenge_id: &str) {}

    /// Cuenta un fallo TOTP; devuelve true si el challenge sigue vivo.
    async fn record_failed_mfa_attempt(&self, _challenge_id: &str) -> bool {
        false
    }
}

/// Resultado de reclamar una clave de idempotencia.
pub enum IdempotencyClaim {
    /// El llamante reclamó la clave y debe crear el recurso.
    Claimed,
    /// Otro llamante ya completó la operación; repetir su respuesta.
    Completed(serde_json::Value),
    /// Sigue pendiente tras la espera; responder conflicto al cliente.
    InProgress,
}

/// Reclama la clave o espera la respuesta de quien la reclamó. Si el
/// creador falla y libera la clave, se reintenta el reclamo.
pub async fn claim_or_wait_idempotency(store: &dyn UserStore, key: &str) -> IdempotencyClaim {
    for _ in 0..3 {
        if store.claim_idempotency(key).await {
            return IdempotencyClaim::Claimed;
        }
        for _ in 0..200 {
            match store.get_idempotency(key).await {
                Some(value) if !is_idempotency_pending(&value) => {
                    return IdempotencyClaim::Completed(value);
                }
                Some(_) => {}
                None => break,
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    IdempotencyClaim::InProgress
}

/// Implementación en memoria, aislada por `AppState`.
#[derive(Clone, Default)]
pub struct InMemoryStore {
    inner: Arc<RwLock<Inner>>,
}

#[derive(Default)]
struct Inner {
    next_user_id: u64,
    next_session_id: u64,
    next_email_token_id: u64,
    next_cart_id: u64,
    next_cart_item_id: u64,
    next_order_id: u64,
    next_order_item_id: u64,
    next_recovery_id: u64,
    users: Vec<User>,
    sessions: Vec<Session>,
    session_by_hash: HashMap<String, u64>,
    email_tokens: Vec<EmailTokenRecord>,
    carts: Vec<Cart>,
    cart_items: Vec<CartItem>,
    orders: Vec<Order>,
    login_attempts: Vec<LoginAttempt>,
    audit: Vec<AuditEvent>,
    recovery_requests: Vec<RecoveryRequestRecord>,
    idempotency: HashMap<String, serde_json::Value>,
    totp_secrets: HashMap<u64, TotpSecretRecord>,
    mfa_challenges: HashMap<String, MfaChallengeRecord>,
    next_login_attempt_id: u64,
}

/// Conteo de fallos de login en la ventana, desde el último éxito.
/// Misma semántica para la lectura y para la reserva atómica.
fn count_failed_attempts(attempts: &[LoginAttempt], key: &str, ip: &str, since: u64) -> usize {
    let last_success = attempts
        .iter()
        .filter(|attempt| {
            attempt.key == key && attempt.ip == ip && attempt.success && attempt.created_at >= since
        })
        .map(|attempt| attempt.created_at)
        .max();
    attempts
        .iter()
        .filter(|attempt| {
            attempt.key == key
                && attempt.ip == ip
                && !attempt.success
                && attempt.created_at >= since
                && last_success.is_none_or(|success| attempt.created_at > success)
        })
        .count()
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Carga usuarios iniciales (fixtures de contrato o migración futura).
    pub fn with_users(self, users: Vec<User>) -> Self {
        {
            let mut inner = self.write();
            let max_id = users.iter().map(|user| user.id).max().unwrap_or(0);
            inner.next_user_id = inner.next_user_id.max(max_id);
            inner.users.extend(users);
        }
        self
    }

    /// Logica de alta con el lock ya tomado (permite componer la tx de registro).
    fn create_user_locked(inner: &mut Inner, new_user: NewUser) -> Result<User, StoreError> {
        if inner
            .users
            .iter()
            .any(|user| user.email.eq_ignore_ascii_case(&new_user.email))
        {
            return Err(StoreError::DuplicateEmail);
        }
        if inner
            .users
            .iter()
            .any(|user| user.public_id == new_user.public_id)
        {
            return Err(StoreError::Conflict("public_id_conflict"));
        }
        inner.next_user_id += 1;
        let id = inner.next_user_id;
        let user = User {
            id,
            public_id: new_user.public_id,
            email: new_user.email.to_ascii_lowercase(),
            password_hash: new_user.password_hash,
            display_name: new_user.display_name,
            kind: new_user.kind,
            status: new_user.status,
            created_at: new_user.created_at,
            updated_at: new_user.created_at,
            last_login_at: None,
            roles: new_user.roles,
        };
        inner.users.push(user.clone());
        Ok(user)
    }

    /// Asocia un secreto TOTP a un usuario (fixtures y alta de MFA).
    pub fn with_totp_secret(self, user_id: u64, secret: Vec<u8>) -> Self {
        self.write().totp_secrets.insert(
            user_id,
            TotpSecretRecord {
                secret,
                last_used_step: None,
            },
        );
        self
    }

    fn read(&self) -> RwLockReadGuard<'_, Inner> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[async_trait]
impl UserStore for InMemoryStore {
    async fn find_user_by_email(&self, email: &str) -> Option<User> {
        let email = email.to_ascii_lowercase();
        self.read()
            .users
            .iter()
            .find(|user| user.email.eq_ignore_ascii_case(&email))
            .cloned()
    }

    async fn find_user(&self, id: u64) -> Option<User> {
        self.read().users.iter().find(|user| user.id == id).cloned()
    }

    async fn find_user_with_role(&self, role: &str) -> Option<User> {
        self.read()
            .users
            .iter()
            .find(|user| user.roles.iter().any(|assigned| assigned == role))
            .cloned()
    }

    async fn create_user(&self, new_user: NewUser) -> Result<User, StoreError> {
        let mut inner = self.write();
        Self::create_user_locked(&mut inner, new_user)
    }

    async fn update_user_password(
        &self,
        user_id: u64,
        password_hash: &str,
        now: u64,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        let user = inner
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or(StoreError::NotFound)?;
        user.password_hash = password_hash.to_owned();
        user.updated_at = now;
        Ok(())
    }

    async fn mark_login(&self, user_id: u64, now: u64) -> Result<(), StoreError> {
        let mut inner = self.write();
        let user = inner
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or(StoreError::NotFound)?;
        user.last_login_at = Some(now);
        user.updated_at = now;
        Ok(())
    }

    async fn set_user_status(
        &self,
        user_id: u64,
        status: UserStatus,
        now: u64,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        let user = inner
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or(StoreError::NotFound)?;
        user.status = status;
        user.updated_at = now;
        Ok(())
    }

    async fn set_user_roles(
        &self,
        user_id: u64,
        roles: Vec<String>,
        now: u64,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        let user = inner
            .users
            .iter_mut()
            .find(|user| user.id == user_id)
            .ok_or(StoreError::NotFound)?;
        user.roles = roles;
        user.updated_at = now;
        Ok(())
    }

    async fn create_session(&self, new_session: NewSession) -> Result<Session, StoreError> {
        let mut inner = self.write();
        if inner.session_by_hash.contains_key(&new_session.token_hash) {
            return Err(StoreError::Conflict("session_conflict"));
        }
        inner.next_session_id += 1;
        let id = inner.next_session_id;
        let session = Session {
            id,
            user_id: new_session.user_id,
            token_hash: new_session.token_hash,
            csrf_hash: new_session.csrf_hash,
            kind: new_session.kind,
            created_at: new_session.created_at,
            last_seen_at: new_session.last_seen_at,
            idle_expires_at: new_session.idle_expires_at,
            expires_at: new_session.expires_at,
            revoked_at: None,
            mfa_at: None,
            step_up_at: None,
            ip: new_session.ip,
            user_agent: new_session.user_agent,
        };
        inner.session_by_hash.insert(session.token_hash.clone(), id);
        inner.sessions.push(session.clone());
        Ok(session)
    }

    async fn find_session_by_hash(&self, token_hash: &str) -> Option<Session> {
        let inner = self.read();
        inner
            .session_by_hash
            .get(token_hash)
            .and_then(|id| inner.sessions.iter().find(|session| session.id == *id))
            .cloned()
    }

    async fn find_session(&self, id: u64) -> Option<Session> {
        self.read()
            .sessions
            .iter()
            .find(|session| session.id == id)
            .cloned()
    }

    async fn touch_session(
        &self,
        id: u64,
        now: u64,
        idle_expires_at: u64,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        let session = inner
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        session.last_seen_at = now;
        session.idle_expires_at = idle_expires_at;
        Ok(())
    }

    async fn update_session_csrf(&self, id: u64, csrf_hash: &str) -> Result<(), StoreError> {
        let mut inner = self.write();
        let session = inner
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        session.csrf_hash = csrf_hash.to_owned();
        Ok(())
    }

    async fn set_session_mfa(&self, id: u64, now: u64) -> Result<(), StoreError> {
        let mut inner = self.write();
        let session = inner
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        session.mfa_at = Some(now);
        Ok(())
    }

    async fn set_session_step_up(&self, id: u64, now: u64) -> Result<(), StoreError> {
        let mut inner = self.write();
        let session = inner
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        session.step_up_at = Some(now);
        Ok(())
    }

    async fn revoke_session(&self, id: u64, now: u64) -> Result<(), StoreError> {
        let mut inner = self.write();
        let session = inner
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        session.revoked_at = Some(now);
        Ok(())
    }

    async fn revoke_all_sessions(&self, user_id: u64, now: u64) -> Result<(), StoreError> {
        let mut inner = self.write();
        let mut found = false;
        for session in inner
            .sessions
            .iter_mut()
            .filter(|session| session.user_id == user_id)
        {
            found = true;
            if session.revoked_at.is_none() {
                session.revoked_at = Some(now);
            }
        }
        if !found {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    async fn list_sessions(&self, user_id: u64) -> Vec<Session> {
        let mut sessions: Vec<Session> = self
            .read()
            .sessions
            .iter()
            .filter(|session| session.user_id == user_id && session.revoked_at.is_none())
            .cloned()
            .collect();
        sessions.sort_by_key(|session| session.id);
        sessions
    }

    async fn create_email_token(&self, token: NewEmailToken) -> Result<(), StoreError> {
        let mut inner = self.write();
        inner.next_email_token_id += 1;
        let id = inner.next_email_token_id;
        inner.email_tokens.push(EmailTokenRecord {
            id,
            user_id: token.user_id,
            kind: token.kind,
            token_hash: token.token_hash,
            expires_at: token.expires_at,
            used_at: None,
            created_at: token.created_at,
        });
        Ok(())
    }

    async fn consume_email_token(
        &self,
        kind: &str,
        token_hash: &str,
        now: u64,
    ) -> Result<u64, StoreError> {
        let mut inner = self.write();
        let token = inner
            .email_tokens
            .iter_mut()
            .find(|token| {
                token.kind == kind
                    && token.token_hash == token_hash
                    && token.used_at.is_none()
                    && token.expires_at > now
            })
            .ok_or(StoreError::InvalidToken)?;
        token.used_at = Some(now);
        Ok(token.user_id)
    }

    async fn cart_for_user(&self, user_id: u64, now: u64) -> Result<Cart, StoreError> {
        let mut inner = self.write();
        if let Some(cart) = inner.carts.iter().find(|cart| cart.user_id == user_id) {
            return Ok(cart.clone());
        }
        inner.next_cart_id += 1;
        let cart = Cart {
            id: inner.next_cart_id,
            user_id,
            created_at: now,
            updated_at: now,
        };
        inner.carts.push(cart.clone());
        Ok(cart)
    }

    async fn cart_items(&self, cart_id: u64) -> Vec<CartItem> {
        let mut items: Vec<CartItem> = self
            .read()
            .cart_items
            .iter()
            .filter(|item| item.cart_id == cart_id)
            .cloned()
            .collect();
        items.sort_by_key(|item| (item.position, item.id));
        items
    }

    async fn find_cart_item(&self, item_id: u64) -> Option<CartItem> {
        self.read()
            .cart_items
            .iter()
            .find(|item| item.id == item_id)
            .cloned()
    }

    async fn find_cart_item_by_sku(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
    ) -> Option<CartItem> {
        self.read()
            .cart_items
            .iter()
            .find(|item| {
                item.cart_id == cart_id
                    && item.product_id == product_id
                    && item.variant_id == variant_id
            })
            .cloned()
    }

    async fn set_cart_item_qty(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
        qty: u32,
        now: u64,
    ) -> Result<CartItem, StoreError> {
        let mut inner = self.write();
        if qty == 0 {
            return Err(StoreError::Conflict("invalid_quantity"));
        }
        if let Some(item) = inner.cart_items.iter_mut().find(|item| {
            item.cart_id == cart_id
                && item.product_id == product_id
                && item.variant_id == variant_id
        }) {
            item.qty = qty;
            item.updated_at = now;
            return Ok(item.clone());
        }
        inner.next_cart_item_id += 1;
        let position = inner
            .cart_items
            .iter()
            .filter(|item| item.cart_id == cart_id)
            .count() as u32;
        let item = CartItem {
            id: inner.next_cart_item_id,
            cart_id,
            product_id,
            variant_id,
            qty,
            position,
            added_at: now,
            updated_at: now,
        };
        inner.cart_items.push(item.clone());
        Ok(item)
    }

    async fn delete_cart_item(&self, item_id: u64) -> Result<(), StoreError> {
        let mut inner = self.write();
        let before = inner.cart_items.len();
        inner.cart_items.retain(|item| item.id != item_id);
        if inner.cart_items.len() == before {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    async fn create_order(&self, order: NewOrder) -> Result<Order, StoreError> {
        let mut inner = self.write();
        if inner
            .orders
            .iter()
            .any(|existing| existing.public_id == order.public_id)
        {
            return Err(StoreError::Conflict("order_conflict"));
        }
        inner.next_order_id += 1;
        let order_id = inner.next_order_id;
        let mut items = Vec::with_capacity(order.items.len());
        for new_item in order.items {
            inner.next_order_item_id += 1;
            let line_total_clp = new_item.unit_price_clp * i64::from(new_item.qty);
            items.push(OrderItem {
                id: inner.next_order_item_id,
                order_id,
                product_id: new_item.product_id,
                variant_id: new_item.variant_id,
                sku: new_item.sku,
                name: new_item.name,
                unit_price_clp: new_item.unit_price_clp,
                qty: new_item.qty,
                line_total_clp,
                attrs_json: new_item.attrs_json,
            });
        }
        let audit = order.audit;
        let order = Order {
            id: order_id,
            public_id: order.public_id,
            user_id: order.user_id,
            contact_email: order.contact_email,
            status: crate::models::OrderStatus::Pending,
            subtotal_clp: order.subtotal_clp,
            shipping_clp: order.shipping_clp,
            total_clp: order.total_clp,
            tracking_token_hash: order.tracking_token_hash,
            shipping_address_json: order.shipping_address_json,
            metadata: order.metadata,
            created_at: order.created_at,
            updated_at: order.created_at,
            items,
        };
        inner.orders.push(order.clone());
        if let Some(event) = audit {
            inner.audit.push(event);
        }
        Ok(order)
    }

    async fn find_order(&self, public_id: &str) -> Option<Order> {
        self.read()
            .orders
            .iter()
            .find(|order| order.public_id == public_id)
            .cloned()
    }

    async fn find_order_by_tracking_hash(&self, hash: &str) -> Option<Order> {
        self.read()
            .orders
            .iter()
            .find(|order| order.tracking_token_hash == hash)
            .cloned()
    }

    async fn record_login_attempt(&self, attempt: LoginAttempt) {
        let mut inner = self.write();
        let mut attempt = attempt;
        if attempt.id == 0 {
            inner.next_login_attempt_id += 1;
            attempt.id = inner.next_login_attempt_id;
        }
        inner.login_attempts.push(attempt);
    }

    async fn failed_login_attempts(&self, key: &str, ip: &str, since: u64) -> usize {
        let inner = self.read();
        let last_success = inner
            .login_attempts
            .iter()
            .filter(|attempt| {
                attempt.key == key
                    && attempt.ip == ip
                    && attempt.success
                    && attempt.created_at >= since
            })
            .map(|attempt| attempt.created_at)
            .max();
        inner
            .login_attempts
            .iter()
            .filter(|attempt| {
                attempt.key == key
                    && attempt.ip == ip
                    && !attempt.success
                    && attempt.created_at >= since
                    && last_success.is_none_or(|success| attempt.created_at > success)
            })
            .count()
    }

    async fn record_audit(&self, event: AuditEvent) {
        self.write().audit.push(event);
    }

    async fn create_recovery_request(
        &self,
        request: NewRecoveryRequest,
    ) -> Result<RecoveryRequestRecord, StoreError> {
        let mut inner = self.write();
        inner.next_recovery_id += 1;
        let record = RecoveryRequestRecord {
            id: inner.next_recovery_id,
            user_id: request.user_id,
            recovery_key_id: request.recovery_key_id,
            status: request.status,
            requested_at: request.requested_at,
            execute_after: request.execute_after,
            approved_by: None,
            metadata: request.metadata,
        };
        inner.recovery_requests.push(record.clone());
        Ok(record)
    }

    async fn increment_cart_item(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
        delta: u32,
        limit: CartLimit,
        now: u64,
    ) -> Result<CartItem, StoreError> {
        let mut inner = self.write();
        if delta == 0 {
            return Err(StoreError::Conflict("invalid_quantity"));
        }
        let existing_qty = inner
            .cart_items
            .iter()
            .find(|item| {
                item.cart_id == cart_id
                    && item.product_id == product_id
                    && item.variant_id == variant_id
            })
            .map_or(0, |item| item.qty);
        let desired = existing_qty.saturating_add(delta);
        let final_qty = match limit {
            CartLimit::Max(max) => {
                if desired > max {
                    return Err(StoreError::Conflict("insufficient_stock"));
                }
                desired
            }
            CartLimit::Cap(cap) => desired.min(cap),
        };
        if final_qty == 0 {
            return Err(StoreError::Conflict("invalid_quantity"));
        }
        if let Some(item) = inner.cart_items.iter_mut().find(|item| {
            item.cart_id == cart_id
                && item.product_id == product_id
                && item.variant_id == variant_id
        }) {
            item.qty = final_qty;
            item.updated_at = now;
            return Ok(item.clone());
        }
        inner.next_cart_item_id += 1;
        let position = inner
            .cart_items
            .iter()
            .filter(|item| item.cart_id == cart_id)
            .count() as u32;
        let item = CartItem {
            id: inner.next_cart_item_id,
            cart_id,
            product_id,
            variant_id,
            qty: final_qty,
            position,
            added_at: now,
            updated_at: now,
        };
        inner.cart_items.push(item.clone());
        Ok(item)
    }

    async fn try_reserve_login_attempt(
        &self,
        key: &str,
        ip: &str,
        now: u64,
        limit: usize,
        since: u64,
    ) -> bool {
        let mut inner = self.write();
        inner
            .login_attempts
            .retain(|attempt| attempt.created_at >= since);
        if count_failed_attempts(&inner.login_attempts, key, ip, since) >= limit {
            return false;
        }
        inner.next_login_attempt_id += 1;
        let attempt_id = inner.next_login_attempt_id;
        inner.login_attempts.push(LoginAttempt {
            id: attempt_id,
            key: key.to_owned(),
            ip: ip.to_owned(),
            success: false,
            created_at: now,
        });
        true
    }

    async fn find_totp_secret(&self, user_id: u64) -> Option<TotpSecretRecord> {
        self.read().totp_secrets.get(&user_id).cloned()
    }

    async fn set_user_totp_secret(
        &self,
        user_id: u64,
        secret: &[u8],
        _now: u64,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        let record = inner
            .totp_secrets
            .entry(user_id)
            .or_insert(TotpSecretRecord {
                secret: Vec::new(),
                last_used_step: None,
            });
        record.secret = secret.to_vec();
        Ok(())
    }

    async fn mark_totp_step_used(&self, user_id: u64, step: u64) -> Result<bool, StoreError> {
        let mut inner = self.write();
        let Some(record) = inner.totp_secrets.get_mut(&user_id) else {
            return Ok(false);
        };
        if record.last_used_step.is_some_and(|last| step <= last) {
            return Ok(false);
        }
        record.last_used_step = Some(step);
        Ok(true)
    }

    async fn create_user_with_verify_token(
        &self,
        user: NewUser,
        token: Option<PendingEmailToken>,
        audit: Option<AuditEvent>,
    ) -> Result<User, StoreError> {
        let mut inner = self.write();
        let created = Self::create_user_locked(&mut inner, user)?;
        if let Some(token) = token {
            inner.next_email_token_id += 1;
            let token_id = inner.next_email_token_id;
            inner.email_tokens.push(EmailTokenRecord {
                id: token_id,
                user_id: created.id,
                kind: token.kind,
                token_hash: token.token_hash,
                expires_at: token.expires_at,
                used_at: None,
                created_at: token.created_at,
            });
        }
        if let Some(mut event) = audit {
            if event.actor_user_id.is_none() {
                event.actor_user_id = Some(created.id);
            }
            inner.audit.push(event);
        }
        Ok(created)
    }

    async fn finalize_login(
        &self,
        reservation: Option<LoginAttemptReservation>,
        success_attempt: Option<LoginAttempt>,
        mark_login_user: Option<u64>,
        now: u64,
        audit: Option<AuditEvent>,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        if let Some(reservation) = &reservation
            && reservation.id != 0
        {
            inner
                .login_attempts
                .retain(|attempt| attempt.id != reservation.id);
        }
        if let Some(user_id) = mark_login_user
            && !inner.users.iter().any(|user| user.id == user_id)
        {
            return Err(StoreError::NotFound);
        }
        if let Some(mut attempt) = success_attempt {
            if attempt.id == 0 {
                inner.next_login_attempt_id += 1;
                attempt.id = inner.next_login_attempt_id;
            }
            inner.login_attempts.push(attempt);
        }
        if let Some(user_id) = mark_login_user {
            let user = inner
                .users
                .iter_mut()
                .find(|user| user.id == user_id)
                .ok_or(StoreError::NotFound)?;
            user.last_login_at = Some(now);
            user.updated_at = now;
        }
        if let Some(event) = audit {
            inner.audit.push(event);
        }
        Ok(())
    }

    async fn touch_session_csrf(
        &self,
        id: u64,
        now: u64,
        idle_expires_at: u64,
        csrf_hash: &str,
    ) -> Result<(), StoreError> {
        let mut inner = self.write();
        let session = inner
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        session.last_seen_at = now;
        session.idle_expires_at = idle_expires_at;
        session.csrf_hash = csrf_hash.to_owned();
        Ok(())
    }

    async fn reserve_login_attempt(
        &self,
        key: &str,
        ip: &str,
        now: u64,
        limit: usize,
        since: u64,
    ) -> Option<LoginAttemptReservation> {
        let mut inner = self.write();
        inner
            .login_attempts
            .retain(|attempt| attempt.created_at >= since);
        if count_failed_attempts(&inner.login_attempts, key, ip, since) >= limit {
            return None;
        }
        inner.next_login_attempt_id += 1;
        let id = inner.next_login_attempt_id;
        inner.login_attempts.push(LoginAttempt {
            id,
            key: key.to_owned(),
            ip: ip.to_owned(),
            success: false,
            created_at: now,
        });
        Some(LoginAttemptReservation {
            id,
            key: key.to_owned(),
            ip: ip.to_owned(),
            created_at: now,
        })
    }

    async fn release_login_reservation(&self, reservation: &LoginAttemptReservation) {
        if reservation.id == 0 {
            return;
        }
        self.write()
            .login_attempts
            .retain(|attempt| attempt.id != reservation.id);
    }

    async fn create_mfa_challenge(
        &self,
        challenge_id: &str,
        user_id: u64,
        expires_at: u64,
        _now: u64,
    ) -> Result<(), StoreError> {
        self.write().mfa_challenges.insert(
            challenge_id.to_owned(),
            MfaChallengeRecord {
                challenge_id: challenge_id.to_owned(),
                user_id,
                expires_at,
                attempts: 0,
            },
        );
        Ok(())
    }

    async fn get_mfa_challenge(&self, challenge_id: &str, now: u64) -> Option<MfaChallengeRecord> {
        let mut inner = self.write();
        let record = inner.mfa_challenges.get(challenge_id)?.clone();
        if record.expires_at > now && record.attempts < 5 {
            return Some(record);
        }
        inner.mfa_challenges.remove(challenge_id);
        None
    }

    async fn remove_mfa_challenge(&self, challenge_id: &str) {
        self.write().mfa_challenges.remove(challenge_id);
    }

    async fn record_failed_mfa_attempt(&self, challenge_id: &str) -> bool {
        let mut inner = self.write();
        let Some(record) = inner.mfa_challenges.get_mut(challenge_id) else {
            return false;
        };
        record.attempts += 1;
        if record.attempts >= 5 {
            inner.mfa_challenges.remove(challenge_id);
            return false;
        }
        true
    }

    async fn get_idempotency(&self, key: &str) -> Option<serde_json::Value> {
        self.read().idempotency.get(key).cloned()
    }

    async fn save_idempotency(&self, key: &str, value: serde_json::Value) {
        self.write().idempotency.insert(key.to_owned(), value);
    }

    async fn claim_idempotency(&self, key: &str) -> bool {
        let mut inner = self.write();
        if inner.idempotency.contains_key(key) {
            return false;
        }
        inner
            .idempotency
            .insert(key.to_owned(), idempotency_pending_value());
        true
    }

    async fn release_idempotency(&self, key: &str) {
        let mut inner = self.write();
        if inner
            .idempotency
            .get(key)
            .is_some_and(is_idempotency_pending)
        {
            inner.idempotency.remove(key);
        }
    }
}

/// Los helpers de rol se mantienen aquí para no duplicar la tabla en los handlers.
pub fn role_permissions(roles: &[String]) -> Vec<String> {
    let mut permissions = Vec::new();
    for role in roles {
        match role.as_str() {
            "editor" => permissions.extend(
                ["catalog:read", "catalog:write"]
                    .iter()
                    .map(|value| (*value).to_owned()),
            ),
            "manager" => permissions.extend(
                [
                    "catalog:read",
                    "catalog:write",
                    "catalog:delete",
                    "orders:read",
                ]
                .iter()
                .map(|value| (*value).to_owned()),
            ),
            "admin" => permissions.extend(
                [
                    "catalog:read",
                    "catalog:write",
                    "catalog:delete",
                    "orders:read",
                    "users:read",
                    "audit:read",
                ]
                .iter()
                .map(|value| (*value).to_owned()),
            ),
            "owner" => permissions.extend(
                [
                    "catalog:read",
                    "catalog:write",
                    "catalog:delete",
                    "orders:read",
                    "users:read",
                    "users:manage",
                    "audit:read",
                    "settings:manage",
                ]
                .iter()
                .map(|value| (*value).to_owned()),
            ),
            _ => {}
        }
    }
    permissions.sort();
    permissions.dedup();
    permissions
}
