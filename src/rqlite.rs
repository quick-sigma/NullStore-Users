//! Adaptador rqlite de UserStore.
//!
//! Cliente HTTP/1.1 mínimo sobre tokio::net::TcpStream (sin dependencias
//! nuevas): POST /db/query para lecturas y POST /db/execute?transaction
//! para escrituras, con Basic Auth. Solo se soporta http:// porque el
//! contenedor se alcanza por la red local de Podman o por 127.0.0.1.
//!
//! Las operaciones que deben ser atómicas se resuelven en una sola
//! sentencia (upsert de carrito, inserción condicional de rate limit,
//! reclamo de idempotencia y consumo de paso TOTP) o en una transacción
//! de rqlite (alta de usuario con roles, orden con ítems e historial).
//!
//! Representación en la base: timestamps TEXT ISO-8601 UTC (compatible
//! con las migraciones) convertidos desde/hacia epoch en los helpers de
//! este módulo; los hashes BLOB se escriben como texto hexadecimal y se
//! leen como texto, de forma consistente en lectura y escritura.

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::models::{
    AuditEvent, Cart, CartItem, LoginAttempt, Order, OrderItem, OrderStatus, Product,
    RecoveryRequestRecord, Session, SessionKind, User, UserKind, UserStatus,
};
use crate::store::{
    CartLimit, LoginAttemptReservation, MfaChallengeRecord, NewEmailToken, NewOrder,
    NewRecoveryRequest, NewSession, NewUser, PendingEmailToken, StoreError, TotpSecretRecord,
    UserStore, idempotency_pending_value,
};

const USER_COLS: &str = "id,public_id,email,password_hash,display_name,kind,status,created_at,updated_at,last_login_at,(SELECT GROUP_CONCAT(name) FROM (SELECT r2.name AS name FROM user_role ur2 JOIN role r2 ON r2.id = ur2.role_id WHERE ur2.user_id = app_user.id ORDER BY ur2.role_id))";
const USER_COLS_U: &str = "u.id,u.public_id,u.email,u.password_hash,u.display_name,u.kind,u.status,u.created_at,u.updated_at,u.last_login_at,(SELECT GROUP_CONCAT(name) FROM (SELECT r2.name AS name FROM user_role ur2 JOIN role r2 ON r2.id = ur2.role_id WHERE ur2.user_id = u.id ORDER BY ur2.role_id))";
const SESSION_COLS: &str = "id,user_id,token_hash,csrf_hash,kind,created_at,last_seen_at,idle_expires_at,expires_at,revoked_at,mfa_at,step_up_at,ip,user_agent";
const CART_ITEM_COLS: &str = "id,cart_id,product_id,variant_id,qty,position,added_at,updated_at";
const ORDER_COLS: &str = "id,public_id,user_id,contact_email,status,currency,subtotal_clp,shipping_clp,total_clp,tracking_token_hash,shipping_address_json,metadata,created_at,updated_at";
const ORDER_ITEM_COLS: &str =
    "id,order_id,product_id,variant_id,sku,name,unit_price_clp,qty,line_total_clp,attrs_json";

/// Resultado de una sentencia ejecutada en rqlite.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExecEntry {
    pub last_insert_id: u64,
    pub rows_affected: u64,
}

#[derive(Clone)]
pub(crate) struct Client {
    host_port: String,
    base_path: String,
    authorization: String,
    /// Conexiones reutilizables (keep-alive). 32 concurrentes como maximo:
    /// sin pool, cada sentencia pagaba un handshake TCP completo.
    pool: std::sync::Arc<tokio::sync::Mutex<Vec<TcpStream>>>,
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    pool_max: usize,
}

/// Tamanio del pool de conexiones rqlite por replica (RQLITE_POOL_MAX,
/// 4..=256, defecto 32). Por replica: con N replicas el total es N*pool_max.
fn parse_pool_permits(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .map(|parsed| parsed.clamp(4, 256))
        .unwrap_or(32)
}

fn pool_permits_from_env() -> usize {
    parse_pool_permits(std::env::var("RQLITE_POOL_MAX").ok().as_deref())
}

