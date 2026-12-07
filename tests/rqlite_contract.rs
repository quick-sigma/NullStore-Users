//! Integración con el contenedor rqlite de prueba (Podman 127.0.0.1:4002).
//!
//! Solo corre si RQLITE_TEST_URL está definido; sin la variable, el test
//! termina como SKIP explícito y la suite normal no toca ninguna base.
//! Requiere las migraciones aplicadas:
//!
//!   python3 simulation/apply_db_container.py
//!   RQLITE_TEST_URL=http://127.0.0.1:4002 RQLITE_TEST_USER=SQlite \
//!   RQLITE_TEST_PASSWORD=test cargo nextest run -E 'test(rqlite_)'
//!
//! Cubre el flujo completo contra la base real: registro, verificación,
//! login, carrito, checkout idempotente, y admin con TOTP por usuario
//! (incluido el rechazo de replay del mismo código).

mod common;

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Body,
    http::{HeaderValue, Method, Request, StatusCode, header},
};
use common::{call, first_cookie, json, json_request, read, set_cookies};
use nullstore_users::{
    app_with_state,
    models::{UserKind, UserStatus},
    security::{decode_hex_secret, generate_totp, hash_password},
    state::{AppState, InMemoryEmailSender},
    store::{NewUser, UserStore},
};
use serde_json::{Value, json};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("reloj del sistema")
        .as_secs()
}

