//! Flujos completos de la implementación: carrito, órdenes, admin, reset e
//! inyección de dependencias.
//!
//! Complementa los contratos negativos de `api_contract.rs` y
//! `endpoints_contract.rs` con caminos felices y efectos persistentes.

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Body,
    http::{HeaderValue, Method, Request, StatusCode, header},
};
use common::{call, first_cookie, get, json, json_request, read, set_cookies};
use nullstore_users::{
    app, app_with_state,
    security::{decode_hex_secret, generate_totp},
    state::{AppState, Clock, InMemoryEmailSender},
};
use serde_json::{Value, json};

const PASSWORD: &str = "fixture-password-not-real-9X";
const FIXTURE_TOTP_HEX: &str = "00112233445566778899aabbccddeeff00112233";

struct AuthSession {
    cookie: String,
    csrf: String,
}

async fn login_client(app: &mut Router, email: &str) -> AuthSession {
    login_with(app, email, PASSWORD).await
}

async fn login_with(app: &mut Router, email: &str, password: &str) -> AuthSession {
    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": email, "password": password }),
    );
    let (status, headers, body) = read(call(app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "login de {email}: {}",
        String::from_utf8_lossy(&body)
    );
    let cookie = first_cookie(&headers).expect("cookie de sesión");
    let csrf = json(&body)["csrf_token"]
        .as_str()
        .expect("csrf_token")
        .to_owned();
    AuthSession { cookie, csrf }
}

fn with_session(
    method: Method,
    uri: &str,
    session: &AuthSession,
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, &session.cookie)
        .header("x-csrf-token", &session.csrf);
    if let Some(body) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder
            .body(Body::from(serde_json::to_vec(&body).expect("json")))
            .expect("request con body")
    } else {
        builder.body(Body::empty()).expect("request sin body")
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("reloj del sistema")
        .as_secs()
}

#[tokio::test]
async fn cart_crud_merge_and_isolation() {
    let mut app = app();
    let cliente = login_client(&mut app, "cliente@example.com").await;

    let request = with_session(Method::GET, "/cart", &cliente, None);
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json(&body)["items"], json!([]));

    let request = with_session(
        Method::POST,
        "/cart/items",
        &cliente,
        Some(json!({ "product_id": 1, "variant_id": null, "qty": 1 })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let item_one = json(&body)["id"].as_u64().expect("item id");

    let merge = json!({
        "merge_id": "merge-fixture-1",
        "items": [
            { "product_id": 1, "qty": 2 },
            { "product_id": 2, "qty": 1 }
        ]
    });
    let request = with_session(Method::POST, "/cart/merge", &cliente, Some(merge.clone()));
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let merged = json(&body);
    assert_eq!(merged["adjusted"], json!([]));
    assert_eq!(merged["cart"]["items"].as_array().expect("items").len(), 2);

    let request = with_session(Method::POST, "/cart/merge", &cliente, Some(merge));
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json(&body),
        merged,
        "el mismo merge_id debe ser idempotente"
    );

    let request = with_session(
        Method::PATCH,
        &format!("/cart/items/{item_one}"),
        &cliente,
        Some(json!({ "qty": 5 })),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);

    let request = with_session(
        Method::DELETE,
        &format!("/cart/items/{item_one}"),
        &cliente,
        None,
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let request = with_session(Method::GET, "/cart", &cliente, None);
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    let cart = json(&body);
    let items = cart["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["product_id"], 2);
    let item_two = items[0]["id"].as_u64().expect("item id");

    let invitado = login_client(&mut app, "invitado@example.com").await;
    let request = with_session(Method::GET, "/cart", &invitado, None);
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json(&body)["items"], json!([]));

    let request = with_session(
        Method::PATCH,
        &format!("/cart/items/{item_two}"),
        &invitado,
        Some(json!({ "qty": 2 })),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "IDOR de carrito");
}

#[tokio::test]
async fn guest_checkout_tracking_idempotency_and_ownership() {
    let mut app = app();
    let order_body = json!({
        "contact_email": "invitado@example.com",
        "items": [{ "product_id": 1, "qty": 2 }]
    });
    let request = json_request(Method::POST, "/orders", &order_body);
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let order = json(&body);
    let public_id = order["public_id"].as_str().expect("public_id").to_owned();
    let tracking = order["tracking_token"]
        .as_str()
        .expect("tracking_token")
        .to_owned();
    assert_eq!(order["total_clp"], 2_000);

    let request = get(&format!("/orders/track/{tracking}"));
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json(&body)["public_id"], public_id);

    let request = get(&format!("/orders/{public_id}"));
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let cliente = login_client(&mut app, "cliente@example.com").await;
    let request = with_session(Method::GET, &format!("/orders/{public_id}"), &cliente, None);
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "orden de invitado no es del cliente"
    );

    let request = json_request(
        Method::POST,
        "/orders",
        &json!({
            "contact_email": "invitado@example.com",
            "items": [
                { "product_id": 1, "qty": 60 },
                { "product_id": 1, "qty": 60 }
            ]
        }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "el stock se valida por SKU acumulado, no por línea"
    );

    let mut first = json_request(Method::POST, "/orders", &order_body);
    first
        .headers_mut()
        .insert("idempotency-key", HeaderValue::from_static("order-retry-1"));
    let (status, _, first_body) = read(call(&mut app, first).await).await;
    assert_eq!(status, StatusCode::CREATED);
    let first_value = json(&first_body);

    let mut second = json_request(Method::POST, "/orders", &order_body);
    second
        .headers_mut()
        .insert("idempotency-key", HeaderValue::from_static("order-retry-1"));
    let (status, _, second_body) = read(call(&mut app, second).await).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        json(&second_body),
        first_value,
        "reintentar con Idempotency-Key no debe duplicar la orden"
    );
}

