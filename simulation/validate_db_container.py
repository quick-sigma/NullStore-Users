#!/usr/bin/env python3
"""Valida (solo lectura) el contenedor rqlite contra las migraciones de Usuarios.

No escribe, no aplica migraciones y no toca la rqlite de produccion por defecto.
Usa la instancia de prueba documentada en .env.example (127.0.0.1:4002) o las
variables RQLITE_* que exporte el operador.

Comprobaciones:
- el API responde con autenticacion habilitada;
- existen las 21 tablas de migrations/001_auth.sql,
  simulation/schema/002_cart_order.sql;
- schema_migration tiene las versiones 1, 2, 3 y 4;
- las columnas clave de cada tabla existen;
- PRAGMA foreign_key_check no reporta violaciones;
- el codigo de src/ no contiene ningun cliente/adaptador rqlite (deuda conocida).

Uso:
    python3 simulation/validate_db_container.py
    RQLITE_URL=http://127.0.0.1:4001 RQLITE_USER=... RQLITE_PASSWORD=... \
        python3 simulation/validate_db_container.py

Salida: PASS/FAIL por comprobacion y un resumen. Exit 0 solo si todo pasa.
"""

from __future__ import annotations

import base64
import json
import os
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

EXPECTED_TABLES = {
    "app_user",
    "role",
    "permission",
    "role_permission",
    "user_role",
    "user_session",
    "email_token",
    "mfa_totp",
    "mfa_recovery_code",
    "webauthn_credential",
    "recovery_key",
    "recovery_request",
    "login_attempt",
    "audit_log",
    "schema_migration",
    "idempotency_key",
    "mfa_challenge",
    "user_cart",
    "user_cart_item",
    "shop_order",
    "shop_order_item",
    "shop_order_status_history",
}

REQUIRED_COLUMNS = {
    "app_user": {
        "id", "public_id", "email", "email_verified_at", "password_hash",
        "display_name", "kind", "status", "created_at", "updated_at",
        "last_login_at",
    },
    "user_session": {
        "id", "user_id", "token_hash", "csrf_hash", "kind", "created_at",
        "last_seen_at", "idle_expires_at", "expires_at", "revoked_at",
        "mfa_at", "step_up_at", "ip", "user_agent",
    },
    "email_token": {
        "id", "user_id", "kind", "token_hash", "expires_at", "used_at",
        "created_at",
    },
    "recovery_key": {
        "id", "user_id", "key_hash", "key_prefix", "created_by", "created_at",
        "expires_at", "used_at", "rotated_at",
    },
    "recovery_request": {
        "id", "user_id", "recovery_key_id", "status", "requested_at",
        "execute_after", "approved_by", "approved_at", "cancelled_at",
        "completed_at", "ip", "user_agent", "reason", "metadata",
    },
    "login_attempt": {
        "id", "email_hash", "ip", "success", "user_agent", "created_at",
    },
    "audit_log": {
        "id", "actor_user_id", "action", "target_type", "target_id", "ip",
        "user_agent", "metadata", "created_at",
    },
    "user_cart": {"id", "user_id", "created_at", "updated_at"},
    "user_cart_item": {
        "id", "cart_id", "product_id", "variant_id", "qty", "position",
        "added_at", "updated_at",
    },
    "shop_order": {
        "id", "public_id", "user_id", "contact_email", "status", "currency",
        "subtotal_clp", "shipping_clp", "total_clp", "tracking_token_hash",
        "shipping_address_json", "metadata", "created_at", "updated_at",
    },
    "shop_order_item": {
        "id", "order_id", "product_id", "variant_id", "sku", "name",
        "unit_price_clp", "qty", "line_total_clp", "attrs_json", "created_at",
    },
    "shop_order_status_history": {
        "id", "order_id", "status", "note", "actor_user_id", "created_at",
    },
    "schema_migration": {"version", "name", "applied_at"},
    "idempotency_key": {"key", "response", "created_at", "updated_at"},
    "mfa_challenge": {"challenge_id", "user_id", "attempts", "expires_at", "created_at"},
}


class Checker:
    def __init__(self) -> None:
        self.passed = 0
        self.failed: list[str] = []

    def check(self, condition: bool, label: str, detail: str = "") -> None:
        if condition:
            self.passed += 1
        else:
            suffix = f" ({detail})" if detail else ""
            self.failed.append(label + suffix)
            print(f"FAIL: {label}{suffix}")

    def equal(self, actual, expected, label: str) -> None:
        self.check(actual == expected, label, f"actual={actual!r} esperado={expected!r}")

    def summary(self) -> int:
        total = self.passed + len(self.failed)
        print(f"\nRESULTADO: {self.passed}/{total} PASS, {len(self.failed)} FAIL")
        return 0 if not self.failed else 1


