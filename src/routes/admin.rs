//! Endpoints de administración: login en dos pasos, step-up, recuperación y
//! cambio de roles.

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
    models::{LoginAttempt, SessionKind, UserKind, UserStatus, UserView},
    routes::support::{
        attach_session_cookie, audit, audit_event, identity_payload, issue_session, json_status,
        require_admin, require_csrf, reserve_login_with_wait,
    },
    security::{
        client_ip, constant_time_eq, normalize_email, sha256_hex, verify_password_async,
        verify_totp, verify_totp_step,
    },
    state::AppState,
    store::{NewRecoveryRequest, role_permissions},
};

/// Login de administrador.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminLoginRequest {
    pub email: String,
    pub password: String,
}

/// Verificación TOTP. Los campos son opcionales para responder 401, no 422,
/// cuando falta el challenge.
#[derive(Debug, Deserialize)]
pub struct MfaVerifyRequest {
    #[serde(default)]
    pub challenge_id: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
}

/// Reautenticación para acciones sensibles.
#[derive(Debug, Deserialize)]
pub struct StepUpRequest {
    pub password: String,
    pub code: String,
}

/// Recuperación del owner con llave maestra.
#[derive(Debug, Deserialize)]
pub struct RecoveryRequest {
    pub recovery_key: String,
}

/// Cambio de rol de un usuario.
#[derive(Debug, Deserialize)]
pub struct RoleChangeRequest {
    pub role: String,
}

const KNOWN_ROLES: [&str; 5] = ["customer", "editor", "manager", "admin", "owner"];

fn invalid_recovery_key() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_recovery_key",
        "invalid recovery key",
    )
}

/// Paso 1 del login admin: password correcta responde `mfa_required` sin cookie.
pub async fn admin_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<AdminLoginRequest>,
) -> Result<Response, ApiError> {
    let email = normalize_email(&request.email)
        .unwrap_or_else(|| request.email.trim().to_ascii_lowercase());
    let now = state.clock.now_secs();
    let ip = client_ip(&headers);
    let rate_key = format!("admin:{}", sha256_hex(email.as_bytes()));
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
        && user
            .as_ref()
            .is_some_and(|user| user.kind == UserKind::Staff && user.status == UserStatus::Active);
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
        "admin.auth.challenge",
        "user",
        Some(user.public_id.clone()),
        json!({}),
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
            None,
            now,
            Some(audit_event),
        )
        .await?;
    let challenge_id = state.tokens.token(24);
    state
        .store
        .create_mfa_challenge(
            &challenge_id,
            user.id,
            now + state.config.challenge_ttl,
            now,
        )
        .await?;

    Ok(json_status(
        StatusCode::OK,
        json!({
            "status": "mfa_required",
            "mfa_required": "mfa_required",
            "challenge_id": challenge_id,
        }),
    ))
}

/// Paso 2 del login admin: valida TOTP y emite cookie de sesión admin.
pub async fn admin_mfa_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<MfaVerifyRequest>,
) -> Result<Response, ApiError> {
    let Some(challenge_id) = request.challenge_id else {
        return Err(ApiError::unauthorized_with(
            "mfa_required",
            "MFA challenge required",
        ));
    };
    let Some(code) = request.code else {
        return Err(ApiError::unauthorized_with(
            "mfa_required",
            "MFA code required",
        ));
    };
    let now = state.clock.now_secs();
    let challenge = state.store.get_mfa_challenge(&challenge_id, now).await;
    let Some(challenge) = challenge else {
        return Err(ApiError::unauthorized_with(
            "mfa_required",
            "MFA challenge expired or unknown",
        ));
    };

    // Secreto por usuario (tabla mfa_totp); el secreto global del estado
    // queda como respaldo histórico cuando el usuario no tiene fila.
    let totp_record = state.store.find_totp_secret(challenge.user_id).await;
    let step = totp_record
        .as_ref()
        .map(|record| &record.secret)
        .or(state.admin_totp_secret.as_deref())
        .and_then(|secret| verify_totp_step(secret, &code, now));
    // Anti-replay: un paso ya consumido no autentica una segunda vez.
    let valid = match step {
        Some(step) if totp_record.is_some() => state
            .store
            .mark_totp_step_used(challenge.user_id, step)
            .await
            .unwrap_or(false),
        Some(_) => true,
        None => false,
    };
    if !valid {
        state.store.record_failed_mfa_attempt(&challenge_id).await;
        return Err(ApiError::unauthorized_with(
            "invalid_mfa_code",
            "invalid MFA code",
        ));
    }
    state.store.remove_mfa_challenge(&challenge_id).await;

    let user = state
        .store
        .find_user(challenge.user_id)
        .await
        .filter(|user| user.kind == UserKind::Staff && user.status == UserStatus::Active)
        .ok_or_else(ApiError::unauthorized)?;
    let audit_event = audit_event(
        &state,
        Some(user.id),
        "admin.auth.mfa",
        "user",
        Some(user.public_id.clone()),
        json!({}),
        &headers,
    );
    state
        .store
        .finalize_login(None, None, Some(user.id), now, Some(audit_event))
        .await?;
    let issued = issue_session(&state, user.id, SessionKind::Admin, &headers).await?;
    state.store.set_session_mfa(issued.session.id, now).await?;

    let response = Json(identity_payload(&user, &issued.csrf_token)).into_response();
    Ok(attach_session_cookie(&state, response, &issued))
}

