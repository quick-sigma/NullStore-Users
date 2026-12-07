# NullStore Users

API de usuarios, autenticación y sesiones de NullStore, construida con
[Axum 0.8](https://github.com/tokio-rs/axum). Implementa el contrato HTTP de
`docs/hechos-base-datos-y-backend.md` §3 y la suite de QA de `tests/`.

## Stack

| Componente | Versión | Rol |
| --- | --- | --- |
| Rust | edition 2024 | Lenguaje y toolchain |
| [Axum](https://github.com/tokio-rs/axum) | 0.8 | Framework HTTP y router |
| [Tokio](https://tokio.rs) | 1 | Runtime asíncrono |
| [Serde](https://serde.rs) / serde_json | 1 | Serialización JSON |
| [Argon2](https://docs.rs/argon2) | 0.5 | Hash de contraseñas Argon2id |
| sha2 / hmac / sha1 | 0.10 / 0.12 / 0.10 | Hash de tokens, CSRF y TOTP |
| getrandom / base64 | 0.3 / 0.22 | Tokens opacos con CSPRNG |
| [tracing](https://github.com/tokio-rs/tracing) | 0.1 | Logs estructurados |

## Arquitectura

```text
src/
├── main.rs              # Arranque y listener; usa AppState::from_env()
├── lib.rs               # app() con fixtures y app_with_state(state)
├── error.rs             # ApiError + extractor ApiJson endurecido
├── models.rs            # Usuario, sesión, carrito, orden y vistas públicas
├── security.rs          # Argon2id, tokens, CSRF, cookies, TOTP
├── state.rs             # AppState, Config y traits inyectables
├── store.rs             # UserStore + InMemoryStore
├── rqlite.rs            # Adaptador rqlite de UserStore (HTTP)
└── routes/
    ├── auth.rs          # Registro, login, sesiones, reset y verificación
    ├── admin.rs         # Login TOTP, step-up, recuperación y roles
    ├── cart.rs          # Carrito privado y merge
    ├── orders.rs        # Checkout, consulta privada y tracking
    ├── health.rs        # GET /health
    └── support.rs       # Sesión, CSRF, auditoría y respuestas
```

### Estado inyectable (issue #20)

`AppState` depende de traits, no de implementaciones:

| Frontera | Trait | Implementación por defecto |
| --- | --- | --- |
| Persistencia | `UserStore` | `RqliteStore` si `RQLITE_*` está completo; si no, `InMemoryStore` |
| Reloj | `Clock` | `SystemClock` |
| Entropía/tokens | `TokenSource` | `SystemTokens` (CSPRNG) |
| Email | `EmailSender` | `LoggingEmailSender` / `InMemoryEmailSender` |
| Catálogo | `CatalogClient` | `EmptyCatalog` / `InMemoryCatalog` |

- `app()` → router con fixtures deterministas. Es el constructor de la suite de
  contrato y **no debe usarse en producción**.
- `app_with_state(state)` → router con estado inyectado.
- `AppState::from_env()` → constructor del binario: sin cuentas de prueba, sin
  catálogo y con secretos leídos del entorno.

La persistencia real usa el adaptador rqlite de `UserStore` (`src/rqlite.rs`); las operaciones concurrentes son atómicas en la base. El esquema y
las invariantes viven en `migrations/` y en el repositorio de base de datos.

## Endpoints

| Método | Ruta | Autenticación | Descripción |
| --- | --- | --- | --- |
| GET | `/health` | Pública | Estado del servicio |
| POST | `/auth/register` | Pública | Crea cliente `pending` y envía verificación |
| POST | `/auth/email/verify` | Token de un solo uso | Activa la cuenta |
| POST | `/auth/login` | Pública | Login de cliente; sesión opaca sin TOTP |
| POST | `/auth/logout` | Sesión | Revoca la sesión actual (204) |
| GET | `/auth/me` | Sesión | Usuario, roles, permisos y CSRF rotado |
| POST | `/auth/password/forgot` | Pública | 202 siempre, sin enumerar cuentas |
| POST | `/auth/password/reset` | Token de un solo uso | Cambia contraseña y revoca sesiones |
| GET | `/auth/sessions` | Sesión | Lista sesiones activas |
| DELETE | `/auth/sessions/{id}` | Sesión + CSRF | Revoca una sesión propia |
| POST | `/admin/auth/login` | Staff | Password correcta → `mfa_required` |
| POST | `/admin/auth/mfa/verify` | Challenge TOTP | Crea sesión admin |
| POST | `/admin/auth/step-up` | Admin + CSRF | Reautentica password + TOTP |
| POST | `/admin/recovery` | Llave maestra | Crea solicitud `pending` de 24 h; no crea sesión |
| POST | `/admin/users/{id}/roles` | Staff con `users:manage` + step-up + CSRF | Acción sensible auditada |
| GET | `/cart` | Cliente | Carrito del usuario |
| POST | `/cart/items` | Cliente + CSRF | Agrega o incrementa un ítem |
| PATCH | `/cart/items/{id}` | Cliente + CSRF | Cambia cantidad (`qty > 0`) |
| DELETE | `/cart/items/{id}` | Cliente + CSRF | Quita un ítem |
| POST | `/cart/merge` | Cliente + CSRF | Suma por SKU, capa por stock y reporta ajustes |
| POST | `/orders` | Pública o sesión | Checkout invitado o registrado; devuelve token de tracking |
| GET | `/orders/{public_id}` | Dueño o admin | Consulta privada |
| GET | `/orders/track/{token}` | Token público | Seguimiento de la orden |

### Contrato de seguridad

- **Sesión opaca:** token aleatorio de 32 bytes; el servidor guarda solo su
  SHA-256. Cookies `__Host-ns_session` (cliente) y `__Host-ns_admin` (admin)
  con `HttpOnly; Secure; SameSite=Lax`.
- **Argon2id:** contraseñas y fixtures con PHC string; nunca se serializa el hash.
- **CSRF:** header `x-csrf-token`. Se exige en mutaciones autenticadas por cookie
  (carrito, sesiones, step-up, roles y checkout con sesión). `POST /auth/logout`
  se exime porque solo revoca la sesión portadora.
- **Errores:** sobre JSON `{"code":"...","message":"..."}` con status estable
  (400, 401, 403, 404, 409, 413, 415, 422, 429, 500).
- **Duplicados JSON:** claves repetidas → 422; JSON malformado → 400.
- **Rate limit:** 5 fallos de login por email + IP en 15 minutos → 429.
- **Idempotencia:** `Idempotency-Key` en `POST /orders` y `merge_id` en
  `POST /cart/merge`; el reintento devuelve la misma respuesta.
- **Tracking:** token CSPRNG; se guarda solo SHA-256 y se devuelve una vez.
- **Auditoría:** registro, login, logout, reset, sesiones, MFA, step-up,
  recuperación y cambios de rol.

## Fixtures de contrato

`app()` crea estas cuentas con la contraseña
`fixture-password-not-real-9X`:

| Email | Tipo | Roles |
| --- | --- | --- |
| `cliente@example.com` | customer | customer |
| `invitado@example.com` | customer | customer |
| `admin@example.com` | staff | admin |
| `owner@example.com` | staff | owner |

- Catálogo: productos 1–12, stock 100, precios conocidos.
- TOTP admin de fixtures: `00112233445566778899aabbccddeeff00112233` (solo tests).
- Llave de recuperación del owner: `fixture-owner-recovery-key-not-real` (solo tests).

## Ejecutar

```bash
cargo run
```

Escucha en `http://0.0.0.0:3000`. Variables:

| Variable | Uso |
| --- | --- |
| `PORT` | Puerto del listener (default `3000`) |
| `RUST_LOG` | Filtro de logs (default `nullstore_users=info`) |
| `NULLSTORE_ADMIN_TOTP_SECRET_HEX` | Secreto TOTP del admin, hexadecimal |
| `NULLSTORE_OWNER_RECOVERY_KEY_SHA256` | SHA-256 de la llave maestra del owner |
| `RQLITE_URL, RQLITE_USER, RQLITE_PASSWORD` | Conexión al adaptador rqlite (ver `.env.example`); sin ellas se usa memoria |

Sin `NULLSTORE_ADMIN_TOTP_SECRET_HEX` el MFA admin no acepta códigos; sin
`NULLSTORE_OWNER_RECOVERY_KEY_SHA256` la recuperación del owner queda deshabilitada.

## CI

El workflow de GitHub Actions está en [ci/github-actions.yml](ci/github-actions.yml).
Incluye formato, lint, `cargo nextest`, `cargo audit`, `cargo deny`, simulación,
cobertura y mutación manual. Para activarlo, cópialo a
`.github/workflows/ci.yml` con un token que tenga el scope `workflow`.

## Pruebas

```bash
cargo nextest run --no-fail-fast   # 63 tests
cargo test --no-fail-fast          # alternativa sin nextest
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo audit
cargo deny check
./scripts/mutation.sh             # mutación manual, costosa
```

| Suite | Tests | Cobertura |
| --- | --- | --- |
| `health_contract` | 11 | Router Axum, `/health`, 404/405/HEAD |
| `api_contract` | 19 | Auth, carrito, órdenes y seguridad |
| `endpoints_contract` | 15 | Fronteras de sesión por endpoint |
| `protocol_contract` | 10 | JSON, content-type, tamaño, métodos |
| `implementation_contract` | 7 | Flujos felices, merge, idempotencia, TOTP, reset, reloj |
| Unitario `health.rs` | 1 | Contrato mínimo |

La simulación de base de datos sigue disponible:

```bash
python3 simulation/simulate_db.py
```

## Documentación

- Contrato y hechos: [docs/hechos-base-datos-y-backend.md](docs/hechos-base-datos-y-backend.md)
- Decisión de autenticación: [docs/decision-autenticacion.md](docs/decision-autenticacion.md)
- Modelo de datos: [docs/modelo-datos-nullstore.md](docs/modelo-datos-nullstore.md)
- Matriz de riesgo: [docs/matriz-riesgo-autenticacion.md](docs/matriz-riesgo-autenticacion.md)
- Base de datos rqlite: [docs/base-de-datos.md](docs/base-de-datos.md)
- Stress de contenedor: [docs/stress-contenedor-usuarios.md](docs/stress-contenedor-usuarios.md)
- Curva de escalado: [docs/curva-escalado.md](docs/curva-escalado.md)
- Estrategia de escalado: [docs/estrategia-escalado.md](docs/estrategia-escalado.md)
- Optimizacion 1000 usuarios: [docs/optimizacion-1000-usuarios.md](docs/optimizacion-1000-usuarios.md)
- Plan de QA: [tests/QA_PLAN.md](tests/QA_PLAN.md)
- Actualización de seguridad: [docs/actualizacion-seguridad-2026-12.md](docs/actualizacion-seguridad-2026-12.md)
