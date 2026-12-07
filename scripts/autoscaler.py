#!/usr/bin/env python3
"""Autoscaler del servicio Usuarios para Podman Compose.

Estrategia basada en la evidencia de docs/curva-escalado.md:
- replica medida: 2 CPU / 512 MiB, plateau de lectura ~1200 rps,
  rodilla p95 <= 500 ms entre 100 y 1000 sesiones en burst,
  memoria ~40 KB por conexion (441 MiB con 10000 en una replica).
- senales: CPU (podman stats), porcentaje de memoria del limite y
  latencia p95 de sondeos GET /health a cada replica (IP de su bridge).
- guardarraíl: si la latencia es alta pero CPU/memoria bajas, el cuello
  es la DB (lider Raft): no se agregan replicas, se reporta.

Uso:
  python3 scripts/autoscaler.py --simulate     # decisiones con datos de la curva
  python3 scripts/autoscaler.py --once          # una evaluacion (dry-run por defecto)
  python3 scripts/autoscaler.py --once --apply  # ejecuta podman-compose up --scale
  python3 scripts/autoscaler.py --loop          # bucle con el intervalo de la politica

Sin --apply nunca modifica nada (dry-run). Requiere podman y, para aplicar,
podman-compose en el PATH (o uvx podman-compose).
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
STATE_FILE = Path("/tmp/opencode/autoscaler-state.json")


def load_policy(path: Path) -> dict:
    with open(path, encoding="utf-8") as handle:
        return yaml.safe_load(handle)


def decide(current, agg, policy, low_streak, now, last_action_at):
    """Devuelve (objetivo, motivos). Funcion pura, testeable sin Podman."""
    cfg = policy["replicas"]
    thr = policy["umbrales"]
    iv = policy["intervalos"]
    reasons = []
    if agg is None:
        return current, ["sin datos de contenedores"]
    if current < cfg["max"]:
        if agg["cpu_pct"] > thr["cpu_pct_salida"]:
            reasons.append(f"cpu {agg['cpu_pct']:.0f}% > {thr['cpu_pct_salida']}%")
        if agg["mem_pct"] > thr["memoria_pct_salida"]:
            reasons.append(f"memoria {agg['mem_pct']:.0f}% > {thr['memoria_pct_salida']}%")
        if agg["p95_ms"] > thr["latencia_p95_ms_salida"]:
            reasons.append(f"p95 health {agg['p95_ms']:.0f} ms > {thr['latencia_p95_ms_salida']} ms")
        if reasons and now - last_action_at >= iv["enfriamiento_salida_s"]:
            return current + 1, reasons
        if reasons:
            return current, reasons + ["enfriamiento de salida activo"]
    low = (
        agg["cpu_pct"] < thr["cpu_pct_entrada"]
        and agg["mem_pct"] < thr["memoria_pct_entrada"]
        and agg["p95_ms"] < thr["latencia_p95_ms_entrada"]
    )
    if current > cfg["min"] and low and low_streak >= iv["muestras_bajas_para_bajar"]:
        if now - last_action_at >= iv["enfriamiento_entrada_s"]:
            return current - 1, [f"carga baja sostenida ({low_streak} muestras)"]
    return current, []


def percentile(sorted_vals, q):
    if not sorted_vals:
        return 0.0
    return sorted_vals[round((len(sorted_vals) - 1) * q)]


def run(cmd):
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    return proc.stdout.strip(), proc.returncode


def list_containers():
    out, rc = run(["podman", "ps", "--format", "{{.Names}}"])
    if rc != 0:
        return []
    names = []
    for name in out.splitlines():
        if re.search(r"(^|-)usuarios-\d+$", name) or name == "usuarios":
            names.append(name)
    return names


def container_ip(name):
    out, rc = run(["podman", "inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}", name])
    if rc != 0:
        return None
    parts = out.split()
    return parts[0] if parts else None


def container_stats(name):
    out, rc = run(["podman", "stats", "--no-stream", "--format", "{{.CPUPerc}}|{{.MemUsage}}|{{.MemPerc}}", name])
    if rc != 0 or "|" not in out:
        return None
    cpu_s, _mem, mem_pct_s = out.split("|", 2)
    try:
        return float(cpu_s.rstrip("%")), float(mem_pct_s.rstrip("%"))
    except ValueError:
        return None


def health_latencies_ms(ip, probes=3):
    samples = []
    for _ in range(probes):
        started = time.perf_counter()
        try:
            conn = http.client.HTTPConnection(ip, 3000, timeout=2)
            conn.request("GET", "/health")
            resp = conn.getresponse()
            resp.read()
            conn.close()
            if resp.status != 200:
                return None
            samples.append((time.perf_counter() - started) * 1000.0)
        except Exception:
            return None
    return samples


def collect(names):
    cpus = []
    mems = []
    latencies = []
    for name in names:
        stats = container_stats(name)
        if stats:
            cpus.append(stats[0])
            mems.append(stats[1])
        ip = container_ip(name)
        if ip:
            samples = health_latencies_ms(ip)
            if samples:
                latencies.extend(samples)
    if not cpus and not latencies:
        return None
    latencies.sort()
    return {
        "cpu_pct": sum(cpus) / len(cpus) if cpus else 0.0,
        "mem_pct": max(mems) if mems else 0.0,
        "p95_ms": percentile(latencies, 0.95),
        "contenedores": len(names),
    }


def apply_scale(target, policy, dry_run):
    compose_path = (ROOT / policy["compose"]).resolve()
    cmd = ["podman-compose", "-f", str(compose_path), "up", "-d", "--scale", f"usuarios={target}"]
    print("[apply] " + " ".join(cmd) + ("" if not dry_run else "  (dry-run: no se ejecuta)"))
    if dry_run:
        return
    proc = subprocess.run(cmd, cwd=str(compose_path.parent))
    if proc.returncode != 0:
        print("ERROR: podman-compose fallo; revisa que este instalado (uvx podman-compose)", file=sys.stderr)


def load_state():
    try:
        return json.loads(STATE_FILE.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {"last_action_at": 0.0, "low_streak": 0}


def save_state(state):
    STATE_FILE.parent.mkdir(parents=True, exist_ok=True)
    STATE_FILE.write_text(json.dumps(state), encoding="utf-8")


# Datos de la curva medida (docs/curva-escalado.md), 1 replica:
# nivel -> (cpu_pct aprox, mem_pct aprox, p95_ms medido)
ESCENARIOS = [
    (10, 5.0, 8.0, 21.0),
    (100, 55.0, 9.0, 479.0),
    (1000, 95.0, 16.0, 1078.0),
    (10000, 150.0, 86.0, 17443.0),
]


def simulate(policy):
    current = int(policy["replicas"]["inicial"])
    now = 1000.0
    print(f"Simulacion: inicio con {current} replicas")
    for level, cpu, mem, p95 in ESCENARIOS:
        agg = {"cpu_pct": cpu, "mem_pct": mem, "p95_ms": p95, "contenedores": current}
        for _ in range(12):
            target, reasons = decide(current, agg, policy, 0, now + 3600, 0.0)
            if target == current:
                break
            print(f"  nivel {level}: {current} -> {target} replicas ({'; '.join(reasons)})")
            current = target
        print(f"nivel {level} sesiones: {current} replicas (cpu={cpu:.0f}% mem={mem:.0f}% p95={p95:.0f}ms)")
    return 0


def evaluate_once(policy, apply, state):
    names = list_containers()
    if not names:
        print("Sin contenedores de usuarios en ejecucion; nada que evaluar.")
        return state
    current = len(names)
    agg = collect(names)
    now = time.time()
    low = False
    if agg:
        thr = policy["umbrales"]
        low = (
            agg["cpu_pct"] < thr["cpu_pct_entrada"]
            and agg["mem_pct"] < thr["memoria_pct_entrada"]
            and agg["p95_ms"] < thr["latencia_p95_ms_entrada"]
        )
    state["low_streak"] = state.get("low_streak", 0) + 1 if low else 0
    target, reasons = decide(current, agg, policy, state["low_streak"], now, state.get("last_action_at", 0.0))
    print(f"replicas={current} agg={agg} racha_baja={state['low_streak']} -> objetivo={target} motivos={reasons}")
    if target != current:
        if not apply:
            print("[dry-run] se aplicaria el escalado indicado; usa --apply para ejecutarlo")
        else:
            apply_scale(target, policy, dry_run=False)
            state["last_action_at"] = now
            state["low_streak"] = 0
    return state


def main():
    parser = argparse.ArgumentParser(description="Autoscaler de Usuarios (Podman Compose)")
    parser.add_argument("--policy", default=str(ROOT / "config" / "escalado.yaml"))
    parser.add_argument("--once", action="store_true", help="una evaluacion y salir (defecto)")
    parser.add_argument("--loop", action="store_true", help="bucle continuo con el intervalo de la politica")
    parser.add_argument("--apply", action="store_true", help="ejecutar cambios (sin esto, dry-run)")
    parser.add_argument("--simulate", action="store_true", help="decisiones con los datos de la curva medida")
    args = parser.parse_args()

    policy = load_policy(Path(args.policy))
    if args.simulate:
        return simulate(policy)

    state = load_state()
    if args.loop:
        interval = int(policy["intervalos"]["muestreo_s"])
        while True:
            state = evaluate_once(policy, args.apply, state)
            save_state(state)
            time.sleep(interval)
    else:
        state = evaluate_once(policy, args.apply, state)
        save_state(state)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
