//! Carrito privado: CRUD, aislamiento entre usuarios y merge del carrito público.

use std::collections::BTreeMap;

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
    models::{CartItemView, CartView},
    routes::support::{json_status, require_csrf, require_customer},
    state::AppState,
    store::{CartLimit, IdempotencyClaim, StoreError, claim_or_wait_idempotency},
};

/// Ítem que envía el frontend.
#[derive(Clone, Debug, Deserialize)]
pub struct CartLineRequest {
    pub product_id: u64,
    #[serde(default)]
    pub variant_id: Option<u64>,
    pub qty: u32,
}

/// Alta de ítem.
#[derive(Debug, Deserialize)]
pub struct CartItemAddRequest {
    pub product_id: u64,
    #[serde(default)]
    pub variant_id: Option<u64>,
    pub qty: u32,
}

/// Cambio de cantidad.
#[derive(Debug, Deserialize)]
pub struct CartItemPatchRequest {
    pub qty: u32,
}

/// Merge del carrito público. `merge_id` hace idempotente el reintento.
#[derive(Debug, Deserialize)]
pub struct CartMergeRequest {
    pub items: Vec<CartLineRequest>,
    #[serde(default)]
    pub merge_id: Option<String>,
}

async fn cart_view(state: &AppState, cart_id: u64) -> Result<CartView, ApiError> {
    let items = state.store.cart_items(cart_id).await;
    let mut views = Vec::with_capacity(items.len());
    let mut subtotal_clp = 0_i64;
    for item in items {
        let unit_price_clp = state
            .catalog
            .product(item.product_id)
            .await
            .map(|product| product.unit_price_clp)
            .unwrap_or(0);
        let line_total_clp = unit_price_clp * i64::from(item.qty);
        subtotal_clp += line_total_clp;
        views.push(CartItemView {
            id: item.id,
            product_id: item.product_id,
            variant_id: item.variant_id,
            qty: item.qty,
            unit_price_clp,
            line_total_clp,
        });
    }
    Ok(CartView {
        items: views,
        subtotal_clp,
        total_clp: subtotal_clp,
    })
}

fn item_view(item: &crate::models::CartItem, unit_price_clp: i64) -> CartItemView {
    CartItemView {
        id: item.id,
        product_id: item.product_id,
        variant_id: item.variant_id,
        qty: item.qty,
        unit_price_clp,
        line_total_clp: unit_price_clp * i64::from(item.qty),
    }
}

/// Devuelve el carrito del usuario autenticado.
pub async fn get_cart(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_customer(&state, &headers).await?;
    let cart = state
        .store
        .cart_for_user(session.user_id, state.clock.now_secs())
        .await?;
    Ok(Json(cart_view(&state, cart.id).await?).into_response())
}

/// Agrega o incrementa un ítem. Valida stock y cantidad.
pub async fn add_cart_item(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CartItemAddRequest>,
) -> Result<Response, ApiError> {
    let session = require_customer(&state, &headers).await?;
    require_csrf(&state, &headers, &session)?;
    if request.qty == 0 {
        return Err(ApiError::validation("qty must be greater than zero"));
    }
    let product = state
        .catalog
        .product(request.product_id)
        .await
        .ok_or_else(|| ApiError::conflict("unknown_product", "product does not exist"))?;
    if product.stock == 0 {
        return Err(ApiError::conflict(
            "insufficient_stock",
            "product has no stock",
        ));
    }
    let now = state.clock.now_secs();
    let cart = state.store.cart_for_user(session.user_id, now).await?;
    // Incremento atómico en el almacén: la lectura de la cantidad actual y
    // la escritura son una sola operación, sin ventana de actualización perdida.
    let item = match state
        .store
        .increment_cart_item(
            cart.id,
            request.product_id,
            request.variant_id,
            request.qty,
            CartLimit::Max(product.stock),
            now,
        )
        .await
    {
        Ok(item) => item,
        Err(StoreError::Conflict("insufficient_stock")) => {
            return Err(ApiError::conflict(
                "insufficient_stock",
                "requested quantity exceeds stock",
            ));
        }
        Err(error) => return Err(ApiError::from(error)),
    };
    Ok(json_status(
        StatusCode::CREATED,
        serde_json::to_value(item_view(&item, product.unit_price_clp))
            .map_err(|_| ApiError::internal())?,
    ))
}

