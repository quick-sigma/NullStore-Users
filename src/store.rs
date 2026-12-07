//! Almacén de usuarios, sesiones, carrito y órdenes.
//!
//! La API depende de `UserStore`, no de `InMemoryStore`. La implementación en
//! memoria permite que el contrato HTTP se pruebe sin tocar la rqlite
//! compartida. El adaptador rqlite puede añadirse después sin cambiar los
//! handlers.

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
    pub status: String,
    pub requested_at: u64,
    pub execute_after: u64,
    pub metadata: serde_json::Value,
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
        self.write().login_attempts.push(attempt);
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
            status: request.status,
            requested_at: request.requested_at,
            execute_after: request.execute_after,
            approved_by: None,
            metadata: request.metadata,
        };
        inner.recovery_requests.push(record.clone());
        Ok(record)
    }

    async fn get_idempotency(&self, key: &str) -> Option<serde_json::Value> {
        self.read().idempotency.get(key).cloned()
    }

    async fn save_idempotency(&self, key: &str, value: serde_json::Value) {
        self.write().idempotency.insert(key.to_owned(), value);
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