#[tokio::test]
async fn admin_mfa_step_up_and_role_change() {
    let mut app = app();
    let request = json_request(
        Method::POST,
        "/admin/auth/login",
        &json!({ "email": "owner@example.com", "password": PASSWORD }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    assert!(set_cookies(&headers).is_empty(), "sin TOTP no hay cookie");
    let challenge = json(&body)["challenge_id"]
        .as_str()
        .expect("challenge")
        .to_owned();

    let secret = decode_hex_secret(FIXTURE_TOTP_HEX).expect("secreto fixture");
    let code = generate_totp(&secret, now_secs()).expect("código TOTP");
    let request = json_request(
        Method::POST,
        "/admin/auth/mfa/verify",
        &json!({ "challenge_id": challenge, "code": code }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let cookie = first_cookie(&headers).expect("cookie admin");
    let admin_csrf = json(&body)["csrf_token"].as_str().expect("csrf").to_owned();
    let admin = AuthSession {
        cookie,
        csrf: admin_csrf,
    };

    let request = with_session(Method::GET, "/auth/me", &admin, None);
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    let rotated_csrf = json(&body)["csrf_token"]
        .as_str()
        .expect("csrf rotado")
        .to_owned();
    let admin = AuthSession {
        cookie: admin.cookie,
        csrf: rotated_csrf,
    };

    let request = with_session(
        Method::POST,
        "/admin/users/3/roles",
        &admin,
        Some(json!({ "role": "editor" })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(json(&body)["code"], "step_up_required");

    let code = generate_totp(&secret, now_secs()).expect("código TOTP");
    let request = with_session(
        Method::POST,
        "/admin/auth/step-up",
        &admin,
        Some(json!({ "password": PASSWORD, "code": code })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let request = with_session(
        Method::POST,
        "/admin/users/3/roles",
        &admin,
        Some(json!({ "role": "editor" })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(json(&body)["roles"], json!(["editor"]));
}

#[tokio::test]
async fn register_verify_and_reset_revoke_sessions() {
    let email = Arc::new(InMemoryEmailSender::default());
    let state = AppState::with_fixtures_and_email(email.clone());
    let mut app = app_with_state(state);

    let request = json_request(
        Method::POST,
        "/auth/register",
        &json!({ "email": "nuevo@example.com", "password": "nueva-password-9X" }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );

    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": "nuevo@example.com", "password": "nueva-password-9X" }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "pending no puede entrar");

    let verify_token = email
        .messages()
        .into_iter()
        .find(|message| message.kind == "verify")
        .expect("email de verificación")
        .token;
    let request = json_request(
        Method::POST,
        "/auth/email/verify",
        &json!({ "token": verify_token }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let session = login_with(&mut app, "nuevo@example.com", "nueva-password-9X").await;

    let request = json_request(
        Method::POST,
        "/auth/password/forgot",
        &json!({ "email": "nuevo@example.com" }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let reset_token = email
        .messages()
        .into_iter()
        .rfind(|message| message.kind == "reset")
        .expect("email de reset")
        .token;

    let request = json_request(
        Method::POST,
        "/auth/password/reset",
        &json!({ "token": reset_token, "password": "otra-password-9X" }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let request = with_session(Method::GET, "/auth/me", &session, None);
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "reset revoca sesiones");

    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": "nuevo@example.com", "password": "nueva-password-9X" }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let _session = login_with(&mut app, "nuevo@example.com", "otra-password-9X").await;
}

#[tokio::test]
async fn login_rate_limit_returns_429() {
    let mut app = app();
    for _ in 0..5 {
        let request = json_request(
            Method::POST,
            "/auth/login",
            &json!({ "email": "noexiste@example.com", "password": PASSWORD }),
        );
        let (status, _, _) = read(call(&mut app, request).await).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": "noexiste@example.com", "password": PASSWORD }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(json(&body)["code"], "rate_limited");
}

#[derive(Clone)]
struct TestClock(Arc<AtomicU64>);

impl Clock for TestClock {
    fn now_secs(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn injected_clock_expires_the_session() {
    let mut state = AppState::with_fixtures();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    state.clock = Arc::new(TestClock(clock.clone()));
    let mut app = app_with_state(state);

    let session = login_client(&mut app, "cliente@example.com").await;
    let request = with_session(Method::GET, "/auth/me", &session, None);
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);

    clock.fetch_add(13 * 60 * 60, Ordering::SeqCst);
    let request = with_session(Method::GET, "/auth/me", &session, None);
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "TTL absoluto vencido");
}

#[tokio::test]
async fn sessions_can_be_listed_and_revoked() {
    let mut app = app();
    let first = login_client(&mut app, "cliente@example.com").await;
    let second = login_client(&mut app, "cliente@example.com").await;

    let request = with_session(Method::GET, "/auth/sessions", &first, None);
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    let sessions = json(&body)["sessions"]
        .as_array()
        .expect("sesiones")
        .clone();
    assert_eq!(sessions.len(), 2);
    let other_id = sessions
        .iter()
        .find(|session| session["current"] == false)
        .and_then(|session| session["id"].as_u64())
        .expect("sesión secundaria");

    let request = with_session(
        Method::DELETE,
        &format!("/auth/sessions/{other_id}"),
        &first,
        None,
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let request = with_session(Method::GET, "/auth/me", &second, None);
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "sesión revocada");
}
