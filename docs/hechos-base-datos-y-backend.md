# Hechos de creación de la base de datos y expectativas del backend

- **Fecha:** 2026-12-07
- **Estado:** handoff para implementación y tests.
- **Destinatario:** backend / QA (Cuba).
- **Fuente de verdad:** `migrations/001_auth.sql` y `simulation/schema/002_cart_order.sql`.
- **Simulación:** `python3 simulation/simulate_db.py` → **58 PASS / 0 FAIL**.

## 1. Hechos de la base de datos

### 1.1 Motor y migraciones

| Hecho | Detalle |
| --- | --- |
| Motor | SQLite sobre rqlite |
| Migración 1 | `001_auth`: identidad, roles, sesiones, TOTP, recuperación, auditoría |
| Migración 2 | `002_cart_order`: carrito privado, órdenes, ítems e historial |
| Orden de aplicación | 1 y después 2 |
| Versionado | `schema_migration` con `version` 1 y 2 |
| FKs | `PRAGMA foreign_keys = ON` |

### 1.2 Tablas de autenticación

`app_user`, `role`, `permission`, `role_permission`, `user_role`, `user_session`, `email_token`, `mfa_totp`, `mfa_recovery_code`, `webauthn_credential`, `recovery_key`, `recovery_request`, `login_attempt`, `audit_log`, `schema_migration`.

### 1.3 Tablas de comercio

`user_cart`, `user_cart_item`, `shop_order`, `shop_order_item`, `shop_order_status_history`.

### 1.4 Invariantes que la base ya garantiza

| ID | Invariante |
| --- | --- |
| DB-01 | `app_user.email` es único sin distinguir mayúsculas/minúsculas. |
| DB-02 | `app_user.public_id` es único. |
| DB-03 | `app_user.kind` solo admite `customer` o `staff`. |
| DB-04 | `app_user.status` solo admite `pending`, `active` o `disabled`. |
| DB-05 | `user_session.token_hash` es único. |
| DB-06 | `user_session.kind` solo admite `customer` o `admin`. |
| DB-07 | Solo puede existir un `mfa_totp` por usuario. |
| DB-08 | `recovery_key.key_hash` es único. |
| DB-09 | `recovery_request.status` solo admite `pending`, `approved`, `executed`, `cancelled` o `expired`. |
| DB-10 | `user_cart.user_id` es único: un carrito activo por usuario. |
| DB-11 | `user_cart_item` es único por `cart_id + product_id + variant_id`. |
| DB-12 | `user_cart_item.qty` debe ser mayor que cero. |
| DB-13 | `shop_order.contact_email` es obligatorio y no vacío. |
| DB-14 | `shop_order.status` solo admite `pending`, `paid`, `fulfilled`, `cancelled` o `refunded`. |
| DB-15 | `shop_order.tracking_token_hash` es único. |
| DB-16 | `shop_order_item.qty` debe ser mayor que cero. |
| DB-17 | `shop_order_item.line_total_clp = unit_price_clp * qty`. |
| DB-18 | Borrar un usuario borra su carrito y sus ítems. |
| DB-19 | Borrar un usuario deja la orden con `user_id = NULL` y conserva `contact_email`. |
| DB-20 | `audit_log.actor_user_id` se anula si se borra el actor, pero la fila se conserva. |

### 1.5 Carrito público

- Vive en **IndexedDB**, no en la base.
- Máximo **10 SKUs distintos**.
- Al llegar a 10, el frontend muestra el aviso de registro.
- Es una regla de UX, no un control de seguridad: el usuario puede editar IndexedDB.
- No se envía al servidor hasta login, registro o checkout.
- Al fusionar, el frontend envía los ítems y luego limpia IndexedDB.

### 1.6 Carrito privado

- Un `user_cart` por usuario.
- `user_cart_item` guarda producto, variante, cantidad y posición.
- No aplica el límite de 10: un usuario registrado puede tener más.
- Al borrar el usuario, el carrito y sus ítems se eliminan.

### 1.7 Órdenes

- `shop_order` puede ser de invitado (`user_id NULL`) o de usuario registrado.
- `contact_email` es un snapshot obligatorio para todas las órdenes.
- El checkout invitado **no crea `app_user`**.
- `shop_order_item` guarda snapshots de SKU, nombre, precio y atributos.
- `shop_order_status_history` es append-only.
- El token de seguimiento se guarda solo como hash.
- La dirección de envío se guarda como JSON en fase 1.

## 2. Decisiones cerradas

