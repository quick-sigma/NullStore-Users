# NullStore Users

Base inicial de la API de usuarios y autenticación de NullStore, construida con [Axum](https://github.com/tokio-rs/axum).

## Stack

| Componente | Versión | Rol |
| --- | --- | --- |
| Rust | edition 2024 | Lenguaje y toolchain |
| [Axum](https://github.com/tokio-rs/axum) | 0.8 | Framework HTTP y router |
| [Tokio](https://tokio.rs) | 1 | Runtime asíncrono |
| [Serde](https://serde.rs) | 1 | Serialización JSON |
| [tracing](https://github.com/tokio-rs/tracing) | 0.1 | Logs estructurados |

## Base de datos

SQLite sobre **rqlite** en `http://127.0.0.1:4001` (contenedor `nullstore-rqlite`), usuario
`SQlite` y Basic Auth. Las credenciales viven en `.env` (ignorado por git).

- Cómo funciona, cómo conectarse, migraciones y **group commit**:
  [docs/base-de-datos.md](docs/base-de-datos.md)
- Esquema: `migrations/001_auth.sql` + `simulation/schema/002_cart_order.sql`.
- Benchmark de estrés: `Database/docs/auth-benchmark.md` (repo hermano).

## Estructura

```text
src/
├── main.rs          # Arranque y listener
├── lib.rs           # Router reutilizable y testable
└── routes/
    ├── mod.rs
    └── health.rs    # GET /health
```

## Ejecutar

```bash
cargo run
```

El servidor escucha por defecto en `http://0.0.0.0:3000`. El puerto se puede cambiar con `PORT`:

```bash
PORT=8080 cargo run
```

Los logs se controlan con `RUST_LOG` (por defecto `nullstore_users=info`):

```bash
RUST_LOG=debug cargo run
```

## Endpoints

| Método | Ruta | Descripción |
| --- | --- | --- |
| GET | `/health` | Estado del servicio |

```json
{
  "status": "ok",
  "service": "nullstore-users",
  "version": "0.1.0"
}
```

## Pruebas

```bash
cargo test
```

## Seguridad y dependencias

Las actualizaciones de seguridad y su justificación se documentan en
[docs/actualizacion-seguridad-2026-12.md](docs/actualizacion-seguridad-2026-12.md).

El diseño de autenticación, los diagramas de flujo y el esquema de base de datos están en
[docs/decision-autenticacion.md](docs/decision-autenticacion.md). Los hechos confirmados
y las decisiones abiertas están en [docs/hechos-diseno-autenticacion.md](docs/hechos-diseno-autenticacion.md).
El modelo unificado de auth, carrito y órdenes está en
[docs/modelo-datos-nullstore.md](docs/modelo-datos-nullstore.md). La comparación de opciones
está en [docs/matriz-riesgo-autenticacion.md](docs/matriz-riesgo-autenticacion.md).

El handoff de base de datos, contrato del backend y plan de tests está en
[docs/hechos-base-datos-y-backend.md](docs/hechos-base-datos-y-backend.md).

La simulación de la base y de los supuestos está en
[simulation/README.md](simulation/README.md). Se ejecuta con:

```bash
python3 simulation/simulate_db.py
```

Verificación local:

```bash
cargo audit
cargo test
```
