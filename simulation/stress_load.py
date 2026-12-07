#!/usr/bin/env python3
"""Test de estres del componente Usuarios contra su contenedor y rqlite.

Fases (contra la API HTTP y, en dos fases, directo contra rqlite):
  health, login invalido, registro, login valido, /auth/me, carrito,
  checkout invitado, lectura directa DB y escritura directa DB.

Requiere: API_BASE (default http://127.0.0.1:3100) y, para las fases
autenticadas + DB, RQLITE_URL/RQLITE_USER/RQLITE_PASSWORD apuntando a la
instancia de prueba. Limpia los datos de estres al terminar (por RUN_ID
y por ventana de tiempo, solo seguro en la instancia efimera de test).

Salida: tabla por fase y un JSON final con todas las metricas.
"""

from __future__ import annotations

import asyncio
import base64
import http.client
import json
import os
import re
import threading
import time
import urllib.error
import urllib.request
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from urllib.parse import urlparse

API = urlparse(os.environ.get("API_BASE", "http://127.0.0.1:3100"))
DB_URL = (os.environ.get("RQLITE_TEST_URL") or os.environ.get("RQLITE_URL") or "http://127.0.0.1:4002").rstrip("/")
DB_USER = os.environ.get("RQLITE_TEST_USER") or os.environ.get("RQLITE_USER") or "SQlite"
DB_PASSWORD = os.environ.get("RQLITE_TEST_PASSWORD") or os.environ.get("RQLITE_PASSWORD") or ""
RUN_ID = str(int(time.time()))
START_ISO = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
PASSWORD_STRESS = "stress-password-9X"

_local = threading.local()


def api_request(method, path, body=None, headers=None):
    started = time.perf_counter()
    for attempt in (1, 2):
        try:
            conn = getattr(_local, "conn", None)
            if conn is None:
                conn = http.client.HTTPConnection(API.hostname, API.port, timeout=30)
                _local.conn = conn
            payload = json.dumps(body).encode() if body is not None else None
            hdrs = dict(headers or {})
            if payload is not None:
                hdrs["Content-Type"] = "application/json"
            conn.request(method, path, body=payload, headers=hdrs)
            resp = conn.getresponse()
            data = resp.read()
            resp_headers = {k.lower(): v for k, v in resp.getheaders()}
            return resp.status, time.perf_counter() - started, data, resp_headers
        except (http.client.HTTPException, OSError):
            _local.conn = None
            if attempt == 2:
                return 0, time.perf_counter() - started, b"", {}
    return 0, time.perf_counter() - started, b"", {}


def call(method, path, body=None, headers=None):
    status, elapsed, _data, _headers = api_request(method, path, body, headers)
    return status, elapsed


