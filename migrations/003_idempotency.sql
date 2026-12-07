-- NullStore idempotency keys
-- Target: SQLite / rqlite
-- Version: 003_idempotency
-- Date: 2026-12-07
--
-- Una fila por clave de idempotencia (checkout y merge de carrito).
-- El reclamo es atómico: INSERT de la clave con respuesta centinela
-- pendiente; solo el primer llamante crea el recurso y luego reemplaza
-- la respuesta. Los reintentos concurrentes leen la respuesta final.

CREATE TABLE IF NOT EXISTS idempotency_key (
  key        TEXT PRIMARY KEY,
  response   TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

INSERT OR IGNORE INTO schema_migration(version, name, applied_at)
VALUES (3, '003_idempotency', strftime('%Y-%m-%dT%H:%M:%fZ','now'));
