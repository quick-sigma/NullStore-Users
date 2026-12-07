//! Primitivas de seguridad: Argon2id, tokens opacos, CSRF, cookies y TOTP.

use std::fmt;

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use axum::http::{HeaderMap, header};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};

type HmacSha1 = Hmac<Sha1>;

/// Error interno de las primitivas de seguridad.
#[derive(Debug)]
pub struct SecurityError(pub String);

impl fmt::Display for SecurityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SecurityError {}

/// Longitud mínima de una contraseña nueva.
pub const MIN_PASSWORD_LEN: usize = 8;
/// Longitud máxima defensiva para evitar cuerpos de contraseña absurdos.
pub const MAX_PASSWORD_LEN: usize = 1024;

/// Decodifica bytes aleatorios del sistema operativo.
pub fn random_bytes(len: usize) -> Result<Vec<u8>, SecurityError> {
    let mut buffer = vec![0_u8; len];
    getrandom::fill(&mut buffer).map_err(|err| SecurityError(format!("getrandom: {err}")))?;
    Ok(buffer)
}

/// Token opaco URL-safe sin padding.
pub fn random_token(len: usize) -> Result<String, SecurityError> {
    Ok(URL_SAFE_NO_PAD.encode(random_bytes(len)?))
}

/// Identificador público con prefijo y entropía.
pub fn random_id(prefix: &str, len: usize) -> Result<String, SecurityError> {
    let bytes = random_bytes(len)?;
    Ok(format!("{prefix}{}", to_hex(&bytes)))
}

/// SHA-256 en hexadecimal minúscula.
pub fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    to_hex(&hasher.finalize())
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Hashea una contraseña con Argon2id y los parámetros recomendados.
pub fn hash_password(password: &str) -> Result<String, SecurityError> {
    hash_password_with_params(password, &Argon2::default())
}

/// Hashea una contraseña con una instancia concreta de Argon2id.
pub fn hash_password_with_params(
    password: &str,
    argon2: &Argon2<'_>,
) -> Result<String, SecurityError> {
    let salt_bytes = random_bytes(16)?;
    let salt =
        SaltString::encode_b64(&salt_bytes).map_err(|err| SecurityError(format!("salt: {err}")))?;
    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|err| SecurityError(format!("argon2 hash: {err}")))
}

/// Hash de bajo costo para las cuentas de fixture. No usar en producción.
pub fn fixture_password_hash(password: &str) -> Result<String, SecurityError> {
    let params = Params::new(4096, 1, 1, None)
        .map_err(|err| SecurityError(format!("argon2 params: {err}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    hash_password_with_params(password, &argon2)
}

/// Verifica una contraseña contra un PHC string. Devuelve `false` ante cualquier fallo.
pub fn verify_password(password: &str, phc: &str) -> bool {
    match PasswordHash::new(phc) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// Semaforo global de operaciones Argon2: acota cuantas operaciones
/// criptograficas corren en paralelo (backpressure honesta; la cola de
/// futuros esperando es barata, los hilos bloqueantes quedan acotados).
fn argon2_slots() -> std::sync::Arc<tokio::sync::Semaphore> {
    static SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SLOTS
        .get_or_init(|| {
            let permits = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(2)
                .clamp(1, 8);
            std::sync::Arc::new(tokio::sync::Semaphore::new(permits))
        })
        .clone()
}

/// Hash Argon2 en un hilo bloqueante dedicado, con cupo de concurrencia.
/// Nunca debe llamarse desde el camino async en forma sincrona: bloquea
/// los workers del runtime y estrella la latencia del resto.
pub async fn hash_password_async(password: String) -> Result<String, SecurityError> {
    let permit = argon2_slots()
        .acquire_owned()
        .await
        .map_err(|_| SecurityError("semaforo argon2 cerrado".to_owned()))?;
    tokio::task::spawn_blocking(move || {
        let result = hash_password(&password);
        drop(permit);
        result
    })
    .await
    .map_err(|error| SecurityError(format!("tarea argon2: {error}")))?
}

/// Verifica Argon2 en un hilo bloqueante dedicado, con cupo de concurrencia.
pub async fn verify_password_async(password: String, phc: String) -> bool {
    let Ok(permit) = argon2_slots().acquire_owned().await else {
        return false;
    };
    tokio::task::spawn_blocking(move || {
        let ok = verify_password(&password, &phc);
        drop(permit);
        ok
    })
    .await
    .unwrap_or(false)
}

/// Normaliza y valida un email. Devuelve la forma canónica en minúsculas.
pub fn normalize_email(raw: &str) -> Option<String> {
    let email = raw.trim().to_ascii_lowercase();
    if email.is_empty() || email.len() > 254 || email.chars().any(char::is_whitespace) {
        return None;
    }
    let (local, domain) = email.split_once('@')?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return None;
    }
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return None;
    }
    if !domain.contains('.') || domain.starts_with('.') || domain.ends_with('.') {
        return None;
    }
    Some(email)
}

/// Valida la longitud de una contraseña nueva.
pub fn valid_password(password: &str) -> bool {
    let len = password.len();
    (MIN_PASSWORD_LEN..=MAX_PASSWORD_LEN).contains(&len)
}

/// Extrae el valor de una cookie del header `Cookie`.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            if key == name {
                Some(value.trim().to_owned())
            } else {
                None
            }
        })
}

