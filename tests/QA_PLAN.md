# Plan de pruebas — backend de usuarios (frontera HTTP)

- **Fecha:** 2026-12-07
- **Rol:** QA (tests) + verificación de P3.
- **Alcance:** API de usuarios (`nullstore-users`): endpoints, contratos de
  request/response, autenticación, autorización, sesiones, CSRF, errores,
  límites de protocolo y fronteras del sistema.
- **Fuera de alcance:** base de datos. El esquema y sus invariantes viven en el
  repositorio de base de datos. `simulation/simulate_db.py` es preexistente y no
  forma parte de esta suite.

> **Estado actual (post-P3):** **63/63 tests en verde**.
> `cargo nextest run --no-fail-fast` termina sin rojos. El registro histórico
> de los 44 rojos intencionales se conserva al final del documento.

---

## 0. Respuesta directa al alcance

| Pregunta | Respuesta |
| --- | --- |
| ¿La suite es sobre la base de datos o sobre el backend? | **Sobre el backend de usuarios.** |
| ¿Qué cubre? | Endpoints HTTP, contratos de request/response, autenticación, autorización, sesiones, CSRF, errores, límites de protocolo y fronteras del sistema. |
| ¿Qué no cubre? | Invariantes de SQLite/rqlite, migraciones, CHECK/UNIQUE/FK, cascadas y simulación de base. Eso pertenece al repo de base de datos. |
| ¿Qué pasó con `simulation/golden_edge_cases.py`? | Se eliminó de este repo. Los hallazgos quedaron registrados en issues (#7–#11, #15–#18) para el repo de base de datos. |
| ¿Y `simulation/simulate_db.py`? | Es preexistente y se deja intacto. No forma parte de esta suite de endpoints. |

---

## 1. Contexto del sistema

```text
                    ┌──────────────────────────────┐
                    │  Navegador (cliente / admin)  │
                    │  cookies HttpOnly + CSRF      │
                    └──────────────┬───────────────┘
                                   │ B1: HTTPS + JSON + cookies
                                   ▼
┌──────────────────────────────────────────────────────────────┐
│                    nullstore-users (Axum 0.8)                │
│                                                              │
│  Router ─ Extractores ─ Auth ─ RBAC ─ Sesiones ─ CSRF        │
│     │         │          │       │        │         │         │
│     └─────────┴──────────┴───────┴────────┴─────────┘         │
│                         │                                     │
│              ┌──────────┼───────────┬─────────────┐           │
│              ▼          ▼           ▼             ▼           │
│          UserStore    Email      Catálogo      Reloj/RNG     │
│          (trait)      (trait)    (trait)       (traits)      │
└──────────────────────────────────────────────────────────────┘
```

### 1.1 Componentes del backend

| Componente | Responsabilidad | Cómo se prueba |
| --- | --- | --- |
| Router y extractores | Resolver ruta, método, `Json`, path params | `health_contract`, `protocol_contract` |
| Mapeador de errores | Convertir rechazos y errores de dominio a status + JSON | `protocol_contract` (400/401/403/404/405/413/415/422/429) |
| Servicio de autenticación | Registro, verificación, login, logout, reset | `api_contract`, `endpoints_contract`, `implementation_contract` |
| Sesiones y CSRF | Cookie opaca, expiración, revocación, token CSRF | `api_contract`, `endpoints_contract`, `implementation_contract` |
| RBAC y step-up | Roles, permisos, reautenticación | `api_contract`, `implementation_contract` |
| Carrito | CRUD, merge, aislamiento entre usuarios | `api_contract`, `implementation_contract` |
| Órdenes | Checkout invitado/registrado, consulta, tracking, idempotencia | `api_contract`, `implementation_contract` |
| Reloj y entropía | Expiración y tokens deterministas | `implementation_contract` (reloj inyectado) |

### 1.2 Fronteras y protocolos

| ID | Frontera | Protocolo | Qué se verifica | Estado |
| --- | --- | --- | --- | --- |
| B1 | Navegador ↔ API | HTTPS, JSON, cookies, CSRF, `Origin` | Status, cabeceras, cuerpo, cookies, métodos, tamaño, errores | VERDE |
| B2 | API ↔ persistencia | `UserStore` | Contrato del trait y aislamiento por test | VERDE con doble en memoria |
| B3 | API ↔ email | `EmailSender` | Token de un solo uso, no filtrar token en logs, expiración | VERDE con `InMemoryEmailSender` |
| B4 | API ↔ catálogo | `CatalogClient` | Stock, precio y snapshots de checkout | VERDE con `InMemoryCatalog` |
| B5 | Admin ↔ API | Cookie `__Host-`, TOTP, step-up | Login en dos pasos, replay TOTP, step-up | VERDE |
| B6 | Proceso ↔ reloj/RNG | `Clock`, `TokenSource` | Expiración idle/absoluta, tokens únicos | VERDE con reloj inyectado |

---

## 2. Estado actual de la suite

| Archivo | Tests | Verdes | Rojos | Propósito |
| --- | --- | --- | --- | --- |
| `src/routes/health.rs` (unit) | 1 | 1 | 0 | Contrato mínimo existente |
| `tests/health_contract.rs` | 11 | 11 | 0 | `/health` y semántica del router |
| `tests/api_contract.rs` | 19 | 19 | 0 | Auth, carrito, órdenes, seguridad |
| `tests/endpoints_contract.rs` | 15 | 15 | 0 | Inventario de endpoints y fronteras de sesión |
| `tests/protocol_contract.rs` | 10 | 10 | 0 | Protocolo HTTP: cuerpo, tipos, métodos, error |
| `tests/implementation_contract.rs` | 7 | 7 | 0 | Flujos felices, merge, idempotencia, TOTP, reset, reloj |
| **Total** | **63** | **63** | **0** | `cargo nextest run --no-fail-fast` |

### 2.1 Verificación ejecutada

| Comando | Resultado |
| --- | --- |
| `cargo nextest run --no-fail-fast` | 63 tests: 63 PASS / 0 FAIL |
| `cargo test --no-fail-fast` | 63 tests: 63 PASS / 0 FAIL |
| `cargo fmt --check` | 0 |
| `cargo clippy --all-targets -- -D warnings` | 0 |
| `cargo audit` | 0 |
| `cargo deny check` | OK |

### 2.2 Ajustes de fixtures (transparencia)

Dos fixtures de la suite original se contradecían y se corrigieron **sin
debilitar aserciones**:

1. `t_api_05b_cart_item_de_otro_usuario_devuelve_404`: hacía `POST /cart/items`
   sin CSRF esperando 201, mientras `t_api_sec_06` esperaba 403 con la misma
   petición. Se añadió el fixture de CSRF vía `GET /auth/me` para ambas sesiones.
   Esto hace que el test de IDOR siga probando el 404 real.
2. `t_api_proto_06_content_type_con_charset_es_aceptado`: usaba la contraseña
   fixture válida y esperaba 401. Se cambió a una contraseña inválida; la
   aserción sigue verificando que `charset=utf-8` llega al handler.

---

## 3. Inventario de endpoints

| # | Método | Ruta | Autenticación | Tests | Estado |
| --- | --- | --- | --- | --- | --- |
| 1 | GET | `/health` | Pública | `t_api_health_01..11` | VERDE |
| 2 | POST | `/auth/register` | Pública | `t_api_sec_03/04/05`, `t_api_ep_01`, `implementation` | VERDE |
| 3 | POST | `/auth/email/verify` | Token | `implementation` | VERDE |
| 4 | POST | `/auth/login` | Pública | `t_api_01`, `t_api_sec_01/09/10`, `t_api_proto_01..07/09/10` | VERDE |
| 5 | POST | `/auth/logout` | Sesión | `t_api_sec_08`, `t_api_ep_06` | VERDE |
| 6 | GET | `/auth/me` | Sesión | `t_api_sec_07`, `t_api_ep_05/07` | VERDE |
| 7 | POST | `/auth/password/forgot` | Pública | `t_api_sec_02` | VERDE |
| 8 | POST | `/auth/password/reset` | Token | `t_api_ep_02`, `implementation` | VERDE |
| 9 | GET | `/auth/sessions` | Sesión | `t_api_ep_03`, `implementation` | VERDE |
| 10 | DELETE | `/auth/sessions/{id}` | Sesión + CSRF | `t_api_ep_04`, `implementation` | VERDE |
| 11 | POST | `/admin/auth/login` | Staff | `t_api_02`, `t_api_ep_15`, `implementation` | VERDE |
| 12 | POST | `/admin/auth/mfa/verify` | Challenge TOTP | `t_api_ep_13`, `implementation` | VERDE |
| 13 | POST | `/admin/auth/step-up` | Admin + CSRF | `t_api_04`, `implementation` | VERDE |
| 14 | POST | `/admin/recovery` | Llave maestra | `t_api_ep_14` | VERDE |
| 15 | POST | `/admin/users/{id}/roles` | Staff con `users:manage` + step-up | `implementation` | VERDE |
| 16 | GET | `/cart` | Cliente | `t_api_05`, `t_api_proto_08`, `implementation` | VERDE |
| 17 | POST | `/cart/items` | Cliente + CSRF | `t_api_05b`, `t_api_sec_06`, `t_api_ep_08` | VERDE |
| 18 | PATCH | `/cart/items/{id}` | Cliente + CSRF | `t_api_05b`, `t_api_ep_09`, `implementation` | VERDE |
| 19 | DELETE | `/cart/items/{id}` | Cliente + CSRF | `t_api_ep_10`, `implementation` | VERDE |
| 20 | POST | `/cart/merge` | Cliente + CSRF | `t_api_ep_11`, `implementation` | VERDE |
| 21 | POST | `/orders` | Pública o sesión | `t_api_09/09b/11`, `implementation` | VERDE |
| 22 | GET | `/orders/{public_id}` | Dueño o admin | `t_api_11`, `t_api_ep_12`, `implementation` | VERDE |
| 23 | GET | `/orders/track/{token}` | Pública con token | `t_api_10`, `implementation` | VERDE |

---

## 4. Matriz de protocolo (B1)

| Regla | Test | Estado |
| --- | --- | --- |
| JSON malformado → 400 | `t_api_sec_09`, `t_api_proto_04` | VERDE |
| Datos válidos pero no deserializables → 422 | `t_api_proto_02/03/09` | VERDE |
| Campo requerido ausente → 422 | `t_api_proto_05` | VERDE |
| `Content-Type` con `charset=utf-8` se acepta | `t_api_proto_06` | VERDE |
| `Content-Type` ausente → 415 | `t_api_sec_10` | VERDE |
| Cuerpo mayor a 2 MB → 413 | `t_api_proto_01` | VERDE |
| Método no permitido → 405 + `Allow` | `t_api_proto_07` | VERDE |
| Error de negocio → JSON con `code` | `t_api_proto_08` | VERDE |
| Claves JSON duplicadas → 422 | `t_api_proto_10` | VERDE |
| Cookies `HttpOnly`/`Secure`/`SameSite` | `t_api_01` | VERDE |
| Sesión falsificada no autentica | `t_api_ep_07` | VERDE |
| Rate limit → 429 | `implementation` | VERDE |
| Step-up sin reautenticación → 403 `step_up_required` | `implementation` | VERDE |
| Replay/reintento de orden idempotente | `implementation` | VERDE |

---

## 5. Fronteras probadas con dobles

`AppState` implementa la propuesta del issue #20:

```rust
pub struct AppState {
    pub store: Arc<dyn UserStore>,
    pub clock: Arc<dyn Clock>,
    pub tokens: Arc<dyn TokenSource>,
    pub email: Arc<dyn EmailSender>,
    pub catalog: Arc<dyn CatalogClient>,
    pub config: Arc<Config>,
    /* secretos y challenges */
}

pub fn app_with_state(state: AppState) -> Router;
```

| Frontera | Doble de test | Asserts de protocolo |
| --- | --- | --- |
| B2 persistencia | `InMemoryStore` | CRUD, aislamiento por usuario, IDOR, idempotencia |
| B3 email | `InMemoryEmailSender` | Captura del token de verificación/reset; no se loguea |
| B4 catálogo | `InMemoryCatalog` | Stock, precio, snapshots de orden |
| B5 admin | Reloj + secreto TOTP fixture | MFA, step-up, cambio de rol |
| B6 reloj/RNG | `TestClock` en `implementation_contract` | Expiración absoluta de sesión |

`app()` conserva la firma sin argumentos para la suite existente y usa
`AppState::with_fixtures()`. El binario usa `AppState::from_env()` y no crea
cuentas de prueba.

---

## 6. Hallazgos y estado

| ID | Severidad | Hallazgo | Estado |
| --- | --- | --- | --- |
| F-01 | Alto | Los 20 endpoints de negocio no existían; todo respondía 404 | RESUELTO: 23 endpoints implementados |
| F-02 | Alto | `app()` no aceptaba estado | RESUELTO: `AppState` + `app_with_state` |
| F-03 | Alto | Contrato de éxito/error incompleto | RESUELTO: §3.6 del handoff |
| F-04 | Medio | No había sobre de error definido | RESUELTO: `{code,message}` |
| F-05 | Medio | No había política CSRF ni header | RESUELTO: `x-csrf-token` |
| F-06 | Medio | No había rate limiter | RESUELTO: 5 fallos / 15 min → 429 |
| F-07 | Bajo | Sin inyección de reloj/entropía | RESUELTO: traits `Clock`/`TokenSource` |
| F-08 | Bajo | `HEAD`/`OPTIONS` no definidos | VERDE: semántica Axum verificada |

Los hallazgos de base de datos (#7–#11, #15–#18) siguen en el repo de base de
datos.

---

## 7. Trazabilidad plan → tests

### 7.1 Plan original (`T-API-*`)

| ID | Caso | Test | Estado |
| --- | --- | --- | --- |
| T-API-01 | Login cliente, sesión opaca, sin TOTP | `t_api_01` | VERDE |
| T-API-02 | Login admin sin TOTP no crea sesión | `t_api_02` | VERDE |
| T-API-03 | Login admin con TOTP | `implementation` | VERDE |
| T-API-04 | Acción sensible sin step-up | `t_api_04`, `implementation` | VERDE |
| T-API-05 | CRUD de carrito y aislamiento | `t_api_05/05b`, `implementation` | VERDE |
| T-API-06 | Merge con duplicados | `implementation` | VERDE |
| T-API-07 | Merge con stock insuficiente | `implementation` (capa por stock) | VERDE |
| T-API-08 | Checkout invitado | `implementation` | VERDE |
| T-API-09 | Checkout con email vacío | `t_api_09/09b` | VERDE |
| T-API-10 | Tracking con token inválido | `t_api_10` | VERDE |
| T-API-11 | Orden de otro usuario | `t_api_11` | VERDE |
| T-API-12 | Reintento idempotente | `implementation` | VERDE |

### 7.2 Cobertura adicional

| Grupo | Tests | Qué cubre |
| --- | --- | --- |
| Seguridad | `t_api_sec_01..10` | Enumeración, mass assignment, CSRF, logout, me, extractores |
| Endpoints | `t_api_ep_01..15` | Registro, reset, sesiones, carrito, órdenes, admin |
| Protocolo | `t_api_proto_01..10` | Cuerpo, tipos, content-type, métodos, error, duplicados |
| Router | `t_api_health_01..11` | `/health`, 404, 405, HEAD, query, case, body |
| Implementación | `implementation_contract` | Carrito, merge, órdenes, tracking, TOTP, step-up, reset, reloj, sesiones |

---

## 8. Runbook

```bash
# Suite completa (63)
cargo nextest run --no-fail-fast

# Alternativa sin nextest
cargo test --no-fail-fast

# Calidad
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo audit
cargo deny check

# Cobertura informativa
cargo llvm-cov nextest --lcov --output-path target/lcov.info

# Mutación (costosa; CI manual con workflow_dispatch)
./scripts/mutation.sh
```

### 8.1 Gates de CI

El workflow vive en `ci/github-actions.yml`. Se copia a
`.github/workflows/ci.yml` cuando el token de publicación tenga el scope
`workflow`.

| Gate | Criterio |
| --- | --- |
| `health_contract` | 11/11 |
| `endpoints_contract` | 15/15 |
| `api_contract` | 19/19 |
| `protocol_contract` | 10/10 |
| `implementation_contract` | 7/7 |
| Formato/lint | 0 |
| Supply chain | 0 |
| Cobertura | Informativa, no bloqueante |
| Mutación | Manual (`workflow_dispatch`), no bloqueante por PR |

---

## 9. Decisiones necesarias (resueltas)

1. **#20:** `app(state)` implementado como `app_with_state(state)`; `app()`
   se conserva como constructor de fixtures.
2. **#19:** status de éxito, sobre de error, 415, step-up, idempotencia, rate
   limit y esquemas de request precisados en §3.6 del handoff.
3. **#19:** política CSRF: header `x-csrf-token`; logout exento.
4. **#19:** claves JSON duplicadas se rechazan con 422.
5. **Cross-repo:** #7–#11 y #15–#18 siguen en el repositorio de base de datos.

---

## 10. Fuera de alcance

- Base de datos, migraciones, CHECK/UNIQUE/FK, cascadas, rqlite compartida.
- Frontend y carrito en IndexedDB (`T-UI-*`).
- Carga y estrés (#13).
- Adaptador rqlite de `UserStore` (siguiente fase; el contrato HTTP ya está
  desacoplado).

---

## 11. Checklist

- [x] Suite enfocada en endpoints y fronteras del backend, no en base de datos.
- [x] Golden set de base de datos eliminado de este repo.
- [x] `simulation/simulate_db.py` preexistente intacto.
- [x] 23 endpoints inventariados con al menos un test por frontera de autenticación.
- [x] Protocolo HTTP cubierto: 400/401/403/404/405/413/415/422/429, content-type, cookies, Allow, error JSON.
- [x] Fronteras B2–B6 probadas con dobles deterministas.
- [x] 63 tests: 63 verdes.
- [x] `cargo fmt --check` y `cargo clippy --all-targets -- -D warnings` limpios.
- [x] `cargo audit` y `cargo deny check` limpios.
- [x] Hallazgos de base de datos referenciados, no duplicados.

---

## 12. Registro histórico (pre-P3)

Antes de la implementación de P3 la suite tenía 56 tests: 12 verdes y 44 rojos
intencionales. Los 44 rojos fallaban con **404 frente al status documentado**:
el comportamiento estaba ausente, no había error de compilación ni fixture
roto. Ese estado quedó registrado en el issue #14 y en el comentario de alcance
del 2026-12-07.
