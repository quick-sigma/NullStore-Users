//! Helpers compartidos por los handlers HTTP.

use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::{
    error::ApiError,
    models::{AuditEvent, Session, SessionKind, User},
    security::{client_ip, constant_time_eq, cookie_value, session_cookie, sha256_hex, user_agent},
    state::{AppState, EmailMessage},
    store::{LoginAttemptReservation, NewSession, StoreError, role_permissions},
};

/// Sesión emitida con sus secretos en claro, solo para la respuesta.
pub struct IssuedSession {
    pub session: Session,
    pub token: String,
    pub csrf_token: String,
}

/// Busca una sesión válida en las cookies indicadas.
pub async fn optional_session(
    state: &AppState,
    headers: &HeaderMap,
    kind: Option<SessionKind>,
) -> Option<Session> {
    let cookie_names: Vec<&str> = match kind {
        Some(SessionKind::Customer) => vec![state.config.customer_cookie.as_str()],
        Some(SessionKind::Admin) => vec![state.config.admin_cookie.as_str()],
        None => vec![
            state.config.admin_cookie.as_str(),
            state.config.customer_cookie.as_str(),
        ],
    };

    for cookie_name in cookie_names {
        let Some(raw_token) = cookie_value(headers, cookie_name) else {
            continue;
        };
        let token_hash = sha256_hex(raw_token.as_bytes());
        let Some(session) = state.store.find_session_by_hash(&token_hash).await else {
            continue;
        };
        let now = state.clock.now_secs();
        if !session.is_valid(now) {
            continue;
        }
        if kind.is_some_and(|expected| expected != session.kind) {
            continue;
        }
        if session.kind == SessionKind::Admin && session.mfa_at.is_none() {
            continue;
        }
        let idle_ttl = match session.kind {
            SessionKind::Customer => state.config.session_idle_ttl,
            SessionKind::Admin => state.config.admin_session_idle_ttl,
        };
        let mut session = session;
        // Touch amortizado: en rqlite cada touch es una escritura Raft.
        // Solo se persiste cuando queda menos de la mitad del TTL idle;
        // la sesion sigue siendo valida porque idle_expires_at > now.
        if session.idle_expires_at.saturating_sub(now) <= idle_ttl / 2 {
            let idle_expires_at = (now + idle_ttl).min(session.expires_at);
            if state
                .store
                .touch_session(session.id, now, idle_expires_at)
                .await
                .is_err()
            {
                continue;
            }
            session.last_seen_at = now;
            session.idle_expires_at = idle_expires_at;
        }
        return Some(session);
    }
    None
}

/// Exige una sesión de cliente.
pub async fn require_customer(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    optional_session(state, headers, Some(SessionKind::Customer))
        .await
        .ok_or_else(ApiError::unauthorized)
}

/// Exige una sesión de administrador.
pub async fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    optional_session(state, headers, Some(SessionKind::Admin))
        .await
        .ok_or_else(ApiError::unauthorized)
}

/// Exige cualquier sesión válida.
pub async fn require_any(state: &AppState, headers: &HeaderMap) -> Result<Session, ApiError> {
    optional_session(state, headers, None)
        .await
        .ok_or_else(ApiError::unauthorized)
}

/// Valida el token CSRF de una sesión.
pub fn require_csrf(
    state: &AppState,
    headers: &HeaderMap,
    session: &Session,
) -> Result<(), ApiError> {
    let provided = headers
        .get(state.config.csrf_header.as_str())
        .and_then(|value| value.to_str().ok())
        .ok_or_else(ApiError::csrf_invalid)?;
    let provided_hash = sha256_hex(provided.as_bytes());
    if constant_time_eq(&provided_hash, &session.csrf_hash) {
        Ok(())
    } else {
        Err(ApiError::csrf_invalid())
    }
}

