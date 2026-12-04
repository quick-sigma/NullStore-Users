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
