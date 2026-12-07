//! Helpers compartidos por los tests de integracion.
//!
//! Cada archivo de \`tests/\` se compila como un crate independiente, por eso
//! estos helpers viven en \`tests/common/mod.rs\` y no en \`tests/common.rs\`.

#![allow(dead_code)]

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::Response,
};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::{Service, ServiceExt};

/// Ejecuta una peticion contra el router sin abrir un puerto TCP.
pub async fn call(app: &mut Router, request: Request<Body>) -> Response {
    ServiceExt::<Request<Body>>::ready(app)
        .await
        .expect("el router debe estar listo")
        .call(request)
        .await
        .expect("el router no debe fallar")
}

/// Construye una peticion GET.
pub fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .expect("request GET valida")
}

/// Construye una peticion con metodo, cabeceras y cuerpo JSON.
pub fn json_request(method: Method, uri: &str, value: &Value) -> Request<Body> {
    let body = serde_json::to_vec(value).expect("serializar fixture JSON");
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("request JSON valida")
}

/// Construye una peticion con cuerpo crudo y content-type explicito.
pub fn raw_request(
    method: Method,
    uri: &str,
    content_type: Option<&str>,
    body: &str,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(value) = content_type {
        builder = builder.header(header::CONTENT_TYPE, value);
    }
    builder
        .body(Body::from(body.to_owned()))
        .expect("request cruda valida")
}

/// Consume la respuesta y devuelve status, cabeceras y bytes del cuerpo.
pub async fn read(response: Response) -> (StatusCode, HeaderMap, Vec<u8>) {
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("leer cuerpo")
        .to_bytes()
        .to_vec();
    (status, headers, body)
}

pub fn json(body: &[u8]) -> Value {
    serde_json::from_slice(body).expect("el cuerpo debe ser JSON valido")
}

/// Extrae el par nombre=valor de la primera cabecera Set-Cookie.
pub fn first_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or(value).trim().to_owned())
}

/// Devuelve todas las cabeceras Set-Cookie como texto.
pub fn set_cookies(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}