/// Reserva un cupo de intento de login esperando a que se libere.
/// Los intentos en curso cuentan (anti fuerza bruta en paralelo), pero
/// al completarse con exito la reserva se libera en finalize_login: una
/// oleada de logins validos de la misma cuenta+IP no recibe 429 falso,
/// solo espera su turno. Vencidos 3 s sin cupo, 429 honesto.
pub async fn reserve_login_with_wait(
    state: &AppState,
    key: &str,
    ip: &str,
    now: u64,
) -> Result<LoginAttemptReservation, ApiError> {
    let since = now.saturating_sub(state.config.login_rate_window);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(reservation) = state
            .store
            .reserve_login_attempt(key, ip, now, state.config.login_rate_limit, since)
            .await
        {
            return Ok(reservation);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ApiError::rate_limited());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Emite una sesión opaca y su token CSRF.
pub async fn issue_session(
    state: &AppState,
    user_id: u64,
    kind: SessionKind,
    headers: &HeaderMap,
) -> Result<IssuedSession, ApiError> {
    let now = state.clock.now_secs();
    let (absolute_ttl, idle_ttl) = match kind {
        SessionKind::Customer => (
            state.config.session_absolute_ttl,
            state.config.session_idle_ttl,
        ),
        SessionKind::Admin => (
            state.config.admin_session_absolute_ttl,
            state.config.admin_session_idle_ttl,
        ),
    };
    let token = state.tokens.token(32);
    let csrf_token = state.tokens.token(32);
    let session = state
        .store
        .create_session(NewSession {
            user_id,
            token_hash: sha256_hex(token.as_bytes()),
            csrf_hash: sha256_hex(csrf_token.as_bytes()),
            kind,
            created_at: now,
            last_seen_at: now,
            idle_expires_at: now + idle_ttl,
            expires_at: now + absolute_ttl,
            ip: Some(client_ip(headers)),
            user_agent: user_agent(headers),
        })
        .await?;
    Ok(IssuedSession {
        session,
        token,
        csrf_token,
    })
}

/// Añade la cookie de sesión a una respuesta.
pub fn attach_session_cookie(
    state: &AppState,
    mut response: Response,
    issued: &IssuedSession,
) -> Response {
    let cookie_name = match issued.session.kind {
        SessionKind::Customer => &state.config.customer_cookie,
        SessionKind::Admin => &state.config.admin_cookie,
    };
    let max_age = issued
        .session
        .expires_at
        .saturating_sub(state.clock.now_secs());
    let cookie = session_cookie(cookie_name, &issued.token, max_age);
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// Añade la cookie de borrado a una respuesta.
pub fn clear_session_cookie(
    state: &AppState,
    mut response: Response,
    kind: SessionKind,
) -> Response {
    let cookie_name = match kind {
        SessionKind::Customer => &state.config.customer_cookie,
        SessionKind::Admin => &state.config.admin_cookie,
    };
    let cookie = crate::security::clear_session_cookie(cookie_name);
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// Respuesta JSON con status explícito.
pub fn json_status(status: StatusCode, value: serde_json::Value) -> Response {
    (status, Json(value)).into_response()
}

/// Payload de identidad con roles, permisos y CSRF.
pub fn identity_payload(user: &User, csrf_token: &str) -> serde_json::Value {
    let permissions = role_permissions(&user.roles);
    json!({
        "user": crate::models::UserView::from(user),
        "roles": user.roles,
        "permissions": permissions,
        "csrf_token": csrf_token,
    })
}

/// Construye el evento de auditoria sin persistirlo, para componerlo en
/// la misma transaccion de la operacion auditada (finalize_login, alta, orden).
#[allow(clippy::too_many_arguments)]
pub fn audit_event(
    state: &AppState,
    actor_user_id: Option<u64>,
    action: &str,
    target_type: &str,
    target_id: Option<String>,
    metadata: serde_json::Value,
    headers: &HeaderMap,
) -> AuditEvent {
    AuditEvent {
        actor_user_id,
        action: action.to_owned(),
        target_type: target_type.to_owned(),
        target_id,
        ip: Some(client_ip(headers)),
        user_agent: user_agent(headers),
        metadata,
        created_at: state.clock.now_secs(),
    }
}

/// Registra un evento de auditoría sin exponer secretos.
#[allow(clippy::too_many_arguments)]
pub async fn audit(
    state: &AppState,
    actor_user_id: Option<u64>,
    action: &str,
    target_type: &str,
    target_id: Option<String>,
    metadata: serde_json::Value,
    headers: &HeaderMap,
) {
    let event = audit_event(
        state,
        actor_user_id,
        action,
        target_type,
        target_id,
        metadata,
        headers,
    );
    state.store.record_audit(event).await;
}

/// Envía un token de un solo uso sin bloquear la respuesta si el email falla.
pub async fn send_email_token(state: &AppState, to: &str, kind: &str, token: &str) {
    let message = EmailMessage {
        to: to.to_owned(),
        kind: kind.to_owned(),
        token: token.to_owned(),
    };
    if let Err(error) = state.email.send(message).await {
        tracing::error!(error = %error, kind = %kind, "no se pudo enviar el email");
    }
}

/// Convierte un error de almacén en error HTTP.
pub fn store_error(error: StoreError) -> ApiError {
    ApiError::from(error)
}
