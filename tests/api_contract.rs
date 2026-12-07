//! Contrato HTTP documentado en \`docs/hechos-base-datos-y-backend.md\` §3 y §4.2.
//!
//! Estado esperado: ROJO. La API actual solo expone \`GET /health\`; cada test
//! falla con 404 frente al status documentado. Cuando se implementen los
//! endpoints, estos tests son el criterio de aceptacion.
//!
//! Supuestos de fixture marcados con \`SUPUESTO\` en el comentario de cada test.
//! Si el contrato se precisa distinto, se ajusta el fixture, no la asercion.

mod common;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use common::{call, first_cookie, get, json, json_request, raw_request, read, set_cookies};
use serde_json::{Value, json};

const CLIENTE: &str = "cliente@example.com";
const ADMIN: &str = "admin@example.com";
const PASSWORD: &str = "fixture-password-not-real-9X";
const INVITADO: &str = "invitado@example.com";

async fn login(
    app: &mut Router,
    path: &str,
    email: &str,
    password: &str,
) -> (StatusCode, Option<String>) {
    let request = json_request(
        Method::POST,
        path,
        &json!({ "email": email, "password": password }),
    );
    let (status, headers, _) = read(call(app, request).await).await;
    (status, first_cookie(&headers))
}

/// Obtiene un token CSRF vigente para la sesión. `GET /auth/me` lo rota.
async fn csrf_token(app: &mut Router, cookie: &str) -> String {
    let request = Request::builder()
        .method(Method::GET)
        .uri("/auth/me")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = read(call(app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fixture: /auth/me debe emitir CSRF; body={}",
        String::from_utf8_lossy(&body)
    );
    json(&body)["csrf_token"]
        .as_str()
        .expect("csrf_token")
        .to_owned()
}

// ---------------------------------------------------------------------------
// T-API-01 — login de cliente: sesion opaca, sin TOTP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_01_login_cliente_devuelve_sesion_opaca_sin_totp() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": CLIENTE, "password": PASSWORD }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    let text = String::from_utf8_lossy(&body);

    assert_eq!(status, StatusCode::OK, "body={text}");
    let value = json(&body);
    assert!(
        value.get("mfa_required").is_none(),
        "un cliente no debe recibir challenge TOTP: {text}"
    );

    let cookies = set_cookies(&headers);
    assert!(!cookies.is_empty(), "debe emitir una cookie de sesion");
    for cookie in &cookies {
        assert!(cookie.contains("HttpOnly"), "cookie sin HttpOnly: {cookie}");
        assert!(cookie.contains("Secure"), "cookie sin Secure: {cookie}");
        assert!(cookie.contains("SameSite"), "cookie sin SameSite: {cookie}");
    }
}

