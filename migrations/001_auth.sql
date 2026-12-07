-- NullStore auth schema
-- Target: SQLite / rqlite
-- Version: 001_auth
-- Date: 2026-12-07
--
-- Local validation:
--   sqlite3 /tmp/nullstore-auth.db < migrations/001_auth.sql
--   sqlite3 /tmp/nullstore-auth.db ".tables"
--
-- rqlite:
--   Convert the statements to the JSON array format used by
--   POST /db/execute?transaction and apply with Basic Auth.
--   Do not apply to production without backup and review.

PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS schema_migration (
  version    INTEGER PRIMARY KEY,
  name       TEXT NOT NULL,
  applied_at TEXT NOT NULL
);

-- ---------------------------------------------------------------------------
-- Identidad y autorización
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS app_user (
  id                INTEGER PRIMARY KEY AUTOINCREMENT,
  public_id         TEXT    NOT NULL UNIQUE,
  email             TEXT    NOT NULL COLLATE NOCASE UNIQUE,
  email_verified_at TEXT,
  password_hash     TEXT,
  display_name      TEXT    NOT NULL DEFAULT '',
  kind              TEXT    NOT NULL DEFAULT 'customer'
                    CHECK (kind IN ('customer','staff')),
  status            TEXT    NOT NULL DEFAULT 'pending'
                    CHECK (status IN ('pending','active','disabled')),
  created_at        TEXT    NOT NULL,
  updated_at        TEXT    NOT NULL,
  last_login_at     TEXT
);
CREATE INDEX IF NOT EXISTS idx_app_user_kind_status ON app_user(kind, status);