def db_http(path, payload=None, method="POST"):
    token = base64.b64encode(f"{DB_USER}:{DB_PASSWORD}".encode()).decode()
    data = None if payload is None else json.dumps(payload).encode()
    req = urllib.request.Request(
        DB_URL + path,
        data=data,
        headers={"Authorization": "Basic " + token, "Content-Type": "application/json"},
        method=method,
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return json.loads(resp.read().decode() or "{}")
    except (urllib.error.URLError, TimeoutError, ValueError) as exc:
        return {"transport_error": str(exc)}


def db_stmt(sql, params=None):
    stmt = [sql] + list(params or [])
    return [stmt]


def db_query(sql, params=None):
    return db_http("/db/query", db_stmt(sql, params))


def db_execute(sql, params=None):
    return db_http("/db/execute", db_stmt(sql, params))


def db_ok(body):
    results = body.get("results") if isinstance(body, dict) else None
    if not results:
        return False
    first = results[0]
    return "error" not in first and "error_v2" not in first


def db_rows_affected(body):
    results = body.get("results") if isinstance(body, dict) else None
    if not results:
        return 0
    return int(results[0].get("rows_affected", 0) or 0)


def db_status():
    body = db_http("/status", method="GET")
    store = body.get("store", {}) if isinstance(body, dict) else {}
    runtime = body.get("runtime", {}) if isinstance(body, dict) else {}
    transport_error = body.get("transport_error") if isinstance(body, dict) else None
    return {
        "transport_error": transport_error,
        "version": body.get("build", {}).get("version") if isinstance(body, dict) else None,
        "applied_index": store.get("db_applied_index"),
        "goroutines": runtime.get("num_goroutine"),
        "fk": store.get("db_conf", {}).get("fk_constraints"),
    }


def percentile(sorted_vals, q):
    if not sorted_vals:
        return 0.0
    index = round((len(sorted_vals) - 1) * q)
    return sorted_vals[index]


def run_phase(name, total, conc, fn):
    barrier = threading.Barrier(conc)

    def task(i):
        if i < conc:
            try:
                barrier.wait(timeout=30)
            except threading.BrokenBarrierError:
                pass
        return fn(i)

    started = time.perf_counter()
    with ThreadPoolExecutor(max_workers=conc) as pool:
        results = list(pool.map(task, range(total)))
    wall = time.perf_counter() - started
    lat_ms = sorted(elapsed * 1000.0 for _status, elapsed in results)
    statuses = Counter(status for status, _elapsed in results)
    summary = {
        "fase": name,
        "requests": total,
        "concurrencia": conc,
        "wall_s": round(wall, 3),
        "rps": round(total / wall, 1) if wall > 0 else None,
        "p50_ms": round(percentile(lat_ms, 0.50), 2),
        "p95_ms": round(percentile(lat_ms, 0.95), 2),
        "p99_ms": round(percentile(lat_ms, 0.99), 2),
        "max_ms": round(lat_ms[-1], 2) if lat_ms else 0.0,
        "status": {str(k): v for k, v in sorted(statuses.items())},
    }
    print(
        f"[stress] {name:22} n={total:5} c={conc:3} rps={summary['rps']:>9} "
        f"p50={summary['p50_ms']:>8} p95={summary['p95_ms']:>8} p99={summary['p99_ms']:>8} "
        f"max={summary['max_ms']:>9} status={summary['status']}",
        flush=True,
    )
    return summary


def parse_cookie(headers):
    raw = headers.get("set-cookie", "")
    return raw.split(";")[0].strip() if raw else ""


def setup_user():
    email = f"stress-user-{RUN_ID}@example.com"
    status, _elapsed, _data, _headers = api_request(
        "POST", "/auth/register", {"email": email, "password": PASSWORD_STRESS}
    )
    print(f"[setup] register usuario de estres -> {status} ({email})", flush=True)
    db_execute(
        "UPDATE app_user SET status='active', email_verified_at=COALESCE(email_verified_at, ?) WHERE email=?",
        [START_ISO, email],
    )
    status, _elapsed, data, headers = api_request(
        "POST", "/auth/login", {"email": email, "password": PASSWORD_STRESS}
    )
    cookie = parse_cookie(headers)
    csrf = ""
    try:
        csrf = json.loads(data.decode()).get("csrf_token", "")
    except (ValueError, UnicodeDecodeError):
        pass
    print(f"[setup] login usuario de estres -> {status} cookie={'si' if cookie else 'no'}", flush=True)
    if status != 200 or not cookie:
        return email, "", ""
    return email, cookie, csrf


def cleanup():
    counts = {}
    like = f"%{RUN_ID}%"
    counts["ordenes"] = db_rows_affected(db_execute("DELETE FROM shop_order WHERE contact_email LIKE ?", [like]))
    counts["usuarios"] = db_rows_affected(db_execute("DELETE FROM app_user WHERE email LIKE ?", [like]))
    counts["login_attempts"] = db_rows_affected(db_execute("DELETE FROM login_attempt WHERE created_at >= ?", [START_ISO]))
    counts["idempotency"] = db_rows_affected(db_execute("DELETE FROM idempotency_key WHERE created_at >= ?", [START_ISO]))
    counts["audit"] = db_rows_affected(db_execute("DELETE FROM audit_log WHERE created_at >= ?", [START_ISO]))
    print(f"[cleanup] filas borradas: {counts}", flush=True)
    return counts


def parse_stats(path):
    if not path or not os.path.exists(path):
        return None
    cpus = []
    mems_mib = []
    factors = {
        "B": 1 / 1048576,
        "kB": 1000 / 1048576,
        "KiB": 1 / 1024,
        "MB": 1000000 / 1048576,
        "MiB": 1.0,
        "GiB": 1024.0,
    }
    for line in open(path, encoding="utf-8", errors="ignore"):
        parts = [part.strip() for part in line.split("|")]
        if len(parts) < 2:
            continue
        try:
            cpus.append(float(parts[0].rstrip("%")))
        except ValueError:
            continue
        usage = parts[1].split("/")[0].strip()
        match = re.match(r"^([0-9.]+)\s*([A-Za-z]+)$", usage)
        if match:
            try:
                mems_mib.append(float(match.group(1)) * factors.get(match.group(2), 1.0))
            except ValueError:
                pass
    if not cpus:
        return None
    return {
        "muestras": len(cpus),
        "cpu_pct_max": round(max(cpus), 2),
        "cpu_pct_prom": round(sum(cpus) / len(cpus), 2),
        "mem_mib_max": round(max(mems_mib), 2) if mems_mib else None,
        "mem_mib_prom": round(sum(mems_mib) / len(mems_mib), 2) if mems_mib else None,
    }


def run_sessions(total, cookie):
    """N sesiones concurrentes (hilos) con think time, reutilizando una sesion."""
    headers = {"Cookie": cookie}
    barrier = threading.Barrier(total)

    def vu(i):
        try:
            barrier.wait(timeout=120)
        except threading.BrokenBarrierError:
            pass
        results = []
        for _ in range(3):
            results.append(call("GET", "/health"))
            results.append(call("GET", "/cart", None, headers))
            time.sleep(1)
        return results

    started = time.perf_counter()
    with ThreadPoolExecutor(max_workers=total) as pool:
        nested = list(pool.map(vu, range(total)))
    wall = time.perf_counter() - started
    flat = [item for sub in nested for item in sub]
    lat_ms = sorted(elapsed * 1000.0 for _s, elapsed in flat)
    statuses = Counter(status for status, _e in flat)
    summary = {
        "fase": f"sesiones-{total}",
        "requests": len(flat),
        "concurrencia": total,
        "wall_s": round(wall, 3),
        "rps": round(len(flat) / wall, 1) if wall > 0 else None,
        "p50_ms": round(percentile(lat_ms, 0.50), 2),
        "p95_ms": round(percentile(lat_ms, 0.95), 2),
        "p99_ms": round(percentile(lat_ms, 0.99), 2),
        "max_ms": round(lat_ms[-1], 2) if lat_ms else 0.0,
        "status": {str(k): v for k, v in sorted(statuses.items())},
    }
    print(f"[stress] sesiones-{total:5} requests={len(flat)} wall={wall:.1f}s status={summary['status']} p50={summary['p50_ms']} p95={summary['p95_ms']} p99={summary['p99_ms']} max={summary['max_ms']}", flush=True)
    return summary


async def _timed_get(writer, reader, path, cookie):
    started = time.perf_counter()
    headers = "GET " + path + " HTTP/1.1\r\nHost: 127.0.0.1\r\n"
    if cookie:
        headers += "Cookie: " + cookie + "\r\n"
    headers += "Connection: keep-alive\r\n\r\n"
    writer.write(headers.encode())
    await writer.drain()
    head = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), timeout=30)
    status = int(head.split()[1])
    length = 0
    for line in head.decode("iso-8859-1").split("\r\n")[1:]:
        if line.lower().startswith("content-length:"):
            length = int(line.split(":", 1)[1].strip())
    if length:
        await asyncio.wait_for(reader.readexactly(length), timeout=30)
    return status, time.perf_counter() - started