| ID | Decisión |
| --- | --- |
| D-01 | Carrito público: 10 SKUs distintos. |
| D-02 | Límite por SKU, no por unidades totales. |
| D-03 | Carrito público en IndexedDB. |
| D-04 | Límite validado en frontend; no es control de seguridad. |
| D-05 | Checkout invitado con email. |
| D-06 | `shop_order.contact_email` como snapshot para todas las órdenes. |
| D-07 | Seguimiento con token firmado; sin verificación de email para invitado. |
| D-08 | Fusión: sumar por SKU, capar por stock y limpiar IndexedDB. |
| D-10 | Aviso de registro al llegar a 10. |
| D-11 | Límite por carrito de navegador, no por IP. |
| D-14 | Sin retención de carrito público en servidor. |
| D-15 | Descuentos requieren cuenta; campañas fuera de fase 1. |
| D-16 | Seguimiento por email; cuenta para historial. |
| D-17 | Registrados sin límite práctico de 10. |
| D-18 | Órdenes de invitado se vinculan tras verificar email. |
| D-19 | Dirección de envío como JSON snapshot en fase 1. |

Decisiones abiertas: D-09 (beneficio por registro), D-12 (passkey del owner), D-13 (aprobación de recuperación), D-20 (reserva de stock).

## 3. Expectativas del backend

### 3.1 Autenticación

| Endpoint | Esperado |
| --- | --- |
| `POST /auth/register` | Crea cliente, envía verificación; no crea staff. |
| `POST /auth/login` | Verifica Argon2id; crea sesión opaca de cliente; no pide TOTP. |
| `POST /auth/logout` | Revoca la sesión actual. |
| `GET /auth/me` | Devuelve usuario, roles, permisos y CSRF token. |
| `POST /auth/password/forgot` | Responde 202 siempre; no revela si el email existe. |
| `POST /auth/password/reset` | Token de un solo uso; revoca todas las sesiones. |
| `POST /admin/auth/login` | Solo staff; responde `mfa_required` tras password correcta. |
| `POST /admin/auth/mfa/verify` | Verifica TOTP y crea sesión admin. |
| `POST /admin/auth/step-up` | Reautentica para acciones sensibles. |
| `POST /admin/recovery` | Inicia recuperación del owner con llave maestra; no crea sesión directa. |
| `GET /auth/sessions` | Lista sesiones activas. |
| `DELETE /auth/sessions/{id}` | Revoca una sesión. |

Reglas:

- Cookies `HttpOnly`, `Secure`, `SameSite`.
- Cliente: sin TOTP.
- Admin: TOTP obligatorio.
- Errores de login genéricos.
- Rate limit por IP y cuenta.
- CSRF en mutaciones autenticadas por cookie.
- Toda recuperación y cambio de rol va a `audit_log`.

### 3.2 Carrito privado

| Endpoint | Esperado |
| --- | --- |
| `GET /cart` | Devuelve el carrito del usuario autenticado. |
| `POST /cart/items` | Agrega o actualiza un ítem; valida stock y cantidad. |
| `PATCH /cart/items/{id}` | Cambia cantidad; `qty > 0`. |
| `DELETE /cart/items/{id}` | Quita el ítem. |
| `POST /cart/merge` | Fusiona ítems del carrito público; suma por SKU, capa por stock, devuelve el carrito final. |

Reglas:

- Requiere sesión de cliente.
- No aplica el límite de 10.
- Un usuario no puede ver ni modificar el carrito de otro.
- Si el producto no existe o no tiene stock, responde 409/422.
- El merge es idempotente por ítem cuando se reintenta con el mismo carrito.

### 3.3 Órdenes

| Endpoint | Esperado |
| --- | --- |
| `POST /orders` | Crea orden de invitado o de usuario; calcula totales; devuelve `public_id` y token de seguimiento. |
| `GET /orders/{public_id}` | Consulta la orden; solo el dueño o un admin. |
| `GET /orders/track/{token}` | Consulta pública de seguimiento con token. |

Reglas:

- `contact_email` obligatorio y no vacío.
- Invitado: `user_id = NULL`, no se crea `app_user`.
- Registrado: `user_id` de la sesión y `contact_email` snapshot.
- `shop_order_item` guarda snapshots; no depende del catálogo actual.
- `line_total_clp = unit_price_clp * qty` en fase 1, sin descuentos por línea.
- `total_clp = subtotal_clp + shipping_clp`.
- El token de seguimiento se genera con CSPRNG, se guarda su SHA-256 y se devuelve una sola vez.
- La orden sobrevive al borrado del usuario; `user_id` queda `NULL` y `contact_email` se conserva.
- Cambios de estado se registran en `shop_order_status_history`.

### 3.4 Errores esperados

| Código | Uso |
| --- | --- |
| 400 | JSON malformado o parámetro inválido. |
| 401 | Sin sesión o sesión expirada. |
| 403 | Sesión válida sin permiso, CSRF inválido o step-up requerido. |
| 404 | Recurso inexistente o no visible. |
| 409 | Conflicto de stock, SKU duplicado o estado incompatible. |
| 422 | Validación de campos. |
| 429 | Rate limit. |

### 3.5 Separación de dominios

