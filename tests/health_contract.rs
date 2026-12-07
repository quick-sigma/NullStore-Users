//! Contrato HTTP de \`GET /health\` y comportamiento del router Axum 0.8.
//!
//! Estos tests son verdes contra el codigo actual y funcionan como red de
//! seguridad para la infraestructura de pruebas. Los casos de negocio de auth,
//! carrito y ordenes viven en \`api_contract.rs\` (rojos hasta implementar).

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use common::{get, json, read};
use serde_json::Value;

#[tokio::test]
async fn t_api_health_01_returns_200() {
    let mut app = nullstore_users::app();
    let (status, _, _) = read(common::call(&mut app, get("/health")).await).await;

    assert_eq!(status, StatusCode::OK, "GET /health debe responder 200");
}

#[tokio::test]
async fn t_api_health_02_content_type_is_json() {
    let mut app = nullstore_users::app();
    let (_, headers, _) = read(common::call(&mut app, get("/health")).await).await;

    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json"),
        "el contrato exige application/json"
    );
}

#[tokio::test]
async fn t_api_health_03_exact_json_shape() {
    let mut app = nullstore_users::app();
    let (_, _, body) = read(common::call(&mut app, get("/health")).await).await;
    let value = json(&body);

    assert_eq!(value["status"], "ok");
    assert_eq!(value["service"], "nullstore-users");
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));

    let object = value.as_object().expect("el cuerpo debe ser un objeto");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["service", "status", "version"],
        "no debe haber campos fuera del contrato"
    );
}

#[tokio::test]
async fn t_api_health_04_head_returns_200_and_empty_body() {
    let mut app = nullstore_users::app();
    let request = Request::builder()
        .method(Method::HEAD)
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = read(common::call(&mut app, request).await).await;

    assert_eq!(status, StatusCode::OK, "Axum enruta HEAD a GET");
    assert!(body.is_empty(), "HEAD no debe devolver cuerpo");
}

#[tokio::test]
async fn t_api_health_05_post_returns_405_with_allow_header() {
    let mut app = nullstore_users::app();
    let request = Request::builder()
        .method(Method::POST)
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let (status, headers, _) = read(common::call(&mut app, request).await).await;

    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let allow = headers
        .get(header::ALLOW)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(
        allow.split(',').any(|method| method.trim() == "GET"),
        "Allow debe incluir GET, actual={allow:?}"
    );
}

#[tokio::test]
async fn t_api_health_06_unknown_route_returns_404() {
    let mut app = nullstore_users::app();
    let (status, _, _) = read(common::call(&mut app, get("/desconocido")).await).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn t_api_health_07_trailing_slash_is_not_the_same_route() {
    let mut app = nullstore_users::app();
    let (status, _, _) = read(common::call(&mut app, get("/health/")).await).await;

    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "Axum 0.8 no normaliza la barra final automaticamente"
    );
}

#[tokio::test]
async fn t_api_health_08_query_string_is_ignored() {
    let mut app = nullstore_users::app();
    let (status, _, body) = read(common::call(&mut app, get("/health?verbose=1")).await).await;
    let value = json(&body);

    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["status"], "ok");
}

#[tokio::test]
async fn t_api_health_09_path_is_case_sensitive() {
    let mut app = nullstore_users::app();
    let (status, _, _) = read(common::call(&mut app, get("/HEALTH")).await).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn t_api_health_10_options_returns_405() {
    let mut app = nullstore_users::app();
    let request = Request::builder()
        .method(Method::OPTIONS)
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = read(common::call(&mut app, request).await).await;

    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn t_api_health_11_does_not_accept_a_body_as_input() {
    let mut app = nullstore_users::app();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/health")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"any":"thing"}"#))
        .unwrap();
    let (status, _, body) = read(common::call(&mut app, request).await).await;

    assert_eq!(status, StatusCode::OK, "GET ignora el cuerpo");
    let value: Value = json(&body);
    assert_eq!(value["service"], "nullstore-users");
}