/// Construye una cookie de sesión opaca.
pub fn session_cookie(name: &str, token: &str, max_age: u64) -> String {
    format!("{name}={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={max_age}")
}

/// Construye una cookie que borra la sesión.
pub fn clear_session_cookie(name: &str) -> String {
    format!("{name}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0")
}

/// IP del cliente con proxies de confianza. En tests no hay `ConnectInfo`.
pub fn client_ip(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            headers
                .get("x-real-ip")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("unknown")
        .to_owned()
}

/// User-Agent del cliente, truncado por seguridad.
pub fn user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.chars().take(256).collect())
}

/// Compara dos cadenas en tiempo constante.
pub fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Verifica un código TOTP de 6 dígitos con una ventana de ±1 paso.
/// Devuelve el paso que coincidió, para persistir el ultimo paso usado
/// y rechazar replays del mismo código.
pub fn verify_totp_step(secret: &[u8], code: &str, now_secs: u64) -> Option<u64> {
    if secret.is_empty() || code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let step = now_secs / 30;
    for offset in [-1_i64, 0, 1] {
        let Some(candidate_step) = step.checked_add_signed(offset) else {
            continue;
        };
        let Some(candidate) = totp_code(secret, candidate_step) else {
            continue;
        };
        let candidate = format!("{candidate:06}");
        if constant_time_eq(&candidate, code) {
            return Some(candidate_step);
        }
    }
    None
}

/// Verifica un código TOTP de 6 dígitos con una ventana de ±1 paso.
pub fn verify_totp(secret: &[u8], code: &str, now_secs: u64) -> bool {
    verify_totp_step(secret, code, now_secs).is_some()
}

/// Genera el código TOTP actual. Se usa en pruebas y en el alta de TOTP.
pub fn generate_totp(secret: &[u8], now_secs: u64) -> Option<String> {
    totp_code(secret, now_secs / 30).map(|code| format!("{code:06}"))
}

fn totp_code(secret: &[u8], step: u64) -> Option<u32> {
    let mut mac = HmacSha1::new_from_slice(secret).ok()?;
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let binary = ((digest[offset] & 0x7f) as u32) << 24
        | (digest[offset + 1] as u32) << 16
        | (digest[offset + 2] as u32) << 8
        | digest[offset + 3] as u32;
    Some(binary % 1_000_000)
}

/// Decodifica un secreto TOTP en hexadecimal.
pub fn decode_hex_secret(raw: &str) -> Option<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() || !raw.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = hex_nibble(bytes[index])?;
        let low = hex_nibble(bytes[index + 1])?;
        out.push((high << 4) | low);
        index += 2;
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