impl Client {
    fn parse(base_url: &str, user: &str, password: &str) -> Result<Self, StoreError> {
        let rest = base_url
            .trim()
            .strip_prefix("http://")
            .ok_or_else(|| StoreError::Internal("RQLITE_URL debe usar http://".to_owned()))?;
        let (host_port, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        if host_port.is_empty() {
            return Err(StoreError::Internal("RQLITE_URL sin host".to_owned()));
        }
        let pool_max = pool_permits_from_env();
        Ok(Self {
            host_port: host_port.to_owned(),
            base_path: path.trim_end_matches('/').to_owned(),
            authorization: format!(
                "Basic {}",
                BASE64.encode(format!("{user}:{password}").as_bytes())
            ),
            pool: std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new())),
            permits: std::sync::Arc::new(tokio::sync::Semaphore::new(pool_max)),
            pool_max,
        })
    }

    async fn request(&self, path: &str, payload: &Value) -> Result<Value, StoreError> {
        match tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.request_inner(path, payload),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(StoreError::Internal("rqlite timeout (10 s)".to_owned())),
        }
    }

    async fn request_inner(&self, path: &str, payload: &Value) -> Result<Value, StoreError> {
        let body = payload.to_string();
        // Dos intentos como maximo: el segundo solo cuando una conexion del
        // pool estaba cerrada por el servidor antes de responder (stale).
        for attempt in 0..2 {
            let _permit = self
                .permits
                .acquire()
                .await
                .map_err(|_| StoreError::Internal("pool rqlite cerrado".to_owned()))?;
            let pooled = { self.pool.lock().await.pop() };
            let was_pooled = pooled.is_some();
            let mut stream = match pooled {
                Some(stream) => stream,
                None => self.connect().await?,
            };
            let request_text = format!(
                "POST {}{} HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                self.base_path,
                path,
                self.host_port,
                self.authorization,
                body.len(),
                body
            );
            let exchange = async {
                stream
                    .write_all(request_text.as_bytes())
                    .await
                    .map_err(|error| StoreError::Internal(format!("rqlite write: {error}")))?;
                read_http_response(&mut stream).await
            }
            .await;
            match exchange {
                Ok((status, decoded)) => {
                    {
                        let mut pool = self.pool.lock().await;
                        if pool.len() < self.pool_max {
                            pool.push(stream);
                        }
                    }
                    if !(200..300).contains(&status) {
                        return Err(StoreError::Internal(format!(
                            "rqlite HTTP {status}: {decoded}"
                        )));
                    }
                    return serde_json::from_str(&decoded)
                        .map_err(|error| StoreError::Internal(format!("rqlite JSON: {error}")));
                }
                Err(error) => {
                    if was_pooled && attempt == 0 {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        Err(StoreError::Internal(
            "rqlite reintentos agotados".to_owned(),
        ))
    }

    async fn connect(&self) -> Result<TcpStream, StoreError> {
        match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            TcpStream::connect(&self.host_port),
        )
        .await
        {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(error)) => Err(StoreError::Internal(format!("rqlite connect: {error}"))),
            Err(_) => Err(StoreError::Internal(
                "rqlite connect timeout (3 s)".to_owned(),
            )),
        }
    }

    async fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<Vec<Value>>, StoreError> {
        self.query_with_level(sql, params, None).await
    }

    /// Lectura con nivel none: no pasa por el lider; apta para datos
    /// calientes donde un estado apenas anterior es aceptable.
    async fn query_none(&self, sql: &str, params: &[Value]) -> Result<Vec<Vec<Value>>, StoreError> {
        self.query_with_level(sql, params, Some("none")).await
    }

    async fn query_with_level(
        &self,
        sql: &str,
        params: &[Value],
        level: Option<&str>,
    ) -> Result<Vec<Vec<Value>>, StoreError> {
        let payload = json!([stmt_array(sql, params)]);
        let path = match level {
            Some(level) => format!("/db/query?level={level}"),
            None => "/db/query".to_owned(),
        };
        let response = self.request(&path, &payload).await?;
        let result = first_result(&response)?;
        Ok(result
            .get("values")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .map(|row| row.as_array().cloned().unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn execute(&self, sql: &str, params: &[Value]) -> Result<ExecEntry, StoreError> {
        let payload = json!([stmt_array(sql, params)]);
        let response = self.request("/db/execute", &payload).await?;
        parse_entry(first_result(&response)?)
    }

    async fn execute_tx(
        &self,
        statements: &[(String, Vec<Value>)],
    ) -> Result<Vec<ExecEntry>, StoreError> {
        let payload: Vec<Value> = statements
            .iter()
            .map(|(sql, params)| stmt_array(sql, params))
            .collect();
        let response = self
            .request("/db/execute?transaction", &json!(payload))
            .await?;
        let results = response
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| StoreError::Internal("respuesta rqlite sin results".to_owned()))?;
        let mut entries = Vec::with_capacity(results.len());
        for result in results {
            if let Some(error) = result_error(result) {
                return Err(StoreError::Internal(error));
            }
            entries.push(parse_entry(result)?);
        }
        Ok(entries)
    }
}

fn stmt_array(sql: &str, params: &[Value]) -> Value {
    let mut array = Vec::with_capacity(params.len() + 1);
    array.push(json!(sql));
    array.extend(params.iter().cloned());
    Value::Array(array)
}

fn result_error(result: &Value) -> Option<String> {
    result.get("error").and_then(|error| match error {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

fn first_result(response: &Value) -> Result<&Value, StoreError> {
    let result = response
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first())
        .ok_or_else(|| StoreError::Internal("respuesta rqlite sin results".to_owned()))?;
    if let Some(error) = result_error(result) {
        return Err(StoreError::Internal(error));
    }
    Ok(result)
}

fn parse_entry(result: &Value) -> Result<ExecEntry, StoreError> {
    Ok(ExecEntry {
        last_insert_id: as_u64(result.get("last_insert_id").unwrap_or(&Value::Null)),
        rows_affected: as_u64(result.get("rows_affected").unwrap_or(&Value::Null)),
    })
}

async fn read_http_response(stream: &mut TcpStream) -> Result<(u32, String), StoreError> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 4096];
    loop {
        if let Some(parsed) = try_parse_response(&buf) {
            return Ok(parsed);
        }
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|error| StoreError::Internal(format!("rqlite read: {error}")))?;
        if read == 0 {
            return Err(StoreError::Internal("rqlite cerro la conexion".to_owned()));
        }
        buf.extend_from_slice(&chunk[..read]);
        if buf.len() > 16 * 1024 * 1024 {
            return Err(StoreError::Internal(
                "respuesta rqlite demasiado grande".to_owned(),
            ));
        }
    }
}

fn try_parse_response(buf: &[u8]) -> Option<(u32, String)> {
    let head_end = find_subsequence(buf, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let status: u32 = head
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let lower = head.to_ascii_lowercase();
    let body_start = head_end + 4;
    if lower.contains("transfer-encoding: chunked") {
        let decoded = dechunk_complete(&buf[body_start..])?;
        return Some((status, String::from_utf8_lossy(&decoded).into_owned()));
    }
    let len_line = lower
        .lines()
        .find(|line| line.starts_with("content-length:"))?;
    let len: usize = len_line.split(':').nth(1)?.trim().parse().ok()?;
    if buf.len() < body_start + len {
        return None;
    }
    Some((
        status,
        String::from_utf8_lossy(&buf[body_start..body_start + len]).into_owned(),
    ))
}

fn dechunk_complete(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        let line_end = find_subsequence(rest, b"\r\n")?;
        let size_line = String::from_utf8_lossy(&rest[..line_end]).into_owned();
        let size_str = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).ok()?;
        let start = line_end + 2;
        if size == 0 {
            let after = &rest[start..];
            if after.starts_with(b"\r\n") || find_subsequence(after, b"\r\n\r\n").is_some() {
                return Some(out);
            }
            return None;
        }
        if rest.len() < start + size + 2 {
            return None;
        }
        out.extend_from_slice(&rest[start..start + size]);
        rest = &rest[start + size..];
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        } else {
            return None;
        }
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn as_u64(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_i64().map(|number| number.max(0) as u64))
        .unwrap_or(0)
}

fn as_i64(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| {
            value
                .as_u64()
                .map(|number| number.min(i64::MAX as u64) as i64)
        })
        .unwrap_or(0)
}

fn as_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn opt_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn system_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Convierte epoch (segundos) a ISO-8601 UTC con formato YYYY-MM-DDTHH:MM:SSZ.
fn iso(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Convierte un timestamp TEXT de la base a epoch. Acepta el formato con
/// T, el separador habitual de SQLite, fracciones de segundo y sufijo Z.
fn epoch(text: &str) -> u64 {
    let groups: Vec<i64> = text
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse().ok())
        .collect();
    if groups.len() < 3 {
        return 0;
    }
    let days = days_from_civil(groups[0], groups[1] as u64, groups[2] as u64);
    let total = days * 86_400
        + groups.get(3).copied().unwrap_or(0) * 3600
        + groups.get(4).copied().unwrap_or(0) * 60
        + groups.get(5).copied().unwrap_or(0);
    total.max(0) as u64
}

fn epoch_value(value: &Value) -> u64 {
    match value {
        Value::String(text) => epoch(text),
        Value::Number(_) => as_u64(value),
        _ => 0,
    }
}