/// Cambia la cantidad de un ítem propio.
pub async fn patch_cart_item(
    State(state): State<AppState>,
    Path(item_id): Path<u64>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CartItemPatchRequest>,
) -> Result<Response, ApiError> {
    let session = require_customer(&state, &headers).await?;
    require_csrf(&state, &headers, &session)?;
    if request.qty == 0 {
        return Err(ApiError::validation("qty must be greater than zero"));
    }
    let item = state
        .store
        .find_cart_item(item_id)
        .await
        .ok_or_else(ApiError::not_found)?;
    let cart = state
        .store
        .cart_for_user(session.user_id, state.clock.now_secs())
        .await?;
    if item.cart_id != cart.id {
        return Err(ApiError::not_found());
    }
    let product = state
        .catalog
        .product(item.product_id)
        .await
        .ok_or_else(|| ApiError::conflict("unknown_product", "product does not exist"))?;
    if request.qty > product.stock {
        return Err(ApiError::conflict(
            "insufficient_stock",
            "requested quantity exceeds stock",
        ));
    }
    let updated = state
        .store
        .set_cart_item_qty(
            cart.id,
            item.product_id,
            item.variant_id,
            request.qty,
            state.clock.now_secs(),
        )
        .await?;
    Ok(Json(item_view(&updated, product.unit_price_clp)).into_response())
}

/// Quita un ítem propio.
pub async fn delete_cart_item(
    State(state): State<AppState>,
    Path(item_id): Path<u64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_customer(&state, &headers).await?;
    require_csrf(&state, &headers, &session)?;
    let item = state
        .store
        .find_cart_item(item_id)
        .await
        .ok_or_else(ApiError::not_found)?;
    let cart = state
        .store
        .cart_for_user(session.user_id, state.clock.now_secs())
        .await?;
    if item.cart_id != cart.id {
        return Err(ApiError::not_found());
    }
    state.store.delete_cart_item(item_id).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Fusiona el carrito público: suma por SKU, capa por stock y limpia el origen.
pub async fn merge_cart(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CartMergeRequest>,
) -> Result<Response, ApiError> {
    let session = require_customer(&state, &headers).await?;
    require_csrf(&state, &headers, &session)?;
    let merge_key = request
        .merge_id
        .as_deref()
        .map(|merge_id| format!("cart:{}:{merge_id}", session.user_id));
    let mut claimed = false;
    if let Some(key) = merge_key.as_deref() {
        match claim_or_wait_idempotency(state.store.as_ref(), key).await {
            IdempotencyClaim::Claimed => {
                claimed = true;
            }
            IdempotencyClaim::Completed(previous) => {
                return Ok(Json(previous).into_response());
            }
            IdempotencyClaim::InProgress => {
                return Err(ApiError::conflict(
                    "idempotency_in_progress",
                    "idempotent operation already in progress",
                ));
            }
        }
    }
    match merge_cart_body(&state, session.user_id, &request).await {
        Ok(response) => {
            if let Some(key) = merge_key.as_deref() {
                state.store.save_idempotency(key, response.clone()).await;
            }
            Ok(Json(response).into_response())
        }
        Err(error) => {
            if claimed && let Some(key) = merge_key.as_deref() {
                state.store.release_idempotency(key).await;
            }
            Err(error)
        }
    }
}

async fn merge_cart_body(
    state: &AppState,
    user_id: u64,
    request: &CartMergeRequest,
) -> Result<serde_json::Value, ApiError> {
    if request.items.is_empty() {
        return Err(ApiError::validation("items must not be empty"));
    }

    let now = state.clock.now_secs();
    let cart = state.store.cart_for_user(user_id, now).await?;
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

    let mut adjusted = Vec::new();
    for ((product_id, variant_id), requested_qty) in requested {
        let product = state
            .catalog
            .product(product_id)
            .await
            .ok_or_else(|| ApiError::conflict("unknown_product", "product does not exist"))?;
        let existing = state
            .store
            .find_cart_item_by_sku(cart.id, product_id, variant_id)
            .await;
        let current_qty = existing.as_ref().map_or(0, |item| item.qty);
        let desired_qty = current_qty.saturating_add(requested_qty);
        let final_qty = desired_qty.min(product.stock);
        if final_qty != desired_qty {
            adjusted.push(json!({
                "product_id": product_id,
                "variant_id": variant_id,
                "existing_qty": current_qty,
                "requested_qty": requested_qty,
                "final_qty": final_qty,
            }));
        }
        if final_qty == 0 {
            if let Some(item) = existing {
                state.store.delete_cart_item(item.id).await?;
            }
            continue;
        }
        // El incremento es atómico y capado por stock en el almacén; la
        // lectura previa solo alimenta el reporte de ajustes.
        state
            .store
            .increment_cart_item(
                cart.id,
                product_id,
                variant_id,
                requested_qty,
                CartLimit::Cap(product.stock),
                now,
            )
            .await?;
    }

    Ok(json!({
        "cart": cart_view(state, cart.id).await?,
        "adjusted": adjusted,
    }))
}
