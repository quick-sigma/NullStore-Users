#!/usr/bin/env python3
"""Aplica las migraciones de Usuarios en una instancia rqlite.

Idempotente: todos los CREATE son IF NOT EXISTS y los INSERT semilla
usan OR IGNORE. Ejecuta un solo POST /db/execute?transaction.

Destino: variables RQLITE_URL/RQLITE_USER/RQLITE_PASSWORD (o las
RQLITE_TEST_*). Sin variables, usa la instancia de prueba documentada
en .env.example (http://127.0.0.1:4002, SQlite/test).

Uso:
    python3 simulation/apply_db_container.py            # 001 + 002 + 003
    python3 simulation/apply_db_container.py 003        # solo 003_idempotency

Nunca imprime la contraseña.
"""

from __future__ import annotations

import base64
import json
import os
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FILES = [
    ROOT / "migrations" / "001_auth.sql",
    ROOT / "simulation" / "schema" / "002_cart_order.sql",
    ROOT / "migrations" / "003_idempotency.sql",
    ROOT / "migrations" / "004_mfa_challenge.sql",
]


def connection() -> tuple[str, str, str, str]:
    url = os.environ.get("RQLITE_URL") or os.environ.get("RQLITE_TEST_URL")
    user = os.environ.get("RQLITE_USER") or os.environ.get("RQLITE_TEST_USER")
    password = os.environ.get("RQLITE_PASSWORD") or os.environ.get("RQLITE_TEST_PASSWORD")
    if url and user and password:
        return url.rstrip("/"), user, password, "variables de entorno"
    return "http://127.0.0.1:4002", "SQlite", "test", "fallback de prueba (127.0.0.1:4002)"


def statements(path: Path) -> list[str]:
    lines = [line for line in path.read_text(encoding="utf-8").splitlines() if not line.strip().startswith("--")]
    sql = "\n".join(lines)
    return [stmt.strip() for stmt in sql.split(";") if stmt.strip() and not stmt.strip().upper().startswith("PRAGMA")]


def main() -> int:
    filters = sys.argv[1:]
    files = [p for p in FILES if not filters or any(f in p.name for f in filters)]
    url, user, password, origin = connection()
    print(f"Destino: {url} (usuario {user!r}, origen: {origin})")
    print("Archivos:", ", ".join(p.name for p in files))
    stmts: list[str] = []
    for path in files:
        stmts.extend(statements(path))
    payload = [[stmt] for stmt in stmts]
    token = base64.b64encode(f"{user}:{password}".encode()).decode()
    request = urllib.request.Request(
        f"{url}/db/execute?transaction",
        data=json.dumps(payload).encode(),
        headers={"Authorization": f"Basic {token}", "Content-Type": "application/json"},
        method="POST",
    )
    body = None
    for attempt in range(1, 16):
        req = urllib.request.Request(
            request.full_url,
            data=request.data,
            headers=dict(request.headers),
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=15) as response:
                body = json.loads(response.read().decode() or "{}")
            break
        except urllib.error.HTTPError as exc:
            if exc.code == 503 and attempt < 15:
                print(f"INFO: rqlite aun sin lider (503), reintento {attempt}/15")
                time.sleep(1)
                continue
            print(f"ERROR: HTTP {exc.code} desde {url}")
            return 2
        except (urllib.error.URLError, TimeoutError) as exc:
            print(f"ERROR: no se puede alcanzar {url}: {exc}")
            return 2
    results = body.get("results", [])
    errors = [r.get("error") for r in results if r.get("error")]
    if errors:
        print(f"FAIL: {len(errors)} sentencia(s) con error:")
        for error in errors:
            print("  -", error)
        return 1
    print(f"OK: {len(stmts)} sentencias aplicadas sin error en {len(results)} resultados")
    return 0


if __name__ == "__main__":
    sys.exit(main())
