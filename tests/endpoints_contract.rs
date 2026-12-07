//! Inventario de endpoints del backend de usuarios.
//!
//! Cubre las fronteras de autenticacion y autorizacion de cada ruta
//! documentada: toda ruta privada debe responder 401 sin sesion, toda
//! validacion de campo debe responder 422, y el login no debe permitir
//! enumeracion de cuentas. La implementacion todavia no existe, por eso la
//! suite esta en ROJO con 404.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use common::{call, get, json, json_request, read};
use serde_json::json;

const PASSWORD: &str = "fixture-password-not-real-9X";

fn request(method: Method, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .expect("request valida")
}

fn invalid_cookie_request(method: Method, uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .expect("request con cookie valida")
}

// ---------------------------------------------------------------------------
// Registro y recuperacion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_ep_01_register_success_returns_201() {
    let mut app = nullstore_users::app();
    let req = json_request(
        Method::POST,
        "/auth/register",
        &json!({ "email": "nuevo@example.com", "password": PASSWORD }),
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::CREATED,
        "SUPUESTO: alta de cliente responde 201; body={}",
        String::from_utf8_lossy(&body)
    );
    let value = json(&body);
    assert_ne!(
        value["kind"], "staff",
        "el registro publico nunca debe crear staff"
    );
}

#[tokio::test]
async fn t_api_ep_02_password_reset_sin_token_devuelve_422() {
    let mut app = nullstore_users::app();
    let req = json_request(Method::POST, "/auth/password/reset", &json!({}));
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "falta el token de un solo uso; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// Sesiones
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_ep_03_sessions_list_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let (status, _, body) = read(call(&mut app, get("/auth/sessions")).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_04_revoke_session_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = request(Method::DELETE, "/auth/sessions/1");
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_05_me_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let (status, _, body) = read(call(&mut app, get("/auth/me")).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_06_logout_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = request(Method::POST, "/auth/logout");
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_07_cookie_de_sesion_falsificada_no_autentica() {
    let mut app = nullstore_users::app();
    let req = invalid_cookie_request(
        Method::GET,
        "/auth/me",
        "__Host-ns_session=token-inventado-que-no-existe",
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "una cookie opaca desconocida no debe crear sesion; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// Carrito privado
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_ep_08_cart_add_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = json_request(
        Method::POST,
        "/cart/items",
        &json!({ "product_id": 1, "variant_id": null, "qty": 1 }),
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_09_cart_patch_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = json_request(Method::PATCH, "/cart/items/1", &json!({ "qty": 2 }));
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_10_cart_delete_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = request(Method::DELETE, "/cart/items/1");
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_11_cart_merge_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = json_request(
        Method::POST,
        "/cart/merge",
        &json!({ "items": [{ "product_id": 1, "qty": 1 }] }),
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// Ordenes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_ep_12_order_get_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let (status, _, body) = read(call(&mut app, get("/orders/abc123")).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "la orden privada exige dueno o admin; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// Administracion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_ep_13_admin_mfa_verify_sin_challenge_devuelve_401() {
    let mut app = nullstore_users::app();
    let req = json_request(
        Method::POST,
        "/admin/auth/mfa/verify",
        &json!({ "code": "000000" }),
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "sin challenge no se puede verificar TOTP; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_14_admin_recovery_sin_llave_devuelve_422() {
    let mut app = nullstore_users::app();
    let req = json_request(Method::POST, "/admin/recovery", &json!({}));
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "la llave maestra es obligatoria; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_ep_15_admin_login_no_enumera_cuentas() {
    let mut app = nullstore_users::app();
    let unknown = json_request(
        Method::POST,
        "/admin/auth/login",
        &json!({ "email": "noexiste-admin@example.com", "password": PASSWORD }),
    );
    let (unknown_status, _, unknown_body) = read(call(&mut app, unknown).await).await;

    let wrong = json_request(
        Method::POST,
        "/admin/auth/login",
        &json!({ "email": "admin@example.com", "password": "password-incorrecta" }),
    );
    let (wrong_status, _, wrong_body) = read(call(&mut app, wrong).await).await;

    assert_eq!(unknown_status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        unknown_body, wrong_body,
        "el login admin no debe distinguir cuenta inexistente de password mala"
    );
}
