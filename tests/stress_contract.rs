//! Contratos de estrés y concurrencia del backend.
//!
//! Mide el comportamiento de los componentes cuando reciben carga concurrente
//! y afirma invariantes de negocio, no tiempos concretos:
//!
//! - T-STRESS-01: el router sostiene lectura concurrente sin 5xx.
//! - T-STRESS-02: el rate limit no se puede saltar con peticiones paralelas.
//! - T-STRESS-03: las sumas concurrentes al carrito no pierden cantidades.
//! - T-STRESS-04: la idempotencia de checkout no duplica órdenes en paralelo.
//! - T-STRESS-05: cargas mixtas de lectura y rechazos de auth no degradan el contrato.
//!
//! Los percentiles se imprimen como diagnóstico. Las aserciones son sobre
//! status e invariantes persistentes; nunca sobre latencias absolutas.

mod common;

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use common::{call, first_cookie, get, json, json_request, read};
use serde_json::{Value, json};
use tokio::sync::Barrier;

const PASSWORD: &str = "fixture-password-not-real-9X";

fn percentiles(samples: &[Duration]) -> (Duration, Duration, Duration) {
    assert!(!samples.is_empty(), "se necesitan muestras");
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let pick = |q: f64| {
        let index = ((sorted.len() - 1) as f64 * q).round() as usize;
        sorted[index]
    };
    (pick(0.50), pick(0.95), pick(0.99))
}

fn print_metrics(label: &str, count: usize, wall: Duration, samples: &[Duration]) {
    let (p50, p95, p99) = percentiles(samples);
    let seconds = wall.as_secs_f64();
    let rps = if seconds > 0.0 {
        count as f64 / seconds
    } else {
        f64::INFINITY
    };
    println!(
        "[stress] {label}: n={count} wall={:.1}ms rps={rps:.0} p50={:.2}ms p95={:.2}ms p99={:.2}ms",
        seconds * 1_000.0,
        p50.as_secs_f64() * 1_000.0,
        p95.as_secs_f64() * 1_000.0,
        p99.as_secs_f64() * 1_000.0,
    );
}

async fn timed(
    app: &mut Router,
    request: Request<Body>,
) -> (StatusCode, HeaderMap, Vec<u8>, Duration) {
    let started = Instant::now();
    let (status, headers, body) = read(call(app, request).await).await;
    (status, headers, body, started.elapsed())
}

async fn login(app: &mut Router, email: &str) -> (String, String) {
    let request = json_request(
        Method::POST,
        "/auth/login",
        &json!({ "email": email, "password": PASSWORD }),
    );
    let (status, headers, body, _) = timed(app, request).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fixture de login para {email}: {}",
        String::from_utf8_lossy(&body)
    );
    let cookie = first_cookie(&headers).expect("cookie de sesión");
    let csrf = json(&body)["csrf_token"]
        .as_str()
        .expect("csrf_token del login")
        .to_owned();
    (cookie, csrf)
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
            .body(Body::from(
                serde_json::to_vec(&value).expect("json de fixture"),
            ))
            .expect("request con cuerpo")
    } else {
        builder.body(Body::empty()).expect("request sin cuerpo")
    }
}

// ---------------------------------------------------------------------------
// T-STRESS-01 — lectura concurrente del router
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t_stress_01_health_sustains_concurrent_load() {
    const WORKERS: usize = 32;
    const PER_WORKER: usize = 50;

    let app = nullstore_users::app();
    let barrier = Arc::new(Barrier::new(WORKERS));
    let started = Instant::now();
    let mut handles = Vec::with_capacity(WORKERS);

    for _ in 0..WORKERS {
        let mut app = app.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut samples = Vec::with_capacity(PER_WORKER);
            for _ in 0..PER_WORKER {
                let (status, _, body, elapsed) = timed(&mut app, get("/health")).await;
                samples.push(elapsed);
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "bajo carga /health debe seguir en 200: {}",
                    String::from_utf8_lossy(&body)
                );
                assert_eq!(json(&body)["status"], "ok");
            }
            samples
        }));
    }

    let mut all = Vec::with_capacity(WORKERS * PER_WORKER);
    for handle in handles {
        all.extend(handle.await.expect("worker de estrés"));
    }
    let wall = started.elapsed();

    print_metrics("health concurrente", all.len(), wall, &all);
    assert_eq!(all.len(), WORKERS * PER_WORKER);
}

