//! Estado inyectable de la aplicación (issue #20).
//!
//! Los handlers reciben `State<AppState>` y dependen de traits, no de
//! implementaciones concretas. `AppState::with_fixtures` es el constructor de
//! contrato que usan los tests; `AppState::from_env` es el constructor del
//! binario y no crea cuentas de prueba.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;

use crate::{
    models::{Product, User, UserKind, UserStatus},
    rqlite::RqliteStore,
    security::{random_id, random_token, sha256_hex},
    store::{InMemoryStore, UserStore},
};

/// Contraseña de las cuentas fixture. Solo existe en `with_fixtures`.
pub const FIXTURE_PASSWORD: &str = "fixture-password-not-real-9X";

/// Secreto TOTP del admin fixture, en hexadecimal. Solo para tests.
const FIXTURE_ADMIN_TOTP_HEX: &str = "00112233445566778899aabbccddeeff00112233";
/// Llave de recuperación del owner fixture. Solo para tests.
const FIXTURE_OWNER_RECOVERY_KEY: &[u8] = b"fixture-owner-recovery-key-not-real";

/// Reloj inyectable.
pub trait Clock: Send + Sync {
    fn now_secs(&self) -> u64;
}

/// Reloj del sistema.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

/// Generador de tokens inyectable.
pub trait TokenSource: Send + Sync {
    fn token(&self, bytes: usize) -> String;
    fn public_id(&self, prefix: &str) -> String;
}

/// CSPRNG del sistema.
#[derive(Debug, Default)]
pub struct SystemTokens;

impl TokenSource for SystemTokens {
    fn token(&self, bytes: usize) -> String {
        random_token(bytes).expect("el CSPRNG del sistema debe responder")
    }

    fn public_id(&self, prefix: &str) -> String {
        random_id(prefix, 12).expect("el CSPRNG del sistema debe responder")
    }
}

/// Mensaje de email. El token nunca se loguea.
#[derive(Clone, Debug)]
pub struct EmailMessage {
    pub to: String,
    pub kind: String,
    pub token: String,
}

/// Frontera de email.
#[async_trait]
pub trait EmailSender: Send + Sync {
    async fn send(&self, message: EmailMessage) -> Result<(), String>;
}

/// Captura emails en memoria para tests de frontera.
#[derive(Clone, Debug, Default)]
pub struct InMemoryEmailSender {
    messages: Arc<Mutex<Vec<EmailMessage>>>,
}

