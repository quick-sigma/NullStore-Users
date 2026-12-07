#!/usr/bin/env bash
# Orquestador del stress del contenedor de Usuarios (Podman, seguro por defecto).
#
# Estandares aplicados:
# - Imagen scratch multi-stage, usuario numerico no-root (10001), sin shell.
# - Contenedor de Usuarios --read-only, --cap-drop=ALL, no-new-privileges.
# - Limites duros: 512 MiB RAM (sin swap extra), 2 CPU, 128 PIDs.
# - API publicada SOLO en 127.0.0.1:3100; el clon de DB solo en 127.0.0.1:4102.
# - Secretos como podman secret de solo lectura (mode=0400) en /run/secrets;
#   la contrasena viaja al clon efimero por entorno solo en el arranque.
# - Usuarios y un CLON FRESCO de la DB comparten una red bridge dedicada y
#   temporal; Usuarios llega por IP literal (scratch sin DNS fiable).
# - La instancia de prueba original NUNCA se detiene ni se renombra: su
#   directorio de datos es tmpfs y se perderia al parar. El clon se crea,
#   se le aplican las migraciones, se usa para el stress y se descarta.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

IMAGE="localhost/nullstore-users:stress-test"
NAME="nullstore-users-stress"
NETWORK="nullstore-stress-net"
PORT="3100"
DB_ORIGINAL="nullstore-rqlite-test"
DB_CLONE="nullstore-rqlite-stressdb"
DB_IMAGE="localhost/nullstore-rqlite:latest"
DB_CLONE_PORT="4102"
SECRET_NAME="nullstore_rqlite_test_password"
WORKDIR="/tmp/opencode"
SECRET_FILE="$WORKDIR/stress-rqlite-secret"
STATS_FILE="$WORKDIR/stress-stats.txt"
INSPECT_FILE="$WORKDIR/stress-inspect.json"
SAMPLER_PID=""

db_password() {
  cat "$SECRET_FILE"
}

cleanup() {
  if [ -n "$SAMPLER_PID" ]; then
    kill "$SAMPLER_PID" 2>/dev/null || true
  fi
  podman rm -f "$NAME" >/dev/null 2>&1 || true
  podman rm -f "$DB_CLONE" >/dev/null 2>&1 || true
  podman network rm "$NETWORK" >/dev/null 2>&1 || true
  podman secret rm "$SECRET_NAME" >/dev/null 2>&1 || true
  rm -f "$SECRET_FILE"
}
trap cleanup EXIT

mkdir -p "$WORKDIR"
umask 077

echo "== Extraer secreto de $DB_ORIGINAL (solo lectura, sin imprimirlo)"
podman exec "$DB_ORIGINAL" cat /rqlite/file/.rqlite-password > "$SECRET_FILE"
chmod 600 "$SECRET_FILE"
podman secret rm "$SECRET_NAME" >/dev/null 2>&1 || true
podman secret create "$SECRET_NAME" "$SECRET_FILE" >/dev/null

echo "== Build de la imagen de Usuarios (scratch, non-root)"
podman build --pull=never -t "$IMAGE" -f Containerfile .

echo "== Red bridge dedicada $NETWORK y clon fresco de la DB"
podman rm -f "$NAME" "$DB_CLONE" >/dev/null 2>&1 || true
podman network rm "$NETWORK" >/dev/null 2>&1 || true
podman network create "$NETWORK" >/dev/null
podman run -d --name "$DB_CLONE" --pull=never \
  --network=$NETWORK \
  --publish=127.0.0.1:$DB_CLONE_PORT:4001 \
  --env=RQLITE_PASSWORD="$(db_password)" \
  "$DB_IMAGE" >/dev/null

DB_OK=0
for i in $(seq 1 30); do
  if curl -fsS -m 2 -u "SQlite:$(db_password)" "http://127.0.0.1:$DB_CLONE_PORT/status" >/dev/null 2>&1; then
    DB_OK=1
    break
  fi
  sleep 1
done
if [ "$DB_OK" != "1" ]; then
  echo "ERROR: el clon de la DB no respondio en 30s" >&2
  podman logs --tail 40 "$DB_CLONE" >&2 || true
  exit 1
fi

echo "Aplicar migraciones 001+002+003 en el clon"
RQLITE_URL=http://127.0.0.1:$DB_CLONE_PORT RQLITE_USER=SQlite RQLITE_PASSWORD="$(db_password)" python3 simulation/apply_db_container.py