CREATE TABLE IF NOT EXISTS role (
  id          INTEGER PRIMARY KEY,
  name        TEXT NOT NULL UNIQUE,
  description TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS permission (
  id   INTEGER PRIMARY KEY,
  code TEXT NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS role_permission (
  role_id       INTEGER NOT NULL REFERENCES role(id) ON DELETE CASCADE,
  permission_id INTEGER NOT NULL REFERENCES permission(id) ON DELETE CASCADE,
  PRIMARY KEY (role_id, permission_id)
);

CREATE TABLE IF NOT EXISTS user_role (
  user_id INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  role_id INTEGER NOT NULL REFERENCES role(id) ON DELETE CASCADE,
  PRIMARY KEY (user_id, role_id)
);
CREATE INDEX IF NOT EXISTS idx_user_role_role ON user_role(role_id);

-- ---------------------------------------------------------------------------
-- Sesiones y factores
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS user_session (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id         INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  token_hash      BLOB    NOT NULL UNIQUE,
  kind            TEXT    NOT NULL CHECK (kind IN ('customer','admin')),
  csrf_hash       BLOB,
  created_at      TEXT    NOT NULL,
  last_seen_at    TEXT    NOT NULL,
  idle_expires_at TEXT    NOT NULL,
  expires_at      TEXT    NOT NULL,
  revoked_at      TEXT,
  mfa_at          TEXT,
  step_up_at      TEXT,
  ip              TEXT,
  user_agent      TEXT
);
CREATE INDEX IF NOT EXISTS idx_user_session_user ON user_session(user_id);
CREATE INDEX IF NOT EXISTS idx_user_session_expiry ON user_session(expires_at);

CREATE TABLE IF NOT EXISTS email_token (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  kind       TEXT    NOT NULL CHECK (kind IN ('verify','reset','invite')),
  token_hash BLOB    NOT NULL UNIQUE,
  expires_at TEXT    NOT NULL,
  used_at    TEXT,
  created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_email_token_user_kind ON email_token(user_id, kind);
CREATE INDEX IF NOT EXISTS idx_email_token_expiry ON email_token(expires_at);

CREATE TABLE IF NOT EXISTS mfa_totp (
  user_id          INTEGER PRIMARY KEY REFERENCES app_user(id) ON DELETE CASCADE,
  secret_encrypted BLOB    NOT NULL,
  confirmed_at     TEXT,
  last_used_step   INTEGER,
  created_at       TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS mfa_recovery_code (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  code_hash  BLOB    NOT NULL,
  used_at    TEXT,
  created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mfa_recovery_user ON mfa_recovery_code(user_id);

CREATE TABLE IF NOT EXISTS webauthn_credential (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id         INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  credential_id   BLOB    NOT NULL UNIQUE,
  public_key      BLOB    NOT NULL,
  counter         INTEGER NOT NULL DEFAULT 0,
  transports      TEXT    NOT NULL DEFAULT '',
  aaguid          TEXT,
  backup_eligible INTEGER NOT NULL DEFAULT 0,
  backup_state    INTEGER NOT NULL DEFAULT 0,
  created_at      TEXT    NOT NULL,
  last_used_at    TEXT
);
CREATE INDEX IF NOT EXISTS idx_webauthn_user ON webauthn_credential(user_id);

-- ---------------------------------------------------------------------------
-- Recuperación del owner
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS recovery_key (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  key_hash   BLOB    NOT NULL UNIQUE,
  key_prefix TEXT    NOT NULL,
  label      TEXT    NOT NULL DEFAULT 'owner-recovery',
  created_by INTEGER REFERENCES app_user(id) ON DELETE SET NULL,
  created_at TEXT    NOT NULL,
  expires_at TEXT    NOT NULL,
  used_at    TEXT,
  rotated_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_recovery_key_user ON recovery_key(user_id);

CREATE TABLE IF NOT EXISTS recovery_request (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id         INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  recovery_key_id INTEGER NOT NULL REFERENCES recovery_key(id),
  status          TEXT    NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending','approved','executed','cancelled','expired')),
  requested_at    TEXT    NOT NULL,
  execute_after   TEXT    NOT NULL,
  approved_by     INTEGER REFERENCES app_user(id) ON DELETE SET NULL,
  approved_at     TEXT,
  cancelled_at    TEXT,
  completed_at    TEXT,
  ip              TEXT,
  user_agent      TEXT,
  reason          TEXT    NOT NULL DEFAULT '',
  metadata        TEXT    NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_recovery_request_status ON recovery_request(status);
CREATE INDEX IF NOT EXISTS idx_recovery_request_execute_after ON recovery_request(execute_after);

-- ---------------------------------------------------------------------------
-- Operación y auditoría
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS login_attempt (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  email_hash TEXT,
  ip         TEXT,
  success    INTEGER NOT NULL CHECK (success IN (0,1)),
  user_agent TEXT,
  created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_login_email_time ON login_attempt(email_hash, created_at);
CREATE INDEX IF NOT EXISTS idx_login_ip_time ON login_attempt(ip, created_at);

CREATE TABLE IF NOT EXISTS audit_log (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  actor_user_id INTEGER REFERENCES app_user(id) ON DELETE SET NULL,
  action        TEXT    NOT NULL,
  target_type   TEXT    NOT NULL,
  target_id     TEXT,
  ip            TEXT,
  user_agent    TEXT,
  metadata      TEXT    NOT NULL DEFAULT '{}',
  created_at    TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_actor_time ON audit_log(actor_user_id, created_at);
CREATE INDEX IF NOT EXISTS idx_audit_target ON audit_log(target_type, target_id);

-- ---------------------------------------------------------------------------
-- Datos base
-- ---------------------------------------------------------------------------

INSERT OR IGNORE INTO role(name, description) VALUES
  ('customer', 'Cliente de la tienda'),
  ('editor',   'Editor de catálogo'),
  ('manager',  'Gestor de catálogo y pedidos'),
  ('admin',    'Administrador'),
  ('owner',    'Owner con control total');

INSERT OR IGNORE INTO permission(code) VALUES
  ('catalog:read'),
  ('catalog:write'),
  ('catalog:delete'),
  ('orders:read'),
  ('users:read'),
  ('users:manage'),
  ('audit:read'),
  ('settings:manage');

INSERT OR IGNORE INTO role_permission(role_id, permission_id)
SELECT r.id, p.id FROM role r CROSS JOIN permission p
WHERE r.name = 'editor'
  AND p.code IN ('catalog:read','catalog:write');

INSERT OR IGNORE INTO role_permission(role_id, permission_id)
SELECT r.id, p.id FROM role r CROSS JOIN permission p
WHERE r.name = 'manager'
  AND p.code IN ('catalog:read','catalog:write','catalog:delete','orders:read');

INSERT OR IGNORE INTO role_permission(role_id, permission_id)
SELECT r.id, p.id FROM role r CROSS JOIN permission p
WHERE r.name = 'admin'
  AND p.code IN ('catalog:read','catalog:write','catalog:delete','orders:read','users:read','audit:read');

INSERT OR IGNORE INTO role_permission(role_id, permission_id)
SELECT r.id, p.id FROM role r CROSS JOIN permission p
WHERE r.name = 'owner';

INSERT OR IGNORE INTO schema_migration(version, name, applied_at)
VALUES (1, '001_auth', strftime('%Y-%m-%dT%H:%M:%fZ','now'));