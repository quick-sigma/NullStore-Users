//! Modelos de dominio compartidos por los handlers y el almacén en memoria.
//!
//! Las vistas (`*View`) son la representación pública: nunca incluyen hashes de
//! contraseña, tokens de sesión ni el hash del token de seguimiento.

use serde::{Deserialize, Serialize};

/// Tipo de cuenta. Un cliente no puede convertirse en staff desde el registro.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserKind {
    Customer,
    Staff,
}

impl UserKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Customer => "customer",
            Self::Staff => "staff",
        }
    }
}

/// Estado de la cuenta.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserStatus {
    Pending,
    Active,
    Disabled,
}

impl UserStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }
}

/// Cuenta persistida. `password_hash` nunca se serializa.
#[derive(Clone, Debug)]
pub struct User {
    pub id: u64,
    pub public_id: String,
    pub email: String,
    pub password_hash: String,
    pub display_name: String,
    pub kind: UserKind,
    pub status: UserStatus,
    pub created_at: u64,
    pub updated_at: u64,
    pub last_login_at: Option<u64>,
    pub roles: Vec<String>,
}

/// Representación pública de una cuenta.
#[derive(Clone, Debug, Serialize)]
pub struct UserView {
    pub id: u64,
    pub public_id: String,
    pub email: String,
    pub display_name: String,
    pub kind: UserKind,
    pub status: UserStatus,
    pub created_at: u64,
    pub last_login_at: Option<u64>,
}

impl From<&User> for UserView {
    fn from(user: &User) -> Self {
        Self {
            id: user.id,
            public_id: user.public_id.clone(),
            email: user.email.clone(),
            display_name: user.display_name.clone(),
            kind: user.kind,
            status: user.status,
            created_at: user.created_at,
            last_login_at: user.last_login_at,
        }
    }
}

/// Tipo de sesión. Un cliente no puede usar una cookie de administrador.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    Customer,
    Admin,
}

impl SessionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Customer => "customer",
            Self::Admin => "admin",
        }
    }
}

/// Sesión opaca. Solo se guarda el hash del token y el hash del token CSRF.
#[derive(Clone, Debug)]
pub struct Session {
    pub id: u64,
    pub user_id: u64,
    pub token_hash: String,
    pub csrf_hash: String,
    pub kind: SessionKind,
    pub created_at: u64,
    pub last_seen_at: u64,
    pub idle_expires_at: u64,
    pub expires_at: u64,
    pub revoked_at: Option<u64>,
    pub mfa_at: Option<u64>,
    pub step_up_at: Option<u64>,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

impl Session {
    pub fn is_valid(&self, now: u64) -> bool {
        self.revoked_at.is_none() && now < self.idle_expires_at && now < self.expires_at
    }
}

/// Representación pública de una sesión.
#[derive(Clone, Debug, Serialize)]
pub struct SessionView {
    pub id: u64,
    pub kind: SessionKind,
    pub created_at: u64,
    pub last_seen_at: u64,
    pub expires_at: u64,
    pub current: bool,
}

/// Carrito privado de un usuario.
#[derive(Clone, Debug)]
pub struct Cart {
    pub id: u64,
    pub user_id: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Ítem del carrito privado.
#[derive(Clone, Debug)]
pub struct CartItem {
    pub id: u64,
    pub cart_id: u64,
    pub product_id: u64,
    pub variant_id: Option<u64>,
    pub qty: u32,
    pub position: u32,
    pub added_at: u64,
    pub updated_at: u64,
}

/// Ítem de carrito con precio resuelto por el catálogo.
#[derive(Clone, Debug, Serialize)]
pub struct CartItemView {
    pub id: u64,
    pub product_id: u64,
    pub variant_id: Option<u64>,
    pub qty: u32,
    pub unit_price_clp: i64,
    pub line_total_clp: i64,
}

/// Carrito completo.
#[derive(Clone, Debug, Serialize)]
pub struct CartView {
    pub items: Vec<CartItemView>,
    pub subtotal_clp: i64,
    pub total_clp: i64,
}

/// Estado de una orden.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrderStatus {
    Pending,
    Paid,
    Fulfilled,
    Cancelled,
    Refunded,
}

impl OrderStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Paid => "paid",
            Self::Fulfilled => "fulfilled",
            Self::Cancelled => "cancelled",
            Self::Refunded => "refunded",
        }
    }
}

