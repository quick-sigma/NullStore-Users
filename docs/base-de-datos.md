# Base de datos de NullStore Users

## Motor y despliegue

| Dato | Valor |
|---|---|
| Motor | SQLite sobre **rqlite** |
| Contenedor | `nullstore-rqlite` (Podman) — única instancia |
| URL | `http://127.0.0.1:4001` |
| Usuario | `SQlite` |
| Auth | HTTP Basic Auth |
| Volumen | ext4, configurado con `RQLITE_DATA_DIR` |
| Límite | 512 MB |
| Foreign keys | Activas (`rqlited -fk`) |

El catálogo (repo `Database`) comparte la misma instancia con tablas distintas. Si en el
futuro se separan, `user_id`, `product_id` y `variant_id` pasan a ser referencias lógicas
validadas por API.

## Cómo conectarse

La contraseña está en `.env` (ignorado por git) o en el volumen:

```bash
podman exec nullstore-rqlite cat /rqlite/file/.rqlite-password
```

API (JSON, Basic Auth):

```bash
source .env
curl -s -u "$RQLITE_USER:$RQLITE_PASSWORD" -XPOST "$RQLITE_URL/db/query" \
  -H 'Content-Type: application/json' \
  -d '[["SELECT id, email FROM app_user WHERE email = ?", "user1@example.com"]]'
```

- `POST /db/query` → lecturas (`?level=none` para lectura local sin round-trip al líder).
- `POST /db/execute` → escrituras (`?transaction` para lotes atómicos).
- Parámetros: `[["SQL con ?", arg1, arg2]]`.

## Esquema y propiedad

| Migración | Dueño | Contenido |
|---|---|---|
| `migrations/001_auth.sql` | Usuarios | identidad, roles, sesiones, TOTP, recuperación, auditoría |
| `simulation/schema/002_cart_order.sql` | backend | carrito privado, órdenes, ítems e historial |
| `migrations/003_idempotency.sql` | Usuarios | claves de idempotencia (checkout y merge) |

Invariantes documentadas: `docs/hechos-base-datos-y-backend.md` (DB-01 … DB-20).
Validación independiente: 43/43 PASS (issue #12 del repo de Usuarios).

## Aplicar migraciones

```bash
python3 - <<'PY'
import json, re
stmts = []
for p in ("migrations/001_auth.sql", "simulation/schema/002_cart_order.sql", "migrations/003_idempotency.sql"):
    sql = re.sub(r"--.*", "", open(p).read())
    stmts += [s.strip() for s in sql.split(";") if s.strip() and not s.strip().upper().startswith("PRAGMA")]
json.dump(stmts, open("/tmp/users-schema.json", "w"))
PY
curl -u "$RQLITE_USER:$RQLITE_PASSWORD" -XPOST "$RQLITE_URL/db/execute?transaction" \
  -H 'Content-Type: application/json' --data @/tmp/users-schema.json
```

## Cómo implementar group commit

**Por qué**: SQLite tiene un solo escritor. Si cada petición abre su transacción, las
escrituras se serializan una a una y la cola dispara la p99. El group commit agrupa N
operaciones en una sola transacción.

**Patrón** (cola en proceso + escritor único):

1. Cada request encola sus sentencias en un canal con un `ack`.
2. Una tarea escritora acumula hasta `N` operaciones o `T` milisegundos (lo que ocurra
   primero).
3. Ejecuta **un solo** `POST /db/execute?transaction` con todas las sentencias.
4. Tras el commit, responde el `ack` a cada operación (éxito o error).
5. El canal acotado da backpressure; el cliente espera el `ack`, nunca el envío.

```rust
// Escritor único con group commit (Tokio)
let (tx, mut rx) = tokio::sync::mpsc::channel::<WriteOp>(4096);
tokio::spawn(async move {
    while let Some(first) = rx.recv().await {
        let mut batch = vec![first];
        let flush = tokio::time::sleep(std::time::Duration::from_millis(5));
        tokio::pin!(flush);
        loop {
            tokio::select! {
                maybe = rx.recv() => match maybe {
                    Some(op) => { batch.push(op); if batch.len() >= 64 { break; } }
                    None => break,
                },
                _ = &mut flush => break,
            }
        }
        let statements: Vec<_> = batch.iter().flat_map(|op| op.statements()).collect();
        let result = post_execute_transaction(&statements).await; // 1 transacción
        for op in batch { op.ack(result.clone()); }
    }
});
```

**Recomendaciones**:

- Lote de 64 operaciones o 5 ms (medido como el mejor punto).
- Idempotencia por operación (clave única) antes de reintentar.
- No mezclar lecturas en el lote; solo escrituras.
- Contadores agregables (vistas, `last_seen_at`) pueden agruparse por clave y escribirse
  una sola vez por lote.

**Efecto medido** (benchmark de catálogo, SQLite): a 1000 conexiones, p99 pasó de
**1.070 ms a 428 ms** y el RPS de 15.218 a 19.858.

## Consistencia

- Lecturas de sesión con `level=none`: válidas para datos calientes de corta vida. En un
  clúster pueden leer un estado ligeramente anterior; si eso no es aceptable, usar el
  nivel por defecto.

## Comportamiento medido (benchmark de estrés)

| Conexiones | RPS (ext4) | p50 | p99 | CPU cores | Pico RAM |
|---|---|---|---|---|---|
| 10 | 5.405 | 0,5 ms | 11 ms | 2,58 | 220 MB |
| 100 | 2.694 | 28 ms | 150 ms | 4,92 | 220 MB |
| 1000 | 2.458 | 83 ms | 2.264 ms | 4,89 | 235 MB |

0 errores. En ext4 el limitante es CPU/contención (~5 de 8 cores); en NTFS/FUSE era el
disco. La RAM es un costo fijo (~150-235 MB). Detalle en `Database/docs/auth-benchmark.md`.

## Operación

- No exponer el puerto 4001 a Internet (sin TLS).
- Un solo contenedor escribe el volumen.
- Retención pendiente para `login_attempt` y `audit_log`.