def connection_settings() -> tuple[str, str, str, str]:
    """Devuelve url, user, password y etiqueta de origen sin imprimir el secreto."""
    url = os.environ.get("RQLITE_URL") or os.environ.get("RQLITE_TEST_URL")
    user = os.environ.get("RQLITE_USER") or os.environ.get("RQLITE_TEST_USER")
    password = os.environ.get("RQLITE_PASSWORD") or os.environ.get("RQLITE_TEST_PASSWORD")
    if url and user and password:
        return url.rstrip("/"), user, password, "variables de entorno"
    # Fallback documentado en .env.example: instancia de prueba efimera.
    return (
        "http://127.0.0.1:4002",
        "SQlite",
        "test",
        "fallback de prueba (127.0.0.1:4002)",
    )


def request(url: str, user: str, password: str, path: str, payload=None):
    token = base64.b64encode(f"{user}:{password}".encode()).decode()
    data = None if payload is None else json.dumps(payload).encode()
    request = urllib.request.Request(
        f"{url}{path}",
        data=data,
        headers={
            "Authorization": f"Basic {token}",
            "Content-Type": "application/json",
        },
        method="GET" if payload is None else "POST",
    )
    with urllib.request.urlopen(request, timeout=5) as response:
        return response.status, json.loads(response.read().decode() or "{}")


def main() -> int:
    url, user, password, origin = connection_settings()
    print("NullStore DB container validation (solo lectura)")
    print(f"URL:    {url}")
    print(f"Auth:   usuario {user!r}, origen: {origin}")
    checker = Checker()

    try:
        status_code, status = request(url, user, password, "/status")
    except urllib.error.HTTPError as exc:
        print(f"ERROR: /status respondio HTTP {exc.code}; configura RQLITE_* correctamente")
        return 2
    except (urllib.error.URLError, TimeoutError) as exc:
        print(f"ERROR: no se puede alcanzar {url}: {exc}")
        return 2

    checker.equal(status_code, 200, "el API rqlite responde /status")
    checker.equal(
        status.get("http", {}).get("auth"),
        "enabled",
        "autenticacion HTTP habilitada en el contenedor",
    )
    print(
        "rqlite: version={} nodo={} fk={}".format(
            status.get("build", {}).get("version"),
            status.get("store", {}).get("node_id"),
            status.get("store", {}).get("db_conf", {}).get("fk_constraints"),
        )
    )

    def query(sql: str):
        _, body = request(url, user, password, "/db/query", [sql])
        return body.get("results", [{}])[0]

    tables_result = query(
        "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name"
    )
    tables = {row[0] for row in tables_result.get("values", [])}
    missing_tables = sorted(EXPECTED_TABLES - tables)
    extra_tables = sorted(tables - EXPECTED_TABLES)
    checker.check(not missing_tables, f"estan las {len(EXPECTED_TABLES)} tablas de las migraciones", str(missing_tables))
    if extra_tables:
        print(f"INFO: tablas extra en el contenedor: {extra_tables}")

    migrations_result = query("SELECT version, name FROM schema_migration ORDER BY version")
    if "error" in migrations_result:
        checker.check(False, "schema_migration existe", migrations_result["error"])
        versions = set()
    else:
        versions = {row[0] for row in migrations_result.get("values", [])}
        checker.equal(versions, {1, 2, 3, 4}, "migraciones 1, 2, 3 y 4 aplicadas")
        if versions != {1, 2, 3, 4}:
            print(f"INFO: versiones encontradas: {sorted(versions)}")

    for table, required in REQUIRED_COLUMNS.items():
        if table not in tables:
            checker.check(False, f"columnas de {table}", "tabla ausente")
            continue
        columns_result = query(f"PRAGMA table_info('{table}')")
        columns = {row[1] for row in columns_result.get("values", [])}
        missing = sorted(required - columns)
        checker.check(not missing, f"columnas clave de {table}", str(missing))

    fk_result = query("PRAGMA foreign_key_check")
    violations = fk_result.get("values", [])
    checker.equal(violations, [], "foreign_key_check sin violaciones")

    # Deuda de integracion conocida: la API compila contra InMemoryStore.
    src_text = "\n".join(
        path.read_text(encoding="utf-8", errors="ignore")
        for path in sorted((ROOT / "src").rglob("*.rs"))
    )
    cargo_text = (ROOT / "Cargo.toml").read_text(encoding="utf-8", errors="ignore")
    uses_rqlite_env = "RQLITE_" in src_text
    has_http_client = any(
        dependency in cargo_text for dependency in ("reqwest", "ureq", "surf", "hyper-util")
    )
    checker.check(
        uses_rqlite_env or has_http_client,
        "la API declara un adaptador/cliente rqlite",
        "src/ solo menciona rqlite en un comentario; no hay cliente HTTP en Cargo.toml",
    )

    return checker.summary()


if __name__ == "__main__":
    sys.exit(main())