impl InMemoryEmailSender {
    pub fn messages(&self) -> Vec<EmailMessage> {
        self.messages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[async_trait]
impl EmailSender for InMemoryEmailSender {
    async fn send(&self, message: EmailMessage) -> Result<(), String> {
        self.messages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(message);
        Ok(())
    }
}

/// Envío de desarrollo: registra destinatario y tipo, nunca el token.
#[derive(Debug, Default)]
pub struct LoggingEmailSender;

#[async_trait]
impl EmailSender for LoggingEmailSender {
    async fn send(&self, message: EmailMessage) -> Result<(), String> {
        tracing::info!(to = %message.to, kind = %message.kind, "email encolado");
        Ok(())
    }
}

/// Frontera de catálogo para stock y precio.
#[async_trait]
pub trait CatalogClient: Send + Sync {
    async fn product(&self, product_id: u64) -> Option<Product>;

    /// Descuenta stock de forma atomica en el checkout. Devuelve false si
    /// no hay stock suficiente (la orden no debe crearse ni descontarse).
    async fn decrement_stock(&self, _product_id: u64, _variant_id: Option<u64>, _qty: u32) -> bool {
        true
    }

    /// Revierte un descuento previo (compensacion si la orden falla).
    async fn restore_stock(&self, _product_id: u64, _variant_id: Option<u64>, _qty: u32) {}
}

/// Catálogo vacío para el binario hasta integrar el backend de productos.
#[derive(Debug, Default)]
pub struct EmptyCatalog;

#[async_trait]
impl CatalogClient for EmptyCatalog {
    async fn product(&self, _product_id: u64) -> Option<Product> {
        None
    }
}

/// Catálogo determinista de fixtures.
#[derive(Clone, Debug, Default)]
pub struct InMemoryCatalog {
    products: Arc<RwLock<HashMap<u64, Product>>>,
}

impl InMemoryCatalog {
    pub fn with_fixtures() -> Self {
        let mut products = HashMap::new();
        for id in 1..=12 {
            products.insert(
                id,
                Product {
                    id,
                    sku: format!("SKU-{id:03}"),
                    name: format!("Producto {id}"),
                    unit_price_clp: 1_000 * i64::try_from(id).unwrap_or_default(),
                    stock: 100,
                },
            );
        }
        Self {
            products: Arc::new(RwLock::new(products)),
        }
    }
}

#[async_trait]
impl CatalogClient for InMemoryCatalog {
    async fn product(&self, product_id: u64) -> Option<Product> {
        self.products
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&product_id)
            .cloned()
    }

    async fn decrement_stock(&self, product_id: u64, _variant_id: Option<u64>, qty: u32) -> bool {
        let mut products = self
            .products
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match products.get_mut(&product_id) {
            Some(product) if product.stock >= qty => {
                product.stock -= qty;
                true
            }
            _ => false,
        }
    }

    async fn restore_stock(&self, product_id: u64, _variant_id: Option<u64>, qty: u32) {
        let mut products = self
            .products
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(product) = products.get_mut(&product_id) {
            product.stock = product.stock.saturating_add(qty);
        }
    }
}

/// Configuración de sesión, CSRF y límites.
#[derive(Clone, Debug)]
pub struct Config {
    pub customer_cookie: String,
    pub admin_cookie: String,
    pub csrf_header: String,
    pub session_absolute_ttl: u64,
    pub session_idle_ttl: u64,
    pub admin_session_absolute_ttl: u64,
    pub admin_session_idle_ttl: u64,
    pub challenge_ttl: u64,
    pub step_up_ttl: u64,
    pub email_token_ttl: u64,
    pub recovery_delay: u64,
    pub login_rate_limit: usize,
    pub login_rate_window: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            customer_cookie: "__Host-ns_session".to_owned(),
            admin_cookie: "__Host-ns_admin".to_owned(),
            csrf_header: "x-csrf-token".to_owned(),
            session_absolute_ttl: 12 * 60 * 60,
            session_idle_ttl: 30 * 60,
            admin_session_absolute_ttl: 8 * 60 * 60,
            admin_session_idle_ttl: 15 * 60,
            challenge_ttl: 5 * 60,
            step_up_ttl: 10 * 60,
            email_token_ttl: 24 * 60 * 60,
            recovery_delay: 24 * 60 * 60,
            login_rate_limit: 5,
            login_rate_window: 15 * 60,
        }
    }
}

/// Estado compartido y clonable de la API.
#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn UserStore>,
    pub clock: Arc<dyn Clock>,
    pub tokens: Arc<dyn TokenSource>,
    pub email: Arc<dyn EmailSender>,
    pub catalog: Arc<dyn CatalogClient>,
    pub config: Arc<Config>,
    pub admin_totp_secret: Option<Arc<Vec<u8>>>,
    pub owner_recovery_key_hash: Option<Arc<String>>,
    /// Hash señuelo para igualar el costo de Argon2 en logins inexistentes.
    pub dummy_password_hash: Arc<String>,
}

impl AppState {
    /// Constructor de contrato: cuentas, catálogo y secretos deterministas.
    pub fn with_fixtures() -> Self {
        Self::with_fixtures_and_email(Arc::new(InMemoryEmailSender::default()))
    }