fn civil_from_days(z_in: i64) -> (i64, u64, u64) {
    let z = z_in + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn days_from_civil(year_in: i64, month: u64, day: u64) -> i64 {
    let year = if month <= 2 { year_in - 1 } else { year_in };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = (year - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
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

fn parse_user_kind(text: &str) -> UserKind {
    match text {
        "staff" => UserKind::Staff,
        _ => UserKind::Customer,
    }
}

fn parse_user_status(text: &str) -> UserStatus {
    match text {
        "active" => UserStatus::Active,
        "disabled" => UserStatus::Disabled,
        _ => UserStatus::Pending,
    }
}

fn parse_session_kind(text: &str) -> SessionKind {
    match text {
        "admin" => SessionKind::Admin,
        _ => SessionKind::Customer,
    }
}

fn parse_order_status(text: &str) -> OrderStatus {
    match text {
        "paid" => OrderStatus::Paid,
        "fulfilled" => OrderStatus::Fulfilled,
        "cancelled" => OrderStatus::Cancelled,
        "refunded" => OrderStatus::Refunded,
        _ => OrderStatus::Pending,
    }
}

fn map_unique(error: StoreError, conflict: &'static str, email_duplicate: bool) -> StoreError {
    match error {
        StoreError::Internal(message) if message.to_ascii_lowercase().contains("unique") => {
            if email_duplicate && message.to_ascii_lowercase().contains("email") {
                StoreError::DuplicateEmail
            } else {
                StoreError::Conflict(conflict)
            }
        }
        other => other,
    }
}

/// Almacén persistente sobre rqlite. Implementa el mismo trait que la
/// memoria, con atomicidad real en la base para las rutas concurrentes.
pub struct RqliteStore {
    client: Client,
    /// Grupo de escritura diferible (auditoria): se vacia en lotes.
    audit_tx: Option<tokio::sync::mpsc::Sender<AuditEvent>>,
}

impl RqliteStore {
    /// Construye el cliente desde la URL base y las credenciales Basic.
    pub fn new(base_url: &str, user: &str, password: &str) -> Result<Self, StoreError> {
        let client = Client::parse(base_url, user, password)?;
        // Group commit de auditoria: un hilo que junta eventos hasta 64 o
        // 5 ms y los persiste en UNA transaccion. Sin runtime (tests
        // sincronicos) no hay flusher y record_audit escribe directo.
        let audit_tx = match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let (tx, mut rx) = tokio::sync::mpsc::channel::<AuditEvent>(4096);
                let flush_client = client.clone();
                handle.spawn(async move {
                    while let Some(first) = rx.recv().await {
                        let mut batch = vec![first];
                        let deadline =
                            tokio::time::sleep(std::time::Duration::from_millis(5));
                        tokio::pin!(deadline);
                        loop {
                            if batch.len() >= 64 {
                                break;
                            }
                            tokio::select! {
                                maybe = rx.recv() => match maybe {
                                    Some(event) => batch.push(event),
                                    None => break,
                                },
                                _ = &mut deadline => break,
                            }
                        }
                        let statements: Vec<(String, Vec<Value>)> =
                            batch.iter().map(audit_insert_stmt).collect();
                        if let Err(error) = flush_client.execute_tx(&statements).await {
                            tracing::error!(error = %error_msg(&error), "group commit de auditoria fallo; reintento unico");
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            if let Err(error) = flush_client.execute_tx(&statements).await {
                                tracing::error!(error = %error_msg(&error), "group commit de auditoria fallo dos veces; lote descartado");
                            }
                        }
                    }
                });
                Some(tx)
            }
            Err(_) => None,
        };
        Ok(Self { client, audit_tx })
    }

    /// Construye desde el entorno: RQLITE_URL, RQLITE_USER y
    /// RQLITE_PASSWORD (o RQLITE_PASSWORD_FILE si hay archivo de secreto).
    /// Devuelve None si falta alguna pieza.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("RQLITE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        let user = std::env::var("RQLITE_USER")
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        let password = std::env::var("RQLITE_PASSWORD")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| {
                std::env::var("RQLITE_PASSWORD_FILE")
                    .ok()
                    .and_then(|path| std::fs::read_to_string(path).ok())
                    .map(|text| text.trim().to_owned())
                    .filter(|v| !v.is_empty())
            })?;
        Self::new(&url, &user, &password).ok()
    }

    /// Cliente de catalogo sobre la misma DB (comparte el pool de conexiones).
    pub fn catalog_client(&self) -> RqliteCatalog {
        RqliteCatalog::new(self.client.clone())
    }

    /// Consulta cruda (mantenimiento y tests de integración).
    pub async fn query_raw(
        &self,
        sql: &str,
        params: &[Value],
    ) -> Result<Vec<Vec<Value>>, StoreError> {
        self.client.query(sql, params).await
    }

    /// Ejecución cruda de una sentencia (mantenimiento y tests).
    pub async fn execute_raw(&self, sql: &str, params: &[Value]) -> Result<ExecEntry, StoreError> {
        self.client.execute(sql, params).await
    }

    async fn query_opt(&self, sql: &str, params: &[Value]) -> Option<Vec<Vec<Value>>> {
        match self.client.query(sql, params).await {
            Ok(rows) => Some(rows),
            Err(error) => {
                tracing::error!(error = %error_msg(&error), "consulta rqlite falló");
                None
            }
        }
    }

    async fn query_opt_none(&self, sql: &str, params: &[Value]) -> Option<Vec<Vec<Value>>> {
        match self.client.query_none(sql, params).await {
            Ok(rows) => Some(rows),
            Err(error) => {
                tracing::error!(error = %error_msg(&error), "consulta rqlite (level=none) falló");
                None
            }
        }
    }

    async fn update(&self, sql: &str, params: &[Value]) -> Result<(), StoreError> {
        let entry = self.client.execute(sql, params).await?;
        if entry.rows_affected == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    async fn first_user(&self, sql: &str, params: &[Value], level_none: bool) -> Option<User> {
        let rows = if level_none {
            self.query_opt_none(sql, params).await?
        } else {
            self.query_opt(sql, params).await?
        };
        let row = rows.into_iter().next()?;
        Some(user_from_row(&row))
    }

    async fn cart_item_by_sku(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
    ) -> Option<CartItem> {
        let rows = self
            .query_opt(
                &format!("SELECT {CART_ITEM_COLS} FROM user_cart_item WHERE cart_id = ? AND product_id = ? AND IFNULL(variant_id, 0) = IFNULL(?, 0)"),
                &[json!(cart_id), json!(product_id), json!(variant_id)],
            )
            .await?;
        rows.into_iter().next().map(|row| cart_item_from_row(&row))
    }

    async fn first_order(&self, sql: &str, params: &[Value]) -> Option<Order> {
        self.first_order_level(sql, params, false).await
    }

    async fn first_order_level(
        &self,
        sql: &str,
        params: &[Value],
        level_none: bool,
    ) -> Option<Order> {
        let rows = if level_none {
            self.query_opt_none(sql, params).await?
        } else {
            self.query_opt(sql, params).await?
        };
        let row = rows.into_iter().next()?;
        Some(self.load_order(&row).await)
    }

    async fn load_order(&self, row: &[Value]) -> Order {
        let mut order = order_from_row(row, Vec::new());
        if let Some(items) = self
            .query_opt(
                &format!(
                    "SELECT {ORDER_ITEM_COLS} FROM shop_order_item WHERE order_id = ? ORDER BY id"
                ),
                &[json!(order.id)],
            )
            .await
        {
            order.items = items.iter().map(|item| order_item_from_row(item)).collect();
        }
        order
    }

    async fn fetch_cart(&self, user_id: u64) -> Option<Cart> {
        let rows = self
            .client
            .query(
                "SELECT id,user_id,created_at,updated_at FROM user_cart WHERE user_id = ?",
                &[json!(user_id)],
            )
            .await
            .unwrap_or_default();
        rows.into_iter().next().map(|row| Cart {
            id: as_u64(&row[0]),
            user_id: as_u64(&row[1]),
            created_at: epoch_value(&row[2]),
            updated_at: epoch_value(&row[3]),
        })
    }
}

/// Catalogo sobre product/variant de la misma rqlite, con cache en memoria
/// (TTL 30 s). La fuente no publica stock: se trata como sin limite hasta
/// que el backend de catalogo lo exponga (decrement/restore heredan el
/// default del trait: sin efecto).
pub struct RqliteCatalog {
    client: Client,
    cache: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<u64, (Product, std::time::Instant)>>,
    >,
}

impl RqliteCatalog {
    pub(crate) fn new(client: Client) -> Self {
        Self {
            client,
            cache: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        }
    }
}

#[async_trait]
impl crate::state::CatalogClient for RqliteCatalog {
    async fn product(&self, product_id: u64) -> Option<Product> {
        if let Some((product, at)) = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&product_id)
            .cloned()
            && at.elapsed() < std::time::Duration::from_secs(30)
        {
            return Some(product);
        }
        let rows = self
            .client
            .query_none(
                "SELECT p.sku,p.name,p.status,v.price_clp FROM product p LEFT JOIN variant v ON v.product_id = p.id WHERE p.id = ? ORDER BY (v.parent_id IS NOT NULL), v.id LIMIT 1",
                &[json!(product_id)],
            )
            .await
            .ok()?;
        let row = rows.into_iter().next()?;
        if as_string(&row[2]) != "active" {
            return None;
        }
        let price_clp = match &row[3] {
            Value::Null => return None,
            value => as_i64(value),
        };
        let product = Product {
            id: product_id,
            sku: as_string(&row[0]),
            name: as_string(&row[1]),
            unit_price_clp: price_clp,
            stock: u32::MAX,
        };
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(product_id, (product.clone(), std::time::Instant::now()));
        Some(product)
    }
}

fn audit_insert_stmt(event: &AuditEvent) -> (String, Vec<Value>) {
    (
        "INSERT INTO audit_log(actor_user_id,action,target_type,target_id,ip,user_agent,metadata,created_at) VALUES(?,?,?,?,?,?,?,?)".to_owned(),
        vec![
            json!(event.actor_user_id),
            json!(&event.action),
            json!(&event.target_type),
            json!(event.target_id),
            json!(&event.ip),
            json!(&event.user_agent),
            json!(event.metadata.to_string()),
            json!(iso(event.created_at)),
        ],
    )
}

fn error_msg(error: &StoreError) -> String {
    match error {
        StoreError::Internal(message) => message.clone(),
        other => format!("{other:?}"),
    }
}

