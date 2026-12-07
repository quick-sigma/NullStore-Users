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
        attach_session_cookie, audit, identity_payload, issue_session, json_status, require_admin,
        require_csrf,
    },
    security::{
        client_ip, constant_time_eq, normalize_email, sha256_hex, verify_password, verify_totp,
    },
    state::{AdminChallenge, AppState},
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
    let failed = state
        .store
        .failed_login_attempts(
            &rate_key,
            &ip,
            now.saturating_sub(state.config.login_rate_window),
        )
        .await;
    if failed >= state.config.login_rate_limit {
        return Err(ApiError::rate_limited());
    }

    let user = state.store.find_user_by_email(&email).await;
    let password_hash = user
        .as_ref()
        .map_or(state.dummy_password_hash.as_str(), |user| {
            user.password_hash.as_str()
        });
    let password_ok = verify_password(&request.password, password_hash);
    let valid = password_ok
        && user
            .as_ref()
            .is_some_and(|user| user.kind == UserKind::Staff && user.status == UserStatus::Active);
    let Some(user) = user else {
        state
            .store
            .record_login_attempt(LoginAttempt {
                key: rate_key,
                ip,
                success: false,
                created_at: now,
            })
            .await;
        return Err(ApiError::invalid_credentials());
    };
    if !valid {
        state
            .store
            .record_login_attempt(LoginAttempt {
                key: rate_key,
                ip,
                success: false,
                created_at: now,
            })
            .await;
        return Err(ApiError::invalid_credentials());
    }

    state
        .store
        .record_login_attempt(LoginAttempt {
            key: rate_key,
            ip,
            success: true,
            created_at: now,
        })
        .await;
    let challenge_id = state.tokens.token(24);
    {
        let mut challenges = state
            .challenges
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        challenges.insert(
            challenge_id.clone(),
            AdminChallenge {
                user_id: user.id,
                expires_at: now + state.config.challenge_ttl,
                attempts: 0,
            },
        );
    }
    audit(
        &state,
        Some(user.id),
        "admin.auth.challenge",
        "user",
        Some(user.public_id.clone()),
        json!({}),
        &headers,
    )
    .await;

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
    let challenge = {
        let mut challenges = state
            .challenges
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match challenges.get(&challenge_id) {
            Some(challenge) if challenge.expires_at > now && challenge.attempts < 5 => {
                Some(challenge.clone())
            }
            Some(_) => {
                challenges.remove(&challenge_id);
                None
            }
            None => None,
        }
    };
    let Some(challenge) = challenge else {
        return Err(ApiError::unauthorized_with(
            "mfa_required",
            "MFA challenge expired or unknown",
        ));
    };

    let valid = state
        .admin_totp_secret
        .as_ref()
        .is_some_and(|secret| verify_totp(secret, &code, now));
    if !valid {
        let mut challenges = state
            .challenges
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let remove = if let Some(entry) = challenges.get_mut(&challenge_id) {
            entry.attempts += 1;
            entry.attempts >= 5
        } else {
            false
        };
        if remove {
            challenges.remove(&challenge_id);
        }
        return Err(ApiError::unauthorized_with(
            "invalid_mfa_code",
            "invalid MFA code",
        ));
    }
    state
        .challenges
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&challenge_id);

    let user = state
        .store
        .find_user(challenge.user_id)
        .await
        .filter(|user| user.kind == UserKind::Staff && user.status == UserStatus::Active)
        .ok_or_else(ApiError::unauthorized)?;
    state.store.mark_login(user.id, now).await?;
    let issued = issue_session(&state, user.id, SessionKind::Admin, &headers).await?;
    state.store.set_session_mfa(issued.session.id, now).await?;
    audit(
        &state,
        Some(user.id),
        "admin.auth.mfa",
        "user",
        Some(user.public_id.clone()),
        json!({}),
        &headers,
    )
    .await;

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
    let password_ok = verify_password(&request.password, &user.password_hash);
    let totp_ok = state
        .admin_totp_secret
        .as_ref()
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