/// Reautentica una sesión admin para acciones sensibles.
pub async fn admin_step_up(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<StepUpRequest>,
) -> Result<Response, ApiError> {
    let session = require_admin(&state, &headers).await?;
    require_csrf(&state, &headers, &session)?;
    let user = state
        .store
        .find_user(session.user_id)
        .await
        .ok_or_else(ApiError::unauthorized)?;
    let password_ok =
        verify_password_async(request.password.clone(), user.password_hash.clone()).await;
    let totp_record = state.store.find_totp_secret(user.id).await;
    let totp_ok = totp_record
        .as_ref()
        .map(|record| &record.secret)
        .or(state.admin_totp_secret.as_deref())
        .is_some_and(|secret| verify_totp(secret, &request.code, state.clock.now_secs()));
    if !password_ok || !totp_ok {
        audit(
            &state,
            Some(user.id),
            "admin.auth.step_up.failed",
            "user",
            Some(user.public_id.clone()),
            json!({}),
            &headers,
        )
        .await;
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "invalid_step_up",
            "invalid password or TOTP code",
        ));
    }
    let now = state.clock.now_secs();
    state.store.set_session_step_up(session.id, now).await?;
    audit(
        &state,
        Some(user.id),
        "admin.auth.step_up",
        "user",
        Some(user.public_id.clone()),
        json!({}),
        &headers,
    )
    .await;
    Ok(json_status(
        StatusCode::OK,
        json!({ "step_up": true, "step_up_at": now }),
    ))
}

/// Inicia la recuperación del owner. No crea sesión: exige 24 h y auditoría.
pub async fn admin_recovery(
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RecoveryRequest>,
) -> Result<Response, ApiError> {
    if request.recovery_key.trim().is_empty() {
        return Err(ApiError::validation("recovery_key is required"));
    }
    let Some(expected_hash) = state
        .owner_recovery_key_hash
        .as_ref()
        .map(|hash| hash.as_str())
    else {
        return Err(invalid_recovery_key());
    };
    let provided_hash = sha256_hex(request.recovery_key.trim().as_bytes());
    if !constant_time_eq(&provided_hash, expected_hash) {
        return Err(invalid_recovery_key());
    }
    let owner = state
        .store
        .find_user_with_role("owner")
        .await
        .ok_or_else(invalid_recovery_key)?;
    let now = state.clock.now_secs();
    let record = state
        .store
        .create_recovery_request(NewRecoveryRequest {
            user_id: owner.id,
            recovery_key_id: None,
            status: "pending".to_owned(),
            requested_at: now,
            execute_after: now + state.config.recovery_delay,
            metadata: json!({ "source": "master_key" }),
        })
        .await?;
    audit(
        &state,
        None,
        "admin.recovery.request",
        "user",
        Some(owner.public_id.clone()),
        json!({ "recovery_request_id": record.id }),
        &headers,
    )
    .await;
    Ok(json_status(
        StatusCode::ACCEPTED,
        json!({
            "request_id": record.id,
            "status": record.status,
            "execute_after": record.execute_after,
        }),
    ))
}

/// Acción sensible concreta para step-up: cambiar roles de un usuario.
pub async fn admin_change_roles(
    State(state): State<AppState>,
    Path(user_id): Path<u64>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<RoleChangeRequest>,
) -> Result<Response, ApiError> {
    let session = require_admin(&state, &headers).await?;
    require_csrf(&state, &headers, &session)?;
    let actor = state
        .store
        .find_user(session.user_id)
        .await
        .ok_or_else(ApiError::unauthorized)?;
    if !role_permissions(&actor.roles)
        .iter()
        .any(|permission| permission == "users:manage")
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "insufficient permission",
        ));
    }
    let now = state.clock.now_secs();
    let step_up_fresh = session
        .step_up_at
        .is_some_and(|at| now.saturating_sub(at) <= state.config.step_up_ttl);
    if !step_up_fresh {
        return Err(ApiError::step_up_required());
    }
    if !KNOWN_ROLES.contains(&request.role.as_str()) {
        return Err(ApiError::validation("unknown role"));
    }
    let target = state
        .store
        .find_user(user_id)
        .await
        .ok_or_else(ApiError::not_found)?;
    state
        .store
        .set_user_roles(target.id, vec![request.role.clone()], now)
        .await?;
    audit(
        &state,
        Some(actor.id),
        "admin.user.roles",
        "user",
        Some(target.public_id.clone()),
        json!({ "role": request.role }),
        &headers,
    )
    .await;
    let updated = state
        .store
        .find_user(target.id)
        .await
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({
        "user": UserView::from(&updated),
        "roles": updated.roles,
    }))
    .into_response())
}