// ---------------------------------------------------------------------------
// T-STRESS-02 — rate limit bajo peticiones paralelas
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn t_stress_02_parallel_login_cannot_bypass_rate_limit() {
    const ATTEMPTS: usize = 20;
    const LIMIT: usize = 5;

    let app = nullstore_users::app();
    let barrier = Arc::new(Barrier::new(ATTEMPTS));
    let mut handles = Vec::with_capacity(ATTEMPTS);

    for _ in 0..ATTEMPTS {
        let mut app = app.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let request = json_request(
                Method::POST,
                "/auth/login",
                &json!({
                    "email": "stress-rate-limit@example.com",
                    "password": "wrong-password-for-stress"
                }),
            );
            let (status, _, body, _) = timed(&mut app, request).await;
            (status, body)
        }));
    }

    let mut unauthorized = 0_usize;
    let mut limited = 0_usize;
    let mut unexpected = Vec::new();
    for handle in handles {
        let (status, body) = handle.await.expect("worker de rate limit");
        match status {
            StatusCode::UNAUTHORIZED => unauthorized += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => unexpected.push((other, String::from_utf8_lossy(&body).into_owned())),
        }
    }

    println!(
        "[stress] rate limit paralelo: 401={unauthorized} 429={limited} otros={}",
        unexpected.len()
    );
    assert!(unexpected.is_empty(), "status inesperados: {unexpected:?}");
    assert_eq!(
        unauthorized, LIMIT,
        "con {ATTEMPTS} intentos paralelos solo {LIMIT} deben evaluar credenciales; el resto debe ser 429 (rate limit saltado por concurrencia)"
    );
    assert_eq!(
        limited,
        ATTEMPTS - LIMIT,
        "el resto de intentos paralelos debe recibir 429"
    );
}

// ---------------------------------------------------------------------------
// T-STRESS-03 — consistencia del carrito bajo sumas concurrentes
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn t_stress_03_concurrent_cart_adds_do_not_lose_quantity() {
    // Rondas independientes sobre productos distintos: una ronda sin pérdida no
    // compensa a otra, y se repite la carrera para que el rojo no sea casual.
    const ROUNDS: u64 = 12;
    const ADDS: usize = 20;

    let mut app = nullstore_users::app();
    let (cookie, csrf) = login(&mut app, "cliente@example.com").await;

    for product_id in 1..=ROUNDS {
        let barrier = Arc::new(Barrier::new(ADDS));
        let mut handles = Vec::with_capacity(ADDS);
        for _ in 0..ADDS {
            let mut app = app.clone();
            let barrier = barrier.clone();
            let cookie = cookie.clone();
            let csrf = csrf.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let request = session_request(
                    Method::POST,
                    "/cart/items",
                    &cookie,
                    &csrf,
                    Some(json!({
                        "product_id": product_id,
                        "variant_id": null,
                        "qty": 1
                    })),
                );
                let (status, _, body, _) = timed(&mut app, request).await;
                (status, body)
            }));
        }

        let mut created = 0_usize;
        let mut failures = Vec::new();
        for handle in handles {
            let (status, body) = handle.await.expect("worker de carrito");
            if status == StatusCode::CREATED {
                created += 1;
            } else {
                failures.push((status, String::from_utf8_lossy(&body).into_owned()));
            }
        }
        assert!(
            failures.is_empty(),
            "altas fallidas en producto {product_id}: {failures:?}"
        );
        assert_eq!(created, ADDS);
    }

    let request = session_request(Method::GET, "/cart", &cookie, &csrf, None);
    let (status, _, body, _) = timed(&mut app, request).await;
    assert_eq!(status, StatusCode::OK);
    let cart = json(&body);
    let quantities: Vec<u64> = cart["items"]
        .as_array()
        .expect("items del carrito")
        .iter()
        .filter_map(|item| item["qty"].as_u64())
        .collect();

    println!(
        "[stress] carrito concurrente: rondas={ROUNDS} sumas_por_producto={ADDS} cantidades={quantities:?}"
    );
    assert_eq!(
        quantities.len(),
        ROUNDS as usize,
        "cada producto debe tener su ítem: {quantities:?}"
    );
    for (index, quantity) in quantities.iter().enumerate() {
        assert_eq!(
            *quantity, ADDS as u64,
            "producto {index}: {ADDS} sumas concurrentes de qty=1 deben dejar qty={ADDS}; la lectura-modificación-escritura no es atómica (cantidades={quantities:?})"
        );
    }
}

