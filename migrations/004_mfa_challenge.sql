-- NullStore MFA challenges persistidos (escala horizontal de la API)
-- Target: SQLite / rqlite
-- Version: 004_mfa_challenge
-- Date: 2026-12-07

CREATE TABLE IF NOT EXISTS mfa_challenge (
  challenge_id TEXT PRIMARY KEY,
  user_id      INTEGER NOT NULL REFERENCES app_user(id) ON DELETE CASCADE,
  attempts     INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  expires_at   TEXT NOT NULL,
  created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mfa_challenge_expiry ON mfa_challenge(expires_at);

INSERT OR IGNORE INTO schema_migration(version, name, applied_at)
VALUES (4, '004_mfa_challenge', strftime('%Y-%m-%dT%H:%M:%fZ','now'));