// ---------------------------------------------------------------------------
// T-API-02 — login de admin sin TOTP no crea sesion completa
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_02_admin_login_sin_totp_no_crea_sesion() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/admin/auth/login",
        &json!({ "email": ADMIN, "password": PASSWORD }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    let text = String::from_utf8_lossy(&body);

    assert_eq!(
        status,
        StatusCode::OK,
        "SUPUESTO: password correcta responde mfa_required; body={text}"
    );
    let value = json(&body);
    let challenge = value
        .get("mfa_required")
        .or_else(|| value.get("status"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert_eq!(challenge, "mfa_required", "body={text}");
    assert!(
        set_cookies(&headers).is_empty(),
        "sin TOTP no debe emitirse cookie de sesion admin"
    );
}

// ---------------------------------------------------------------------------
// T-API-04 — step-up: sin sesion no se puede iniciar
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_04_step_up_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/admin/auth/step-up",
        &json!({ "password": PASSWORD, "code": "000000" }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "sin sesion el step-up no puede ejecutarse; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// T-API-05 — carrito privado: sesion obligatoria e IDOR
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_05_cart_sin_sesion_devuelve_401() {
    let mut app = nullstore_users::app();
    let (status, _, body) = read(call(&mut app, get("/cart")).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "GET /cart exige sesion de cliente; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_05b_cart_item_de_otro_usuario_devuelve_404() {
    // Usuario A crea un item.
    let mut app = nullstore_users::app();
    let (login_a, cookie_a) = login(&mut app, "/auth/login", CLIENTE, PASSWORD).await;
    assert_eq!(
        login_a,
        StatusCode::OK,
        "fixture: login de A debe funcionar"
    );
    let cookie_a = cookie_a.expect("fixture: cookie de A");
    let csrf_a = csrf_token(&mut app, &cookie_a).await;

    let add = Request::builder()
        .method(Method::POST)
        .uri("/cart/items")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &cookie_a)
        .header("x-csrf-token", &csrf_a)
        .body(Body::from(r#"{"product_id":1,"variant_id":null,"qty":1}"#))
        .unwrap();
    let (add_status, _, add_body_bytes) = read(call(&mut app, add).await).await;
    assert_eq!(
        add_status,
        StatusCode::CREATED,
        "SUPUESTO: crear item responde 201; body={}",
        String::from_utf8_lossy(&add_body_bytes)
    );
    let item_id = json(&add_body_bytes)["id"].as_i64().expect("item.id");

    // Usuario B intenta leer/modificar el item de A.
    let (login_b, cookie_b) = login(&mut app, "/auth/login", INVITADO, PASSWORD).await;
    assert_eq!(
        login_b,
        StatusCode::OK,
        "fixture: login de B debe funcionar"
    );
    let cookie_b = cookie_b.expect("fixture: cookie de B");
    let csrf_b = csrf_token(&mut app, &cookie_b).await;

    let request = Request::builder()
        .method(Method::PATCH)
        .uri(format!("/cart/items/{item_id}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie_b)
        .header("x-csrf-token", csrf_b)
        .body(Body::from(r#"{"qty":2}"#))
        .unwrap();
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "IDOR: el item ajeno no debe revelarse; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// T-API-09 — checkout con email vacio
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_09_checkout_email_vacio_devuelve_422() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/orders",
        &json!({
            "contact_email": "",
            "items": [{ "product_id": 1, "qty": 1 }]
        }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "contact_email vacio es validacion de campo; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_09b_checkout_email_solo_espacios_devuelve_422() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/orders",
        &json!({
            "contact_email": "   ",
            "items": [{ "product_id": 1, "qty": 1 }]
        }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "SUPUESTO: trim() en la API; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// T-API-10 — tracking con token invalido
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_10_tracking_invalido_devuelve_404_json() {
    let mut app = nullstore_users::app();
    let (status, headers, body) =
        read(call(&mut app, get("/orders/track/not-a-token")).await).await;

    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "body={}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json"),
        "el 404 debe ser JSON de la API, no el 404 vacio del router"
    );
}

// ---------------------------------------------------------------------------
// T-API-11 — orden de otro usuario no visible
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_11_orden_de_otro_usuario_devuelve_404() {
    let mut app = nullstore_users::app();
    let create = json_request(
        Method::POST,
        "/orders",
        &json!({
            "contact_email": INVITADO,
            "items": [{ "product_id": 1, "qty": 1 }]
        }),
    );
    let (create_status, _, create_body) = read(call(&mut app, create).await).await;
    assert_eq!(
        create_status,
        StatusCode::CREATED,
        "SUPUESTO: checkout invitado responde 201; body={}",
        String::from_utf8_lossy(&create_body)
    );
    let public_id = json(&create_body)["public_id"]
        .as_str()
        .expect("public_id")
        .to_owned();

    let (login_status, cookie) = login(&mut app, "/auth/login", CLIENTE, PASSWORD).await;
    assert_eq!(
        login_status,
        StatusCode::OK,
        "fixture: login debe funcionar"
    );
    let cookie = cookie.expect("fixture: cookie");

    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("/orders/{public_id}"))
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "IDOR: la orden de otro no debe revelarse; body={}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// Seguridad: enumeracion, mass assignment, CSRF, sesiones, extractores
// ---------------------------------------------------------------------------

#[tokio::test]
async fn t_api_sec_01_login_no_revela_si_el_usuario_existe() {
    let mut app = nullstore_users::app();
    let unknown = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": "noexiste@example.com", "password": PASSWORD }),
    );
    let (unknown_status, _, unknown_body) = read(call(&mut app, unknown).await).await;

    let wrong = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": CLIENTE, "password": "otra-password-invalida" }),
    );
    let (wrong_status, _, wrong_body) = read(call(&mut app, wrong).await).await;

    assert_eq!(unknown_status, StatusCode::UNAUTHORIZED);
    assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        unknown_body, wrong_body,
        "la respuesta debe ser identica para no enumerar cuentas"
    );
}

#[tokio::test]
async fn t_api_sec_02_forgot_password_siempre_202() {
    let mut app = nullstore_users::app();
    let existing = json_request(
        Method::POST,
        "/auth/password/forgot",
        &json!({ "email": CLIENTE }),
    );
    let (existing_status, _, existing_body) = read(call(&mut app, existing).await).await;

    let unknown = json_request(
        Method::POST,
        "/auth/password/forgot",
        &json!({ "email": "noexiste@example.com" }),
    );
    let (unknown_status, _, unknown_body) = read(call(&mut app, unknown).await).await;

    assert_eq!(existing_status, StatusCode::ACCEPTED);
    assert_eq!(unknown_status, StatusCode::ACCEPTED);
    assert_eq!(existing_body, unknown_body);
}

#[tokio::test]
async fn t_api_sec_03_registro_no_permite_fijar_kind() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/auth/register",
        &json!({
            "email": "mass-assignment@example.com",
            "password": PASSWORD,
            "kind": "staff",
            "status": "active",
            "id": 1
        }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "SUPUESTO: campos privilegiados se rechazan; si se ignoran, el body no debe reflejar staff. body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_sec_04_registro_email_invalido_devuelve_422() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/auth/register",
        &json!({ "email": "not-an-email", "password": PASSWORD }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_sec_05_registro_password_vacia_devuelve_422() {
    let mut app = nullstore_users::app();
    let request = json_request(
        Method::POST,
        "/auth/register",
        &json!({ "email": "vacia@example.com", "password": "" }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_sec_06_mutacion_con_cookie_exige_csrf() {
    let mut app = nullstore_users::app();
    let (login_status, cookie) = login(&mut app, "/auth/login", CLIENTE, PASSWORD).await;
    assert_eq!(
        login_status,
        StatusCode::OK,
        "fixture: login debe funcionar"
    );
    let cookie = cookie.expect("fixture: cookie");

    let request = Request::builder()
        .method(Method::POST)
        .uri("/cart/items")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .body(Body::from(r#"{"product_id":1,"variant_id":null,"qty":1}"#))
        .unwrap();
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "sin token CSRF la mutacion debe rechazarse; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_sec_07_me_devuelve_usuario_roles_permisos_y_csrf() {
    let mut app = nullstore_users::app();
    let (login_status, cookie) = login(&mut app, "/auth/login", CLIENTE, PASSWORD).await;
    assert_eq!(
        login_status,
        StatusCode::OK,
        "fixture: login debe funcionar"
    );
    let cookie = cookie.expect("fixture: cookie");

    let request = Request::builder()
        .method(Method::GET)
        .uri("/auth/me")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::OK,
        "body={}",
        String::from_utf8_lossy(&body)
    );
    let value = json(&body);
    for field in ["user", "roles", "permissions", "csrf_token"] {
        assert!(
            value.get(field).is_some(),
            "GET /auth/me debe incluir {field}: {value}"
        );
    }
}

#[tokio::test]
async fn t_api_sec_08_logout_revoca_la_sesion() {
    let mut app = nullstore_users::app();
    let (login_status, cookie) = login(&mut app, "/auth/login", CLIENTE, PASSWORD).await;
    assert_eq!(
        login_status,
        StatusCode::OK,
        "fixture: login debe funcionar"
    );
    let cookie = cookie.expect("fixture: cookie");

    let logout = Request::builder()
        .method(Method::POST)
        .uri("/auth/logout")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    let (logout_status, _, _) = read(call(&mut app, logout).await).await;
    assert_eq!(
        logout_status,
        StatusCode::NO_CONTENT,
        "SUPUESTO: logout responde 204"
    );

    let me = Request::builder()
        .method(Method::GET)
        .uri("/auth/me")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let (me_status, _, body) = read(call(&mut app, me).await).await;
    assert_eq!(
        me_status,
        StatusCode::UNAUTHORIZED,
        "la sesion revocada no debe servir; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_sec_09_json_malformado_devuelve_400() {
    let mut app = nullstore_users::app();
    let request = raw_request(
        Method::POST,
        "/auth/login",
        Some("application/json"),
        r#"{"email":"cliente@example.com","#,
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "JSON invalido es 400 segun el contrato; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_sec_10_sin_content_type_devuelve_415() {
    let mut app = nullstore_users::app();
    let request = raw_request(
        Method::POST,
        "/auth/login",
        None,
        r#"{"email":"cliente@example.com","password":"x"}"#,
    );
    let (status, _, body) = read(call(&mut app, request).await).await;

    assert_eq!(
        status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "SUPUESTO: comportamiento del extractor Json de Axum 0.8; body={}",
        String::from_utf8_lossy(&body)
    );
}