// ---------------------------------------------------------------------------
// T-STRESS-04 — idempotencia de checkout bajo reintentos paralelos
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t_stress_04_parallel_idempotent_checkout_creates_one_order() {
    const RETRIES: usize = 10;

    let app = nullstore_users::app();
    let barrier = Arc::new(Barrier::new(RETRIES));
    let mut handles = Vec::with_capacity(RETRIES);

    for _ in 0..RETRIES {
        let mut app = app.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut request = json_request(
                Method::POST,
                "/orders",
                &json!({
                    "contact_email": "stress-idempotency@example.com",
                    "items": [{ "product_id": 1, "qty": 1 }]
                }),
            );
            request.headers_mut().insert(
                "idempotency-key",
                "stress-order-same-key"
                    .parse()
                    .expect("header idempotency-key"),
            );
            let (status, _, body, _) = timed(&mut app, request).await;
            (status, body)
        }));
    }

    let mut created = 0_usize;
    let mut public_ids = HashSet::new();
    let mut failures = Vec::new();
    for handle in handles {
        let (status, body) = handle.await.expect("worker de checkout");
        if status == StatusCode::CREATED {
            created += 1;
            let value = json(&body);
            if let Some(public_id) = value["public_id"].as_str() {
                public_ids.insert(public_id.to_owned());
            }
        } else {
            failures.push((status, String::from_utf8_lossy(&body).into_owned()));
        }
    }

    println!(
        "[stress] checkout idempotente paralelo: reintentos={RETRIES} 201={created} ordenes_unicas={}",
        public_ids.len()
    );
    assert!(failures.is_empty(), "reintentos fallidos: {failures:?}");
    assert_eq!(created, RETRIES);
    assert_eq!(
        public_ids.len(),
        1,
        "la misma Idempotency-Key en paralelo debe producir una sola orden; se crearon {}",
        public_ids.len()
    );
}

// ---------------------------------------------------------------------------
// T-STRESS-05 — carga mixta de lecturas y rechazos de autenticación
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t_stress_05_mixed_read_and_auth_rejections_keep_contract() {
    const WORKERS: usize = 16;
    const ITERATIONS: usize = 40;

    let app = nullstore_users::app();
    let barrier = Arc::new(Barrier::new(WORKERS));
    let started = Instant::now();
    let mut handles = Vec::with_capacity(WORKERS);

    for _ in 0..WORKERS {
        let mut app = app.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut samples = Vec::with_capacity(ITERATIONS);
            for iteration in 0..ITERATIONS {
                let (request, expected) = match iteration % 5 {
                    0 => (get("/health"), StatusCode::OK),
                    1 => (get("/cart"), StatusCode::UNAUTHORIZED),
                    2 => (get("/auth/me"), StatusCode::UNAUTHORIZED),
                    3 => (get("/orders/track/not-a-token"), StatusCode::NOT_FOUND),
                    _ => (get("/orders/ord_inexistente"), StatusCode::UNAUTHORIZED),
                };
                let (status, _, body, elapsed) = timed(&mut app, request).await;
                samples.push(elapsed);
                assert_eq!(
                    status,
                    expected,
                    "carga mixta rompió el contrato: body={}",
                    String::from_utf8_lossy(&body)
                );
            }
            samples
        }));
    }

    let mut all = Vec::with_capacity(WORKERS * ITERATIONS);
    for handle in handles {
        all.extend(handle.await.expect("worker mixto"));
    }
    let wall = started.elapsed();

    print_metrics("carga mixta", all.len(), wall, &all);
    assert_eq!(all.len(), WORKERS * ITERATIONS);
}
