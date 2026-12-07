//! Protocolo de la frontera HTTP: cuerpo, tipos, Content-Type, metodos y
//! sobre de error. Son las reglas que aplican a todos los endpoints, no a uno
//! en particular. La implementacion no existe todavia: la suite esta en ROJO.

mod common;

use axum::http::{Method, StatusCode, header};
use common::{call, get, json, json_request, raw_request, read};
use serde_json::json;

const PASSWORD: &str = "fixture-password-not-real-9X";
const LOGIN: &str = "/auth/login";

#[tokio::test]
async fn t_api_proto_01_body_sobre_2mb_devuelve_413() {
    let mut app = nullstore_users::app();
    let relleno = "a".repeat(2 * 1024 * 1024 + 1024);
    let body = format!(
        r#"{{"email":"{}@example.com","password":"{}"}}"#,
        relleno, PASSWORD
    );
    let req = raw_request(Method::POST, LOGIN, Some("application/json"), &body);
    let (status, _, response) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "Axum limita el cuerpo a 2 MB por defecto; body_len={}",
        response.len()
    );
}

#[tokio::test]
async fn t_api_proto_02_tipo_incorrecto_devuelve_422() {
    let mut app = nullstore_users::app();
    let req = json_request(
        Method::POST,
        LOGIN,
        &json!({ "email": 123, "password": PASSWORD }),
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "email numerico no deserializa a String; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_proto_03_array_en_vez_de_objeto_devuelve_422() {
    let mut app = nullstore_users::app();
    let req = json_request(Method::POST, LOGIN, &json!([1, 2, 3]));
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_proto_04_cuerpo_vacio_devuelve_400() {
    let mut app = nullstore_users::app();
    let req = raw_request(Method::POST, LOGIN, Some("application/json"), "");
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "cuerpo vacio es error de sintaxis JSON; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_proto_05_campo_requerido_ausente_devuelve_422() {
    let mut app = nullstore_users::app();
    let req = json_request(Method::POST, LOGIN, &json!({}));
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "faltan email y password; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_proto_06_content_type_con_charset_es_aceptado() {
    let mut app = nullstore_users::app();
    let req = raw_request(
        Method::POST,
        LOGIN,
        Some("application/json; charset=utf-8"),
        r#"{"email":"cliente@example.com","password":"wrong-password-for-charset-test"}"#,
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    // Credenciales invalidas a proposito: lo que se prueba es que el charset
    // no bloquee el extractor. Si bloquea, el status seria 415.
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "charset=utf-8 debe aceptarse y llegar al handler; body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_proto_07_metodo_no_permitido_devuelve_405() {
    let mut app = nullstore_users::app();
    let req = raw_request(Method::PUT, LOGIN, Some("application/json"), "{}");
    let (status, headers, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::METHOD_NOT_ALLOWED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
    let allow = headers
        .get(header::ALLOW)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(
        allow.split(',').any(|method| method.trim() == "POST"),
        "Allow debe incluir POST, actual={allow:?}"
    );
}

#[tokio::test]
async fn t_api_proto_08_error_de_negocio_es_json_con_codigo() {
    let mut app = nullstore_users::app();
    let (status, headers, body) = read(call(&mut app, get("/cart")).await).await;

    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "body={}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json"),
        "el error de la API debe ser JSON, no el 404 vacio del router"
    );
    let value = json(&body);
    assert!(
        value.get("code").is_some(),
        "el sobre de error debe exponer un code estable: {value}"
    );
}

#[tokio::test]
async fn t_api_proto_09_campo_requerido_null_devuelve_422() {
    let mut app = nullstore_users::app();
    let req = json_request(
        Method::POST,
        LOGIN,
        &json!({ "email": null, "password": PASSWORD }),
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body={}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn t_api_proto_10_claves_duplicadas_no_alteran_el_payload() {
    let mut app = nullstore_users::app();
    let req = raw_request(
        Method::POST,
        LOGIN,
        Some("application/json"),
        r#"{"email":"atacante@example.com","email":"cliente@example.com","password":"fixture-password-not-real-9X"}"#,
    );
    let (status, _, body) = read(call(&mut app, req).await).await;

    // SUPUESTO de endurecimiento: rechazar claves duplicadas evita ambiguedad
    // entre validadores y consumidores. Ver issue de contrato.
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "las claves duplicadas deben rechazarse o documentarse; body={}",
        String::from_utf8_lossy(&body)
    );
}
