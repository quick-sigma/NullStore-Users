pub mod routes;

use axum::{Router, routing::get};

/// Construye el router de la API.
pub fn app() -> Router {
    Router::new().route("/health", get(routes::health::health))
}