- `Usuarios` es dueño de las tablas de auth.
- `backend` es dueño de `user_cart`, `user_cart_item`, `shop_order`, `shop_order_item` y `shop_order_status_history`.
- Si comparten rqlite, se pueden declarar FK reales.
- Si están separados, `user_id`, `product_id` y `variant_id` son referencias lógicas y se validan por API.
- `purchase` y `cart_event` quedan como analítica; `shop_order` es la fuente de verdad transaccional.

## 4. Plan de tests para Cuba

### 4.1 Base de datos

| ID | Caso | Esperado |
| --- | --- | --- |
| T-DB-01 | Aplicar migraciones 1 y 2 | 20 tablas y `schema_migration` con 1 y 2. |
| T-DB-02 | Insertar email con distinto case | Falla por unique. |
| T-DB-03 | Insertar `kind` o `status` inválido | Falla por CHECK. |
| T-DB-04 | Duplicar token de sesión | Falla por unique. |
| T-DB-05 | Duplicar TOTP de usuario | Falla por PK. |
| T-DB-06 | Duplicar hash de llave maestra | Falla por unique. |
| T-DB-07 | Dos carritos para el mismo usuario | Falla por unique. |
| T-DB-08 | Duplicar ítem de carrito | Falla por índice único. |
| T-DB-09 | `contact_email` vacío o nulo | Falla por CHECK/NOT NULL. |
| T-DB-10 | `line_total_clp` inconsistente | Falla por CHECK. |
| T-DB-11 | Borrar usuario con carrito | Carrito e ítems desaparecen. |
| T-DB-12 | Borrar usuario con orden | Orden queda con `user_id NULL` y `contact_email` intacto. |
| T-DB-13 | Borrar actor de auditoría | `audit_log` queda con actor NULL. |
| T-DB-14 | `PRAGMA foreign_key_check` | Sin filas. |

### 4.2 API

| ID | Caso | Esperado |
| --- | --- | --- |
| T-API-01 | Registro y login de cliente | Sesión opaca; no pide TOTP. |
| T-API-02 | Login de admin sin TOTP | 401/403; no crea sesión completa. |
| T-API-03 | Login de admin con TOTP | Sesión admin creada. |
| T-API-04 | Acción sensible sin step-up | 403 con `step_up_required`. |
| T-API-05 | CRUD de carrito | Persiste y no cruza usuarios. |
| T-API-06 | Merge con duplicados | Suma y capa por stock. |
| T-API-07 | Merge con stock insuficiente | Capa y reporta ítems ajustados. |
| T-API-08 | Checkout invitado | Crea orden, no crea `app_user`. |
| T-API-09 | Checkout con email vacío | 422. |
| T-API-10 | Tracking con token inválido | 404. |
| T-API-11 | Orden de otro usuario | 404/403. |
| T-API-12 | Reintento de orden | No duplica si se usa idempotency key. |

### 4.3 Frontend

| ID | Caso | Esperado |
| --- | --- | --- |
| T-UI-01 | Agregar 10 SKUs sin cuenta | Permitido. |
| T-UI-02 | Agregar el SKU 11 | Aviso de registro; no agrega. |
| T-UI-03 | Registro o login | Fusiona carrito y limpia IndexedDB. |
| T-UI-04 | Checkout invitado | Pide solo email y muestra link de seguimiento. |
| T-UI-05 | Recargar la página | El carrito público se conserva en IndexedDB. |

## 5. Fixtures sugeridas

- Usuarios: `owner@example.com`, `admin@example.com`, `cliente@example.com`, `invitado@example.com`.
- Roles: owner, admin, manager, editor, customer.
- Catálogo: 12 SKUs con stock conocido; al menos uno con variantes.
- Órdenes: una de invitado, una de registrado, una vinculada tras verificar email.

## 6. Cómo ejecutar la simulación

```bash
python3 simulation/simulate_db.py
```

Salida actual:

```text
RESULTADO: 58 PASS / 0 FAIL
```

## 7. Checklist de handoff

- [ ] Revisar `migrations/001_auth.sql` y `simulation/schema/002_cart_order.sql`.
- [ ] Aplicar ambas migraciones en una base de prueba.
- [ ] Ejecutar `simulation/simulate_db.py`.
- [ ] Implementar los endpoints de la sección 3.
- [ ] Ejecutar los tests T-DB, T-API y T-UI.
- [ ] Reportar diferencias entre lo esperado y lo implementado.
- [ ] No aplicar a producción sin backup.

## 8. Bloqueos y decisiones abiertas

- D-09: beneficio exacto por registrarse.
- D-12: passkey del owner en fase 1 o 2.
- D-13: aprobación de recuperación del owner.
- D-20: reserva de stock al agregar o al pagar.
- El pago en línea queda fuera de la fase 1.
- La dirección de envío queda como JSON en fase 1.