//! Endpoints de autenticación de clientes, sesiones y recuperación por email.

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
    models::{LoginAttempt, SessionKind, SessionView, UserKind, UserStatus},
    routes::support::{
        attach_session_cookie, audit, audit_event, clear_session_cookie, identity_payload,
        issue_session, json_status, require_any, require_csrf, reserve_login_with_wait,
        send_email_token,
    },
    security::{
        hash_password_async, normalize_email, sha256_hex, valid_password, verify_password_async,
    },
    state::AppState,
    store::{NewEmailToken, NewUser, PendingEmailToken, StoreError},
};

/// Petición de registro. `deny_unknown_fields` bloquea mass assignment.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub display_name: String,
}

/// Petición de login de cliente.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
}

/// Petición de olvido de contraseña.
#[derive(Debug, Deserialize)]
pub struct ForgotRequest {
    pub email: String,
}

/// Petición de reset con token de un solo uso.
#[derive(Debug, Deserialize)]
pub struct ResetRequest {
    pub token: String,
    pub password: String,
}

/// Verificación de email con token de un solo uso.
#[derive(Debug, Deserialize)]
pub struct VerifyEmailRequest {
    pub token: String,
}

/// Activa una cuenta pendiente consumiendo su token de verificación.
pub async fn verify_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<VerifyEmailRequest>,
) -> Result<Response, ApiError> {
    let now = state.clock.now_secs();
    let token_hash = sha256_hex(request.token.as_bytes());
    let user_id = state
        .store
        .consume_email_token("verify", &token_hash, now)
        .await?;
    state
        .store
        .set_user_status(user_id, UserStatus::Active, now)
        .await?;
    audit(
        &state,
        Some(user_id),
        "auth.email.verify",
        "user",
        Some(user_id.to_string()),
        json!({}),
        &headers,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Alta de cliente. Nunca crea staff ni inicia sesión.
pub async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RegisterRequest>,
) -> Result<Response, ApiError> {
    let email = normalize_email(&request.email)
        .ok_or_else(|| ApiError::validation("email is not valid"))?;
    if !valid_password(&request.password) {
        return Err(ApiError::validation(
            "password must be between 8 and 1024 characters",
        ));
    }
    let password_hash = hash_password_async(request.password.clone())
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "no se pudo hashear la contraseña");
            ApiError::internal()
        })?;
    let now = state.clock.now_secs();
    let public_id = state.tokens.public_id("usr_");
    let raw_token = state.tokens.token(32);
    let audit_event = audit_event(
        &state,
        None,
        "auth.register",
        "user",
        Some(public_id.clone()),
        json!({ "kind": "customer" }),
        &headers,
    );
    let user = state
        .store
        .create_user_with_verify_token(
            NewUser {
                public_id,
                email,
                password_hash,
                display_name: request.display_name.trim().to_owned(),
                kind: UserKind::Customer,
                status: UserStatus::Pending,
                roles: vec!["customer".to_owned()],
                created_at: now,
            },
            Some(PendingEmailToken {
                kind: "verify".to_owned(),
                token_hash: sha256_hex(raw_token.as_bytes()),
                expires_at: now + state.config.email_token_ttl,
                created_at: now,
            }),
            Some(audit_event),
        )
        .await?;
    send_email_token(&state, &user.email, "verify", &raw_token).await;

    Ok(json_status(
        StatusCode::CREATED,
        json!({
            "id": user.id,
            "public_id": user.public_id,
            "email": user.email,
            "display_name": user.display_name,
            "kind": user.kind,
            "status": user.status,
            "verification_required": true,
        }),
    ))
}

/// Login de cliente: sesión opaca, sin TOTP.
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<LoginRequest>,
) -> Result<Response, ApiError> {
    let email = normalize_email(&request.email)
        .unwrap_or_else(|| request.email.trim().to_ascii_lowercase());
    let now = state.clock.now_secs();
    let ip = crate::security::client_ip(&headers);
    let rate_key = format!("customer:{}", sha256_hex(email.as_bytes()));
    // Reserva atómica: el intento tentativo se registra antes de verificar
    // la contraseña; así, los intentos paralelos no pueden saltar el límite.
    let reservation = reserve_login_with_wait(&state, &rate_key, &ip, now).await?;

    let user = state.store.find_user_by_email(&email).await;
    let password_hash = user
        .as_ref()
        .map_or(state.dummy_password_hash.as_str(), |user| {
            user.password_hash.as_str()
        });
    let password_ok =
        verify_password_async(request.password.clone(), password_hash.to_owned()).await;
    let valid = password_ok
        && user.as_ref().is_some_and(|user| {
            user.kind == UserKind::Customer && user.status == UserStatus::Active
        });
    // El fallo tentativo ya quedó registrado en la reserva atómica.
    let Some(user) = user else {
        return Err(ApiError::invalid_credentials());
    };
    if !valid {
        return Err(ApiError::invalid_credentials());
    }

    let audit_event = audit_event(
        &state,
        Some(user.id),
        "auth.login",
        "user",
        Some(user.public_id.clone()),
        json!({ "kind": "customer" }),
        &headers,
    );
    state
        .store
        .finalize_login(
            Some(reservation),
            Some(LoginAttempt {
                id: 0,
                key: rate_key,
                ip,
                success: true,
                created_at: now,
            }),
            Some(user.id),
            now,
            Some(audit_event),
        )
        .await?;
    let issued = issue_session(&state, user.id, SessionKind::Customer, &headers).await?;

    let response = Json(identity_payload(&user, &issued.csrf_token)).into_response();
    Ok(attach_session_cookie(&state, response, &issued))
}

