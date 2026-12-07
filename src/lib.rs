//! API de usuarios y autenticación de NullStore (Axum 0.8).
//!
//! `app()` construye el router con fixtures deterministas para la suite de
//! contrato. `app_with_state(state)` es el constructor real: el binario usa
//! `AppState::from_env()`, que no crea cuentas de prueba.

pub mod error;
pub mod models;
pub mod routes;
pub mod rqlite;
pub mod security;
pub mod state;
pub mod store;

use axum::{
    Router,
    routing::{delete, get, patch, post},
};

pub use state::AppState;

/// Router con fixtures deterministas. Pensado para tests de contrato.
pub fn app() -> Router {
    app_with_state(AppState::with_fixtures())
}

/// Router con estado inyectable (issue #20).
pub fn app_with_state(state: AppState) -> Router {
    Router::new()
        .route("/health", get(routes::health::health))
        .route("/auth/register", post(routes::auth::register))
        .route("/auth/login", post(routes::auth::login))
        .route("/auth/logout", post(routes::auth::logout))
        .route("/auth/me", get(routes::auth::me))
        .route("/auth/password/forgot", post(routes::auth::forgot_password))
        .route("/auth/password/reset", post(routes::auth::reset_password))
        .route("/auth/email/verify", post(routes::auth::verify_email))
        .route("/auth/sessions", get(routes::auth::list_sessions))
        .route("/auth/sessions/{id}", delete(routes::auth::revoke_session))
        .route("/admin/auth/login", post(routes::admin::admin_login))
        .route(
            "/admin/auth/mfa/verify",
            post(routes::admin::admin_mfa_verify),
        )
        .route("/admin/auth/step-up", post(routes::admin::admin_step_up))
        .route("/admin/recovery", post(routes::admin::admin_recovery))
        .route(
            "/admin/users/{id}/roles",
            post(routes::admin::admin_change_roles),
        )
        .route("/cart", get(routes::cart::get_cart))
        .route("/cart/items", post(routes::cart::add_cart_item))
        .route(
            "/cart/items/{id}",
            patch(routes::cart::patch_cart_item).delete(routes::cart::delete_cart_item),
        )
        .route("/cart/merge", post(routes::cart::merge_cart))
        .route("/orders", post(routes::orders::create_order))
        .route("/orders/track/{token}", get(routes::orders::track_order))
        .route("/orders/{public_id}", get(routes::orders::get_order))
        .fallback(error::not_found_fallback)
        .with_state(state)
}