async def _vu(cookie, results):
    try:
        reader, writer = await asyncio.wait_for(
            asyncio.open_connection(API.hostname, API.port), timeout=30
        )
    except Exception:
        results.append((0, 0.0))
        return
    try:
        for _round in range(3):
            for path in ("/health", "/cart"):
                try:
                    results.append(await _timed_get(writer, reader, path, cookie))
                except Exception:
                    results.append((0, 0.0))
                    return
            await asyncio.sleep(1)
    finally:
        try:
            writer.close()
            await writer.wait_closed()
        except Exception:
            pass


async def _scaling_level(level, cookie):
    results = []
    tasks = [asyncio.create_task(_vu(cookie, results)) for _ in range(level)]
    started = time.perf_counter()
    await asyncio.gather(*tasks)
    wall = time.perf_counter() - started
    lat_ms = sorted(elapsed * 1000.0 for _s, elapsed in results)
    statuses = Counter(status for status, _e in results)
    summary = {
        "fase": f"escalado-{level}",
        "requests": len(results),
        "concurrencia": level,
        "wall_s": round(wall, 3),
        "rps": round(len(results) / wall, 1) if wall > 0 else None,
        "p50_ms": round(percentile(lat_ms, 0.50), 2),
        "p95_ms": round(percentile(lat_ms, 0.95), 2),
        "p99_ms": round(percentile(lat_ms, 0.99), 2),
        "max_ms": round(lat_ms[-1], 2) if lat_ms else 0.0,
        "status": {str(k): v for k, v in sorted(statuses.items())},
    }
    print(
        f"[escalado-{level}] wall={wall:.1f}s rps={summary['rps']} "
        f"p50={summary['p50_ms']} p95={summary['p95_ms']} p99={summary['p99_ms']} max={summary['max_ms']} status={summary['status']}",
        flush=True,
    )
    return summary


async def _run_scaling(levels, cookie):
    out = []
    for level in levels:
        out.append(await _scaling_level(level, cookie))
    return out


def run_scaling(levels, cookie):
    return asyncio.run(_run_scaling(levels, cookie))