/// Cierra la sesión actual. Logout se exime de CSRF: solo revoca la sesión
/// portadora y no permite actuar sobre otros recursos.
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let session = require_any(&state, &headers).await?;
    state
        .store
        .revoke_session(session.id, state.clock.now_secs())
        .await?;
    audit(
        &state,
        Some(session.user_id),
        "auth.logout",
        "session",
        Some(session.id.to_string()),
        json!({ "kind": session.kind }),
        &headers,
    )
    .await;
    Ok(clear_session_cookie(
        &state,
        StatusCode::NO_CONTENT.into_response(),
        session.kind,
    ))
}

/// Identidad de la sesión actual con roles, permisos y CSRF rotado.
pub async fn me(State(state): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    let session = require_any(&state, &headers).await?;
    let user = state
        .store
        .find_user(session.user_id)
        .await
        .ok_or_else(ApiError::unauthorized)?;
    let csrf_token = state.tokens.token(32);
    let now = state.clock.now_secs();
    let idle_ttl = match session.kind {
        SessionKind::Customer => state.config.session_idle_ttl,
        SessionKind::Admin => state.config.admin_session_idle_ttl,
    };
    let idle_expires_at = (now + idle_ttl).min(session.expires_at);
    state
        .store
        .touch_session_csrf(
            session.id,
            now,
            idle_expires_at,
            &sha256_hex(csrf_token.as_bytes()),
        )
        .await?;
    Ok(Json(identity_payload(&user, &csrf_token)).into_response())
}

/// Solicita reset de contraseña. Responde 202 siempre para no enumerar cuentas.
pub async fn forgot_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ForgotRequest>,
) -> Result<Response, ApiError> {
    if let Some(email) = normalize_email(&request.email)
        && let Some(user) = state.store.find_user_by_email(&email).await
        && user.status == UserStatus::Active
        && user.kind == UserKind::Customer
    {
        let raw_token = state.tokens.token(32);
        let now = state.clock.now_secs();
        let _ = state
            .store
            .create_email_token(NewEmailToken {
                user_id: user.id,
                kind: "reset".to_owned(),
                token_hash: sha256_hex(raw_token.as_bytes()),
                expires_at: now + state.config.email_token_ttl,
                created_at: now,
            })
            .await;
        send_email_token(&state, &user.email, "reset", &raw_token).await;
        audit(
            &state,
            None,
            "auth.password.forgot",
            "user",
            Some(user.public_id.clone()),
            json!({}),
            &headers,
        )
        .await;
    }
    Ok(json_status(
        StatusCode::ACCEPTED,
        json!({ "status": "accepted" }),
    ))
}

/// Consume un token de reset, cambia la contraseña y revoca todas las sesiones.
pub async fn reset_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ResetRequest>,
) -> Result<Response, ApiError> {
    if !valid_password(&request.password) {
        return Err(ApiError::validation(
            "password must be between 8 and 1024 characters",
        ));
    }
    let now = state.clock.now_secs();
    let password_hash = hash_password_async(request.password.clone())
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "no se pudo hashear la contraseña");
            ApiError::internal()
        })?;
    let token_hash = sha256_hex(request.token.as_bytes());
    let user_id = state
        .store
        .consume_email_token("reset", &token_hash, now)
        .await?;
    state
        .store
        .update_user_password(user_id, &password_hash, now)
        .await?;
    if let Err(error) = state.store.revoke_all_sessions(user_id, now).await
        && !matches!(error, StoreError::NotFound)
    {
        return Err(ApiError::from(error));
    }
    audit(
        &state,
        Some(user_id),
        "auth.password.reset",
        "user",
        Some(user_id.to_string()),
        json!({}),
        &headers,
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Lista las sesiones activas de la cuenta actual.
pub async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let current = require_any(&state, &headers).await?;
    let now = state.clock.now_secs();
    let sessions: Vec<SessionView> = state
        .store
        .list_sessions(current.user_id)
        .await
        .into_iter()
        .filter(|session| session.is_valid(now))
        .map(|session| SessionView {
            id: session.id,
            kind: session.kind,
            created_at: session.created_at,
            last_seen_at: session.last_seen_at,
            expires_at: session.expires_at,
            current: session.id == current.id,
        })
        .collect();
    Ok(Json(json!({ "sessions": sessions })).into_response())
}

/// Revoca una sesión de la misma cuenta.
pub async fn revoke_session(
    State(state): State<AppState>,
    Path(id): Path<u64>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let current = require_any(&state, &headers).await?;
    require_csrf(&state, &headers, &current)?;
    let target = state
        .store
        .find_session(id)
        .await
        .ok_or_else(ApiError::not_found)?;
    if target.user_id != current.user_id {
        return Err(ApiError::not_found());
    }
    state
        .store
        .revoke_session(id, state.clock.now_secs())
        .await?;
    audit(
        &state,
        Some(current.user_id),
        "auth.session.revoke",
        "session",
        Some(id.to_string()),
        json!({}),
        &headers,
    )
    .await;
    let response = StatusCode::NO_CONTENT.into_response();
    if target.id == current.id {
        Ok(clear_session_cookie(&state, response, current.kind))
    } else {
        Ok(response)
    }
}