fn session_request(
    method: Method,
    uri: &str,
    cookie: &str,
    csrf: &str,
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, cookie)
        .header("x-csrf-token", csrf);
    if let Some(value) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder
            .body(Body::from(serde_json::to_vec(&value).expect("json")))
            .expect("request con body")
    } else {
        builder.body(Body::empty()).expect("request sin body")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rqlite_end_to_end_flow() {
    let Ok(url) = std::env::var("RQLITE_TEST_URL") else {
        eprintln!("SKIP rqlite: define RQLITE_TEST_URL (ver cabecera del archivo)");
        return;
    };
    let user = std::env::var("RQLITE_TEST_USER").unwrap_or_else(|_| "SQlite".to_owned());
    let password = std::env::var("RQLITE_TEST_PASSWORD").expect("RQLITE_TEST_PASSWORD");
    let store = Arc::new(
        nullstore_users::rqlite::RqliteStore::new(&url, &user, &password)
            .expect("cliente rqlite válido"),
    );

    let email_sender = Arc::new(InMemoryEmailSender::default());
    let mut state = AppState::with_fixtures_and_email(email_sender.clone());
    state.store = store.clone();
    // Sin respaldo global: el TOTP debe salir de la fila del usuario.
    state.admin_totp_secret = None;
    // Catalogo real sobre la misma DB (RqliteCatalog), con id propio de test.
    state.catalog = Arc::new(store.catalog_client());
    let catalog_tables_before = store
        .query_raw(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('product', 'variant')",
            &[],
        )
        .await
        .expect("listar tablas de catalogo");
    let created_catalog_tables = catalog_tables_before.is_empty();
    if created_catalog_tables {
        store
            .execute_raw("CREATE TABLE product (id INTEGER PRIMARY KEY, name TEXT NOT NULL, description_md TEXT NOT NULL, sku TEXT NOT NULL, barcode TEXT NOT NULL, brand TEXT NOT NULL, status TEXT NOT NULL, category_id INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL)", &[])
            .await
            .expect("crear tabla product");
        store
            .execute_raw("CREATE TABLE variant (id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL, parent_id INTEGER, sku TEXT NOT NULL, barcode TEXT NOT NULL, price_clp INTEGER NOT NULL, attrs TEXT NOT NULL DEFAULT '{}')", &[])
            .await
            .expect("crear tabla variant");
        store
            .execute_raw("CREATE TABLE category (id INTEGER PRIMARY KEY, parent_id INTEGER, name TEXT NOT NULL, slug TEXT NOT NULL)", &[])
            .await
            .expect("crear tabla category");
    }
    store
        .execute_raw("INSERT OR IGNORE INTO category(id,parent_id,name,slug) VALUES(900001,NULL,'Categoria E2E','categoria-e2e')", &[])
        .await
        .expect("seed categoria e2e");
    store
        .execute_raw("INSERT OR IGNORE INTO product(id,name,description_md,sku,barcode,brand,status,category_id,created_at,updated_at) VALUES(900001,'Producto E2E','','SKU-E2E-900001','900001','Test','active',900001,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')", &[])
        .await
        .expect("seed producto e2e");
    store
        .execute_raw("INSERT OR IGNORE INTO variant(id,product_id,parent_id,sku,barcode,price_clp,attrs) VALUES(900001,900001,NULL,'SKU-E2E-900001-V1','900001',1000,'{}')", &[])
        .await
        .expect("seed variante e2e");
    let mut app: Router = app_with_state(state);

    let suffix = now_secs();
    let email = format!("rqlite-e2e-{suffix}@example.com");
    let password_cliente = "rqlite-e2e-password-9X";

    // Registro -> login pendiente rechazado -> verificación -> login.
    let request = json_request(
        Method::POST,
        "/auth/register",
        &json!({ "email": email, "password": password_cliente }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "register: {}",
        String::from_utf8_lossy(&body)
    );
    let cliente_id = json(&body)["id"].as_u64().expect("id del cliente");

    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": email, "password": password_cliente }),
    );
    let (status, _, _) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "pending no puede entrar");

    let verify_token = email_sender
        .messages()
        .into_iter()
        .find(|message| message.kind == "verify")
        .expect("email de verificación capturado")
        .token;
    let request = json_request(
        Method::POST,
        "/auth/email/verify",
        &json!({ "token": verify_token }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "verify: {}",
        String::from_utf8_lossy(&body)
    );

    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": email, "password": password_cliente }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "login: {}",
        String::from_utf8_lossy(&body)
    );
    let cookie = first_cookie(&headers).expect("cookie de sesión");
    let csrf = json(&body)["csrf_token"].as_str().expect("csrf").to_owned();

    // El usuario quedó persistido en rqlite (no en memoria).
    let persistido = store
        .find_user_by_email(&email)
        .await
        .expect("usuario persistido en rqlite");
    assert_eq!(persistido.id, cliente_id);
    assert_eq!(persistido.status, UserStatus::Active);
    assert_eq!(persistido.roles, vec!["customer".to_owned()]);

    // Carrito e incremental atómico contra la base.
    let request = session_request(
        Method::POST,
        "/cart/items",
        &cookie,
        &csrf,
        Some(json!({ "product_id": 900001, "variant_id": null, "qty": 2 })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "cart add: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(json(&body)["qty"], 2);

    // Checkout con Idempotency-Key: el reintento no duplica en la base.
    let order_body = json!({
        "contact_email": email,
        "items": [{ "product_id": 900001, "qty": 1 }]
    });
    let mut first = session_request(
        Method::POST,
        "/orders",
        &cookie,
        &csrf,
        Some(order_body.clone()),
    );
    first.headers_mut().insert(
        "idempotency-key",
        HeaderValue::from_static("rqlite-e2e-order-1"),
    );
    let (status, _, body) = read(call(&mut app, first).await).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "order: {}",
        String::from_utf8_lossy(&body)
    );
    let public_id = json(&body)["public_id"]
        .as_str()
        .expect("public_id")
        .to_owned();

    let mut second = session_request(Method::POST, "/orders", &cookie, &csrf, Some(order_body));
    second.headers_mut().insert(
        "idempotency-key",
        HeaderValue::from_static("rqlite-e2e-order-1"),
    );
    let (status, _, body) = read(call(&mut app, second).await).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        json(&body)["public_id"],
        public_id,
        "idempotencia en rqlite"
    );

    let order = store
        .find_order(&public_id)
        .await
        .expect("orden persistida en rqlite");
    assert_eq!(order.items.len(), 1);
    assert_eq!(order.items[0].qty, 1);
    assert_eq!(order.items[0].line_total_clp, 1_000);

    // Admin con TOTP por usuario creado directo en la base.
    let admin_email = format!("rqlite-admin-{suffix}@example.com");
    let admin = store
        .create_user(NewUser {
            public_id: format!("usr_rqlite_admin_{suffix}"),
            email: admin_email.clone(),
            password_hash: hash_password("rqlite-admin-password-9X").expect("hash admin"),
            display_name: "Rqlite Admin".to_owned(),
            kind: UserKind::Staff,
            status: UserStatus::Active,
            roles: vec!["owner".to_owned()],
            created_at: now_secs(),
        })
        .await
        .expect("admin creado en rqlite");
    let secret = decode_hex_secret("00112233445566778899aabbccddeeff00112233").expect("secreto");
    store
        .set_user_totp_secret(admin.id, &secret, now_secs())
        .await
        .expect("secreto TOTP del admin");

    let request = json_request(
        Method::POST,
        "/admin/auth/login",
        &json!({ "email": admin_email, "password": "rqlite-admin-password-9X" }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "admin login: {}",
        String::from_utf8_lossy(&body)
    );
    assert!(
        set_cookies(&headers).is_empty(),
        "sin TOTP no hay cookie admin"
    );
    let challenge = json(&body)["challenge_id"]
        .as_str()
        .expect("challenge")
        .to_owned();

    let code = generate_totp(&secret, now_secs()).expect("código TOTP");
    let request = json_request(
        Method::POST,
        "/admin/auth/mfa/verify",
        &json!({ "challenge_id": challenge, "code": code.clone() }),
    );
    let (status, headers, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "mfa verify: {}",
        String::from_utf8_lossy(&body)
    );
    let admin_cookie = first_cookie(&headers).expect("cookie admin");
    let admin_csrf = json(&body)["csrf_token"]
        .as_str()
        .expect("csrf admin")
        .to_owned();
    let admin_session = (admin_cookie, admin_csrf);

    // Replay: nuevo login, mismo código -> rechazado por last_used_step.
    let request = json_request(
        Method::POST,
        "/admin/auth/login",
        &json!({ "email": admin_email, "password": "rqlite-admin-password-9X" }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(status, StatusCode::OK);
    let challenge2 = json(&body)["challenge_id"]
        .as_str()
        .expect("challenge 2")
        .to_owned();
    let request = json_request(
        Method::POST,
        "/admin/auth/mfa/verify",
        &json!({ "challenge_id": challenge2, "code": code }),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "replay TOTP: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(json(&body)["code"], "invalid_mfa_code");

    // Step-up y cambio de rol del cliente registrado.
    let code = generate_totp(&secret, now_secs()).expect("código TOTP step-up");
    let request = session_request(
        Method::POST,
        "/admin/auth/step-up",
        &admin_session.0,
        &admin_session.1,
        Some(json!({ "password": "rqlite-admin-password-9X", "code": code })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "step-up: {}",
        String::from_utf8_lossy(&body)
    );

    let request = session_request(
        Method::POST,
        &format!("/admin/users/{cliente_id}/roles"),
        &admin_session.0,
        &admin_session.1,
        Some(json!({ "role": "editor" })),
    );
    let (status, _, body) = read(call(&mut app, request).await).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "roles: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(json(&body)["roles"], json!(["editor"]));

    // Limpieza: la instancia de prueba es efímera, pero no dejamos basura.
    store
        .execute_raw(
            "DELETE FROM shop_order WHERE contact_email = ?",
            &[json!(email)],
        )
        .await
        .expect("cleanup orden");
    store
        .execute_raw("DELETE FROM app_user WHERE email = ?", &[json!(email)])
        .await
        .expect("cleanup cliente");
    store
        .execute_raw(
            "DELETE FROM app_user WHERE email = ?",
            &[json!(admin_email)],
        )
        .await
        .expect("cleanup admin");
    store
        .execute_raw("DELETE FROM variant WHERE id = 900001", &[])
        .await
        .expect("cleanup variante");
    store
        .execute_raw("DELETE FROM product WHERE id = 900001", &[])
        .await
        .expect("cleanup producto");
    store
        .execute_raw("DELETE FROM category WHERE id = 900001", &[])
        .await
        .expect("cleanup categoria");
    if created_catalog_tables {
        store
            .execute_raw("DROP TABLE variant", &[])
            .await
            .expect("drop variant de prueba");
        store
            .execute_raw("DROP TABLE product", &[])
            .await
            .expect("drop product de prueba");
        store
            .execute_raw("DROP TABLE category", &[])
            .await
            .expect("drop category de prueba");
    }
    println!("rqlite e2e OK contra {url}");
}
