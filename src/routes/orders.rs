//! Órdenes de invitado y de usuario, consulta privada y seguimiento público.

use std::collections::{BTreeMap, HashMap};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    error::{ApiError, ApiJson},
    models::{Session, SessionKind},
    routes::{
        cart::CartLineRequest,
        support::{audit_event, json_status, optional_session, require_any, require_csrf},
    },
    security::{normalize_email, sha256_hex},
    state::AppState,
    store::{IdempotencyClaim, NewOrder, NewOrderItem, claim_or_wait_idempotency},
};

/// Checkout de invitado o de usuario registrado.
#[derive(Debug, Deserialize)]
pub struct OrderRequest {
    pub contact_email: String,
    pub items: Vec<CartLineRequest>,
    #[serde(default)]
    pub shipping_clp: Option<i64>,
    #[serde(default)]
    pub shipping_address: Option<serde_json::Value>,
}

fn idempotency_key(headers: &HeaderMap, namespace: &str) -> Option<String> {
    headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            format!(
                "order:{}:{}",
                sha256_hex(namespace.as_bytes()),
                sha256_hex(value.as_bytes())
            )
        })
}

/// Crea una orden. Invitado si no hay cookie; registrado si hay sesión.
pub async fn create_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<OrderRequest>,
) -> Result<Response, ApiError> {
    let contact_email = normalize_email(&request.contact_email)
        .ok_or_else(|| ApiError::validation("contact_email is not valid"))?;
    if request.items.is_empty() {
        return Err(ApiError::validation("items must not be empty"));
    }
    let shipping_clp = request.shipping_clp.unwrap_or(0);
    if shipping_clp < 0 {
        return Err(ApiError::validation("shipping_clp must not be negative"));
    }

    let session = optional_session(&state, &headers, None).await;
    if let Some(session) = session.as_ref() {
        require_csrf(&state, &headers, session)?;
    }

    let namespace = session
        .as_ref()
        .map(|session| format!("user:{}", session.user_id))
        .unwrap_or_else(|| format!("guest:{contact_email}"));
    let idempotency_key = idempotency_key(&headers, &namespace);
    // Reclamo atómico: un solo llamante crea la orden; los reintentos en
    // paralelo esperan y reciben la misma respuesta ya guardada.
    let mut claimed = false;
    if let Some(key) = idempotency_key.as_deref() {
        match claim_or_wait_idempotency(state.store.as_ref(), key).await {
            IdempotencyClaim::Claimed => {
                claimed = true;
            }
            IdempotencyClaim::Completed(previous) => {
                return Ok(json_status(StatusCode::CREATED, previous));
            }
            IdempotencyClaim::InProgress => {
                return Err(ApiError::conflict(
                    "idempotency_in_progress",
                    "idempotent operation already in progress",
                ));
            }
        }
    }
    let result = create_order_body(
        &state,
        &headers,
        &request,
        session,
        contact_email,
        shipping_clp,
    )
    .await;
    match result {
        Ok(body) => {
            if let Some(key) = idempotency_key.as_deref() {
                state.store.save_idempotency(key, body.clone()).await;
            }
            Ok(json_status(StatusCode::CREATED, body))
        }
        Err(error) => {
            if claimed && let Some(key) = idempotency_key.as_deref() {
                state.store.release_idempotency(key).await;
            }
            Err(error)
        }
    }
}

