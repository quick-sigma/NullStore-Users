-- NullStore commerce schema (simulation)
-- Target: SQLite / rqlite
-- Version: 002_cart_order
-- Date: 2026-12-07
--
-- This file is the executable version of the commerce part of
-- docs/modelo-datos-nullstore.md. It assumes the auth schema
-- (001_auth.sql) is applied in the same database. If auth and
-- commerce live in separate databases, remove the REFERENCES
-- app_user clauses and validate user_id at the API boundary.

PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS user_cart (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL UNIQUE REFERENCES app_user(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS user_cart_item (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  cart_id    INTEGER NOT NULL REFERENCES user_cart(id) ON DELETE CASCADE,
  product_id INTEGER NOT NULL,
  variant_id INTEGER,
  qty        INTEGER NOT NULL CHECK (qty > 0),
  position   INTEGER NOT NULL DEFAULT 0,
  added_at   TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_user_cart_item_cart ON user_cart_item(cart_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_user_cart_item_unique
  ON user_cart_item(cart_id, product_id, IFNULL(variant_id, 0));

CREATE TABLE IF NOT EXISTS shop_order (
  id                    INTEGER PRIMARY KEY AUTOINCREMENT,
  public_id             TEXT NOT NULL UNIQUE,
  user_id               INTEGER REFERENCES app_user(id) ON DELETE SET NULL,
  contact_email         TEXT NOT NULL COLLATE NOCASE
                        CHECK (length(trim(contact_email)) > 0),
  status                TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending','paid','fulfilled','cancelled','refunded')),
  currency              TEXT NOT NULL DEFAULT 'CLP',
  subtotal_clp          INTEGER NOT NULL DEFAULT 0,
  shipping_clp          INTEGER NOT NULL DEFAULT 0,
  total_clp             INTEGER NOT NULL DEFAULT 0,
  tracking_token_hash   BLOB UNIQUE,
  shipping_address_json TEXT NOT NULL DEFAULT '{}',
  metadata              TEXT NOT NULL DEFAULT '{}',
  created_at            TEXT NOT NULL,
  updated_at            TEXT NOT NULL,
  paid_at               TEXT,
  fulfilled_at          TEXT,
  cancelled_at          TEXT
);
CREATE INDEX IF NOT EXISTS idx_shop_order_user ON shop_order(user_id);
CREATE INDEX IF NOT EXISTS idx_shop_order_contact_email ON shop_order(contact_email);
CREATE INDEX IF NOT EXISTS idx_shop_order_status ON shop_order(status);
CREATE INDEX IF NOT EXISTS idx_shop_order_created ON shop_order(created_at);

CREATE TABLE IF NOT EXISTS shop_order_item (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  order_id       INTEGER NOT NULL REFERENCES shop_order(id) ON DELETE CASCADE,
  product_id     INTEGER NOT NULL,
  variant_id     INTEGER,
  sku            TEXT NOT NULL,
  name           TEXT NOT NULL,
  unit_price_clp INTEGER NOT NULL,
  qty            INTEGER NOT NULL CHECK (qty > 0),
  line_total_clp INTEGER NOT NULL CHECK (line_total_clp = unit_price_clp * qty),
  attrs_json     TEXT NOT NULL DEFAULT '{}',
  created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_shop_order_item_order ON shop_order_item(order_id);

CREATE TABLE IF NOT EXISTS shop_order_status_history (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  order_id      INTEGER NOT NULL REFERENCES shop_order(id) ON DELETE CASCADE,
  status        TEXT NOT NULL,
  note          TEXT NOT NULL DEFAULT '',
  actor_user_id INTEGER REFERENCES app_user(id) ON DELETE SET NULL,
  created_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_shop_order_history_order ON shop_order_status_history(order_id);

INSERT OR IGNORE INTO schema_migration(version, name, applied_at)
VALUES (2, '002_cart_order', strftime('%Y-%m-%dT%H:%M:%fZ','now'));