/// Ítem de orden con snapshots del catálogo.
#[derive(Clone, Debug)]
pub struct OrderItem {
    pub id: u64,
    pub order_id: u64,
    pub product_id: u64,
    pub variant_id: Option<u64>,
    pub sku: String,
    pub name: String,
    pub unit_price_clp: i64,
    pub qty: u32,
    pub line_total_clp: i64,
    pub attrs_json: String,
}

impl OrderItem {
    pub fn view(&self) -> OrderItemView {
        OrderItemView {
            product_id: self.product_id,
            variant_id: self.variant_id,
            sku: self.sku.clone(),
            name: self.name.clone(),
            unit_price_clp: self.unit_price_clp,
            qty: self.qty,
            line_total_clp: self.line_total_clp,
        }
    }
}

/// Orden de invitado o de usuario registrado.
#[derive(Clone, Debug)]
pub struct Order {
    pub id: u64,
    pub public_id: String,
    pub user_id: Option<u64>,
    pub contact_email: String,
    pub status: OrderStatus,
    pub subtotal_clp: i64,
    pub shipping_clp: i64,
    pub total_clp: i64,
    pub tracking_token_hash: String,
    pub shipping_address_json: String,
    pub metadata: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub items: Vec<OrderItem>,
}

impl Order {
    pub fn view(&self) -> OrderView {
        OrderView {
            public_id: self.public_id.clone(),
            contact_email: self.contact_email.clone(),
            status: self.status,
            subtotal_clp: self.subtotal_clp,
            shipping_clp: self.shipping_clp,
            total_clp: self.total_clp,
            created_at: self.created_at,
            items: self.items.iter().map(OrderItem::view).collect(),
        }
    }
}

/// Vista pública de una orden.
#[derive(Clone, Debug, Serialize)]
pub struct OrderView {
    pub public_id: String,
    pub contact_email: String,
    pub status: OrderStatus,
    pub subtotal_clp: i64,
    pub shipping_clp: i64,
    pub total_clp: i64,
    pub created_at: u64,
    pub items: Vec<OrderItemView>,
}

/// Ítem de orden en la vista.
#[derive(Clone, Debug, Serialize)]
pub struct OrderItemView {
    pub product_id: u64,
    pub variant_id: Option<u64>,
    pub sku: String,
    pub name: String,
    pub unit_price_clp: i64,
    pub qty: u32,
    pub line_total_clp: i64,
}

/// Producto mínimo del catálogo.
#[derive(Clone, Debug)]
pub struct Product {
    pub id: u64,
    pub sku: String,
    pub name: String,
    pub unit_price_clp: i64,
    pub stock: u32,
}

/// Registro de auditoría append-only.
#[derive(Clone, Debug)]
pub struct AuditEvent {
    pub actor_user_id: Option<u64>,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<String>,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub metadata: serde_json::Value,
    pub created_at: u64,
}

/// Token de email de un solo uso.
#[derive(Clone, Debug)]
pub struct EmailTokenRecord {
    pub id: u64,
    pub user_id: u64,
    pub kind: String,
    pub token_hash: String,
    pub expires_at: u64,
    pub used_at: Option<u64>,
    pub created_at: u64,
}

/// Solicitud de recuperación del owner.
#[derive(Clone, Debug)]
pub struct RecoveryRequestRecord {
    pub id: u64,
    pub user_id: u64,
    pub recovery_key_id: Option<u64>,
    pub status: String,
    pub requested_at: u64,
    pub execute_after: u64,
    pub approved_by: Option<u64>,
    pub metadata: serde_json::Value,
}

/// Intento de login para rate limiting.
#[derive(Clone, Debug)]
pub struct LoginAttempt {
    pub id: u64,
    pub key: String,
    pub ip: String,
    pub success: bool,
    pub created_at: u64,
}