echo "Versiones de migracion en el clon:"
curl -fsS -m 3 -u "SQlite:$(db_password)" -H 'Content-Type: application/json' \
  -X POST http://127.0.0.1:$DB_CLONE_PORT/db/query \
  -d '[["SELECT version FROM schema_migration ORDER BY version"]]'
echo

DB_IP="$(podman inspect --format '{{(index .NetworkSettings.Networks "nullstore-stress-net").IPAddress}}' "$DB_CLONE")"
if [ -z "$DB_IP" ] || [ "$DB_IP" = "<no value>" ]; then
  echo "ERROR: no se obtuvo la IP del clon en $NETWORK" >&2
  exit 1
fi
echo "DB clon en $NETWORK: $DB_CLONE -> $DB_IP:4001"

echo "== Levantar contenedor de Usuarios (endurecido, solo loopback)"
podman run -d --name "$NAME" --pull=never \
  --network=$NETWORK \
  --read-only \
  --cap-drop=ALL \
  --security-opt=no-new-privileges \
  --user=10001:10001 \
  --memory=512m \
  --memory-swap=512m \
  --cpus=2 \
  --pids-limit=128 \
  --publish=127.0.0.1:$PORT:3000 \
  --secret=$SECRET_NAME,target=/run/secrets/rqlite_password,mode=0400 \
  --env=RQLITE_URL=http://$DB_IP:4001 \
  --env=RQLITE_USER=SQlite \
  --env=RQLITE_PASSWORD_FILE=/run/secrets/rqlite_password \
  --env=NULLSTORE_CATALOG_FIXTURES=1 \
  --env=RUST_LOG=nullstore_users=info \
  --env=PORT=3000 \
  "$IMAGE" >/dev/null

echo "== Esperar /health"
HEALTH_OK=0
for i in $(seq 1 30); do
  if curl -fsS -m 2 "http://127.0.0.1:$PORT/health" >/dev/null 2>&1; then
    HEALTH_OK=1
    break
  fi
  sleep 1
done
if [ "$HEALTH_OK" != "1" ]; then
  echo "ERROR: el contenedor de Usuarios no respondio /health" >&2
  podman logs --tail 40 "$NAME" >&2 || true
  exit 1
fi
curl -fsS "http://127.0.0.1:$PORT/health"
echo

podman inspect "$NAME" > "$INSPECT_FILE"
echo "== Postura de seguridad del contenedor de Usuarios"
python3 - "$INSPECT_FILE" <<'PYEOF'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))[0]
cfg = data.get("Config", {})
host = data.get("HostConfig", {})
print("Usuario:", cfg.get("User"))
print("ReadonlyRootfs:", host.get("ReadonlyRootfs"))
print("CapDrop:", host.get("CapDrop"))
print("CapAdd:", host.get("CapAdd"))
print("SecurityOpt:", host.get("SecurityOpt"))
print("Memory bytes:", host.get("Memory"))
print("MemorySwap bytes:", host.get("MemorySwap"))
print("PidsLimit:", host.get("PidsLimit"))
print("NanoCpus:", host.get("NanoCpus"))
print("PortBindings:", host.get("PortBindings"))
print("Privileged:", host.get("Privileged"))
print("Networks:", list(data.get("NetworkSettings", {}).get("Networks", {}).keys()))
PYEOF

echo "== Muestreo de recursos en segundo plano"
: > "$STATS_FILE"
(
  while podman container exists "$NAME" >/dev/null 2>&1; do
    podman stats --no-stream --format '{{.CPUPerc}}|{{.MemUsage}}|{{.MemPerc}}' "$NAME" >> "$STATS_FILE" 2>/dev/null || true
    sleep 1
  done
) &
SAMPLER_PID=$!

echo "== Ejecutar carga"
export RQLITE_TEST_PASSWORD="$(db_password)"
export RQLITE_TEST_URL="http://127.0.0.1:$DB_CLONE_PORT"
export API_BASE="http://127.0.0.1:$PORT"
export STATS_FILE="$STATS_FILE"
export STRESS_SESSIONS="${STRESS_SESSIONS:-0}"
python3 simulation/stress_load.py 2>&1 | tee "$WORKDIR/stress-users-output.txt"

echo "== Errores recientes en logs del contenedor (conteo)"
podman logs "$NAME" 2>&1 | grep -c "ERROR" || true

kill "$SAMPLER_PID" 2>/dev/null || true
SAMPLER_PID=""
echo "== Listo. Artefactos en $WORKDIR (stats, inspect, output)"