    /// Igual que `with_fixtures`, pero permite capturar los emails enviados.
    pub fn with_fixtures_and_email(email: Arc<InMemoryEmailSender>) -> Self {
        let password_hash =
            crate::security::fixture_password_hash(FIXTURE_PASSWORD).expect("hash fixture");
        let now = SystemClock.now_secs();
        let users = vec![
            fixture_user(
                1,
                "usr_fixture_cliente",
                "cliente@example.com",
                "Cliente",
                UserKind::Customer,
                vec!["customer"],
                &password_hash,
                now,
            ),
            fixture_user(
                2,
                "usr_fixture_admin",
                "admin@example.com",
                "Admin",
                UserKind::Staff,
                vec!["admin"],
                &password_hash,
                now,
            ),
            fixture_user(
                3,
                "usr_fixture_invitado",
                "invitado@example.com",
                "Invitado",
                UserKind::Customer,
                vec!["customer"],
                &password_hash,
                now,
            ),
            fixture_user(
                4,
                "usr_fixture_owner",
                "owner@example.com",
                "Owner",
                UserKind::Staff,
                vec!["owner"],
                &password_hash,
                now,
            ),
        ];
        let fixture_totp_secret = crate::security::decode_hex_secret(FIXTURE_ADMIN_TOTP_HEX);
        let mut memory_store = InMemoryStore::new().with_users(users);
        if let Some(secret) = &fixture_totp_secret {
            // Secreto TOTP por usuario: staff fixture (admin=2, owner=4).
            memory_store = memory_store
                .with_totp_secret(2, secret.clone())
                .with_totp_secret(4, secret.clone());
        }
        let store: Arc<dyn UserStore> = Arc::new(memory_store);
        Self {
            store,
            clock: Arc::new(SystemClock),
            tokens: Arc::new(SystemTokens),
            email,
            catalog: Arc::new(InMemoryCatalog::with_fixtures()),
            config: Arc::new(Config::default()),
            admin_totp_secret: fixture_totp_secret.map(Arc::new),
            owner_recovery_key_hash: Some(Arc::new(sha256_hex(FIXTURE_OWNER_RECOVERY_KEY))),
            dummy_password_hash: Arc::new(
                crate::security::fixture_password_hash(FIXTURE_PASSWORD)
                    .expect("hash señuelo de fixtures"),
            ),
        }
    }

    /// Constructor del binario: sin cuentas de prueba.
    pub fn from_env() -> Self {
        let admin_totp_secret = std::env::var("NULLSTORE_ADMIN_TOTP_SECRET_HEX")
            .ok()
            .and_then(|raw| crate::security::decode_hex_secret(&raw))
            .map(Arc::new);
        if admin_totp_secret.is_none() {
            tracing::warn!(
                "NULLSTORE_ADMIN_TOTP_SECRET_HEX no configurado; el MFA admin no aceptará códigos"
            );
        }
        let owner_recovery_key_hash = std::env::var("NULLSTORE_OWNER_RECOVERY_KEY_SHA256")
            .ok()
            .map(Arc::new);
        if owner_recovery_key_hash.is_none() {
            tracing::warn!(
                "NULLSTORE_OWNER_RECOVERY_KEY_SHA256 no configurado; la recuperación del owner está deshabilitada"
            );
        }
        // Persistencia real si RQLITE_* está completo; si no, memoria
        // (útil para desarrollo local, sin persistir entre reinicios).
        let (store, db_catalog): (Arc<dyn UserStore>, Option<Arc<dyn CatalogClient>>) =
            match RqliteStore::from_env() {
                Some(rqlite) => {
                    let catalog = rqlite.catalog_client();
                    (Arc::new(rqlite), Some(Arc::new(catalog)))
                }
                None => {
                    tracing::warn!(
                        "RQLITE_URL/RQLITE_USER/RQLITE_PASSWORD incompletos; usando InMemoryStore (sin persistencia)"
                    );
                    (Arc::new(InMemoryStore::new()), None)
                }
            };
        let catalog: Arc<dyn CatalogClient> =
            if std::env::var("NULLSTORE_CATALOG_FIXTURES").is_ok_and(|value| value == "1") {
                tracing::warn!(
                    "NULLSTORE_CATALOG_FIXTURES=1; catálogo fixture en memoria (solo stress/dev)"
                );
                Arc::new(InMemoryCatalog::with_fixtures())
            } else if let Some(catalog) = db_catalog {
                catalog
            } else {
                Arc::new(EmptyCatalog)
            };
        Self {
            store,
            clock: Arc::new(SystemClock),
            tokens: Arc::new(SystemTokens),
            email: Arc::new(LoggingEmailSender),
            catalog,
            config: Arc::new(Config::default()),
            admin_totp_secret,
            owner_recovery_key_hash,
            dummy_password_hash: Arc::new(
                crate::security::hash_password(FIXTURE_PASSWORD).expect("hash señuelo de arranque"),
            ),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fixture_user(
    id: u64,
    public_id: &str,
    email: &str,
    display_name: &str,
    kind: UserKind,
    roles: Vec<&str>,
    password_hash: &str,
    now: u64,
) -> User {
    User {
        id,
        public_id: public_id.to_owned(),
        email: email.to_owned(),
        password_hash: password_hash.to_owned(),
        display_name: display_name.to_owned(),
        kind,
        status: UserStatus::Active,
        created_at: now,
        updated_at: now,
        last_login_at: None,
        roles: roles.into_iter().map(str::to_owned).collect(),
    }
}