async fn create_order_body(
    state: &AppState,
    headers: &HeaderMap,
    request: &OrderRequest,
    session: Option<Session>,
    contact_email: String,
    shipping_clp: i64,
) -> Result<serde_json::Value, ApiError> {
    let mut requested: BTreeMap<(u64, Option<u64>), u32> = BTreeMap::new();
    for line in &request.items {
        if line.qty == 0 {
            return Err(ApiError::validation("qty must be greater than zero"));
        }
        let entry = requested
            .entry((line.product_id, line.variant_id))
            .or_insert(0);
        *entry = entry.saturating_add(line.qty);
    }
    let mut products = HashMap::new();
    for ((product_id, _variant), qty) in &requested {
        let product = state
            .catalog
            .product(*product_id)
            .await
            .ok_or_else(|| ApiError::conflict("unknown_product", "product does not exist"))?;
        if *qty > product.stock {
            return Err(ApiError::conflict(
                "insufficient_stock",
                "requested quantity exceeds stock",
            ));
        }
        products.insert(*product_id, product);
    }
    // Descuento atomico de stock (saga compensable si la orden falla).
    let mut decremented: Vec<(u64, Option<u64>, u32)> = Vec::new();
    for line in &request.items {
        if state
            .catalog
            .decrement_stock(line.product_id, line.variant_id, line.qty)
            .await
        {
            decremented.push((line.product_id, line.variant_id, line.qty));
        } else {
            for (product_id, variant_id, qty) in &decremented {
                state
                    .catalog
                    .restore_stock(*product_id, *variant_id, *qty)
                    .await;
            }
            return Err(ApiError::conflict(
                "insufficient_stock",
                "requested quantity exceeds stock",
            ));
        }
    }
    let mut order_items = Vec::with_capacity(request.items.len());
    let mut subtotal_clp = 0_i64;
    for line in &request.items {
        let product = products
            .get(&line.product_id)
            .expect("el producto ya fue validado");
        let line_total_clp = product.unit_price_clp * i64::from(line.qty);
        subtotal_clp += line_total_clp;
        order_items.push(NewOrderItem {
            product_id: product.id,
            variant_id: line.variant_id,
            sku: product.sku.clone(),
            name: product.name.clone(),
            unit_price_clp: product.unit_price_clp,
            qty: line.qty,
            attrs_json: "{}".to_owned(),
        });
    }
    let total_clp = subtotal_clp + shipping_clp;
    let tracking_token = state.tokens.token(32);
    let tracking_token_hash = sha256_hex(tracking_token.as_bytes());
    let shipping_address_json = serde_json::to_string(
        &request
            .shipping_address
            .clone()
            .unwrap_or_else(|| json!({})),
    )
    .map_err(|_| ApiError::internal())?;
    let now = state.clock.now_secs();
    let order_result = state
        .store
        .create_order({
            let public_id = state.tokens.public_id("ord_");
            let audit_event = audit_event(
                state,
                session.as_ref().map(|session| session.user_id),
                "order.create",
                "order",
                Some(public_id.clone()),
                json!({ "guest": session.is_none() }),
                headers,
            );
            NewOrder {
                public_id,
                user_id: session.as_ref().map(|session| session.user_id),
                contact_email,
                subtotal_clp,
                shipping_clp,
                total_clp,
                tracking_token_hash,
                shipping_address_json,
                metadata: json!({
                    "source": if session.is_some() { "account" } else { "guest" },
                })
                .to_string(),
                created_at: now,
                items: order_items,
                audit: Some(audit_event),
            }
        })
        .await;
    let order = match order_result {
        Ok(order) => order,
        Err(error) => {
            for (product_id, variant_id, qty) in &decremented {
                state
                    .catalog
                    .restore_stock(*product_id, *variant_id, *qty)
                    .await;
            }
            return Err(ApiError::from(error));
        }
    };
    let mut body = serde_json::to_value(order.view()).map_err(|_| ApiError::internal())?;
    body["tracking_token"] = json!(tracking_token);
    Ok(body)
}

/// Consulta privada: solo el dueño o un admin.
pub async fn get_order(
    State(state): State<AppState>,
    Path(public_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_any(&state, &headers).await?;
    let order = state
        .store
        .find_order(&public_id)
        .await
        .ok_or_else(ApiError::not_found)?;
    let allowed = session.kind == SessionKind::Admin
        || order.user_id.is_some_and(|owner| owner == session.user_id);
    if !allowed {
        return Err(ApiError::not_found());
    }
    Ok(Json(order.view()).into_response())
}

/// Seguimiento público con token de un solo uso devuelto en el checkout.
pub async fn track_order(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Response, ApiError> {
    let hash = sha256_hex(token.as_bytes());
    let order = state
        .store
        .find_order_by_tracking_hash(&hash)
        .await
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(order.view()).into_response())
}