fn user_from_row(row: &[Value]) -> User {
    let roles = opt_string(&row[10])
        .map(|csv| {
            csv.split(',')
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    User {
        id: as_u64(&row[0]),
        public_id: as_string(&row[1]),
        email: as_string(&row[2]),
        password_hash: as_string(&row[3]),
        display_name: as_string(&row[4]),
        kind: parse_user_kind(&as_string(&row[5])),
        status: parse_user_status(&as_string(&row[6])),
        created_at: epoch_value(&row[7]),
        updated_at: epoch_value(&row[8]),
        last_login_at: opt_string(&row[9]).map(|text| epoch(&text)),
        roles,
    }
}

fn session_from_row(row: &[Value]) -> Session {
    Session {
        id: as_u64(&row[0]),
        user_id: as_u64(&row[1]),
        token_hash: as_string(&row[2]),
        csrf_hash: as_string(&row[3]),
        kind: parse_session_kind(&as_string(&row[4])),
        created_at: epoch_value(&row[5]),
        last_seen_at: epoch_value(&row[6]),
        idle_expires_at: epoch_value(&row[7]),
        expires_at: epoch_value(&row[8]),
        revoked_at: opt_string(&row[9]).map(|text| epoch(&text)),
        mfa_at: opt_string(&row[10]).map(|text| epoch(&text)),
        step_up_at: opt_string(&row[11]).map(|text| epoch(&text)),
        ip: opt_string(&row[12]),
        user_agent: opt_string(&row[13]),
    }
}

fn cart_item_from_row(row: &[Value]) -> CartItem {
    CartItem {
        id: as_u64(&row[0]),
        cart_id: as_u64(&row[1]),
        product_id: as_u64(&row[2]),
        variant_id: match &row[3] {
            Value::Null => None,
            value => Some(as_u64(value)),
        },
        qty: as_u64(&row[4]) as u32,
        position: as_u64(&row[5]) as u32,
        added_at: epoch_value(&row[6]),
        updated_at: epoch_value(&row[7]),
    }
}

fn order_from_row(row: &[Value], items: Vec<OrderItem>) -> Order {
    Order {
        id: as_u64(&row[0]),
        public_id: as_string(&row[1]),
        user_id: match &row[2] {
            Value::Null => None,
            value => Some(as_u64(value)),
        },
        contact_email: as_string(&row[3]),
        status: parse_order_status(&as_string(&row[4])),
        subtotal_clp: as_i64(&row[6]),
        shipping_clp: as_i64(&row[7]),
        total_clp: as_i64(&row[8]),
        tracking_token_hash: as_string(&row[9]),
        shipping_address_json: as_string(&row[10]),
        metadata: as_string(&row[11]),
        created_at: epoch_value(&row[12]),
        updated_at: epoch_value(&row[13]),
        items,
    }
}

fn order_item_from_row(row: &[Value]) -> OrderItem {
    OrderItem {
        id: as_u64(&row[0]),
        order_id: as_u64(&row[1]),
        product_id: as_u64(&row[2]),
        variant_id: match &row[3] {
            Value::Null => None,
            value => Some(as_u64(value)),
        },
        sku: as_string(&row[4]),
        name: as_string(&row[5]),
        unit_price_clp: as_i64(&row[6]),
        qty: as_u64(&row[7]) as u32,
        line_total_clp: as_i64(&row[8]),
        attrs_json: as_string(&row[9]),
    }
}

#[async_trait]
impl UserStore for RqliteStore {
    async fn find_user_by_email(&self, email: &str) -> Option<User> {
        let email = email.to_ascii_lowercase();
        self.first_user(
            &format!("SELECT {USER_COLS} FROM app_user WHERE email = ?"),
            &[json!(email)],
            true,
        )
        .await
    }

    async fn find_user(&self, id: u64) -> Option<User> {
        self.first_user(
            &format!("SELECT {USER_COLS} FROM app_user WHERE id = ?"),
            &[json!(id)],
            false,
        )
        .await
    }

    async fn find_user_with_role(&self, role: &str) -> Option<User> {
        self.first_user(
            &format!(
                "SELECT {USER_COLS_U} FROM app_user u JOIN user_role ur ON ur.user_id = u.id JOIN role r ON r.id = ur.role_id WHERE r.name = ? ORDER BY u.id LIMIT 1"
            ),
            &[json!(role)],
            true,
        )
        .await
    }

    async fn create_user(&self, user: NewUser) -> Result<User, StoreError> {
        let created = iso(user.created_at);
        let verified: Value = if user.status == UserStatus::Active {
            json!(created)
        } else {
            Value::Null
        };
        let mut statements: Vec<(String, Vec<Value>)> = vec![(
            "INSERT INTO app_user(public_id,email,email_verified_at,password_hash,display_name,kind,status,created_at,updated_at,last_login_at) VALUES(?,?,?,?,?,?,?,?,?,NULL)".to_owned(),
            vec![
                json!(user.public_id),
                json!(user.email.to_ascii_lowercase()),
                verified,
                json!(user.password_hash),
                json!(user.display_name),
                json!(user.kind.as_str()),
                json!(user.status.as_str()),
                json!(created),
                json!(created),
            ],
        )];
        for role in &user.roles {
            statements.push((
                "INSERT OR IGNORE INTO user_role(user_id,role_id) SELECT (SELECT last_insert_rowid()), id FROM role WHERE name = ?".to_owned(),
                vec![json!(role)],
            ));
        }
        let entries = self
            .client
            .execute_tx(&statements)
            .await
            .map_err(|error| map_unique(error, "public_id_conflict", true))?;
        let id = entries.first().map_or(0, |entry| entry.last_insert_id);
        self.find_user(id)
            .await
            .ok_or_else(|| StoreError::Internal("usuario creado no encontrado".to_owned()))
    }

    async fn update_user_password(
        &self,
        user_id: u64,
        password_hash: &str,
        now: u64,
    ) -> Result<(), StoreError> {
        self.update(
            "UPDATE app_user SET password_hash = ?, updated_at = ? WHERE id = ?",
            &[json!(password_hash), json!(iso(now)), json!(user_id)],
        )
        .await
    }

    async fn mark_login(&self, user_id: u64, now: u64) -> Result<(), StoreError> {
        let stamp = iso(now);
        self.update(
            "UPDATE app_user SET last_login_at = ?, updated_at = ? WHERE id = ?",
            &[json!(stamp), json!(stamp), json!(user_id)],
        )
        .await
    }

    async fn set_user_status(
        &self,
        user_id: u64,
        status: UserStatus,
        now: u64,
    ) -> Result<(), StoreError> {
        let stamp = iso(now);
        self.update(
            "UPDATE app_user SET status = ?, updated_at = ?, email_verified_at = CASE WHEN ? = 'active' THEN COALESCE(email_verified_at, ?) ELSE email_verified_at END WHERE id = ?",
            &[
                json!(status.as_str()),
                json!(stamp),
                json!(status.as_str()),
                json!(stamp),
                json!(user_id),
            ],
        )
        .await
    }

    async fn set_user_roles(
        &self,
        user_id: u64,
        roles: Vec<String>,
        _now: u64,
    ) -> Result<(), StoreError> {
        if self.find_user(user_id).await.is_none() {
            return Err(StoreError::NotFound);
        }
        let mut statements: Vec<(String, Vec<Value>)> = vec![(
            "DELETE FROM user_role WHERE user_id = ?".to_owned(),
            vec![json!(user_id)],
        )];
        for role in &roles {
            statements.push((
                "INSERT OR IGNORE INTO user_role(user_id,role_id) SELECT ?, id FROM role WHERE name = ?".to_owned(),
                vec![json!(user_id), json!(role)],
            ));
        }
        self.client.execute_tx(&statements).await?;
        Ok(())
    }

    async fn create_user_with_verify_token(
        &self,
        user: NewUser,
        token: Option<PendingEmailToken>,
        audit: Option<AuditEvent>,
    ) -> Result<User, StoreError> {
        let public_id = user.public_id.clone();
        let created_iso = iso(user.created_at);
        let verified: Value = if user.status == UserStatus::Active {
            json!(created_iso)
        } else {
            Value::Null
        };
        let mut statements: Vec<(String, Vec<Value>)> = vec![(
            "INSERT INTO app_user(public_id,email,email_verified_at,password_hash,display_name,kind,status,created_at,updated_at,last_login_at) VALUES(?,?,?,?,?,?,?,?,?,NULL)".to_owned(),
            vec![
                json!(user.public_id),
                json!(user.email.to_ascii_lowercase()),
                verified,
                json!(user.password_hash),
                json!(user.display_name),
                json!(user.kind.as_str()),
                json!(user.status.as_str()),
                json!(created_iso),
                json!(created_iso),
            ],
        )];
        for role in &user.roles {
            statements.push((
                "INSERT OR IGNORE INTO user_role(user_id,role_id) SELECT (SELECT last_insert_rowid()), id FROM role WHERE name = ?".to_owned(),
                vec![json!(role)],
            ));
        }
        if let Some(token) = &token {
            statements.push((
                "INSERT INTO email_token(user_id,kind,token_hash,expires_at,used_at,created_at) SELECT id,?,?,?,NULL,? FROM app_user WHERE public_id = ?".to_owned(),
                vec![
                    json!(&token.kind),
                    json!(&token.token_hash),
                    json!(iso(token.expires_at)),
                    json!(iso(token.created_at)),
                    json!(&public_id),
                ],
            ));
        }
        if let Some(event) = &audit {
            statements.push((
                "INSERT INTO audit_log(actor_user_id,action,target_type,target_id,ip,user_agent,metadata,created_at) VALUES((SELECT id FROM app_user WHERE public_id = ?),?,?,?,?,?,?,?)".to_owned(),
                vec![
                    json!(&public_id),
                    json!(&event.action),
                    json!(&event.target_type),
                    json!(event.target_id),
                    json!(&event.ip),
                    json!(&event.user_agent),
                    json!(event.metadata.to_string()),
                    json!(iso(event.created_at)),
                ],
            ));
        }
        let entries = self
            .client
            .execute_tx(&statements)
            .await
            .map_err(|error| map_unique(error, "public_id_conflict", true))?;
        let id = entries.first().map_or(0, |entry| entry.last_insert_id);
        self.find_user(id)
            .await
            .ok_or_else(|| StoreError::Internal("usuario creado no encontrado".to_owned()))
    }

    async fn finalize_login(
        &self,
        reservation: Option<LoginAttemptReservation>,
        success_attempt: Option<LoginAttempt>,
        mark_login_user: Option<u64>,
        now: u64,
        audit: Option<AuditEvent>,
    ) -> Result<(), StoreError> {
        let mut statements: Vec<(String, Vec<Value>)> = Vec::new();
        if let Some(reservation) = &reservation
            && reservation.id != 0
        {
            statements.push((
                "DELETE FROM login_attempt WHERE id = ?".to_owned(),
                vec![json!(reservation.id)],
            ));
        }
        if let Some(attempt) = &success_attempt {
            statements.push((
                "INSERT INTO login_attempt(email_hash,ip,success,user_agent,created_at) VALUES(?,?,?,NULL,?)".to_owned(),
                vec![
                    json!(&attempt.key),
                    json!(&attempt.ip),
                    json!(if attempt.success { 1 } else { 0 }),
                    json!(iso(attempt.created_at)),
                ],
            ));
        }
        if let Some(user_id) = mark_login_user {
            let stamp = iso(now);
            statements.push((
                "UPDATE app_user SET last_login_at = ?, updated_at = ? WHERE id = ?".to_owned(),
                vec![json!(stamp), json!(stamp), json!(user_id)],
            ));
        }
        if let Some(event) = &audit {
            statements.push((
                "INSERT INTO audit_log(actor_user_id,action,target_type,target_id,ip,user_agent,metadata,created_at) VALUES(?,?,?,?,?,?,?,?)".to_owned(),
                vec![
                    json!(event.actor_user_id),
                    json!(&event.action),
                    json!(&event.target_type),
                    json!(event.target_id),
                    json!(&event.ip),
                    json!(&event.user_agent),
                    json!(event.metadata.to_string()),
                    json!(iso(event.created_at)),
                ],
            ));
        }
        if statements.is_empty() {
            return Ok(());
        }
        self.client.execute_tx(&statements).await?;
        Ok(())
    }

    async fn touch_session_csrf(
        &self,
        id: u64,
        now: u64,
        idle_expires_at: u64,
        csrf_hash: &str,
    ) -> Result<(), StoreError> {
        self.update(
            "UPDATE user_session SET last_seen_at = ?, idle_expires_at = ?, csrf_hash = ? WHERE id = ?",
            &[
                json!(iso(now)),
                json!(iso(idle_expires_at)),
                json!(csrf_hash),
                json!(id),
            ],
        )
        .await
    }

    async fn reserve_login_attempt(
        &self,
        key: &str,
        ip: &str,
        now: u64,
        limit: usize,
        since: u64,
    ) -> Option<LoginAttemptReservation> {
        let stamp = iso(since);
        match self
            .client
            .execute(
                "INSERT INTO login_attempt(email_hash,ip,success,user_agent,created_at) SELECT ?,?,0,NULL,? WHERE (SELECT COUNT(*) FROM login_attempt WHERE email_hash = ? AND ip = ? AND success = 0 AND created_at >= ? AND created_at > COALESCE((SELECT MAX(created_at) FROM login_attempt WHERE email_hash = ? AND ip = ? AND success = 1 AND created_at >= ?), '')) < ?",
                &[
                    json!(key),
                    json!(ip),
                    json!(iso(now)),
                    json!(key),
                    json!(ip),
                    json!(stamp.clone()),
                    json!(key),
                    json!(ip),
                    json!(stamp),
                    json!(limit as u64),
                ],
            )
            .await
        {
            Ok(entry) if entry.rows_affected > 0 => Some(LoginAttemptReservation {
                id: entry.last_insert_id,
                key: key.to_owned(),
                ip: ip.to_owned(),
                created_at: now,
            }),
            Ok(_) => None,
            Err(error) => {
                tracing::error!(error = %error_msg(&error), "reserva de login fallo; se cierra");
                None
            }
        }
    }

    async fn release_login_reservation(&self, reservation: &LoginAttemptReservation) {
        if reservation.id == 0 {
            return;
        }
        let _ = self
            .client
            .execute(
                "DELETE FROM login_attempt WHERE id = ?",
                &[json!(reservation.id)],
            )
            .await;
    }

    async fn create_mfa_challenge(
        &self,
        challenge_id: &str,
        user_id: u64,
        expires_at: u64,
        now: u64,
    ) -> Result<(), StoreError> {
        self.client
            .execute(
                "INSERT INTO mfa_challenge(challenge_id,user_id,attempts,expires_at,created_at) VALUES(?,?,0,?,?)",
                &[
                    json!(challenge_id),
                    json!(user_id),
                    json!(iso(expires_at)),
                    json!(iso(now)),
                ],
            )
            .await?;
        Ok(())
    }

    async fn get_mfa_challenge(&self, challenge_id: &str, now: u64) -> Option<MfaChallengeRecord> {
        let rows = self
            .query_opt(
                "SELECT challenge_id,user_id,attempts,expires_at FROM mfa_challenge WHERE challenge_id = ?",
                &[json!(challenge_id)],
            )
            .await?;
        let row = rows.into_iter().next()?;
        let record = MfaChallengeRecord {
            challenge_id: as_string(&row[0]),
            user_id: as_u64(&row[1]),
            attempts: as_u64(&row[2]) as u32,
            expires_at: epoch_value(&row[3]),
        };
        if record.expires_at > now && record.attempts < 5 {
            return Some(record);
        }
        let _ = self
            .client
            .execute(
                "DELETE FROM mfa_challenge WHERE challenge_id = ?",
                &[json!(challenge_id)],
            )
            .await;
        None
    }

    async fn remove_mfa_challenge(&self, challenge_id: &str) {
        let _ = self
            .client
            .execute(
                "DELETE FROM mfa_challenge WHERE challenge_id = ?",
                &[json!(challenge_id)],
            )
            .await;
    }

    async fn record_failed_mfa_attempt(&self, challenge_id: &str) -> bool {
        if self
            .client
            .execute(
                "UPDATE mfa_challenge SET attempts = attempts + 1 WHERE challenge_id = ?",
                &[json!(challenge_id)],
            )
            .await
            .is_err()
        {
            return false;
        }
        // now=0: get solo descarta por intentos agotados (y los borra).
        self.get_mfa_challenge(challenge_id, 0).await.is_some()
    }

    async fn create_session(&self, session: NewSession) -> Result<Session, StoreError> {
        let entry = self
            .client
            .execute(
                "INSERT INTO user_session(user_id,token_hash,kind,csrf_hash,created_at,last_seen_at,idle_expires_at,expires_at,revoked_at,mfa_at,step_up_at,ip,user_agent) VALUES(?,?,?,?,?,?,?,?,NULL,NULL,NULL,?,?)",
                &[
                    json!(session.user_id),
                    json!(session.token_hash),
                    json!(session.kind.as_str()),
                    json!(session.csrf_hash),
                    json!(iso(session.created_at)),
                    json!(iso(session.last_seen_at)),
                    json!(iso(session.idle_expires_at)),
                    json!(iso(session.expires_at)),
                    json!(session.ip),
                    json!(session.user_agent),
                ],
            )
            .await
            .map_err(|error| map_unique(error, "session_conflict", false))?;
        self.find_session(entry.last_insert_id)
            .await
            .ok_or_else(|| StoreError::Internal("sesión creada no encontrada".to_owned()))
    }

    async fn find_session_by_hash(&self, token_hash: &str) -> Option<Session> {
        let rows = self
            .query_opt(
                &format!("SELECT {SESSION_COLS} FROM user_session WHERE token_hash = ?"),
                &[json!(token_hash)],
            )
            .await?;
        rows.into_iter().next().map(|row| session_from_row(&row))
    }

    async fn find_session(&self, id: u64) -> Option<Session> {
        let rows = self
            .query_opt(
                &format!("SELECT {SESSION_COLS} FROM user_session WHERE id = ?"),
                &[json!(id)],
            )
            .await?;
        rows.into_iter().next().map(|row| session_from_row(&row))
    }

    async fn touch_session(
        &self,
        id: u64,
        now: u64,
        idle_expires_at: u64,
    ) -> Result<(), StoreError> {
        self.update(
            "UPDATE user_session SET last_seen_at = ?, idle_expires_at = ? WHERE id = ?",
            &[json!(iso(now)), json!(iso(idle_expires_at)), json!(id)],
        )
        .await
    }

    async fn update_session_csrf(&self, id: u64, csrf_hash: &str) -> Result<(), StoreError> {
        self.update(
            "UPDATE user_session SET csrf_hash = ? WHERE id = ?",
            &[json!(csrf_hash), json!(id)],
        )
        .await
    }

    async fn set_session_mfa(&self, id: u64, now: u64) -> Result<(), StoreError> {
        self.update(
            "UPDATE user_session SET mfa_at = ? WHERE id = ?",
            &[json!(iso(now)), json!(id)],
        )
        .await
    }

    async fn set_session_step_up(&self, id: u64, now: u64) -> Result<(), StoreError> {
        self.update(
            "UPDATE user_session SET step_up_at = ? WHERE id = ?",
            &[json!(iso(now)), json!(id)],
        )
        .await
    }

    async fn revoke_session(&self, id: u64, now: u64) -> Result<(), StoreError> {
        self.update(
            "UPDATE user_session SET revoked_at = ? WHERE id = ?",
            &[json!(iso(now)), json!(id)],
        )
        .await
    }

    async fn revoke_all_sessions(&self, user_id: u64, now: u64) -> Result<(), StoreError> {
        let rows = self
            .client
            .query(
                "SELECT COUNT(*) FROM user_session WHERE user_id = ?",
                &[json!(user_id)],
            )
            .await?;
        let count = rows.first().and_then(|row| row.first()).map_or(0, as_u64);
        if count == 0 {
            return Err(StoreError::NotFound);
        }
        self.client
            .execute(
                "UPDATE user_session SET revoked_at = ? WHERE user_id = ? AND revoked_at IS NULL",
                &[json!(iso(now)), json!(user_id)],
            )
            .await?;
        Ok(())
    }

    async fn list_sessions(&self, user_id: u64) -> Vec<Session> {
        let rows = self
            .query_opt_none(
                &format!("SELECT {SESSION_COLS} FROM user_session WHERE user_id = ? AND revoked_at IS NULL ORDER BY id"),
                &[json!(user_id)],
            )
            .await
            .unwrap_or_default();
        rows.iter().map(|row| session_from_row(row)).collect()
    }

    async fn create_email_token(&self, token: NewEmailToken) -> Result<(), StoreError> {
        self.client
            .execute(
                "INSERT INTO email_token(user_id,kind,token_hash,expires_at,used_at,created_at) VALUES(?,?,?,?,NULL,?)",
                &[
                    json!(token.user_id),
                    json!(token.kind),
                    json!(token.token_hash),
                    json!(iso(token.expires_at)),
                    json!(iso(token.created_at)),
                ],
            )
            .await?;
        Ok(())
    }

    async fn consume_email_token(
        &self,
        kind: &str,
        token_hash: &str,
        now: u64,
    ) -> Result<u64, StoreError> {
        // Consumo atómico de un solo uso: una sola sentencia UPDATE con la
        // condición de vigencia; el perdedor de la carrera afecta 0 filas.
        let stamp = iso(now);
        let entry = self
            .client
            .execute(
                "UPDATE email_token SET used_at = ? WHERE kind = ? AND token_hash = ? AND used_at IS NULL AND expires_at > ?",
                &[
                    json!(stamp),
                    json!(kind),
                    json!(token_hash),
                    json!(stamp),
                ],
            )
            .await?;
        if entry.rows_affected == 0 {
            return Err(StoreError::InvalidToken);
        }
        let rows = self
            .client
            .query(
                "SELECT user_id FROM email_token WHERE token_hash = ?",
                &[json!(token_hash)],
            )
            .await?;
        rows.first()
            .and_then(|row| row.first())
            .map(as_u64)
            .filter(|id| *id > 0)
            .ok_or(StoreError::InvalidToken)
    }

    async fn cart_for_user(&self, user_id: u64, now: u64) -> Result<Cart, StoreError> {
        if let Some(cart) = self.fetch_cart(user_id).await {
            return Ok(cart);
        }
        let stamp = iso(now);
        match self
            .client
            .execute(
                "INSERT INTO user_cart(user_id,created_at,updated_at) VALUES(?,?,?)",
                &[json!(user_id), json!(stamp), json!(stamp)],
            )
            .await
        {
            Ok(entry) => Ok(Cart {
                id: entry.last_insert_id,
                user_id,
                created_at: now,
                updated_at: now,
            }),
            Err(_) => self
                .fetch_cart(user_id)
                .await
                .ok_or_else(|| StoreError::Internal("carrito no encontrado".to_owned())),
        }
    }

    async fn cart_items(&self, cart_id: u64) -> Vec<CartItem> {
        let rows = self
            .query_opt_none(
                &format!("SELECT {CART_ITEM_COLS} FROM user_cart_item WHERE cart_id = ? ORDER BY position, id"),
                &[json!(cart_id)],
            )
            .await
            .unwrap_or_default();
        rows.iter().map(|row| cart_item_from_row(row)).collect()
    }

    async fn find_cart_item(&self, item_id: u64) -> Option<CartItem> {
        let rows = self
            .query_opt(
                &format!("SELECT {CART_ITEM_COLS} FROM user_cart_item WHERE id = ?"),
                &[json!(item_id)],
            )
            .await?;
        rows.into_iter().next().map(|row| cart_item_from_row(&row))
    }

    async fn find_cart_item_by_sku(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
    ) -> Option<CartItem> {
        self.cart_item_by_sku(cart_id, product_id, variant_id).await
    }

    async fn set_cart_item_qty(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
        qty: u32,
        now: u64,
    ) -> Result<CartItem, StoreError> {
        if qty == 0 {
            return Err(StoreError::Conflict("invalid_quantity"));
        }
        let stamp = iso(now);
        self.client
            .execute(
                "INSERT INTO user_cart_item(cart_id,product_id,variant_id,qty,position,added_at,updated_at) VALUES(?,?,?,?,(SELECT COUNT(*) FROM user_cart_item WHERE cart_id = ?),?,?) ON CONFLICT(cart_id, product_id, IFNULL(variant_id, 0)) DO UPDATE SET qty = excluded.qty, updated_at = excluded.updated_at",
                &[
                    json!(cart_id),
                    json!(product_id),
                    json!(variant_id),
                    json!(qty),
                    json!(cart_id),
                    json!(stamp),
                    json!(stamp.clone()),
                ],
            )
            .await?;
        self.cart_item_by_sku(cart_id, product_id, variant_id)
            .await
            .ok_or_else(|| StoreError::Internal("ítem no encontrado tras escribir".to_owned()))
    }

    async fn increment_cart_item(
        &self,
        cart_id: u64,
        product_id: u64,
        variant_id: Option<u64>,
        delta: u32,
        limit: CartLimit,
        now: u64,
    ) -> Result<CartItem, StoreError> {
        if delta == 0 {
            return Err(StoreError::Conflict("invalid_quantity"));
        }
        let stamp = iso(now);
        match limit {
            CartLimit::Max(max) => {
                // Upsert atómico: el INSERT...SELECT solo ocurre si delta cabe
                // en el máximo y el DO UPDATE solo si la suma cabe.
                let entry = self
                    .client
                    .execute(
                        "INSERT INTO user_cart_item(cart_id,product_id,variant_id,qty,position,added_at,updated_at) SELECT ?,?,?,?,(SELECT COUNT(*) FROM user_cart_item WHERE cart_id = ?),?,? WHERE ? <= ? ON CONFLICT(cart_id, product_id, IFNULL(variant_id, 0)) DO UPDATE SET qty = qty + excluded.qty, updated_at = excluded.updated_at WHERE qty + excluded.qty <= ?",
                        &[
                            json!(cart_id),
                            json!(product_id),
                            json!(variant_id),
                            json!(delta),
                            json!(cart_id),
                            json!(stamp),
                            json!(stamp),
                            json!(delta),
                            json!(max),
                            json!(max),
                        ],
                    )
                    .await?;
                if entry.rows_affected == 0 {
                    return Err(StoreError::Conflict("insufficient_stock"));
                }
            }
            CartLimit::Cap(cap) => {
                if cap == 0 {
                    if let Some(item) = self.cart_item_by_sku(cart_id, product_id, variant_id).await
                    {
                        self.delete_cart_item(item.id).await?;
                    }
                    return Err(StoreError::Conflict("invalid_quantity"));
                }
                self.client
                    .execute(
                        "INSERT INTO user_cart_item(cart_id,product_id,variant_id,qty,position,added_at,updated_at) SELECT ?,?,?,MIN(?,?),(SELECT COUNT(*) FROM user_cart_item WHERE cart_id = ?),?,? ON CONFLICT(cart_id, product_id, IFNULL(variant_id, 0)) DO UPDATE SET qty = MIN(qty + excluded.qty, ?), updated_at = excluded.updated_at",
                        &[
                            json!(cart_id),
                            json!(product_id),
                            json!(variant_id),
                            json!(delta),
                            json!(cap),
                            json!(cart_id),
                            json!(stamp),
                            json!(stamp),
                            json!(cap),
                        ],
                    )
                    .await?;
            }
        }
        self.cart_item_by_sku(cart_id, product_id, variant_id)
            .await
            .ok_or_else(|| StoreError::Internal("ítem no encontrado tras incrementar".to_owned()))
    }

    async fn delete_cart_item(&self, item_id: u64) -> Result<(), StoreError> {
        self.update("DELETE FROM user_cart_item WHERE id = ?", &[json!(item_id)])
            .await
    }

    async fn create_order(&self, order: NewOrder) -> Result<Order, StoreError> {
        let stamp = iso(order.created_at);
        let mut statements: Vec<(String, Vec<Value>)> = vec![
            (
                "INSERT INTO shop_order(public_id,user_id,contact_email,status,currency,subtotal_clp,shipping_clp,total_clp,tracking_token_hash,shipping_address_json,metadata,created_at,updated_at,paid_at,fulfilled_at,cancelled_at) VALUES(?,?,?,'pending','CLP',?,?,?,?,?,?,?,?,NULL,NULL,NULL)".to_owned(),
                vec![
                    json!(order.public_id),
                    json!(order.user_id),
                    json!(order.contact_email),
                    json!(order.subtotal_clp),
                    json!(order.shipping_clp),
                    json!(order.total_clp),
                    json!(order.tracking_token_hash),
                    json!(order.shipping_address_json),
                    json!(order.metadata),
                    json!(stamp),
                    json!(stamp.clone()),
                ],
            ),
            (
                "INSERT INTO shop_order_status_history(order_id,status,note,actor_user_id,created_at) SELECT id,'pending','',NULL,? FROM shop_order WHERE public_id = ?".to_owned(),
                vec![json!(stamp), json!(order.public_id)],
            ),
        ];
        for item in &order.items {
            let line_total = item
                .unit_price_clp
                .checked_mul(i64::from(item.qty))
                .ok_or_else(|| StoreError::Internal("overflow en total de línea".to_owned()))?;
            statements.push((
                "INSERT INTO shop_order_item(order_id,product_id,variant_id,sku,name,unit_price_clp,qty,line_total_clp,attrs_json,created_at) SELECT id,?,?,?,?,?,?,?,?,? FROM shop_order WHERE public_id = ?".to_owned(),
                vec![
                    json!(item.product_id),
                    json!(item.variant_id),
                    json!(item.sku),
                    json!(item.name),
                    json!(item.unit_price_clp),
                    json!(item.qty),
                    json!(line_total),
                    json!(item.attrs_json),
                    json!(stamp),
                    json!(order.public_id),
                ],
            ));
        }
        if let Some(event) = &order.audit {
            statements.push((
                "INSERT INTO audit_log(actor_user_id,action,target_type,target_id,ip,user_agent,metadata,created_at) VALUES(?,?,?,?,?,?,?,?)".to_owned(),
                vec![
                    json!(event.actor_user_id),
                    json!(&event.action),
                    json!(&event.target_type),
                    json!(event.target_id),
                    json!(&event.ip),
                    json!(&event.user_agent),
                    json!(event.metadata.to_string()),
                    json!(iso(event.created_at)),
                ],
            ));
        }
        self.client
            .execute_tx(&statements)
            .await
            .map_err(|error| map_unique(error, "order_conflict", false))?;
        self.find_order(&order.public_id)
            .await
            .ok_or_else(|| StoreError::Internal("orden creada no encontrada".to_owned()))
    }

    async fn find_order(&self, public_id: &str) -> Option<Order> {
        self.first_order(
            &format!("SELECT {ORDER_COLS} FROM shop_order WHERE public_id = ?"),
            &[json!(public_id)],
        )
        .await
    }

    async fn find_order_by_tracking_hash(&self, hash: &str) -> Option<Order> {
        self.first_order_level(
            &format!("SELECT {ORDER_COLS} FROM shop_order WHERE tracking_token_hash = ?"),
            &[json!(hash)],
            true,
        )
        .await
    }

    async fn record_login_attempt(&self, attempt: LoginAttempt) {
        if let Err(error) = self
            .client
            .execute(
                "INSERT INTO login_attempt(email_hash,ip,success,user_agent,created_at) VALUES(?,?,?,NULL,?)",
                &[
                    json!(attempt.key),
                    json!(attempt.ip),
                    json!(if attempt.success { 1 } else { 0 }),
                    json!(iso(attempt.created_at)),
                ],
            )
            .await
        {
            tracing::error!(error = %error_msg(&error), "registro de login falló");
        }
    }

    async fn failed_login_attempts(&self, key: &str, ip: &str, since: u64) -> usize {
        let stamp = iso(since);
        let rows = self
            .client
            .query_none(
                "SELECT COUNT(*) FROM login_attempt WHERE email_hash = ? AND ip = ? AND success = 0 AND created_at >= ? AND created_at > COALESCE((SELECT MAX(created_at) FROM login_attempt WHERE email_hash = ? AND ip = ? AND success = 1 AND created_at >= ?), '')",
                &[
                    json!(key),
                    json!(ip),
                    json!(stamp),
                    json!(key),
                    json!(ip),
                    json!(stamp),
                ],
            )
            .await
            .unwrap_or_default();
        rows.first().and_then(|row| row.first()).map_or(0, as_u64) as usize
    }

    async fn try_reserve_login_attempt(
        &self,
        key: &str,
        ip: &str,
        now: u64,
        limit: usize,
        since: u64,
    ) -> bool {
        let stamp = iso(since);
        // Inserción condicional en una sola sentencia: atómica incluso con
        // peticiones en paralelo de varias instancias.
        match self
            .client
            .execute(
                "INSERT INTO login_attempt(email_hash,ip,success,user_agent,created_at) SELECT ?,?,0,NULL,? WHERE (SELECT COUNT(*) FROM login_attempt WHERE email_hash = ? AND ip = ? AND success = 0 AND created_at >= ? AND created_at > COALESCE((SELECT MAX(created_at) FROM login_attempt WHERE email_hash = ? AND ip = ? AND success = 1 AND created_at >= ?), '')) < ?",
                &[
                    json!(key),
                    json!(ip),
                    json!(iso(now)),
                    json!(key),
                    json!(ip),
                    json!(stamp.clone()),
                    json!(key),
                    json!(ip),
                    json!(stamp),
                    json!(limit as u64),
                ],
            )
            .await
        {
            Ok(entry) => entry.rows_affected > 0,
            Err(error) => {
                tracing::error!(error = %error_msg(&error), "reserva de rate limit falló; se cierra");
                false
            }
        }
    }

    async fn record_audit(&self, event: AuditEvent) {
        // Camino diferible: a la cola del group commit si esta disponible.
        if let Some(tx) = &self.audit_tx
            && tx.try_send(event.clone()).is_ok()
        {
            return;
        }
        if let Err(error) = self
            .client
            .execute(
                "INSERT INTO audit_log(actor_user_id,action,target_type,target_id,ip,user_agent,metadata,created_at) VALUES(?,?,?,?,?,?,?,?)",
                &[
                    json!(event.actor_user_id),
                    json!(event.action),
                    json!(event.target_type),
                    json!(event.target_id),
                    json!(event.ip),
                    json!(event.user_agent),
                    json!(event.metadata.to_string()),
                    json!(iso(event.created_at)),
                ],
            )
            .await
        {
            tracing::error!(error = %error_msg(&error), "registro de auditoría falló");
        }
    }

    async fn create_recovery_request(
        &self,
        request: NewRecoveryRequest,
    ) -> Result<RecoveryRequestRecord, StoreError> {
        let key_id = match request.recovery_key_id {
            Some(id) => id,
            None => {
                let rows = self
                    .client
                    .query(
                        "SELECT id FROM recovery_key WHERE user_id = ? AND used_at IS NULL AND expires_at > ? ORDER BY id DESC LIMIT 1",
                        &[json!(request.user_id), json!(iso(request.requested_at))],
                    )
                    .await?;
                rows.first()
                    .and_then(|row| row.first())
                    .map(as_u64)
                    .filter(|id| *id > 0)
                    .ok_or(StoreError::InvalidToken)?
            }
        };
        let entry = self
            .client
            .execute(
                "INSERT INTO recovery_request(user_id,recovery_key_id,status,requested_at,execute_after,approved_by,approved_at,cancelled_at,completed_at,ip,user_agent,reason,metadata) VALUES(?,?,?,?,?,NULL,NULL,NULL,NULL,NULL,'',?)",
                &[
                    json!(request.user_id),
                    json!(key_id),
                    json!(request.status),
                    json!(iso(request.requested_at)),
                    json!(iso(request.execute_after)),
                    json!(request.metadata.to_string()),
                ],
            )
            .await?;
        Ok(RecoveryRequestRecord {
            id: entry.last_insert_id,
            user_id: request.user_id,
            recovery_key_id: Some(key_id),
            status: request.status,
            requested_at: request.requested_at,
            execute_after: request.execute_after,
            approved_by: None,
            metadata: request.metadata,
        })
    }

    async fn get_idempotency(&self, key: &str) -> Option<Value> {
        let rows = self
            .query_opt_none(
                "SELECT response FROM idempotency_key WHERE key = ?",
                &[json!(key)],
            )
            .await?;
        let text = rows
            .into_iter()
            .next()
            .and_then(|row| row.into_iter().next())
            .and_then(|value| match value {
                Value::String(text) => Some(text),
                _ => None,
            })?;
        serde_json::from_str(&text).ok()
    }

    async fn save_idempotency(&self, key: &str, value: Value) {
        let stamp = iso(system_now());
        if let Err(error) = self
            .client
            .execute(
                "INSERT INTO idempotency_key(key,response,created_at,updated_at) VALUES(?,?,?,?) ON CONFLICT(key) DO UPDATE SET response = excluded.response, updated_at = excluded.updated_at",
                &[
                    json!(key),
                    json!(value.to_string()),
                    json!(stamp.clone()),
                    json!(stamp),
                ],
            )
            .await
        {
            tracing::error!(error = %error_msg(&error), "guardado de idempotencia falló");
        }
    }

    async fn claim_idempotency(&self, key: &str) -> bool {
        let stamp = iso(system_now());
        match self
            .client
            .execute(
                "INSERT INTO idempotency_key(key,response,created_at,updated_at) VALUES(?,?,?,?)",
                &[
                    json!(key),
                    json!(idempotency_pending_value().to_string()),
                    json!(stamp.clone()),
                    json!(stamp),
                ],
            )
            .await
        {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(error = %error_msg(&error), "clave de idempotencia ya reclamada");
                false
            }
        }
    }

    async fn release_idempotency(&self, key: &str) {
        let _ = self
            .client
            .execute(
                "DELETE FROM idempotency_key WHERE key = ? AND response = ?",
                &[json!(key), json!(idempotency_pending_value().to_string())],
            )
            .await;
    }

    async fn find_totp_secret(&self, user_id: u64) -> Option<TotpSecretRecord> {
        let rows = self
            .query_opt_none(
                "SELECT secret_encrypted,last_used_step FROM mfa_totp WHERE user_id = ?",
                &[json!(user_id)],
            )
            .await?;
        let row = rows.into_iter().next()?;
        // El secreto se escribe como hex; si una fila externa trae bytes
        // crudos, el texto tal cual se usa como material del TOTP.
        let raw = as_string(&row[0]);
        let secret = hex_decode(&raw).unwrap_or_else(|| raw.into_bytes());
        Some(TotpSecretRecord {
            secret,
            last_used_step: match &row[1] {
                Value::Null => None,
                value => Some(as_u64(value)),
            },
        })
    }

    async fn set_user_totp_secret(
        &self,
        user_id: u64,
        secret: &[u8],
        now: u64,
    ) -> Result<(), StoreError> {
        let stamp = iso(now);
        self.client
            .execute(
                "INSERT INTO mfa_totp(user_id,secret_encrypted,confirmed_at,last_used_step,created_at) VALUES(?,?,?,NULL,?) ON CONFLICT(user_id) DO UPDATE SET secret_encrypted = excluded.secret_encrypted, confirmed_at = COALESCE(mfa_totp.confirmed_at, excluded.confirmed_at)",
                &[
                    json!(user_id),
                    json!(hex_encode(secret)),
                    json!(stamp.clone()),
                    json!(stamp),
                ],
            )
            .await?;
        Ok(())
    }

    async fn mark_totp_step_used(&self, user_id: u64, step: u64) -> Result<bool, StoreError> {
        let entry = self
            .client
            .execute(
                "UPDATE mfa_totp SET last_used_step = ? WHERE user_id = ? AND (last_used_step IS NULL OR last_used_step < ?)",
                &[json!(step), json!(user_id), json!(step)],
            )
            .await?;
        Ok(entry.rows_affected > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::{epoch, iso};

    #[test]
    fn iso_epoch_roundtrip_conocido() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(epoch("2023-11-14T22:13:20Z"), 1_700_000_000);
        assert_eq!(epoch("2023-11-14T22:13:20.123Z"), 1_700_000_000);
        assert_eq!(epoch("2023-11-14 22:13:20"), 1_700_000_000);
        assert_eq!(epoch(&iso(1_700_000_000)), 1_700_000_000);
        assert_eq!(epoch("basura"), 0);
    }

    #[test]
    fn pool_permits_se_acota() {
        use super::parse_pool_permits;
        assert_eq!(parse_pool_permits(None), 32);
        assert_eq!(parse_pool_permits(Some("64")), 64);
        assert_eq!(parse_pool_permits(Some("1")), 4);
        assert_eq!(parse_pool_permits(Some("9999")), 256);
        assert_eq!(parse_pool_permits(Some("abc")), 32);
    }
}