def main():
    print(f"== Stress Usuarios run_id={RUN_ID} inicio={START_ISO} API={API.scheme}://{API.hostname}:{API.port} DB={DB_URL}", flush=True)
    before = db_status()
    print(f"[db] antes: {before}", flush=True)
    phases = []

    phases.append(run_phase("health", 2000, 50, lambda i: call("GET", "/health")))
    phases.append(run_phase(
        "login-invalido", 150, 20,
        lambda i: call("POST", "/auth/login", {"email": f"stress-login-{RUN_ID}-{i}@example.com", "password": "wrong-password-123"}),
    ))
    phases.append(run_phase(
        "registro", 120, 16,
        lambda i: call("POST", "/auth/register", {"email": f"stress-reg-{RUN_ID}-{i}@example.com", "password": PASSWORD_STRESS}),
    ))

    email_user, cookie, csrf = ("", "", "")
    if DB_PASSWORD:
        try:
            email_user, cookie, csrf = setup_user()
        except Exception as exc:
            print(f"[setup] ERROR: {exc}", flush=True)

    if cookie:
        auth_h = {"Cookie": cookie}
        csrf_h = {"Cookie": cookie, "x-csrf-token": csrf}
        phases.append(run_phase(
            "login-valido", 60, 12,
            lambda i: call("POST", "/auth/login", {"email": email_user, "password": PASSWORD_STRESS}),
        ))
        holder = {"csrf": csrf}

        def auth_me(i):
            status, elapsed, data, _hdrs = api_request("GET", "/auth/me", None, auth_h)
            try:
                rotated = json.loads(data.decode()).get("csrf_token", "")
                if rotated:
                    holder["csrf"] = rotated
            except (ValueError, UnicodeDecodeError):
                pass
            return status, elapsed

        phases.append(run_phase("auth-me", 400, 30, auth_me))
        def cart_add(i):
            # /auth/me rota el CSRF en cada llamada: usar el ultimo emitido.
            hdrs = {"Cookie": cookie, "x-csrf-token": holder["csrf"]}
            return call("POST", "/cart/items", {"product_id": 1 + (i % 12), "variant_id": None, "qty": 1}, hdrs)

        phases.append(run_phase("carrito-add", 80, 20, cart_add))
    else:
        print("[stress] sin sesion de estres: fases autenticadas omitidas", flush=True)

    phases.append(run_phase(
        "checkout-invitado", 60, 12,
        lambda i: call(
            "POST", "/orders",
            {"contact_email": f"stress-guest-{RUN_ID}-{i}@example.com", "items": [{"product_id": 1 + (i % 12), "qty": 1}]},
            {"Idempotency-Key": f"stress-order-{RUN_ID}-{i}"},
        ),
    ))

    sessions_n = int(os.environ.get("STRESS_SESSIONS", "0") or 0)
    if cookie and sessions_n > 0:
        phases.append(run_sessions(sessions_n, cookie))

    scaling_levels = os.environ.get("STRESS_SCALING", "")
    if cookie and scaling_levels:
        levels = [int(x) for x in scaling_levels.split(",") if x.strip()]
        phases.extend(run_scaling(levels, cookie))

    if DB_PASSWORD:
        def db_read(i):
            t0 = time.perf_counter()
            body = db_query("SELECT COUNT(*) FROM app_user")
            return (200 if db_ok(body) else 500), time.perf_counter() - t0

        def db_write(i):
            t0 = time.perf_counter()
            body = db_execute(
                "INSERT INTO login_attempt(email_hash,ip,success,created_at) VALUES(?,?,0,?)",
                [f"stress-direct-{RUN_ID}", "127.0.0.1", START_ISO],
            )
            return (200 if db_ok(body) else 500), time.perf_counter() - t0

        phases.append(run_phase("db-lectura", 600, 30, db_read))
        phases.append(run_phase("db-escritura", 240, 20, db_write))

    cleaned = cleanup() if DB_PASSWORD else {}
    after = db_status()
    print(f"[db] despues: {after}", flush=True)
    stats = parse_stats(os.environ.get("STATS_FILE", ""))
    if stats:
        print(f"[contenedor] stats: {stats}", flush=True)

    summary = {
        "run_id": RUN_ID,
        "inicio": START_ISO,
        "api": f"{API.scheme}://{API.hostname}:{API.port}",
        "db": DB_URL,
        "fases": phases,
        "db_antes": before,
        "db_despues": after,
        "contenedor_stats": stats,
        "cleanup": cleaned,
    }
    print("===RESUMEN_JSON_BEGIN===")
    print(json.dumps(summary, indent=2, ensure_ascii=False))
    print("===RESUMEN_JSON_END===")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
