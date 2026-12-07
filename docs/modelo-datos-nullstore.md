# Modelo de datos NullStore — auth, carrito y órdenes

- **Fecha:** 2026-12-07
- **Estado:** modelo cerrado para carrito público, carrito privado y checkout invitado.
- **Base:** SQLite/rqlite.
- **Decisiones cerradas:** D-01 a D-08, D-10, D-11, D-14 a D-19.

## 1. Dominios

| Dominio | Dueño | Tablas |
| --- | --- | --- |
| Identidad y acceso | `Usuarios` | `app_user`, `role`, `permission`, `user_role`, `role_permission`, `user_session`, `mfa_totp`, `mfa_recovery_code`, `email_token`, `recovery_key`, `recovery_request`, `login_attempt`, `audit_log`, `webauthn_credential` |
| Carrito privado | `backend` | `user_cart`, `user_cart_item` |
| Órdenes | `backend` | `shop_order`, `shop_order_item`, `shop_order_status_history` |
| Carrito público | Navegador | **No hay tabla**: vive en IndexedDB |

El carrito público **no ocupa recursos del servidor**. Se guarda en IndexedDB, limitado a **10 SKUs distintos**. Al llegar al límite se muestra el aviso de registro. El límite es una regla de UX, no un control de seguridad: el usuario puede editar IndexedDB.

El carrito privado **sí vive en la base**: cada usuario tiene un `user_cart` y sus `user_cart_item`. Al registrarse o iniciar sesión, el carrito de IndexedDB se fusiona con el carrito del servidor y se limpia.

## 2. Diagrama entidad-relación

```mermaid
erDiagram
    APP_USER ||--o| USER_CART : "tiene"
    USER_CART ||--o{ USER_CART_ITEM : "contiene"
    APP_USER ||--o{ SHOP_ORDER : "realiza"
    SHOP_ORDER ||--o{ SHOP_ORDER_ITEM : "contiene"
    SHOP_ORDER ||--o{ SHOP_ORDER_STATUS_HISTORY : "registra"

    APP_USER ||--o{ USER_SESSION : "tiene"
    APP_USER ||--o{ USER_ROLE : "tiene"
    ROLE ||--o{ USER_ROLE : "asigna"
    ROLE ||--o{ ROLE_PERMISSION : "concede"
    PERMISSION ||--o{ ROLE_PERMISSION : "incluye"
    APP_USER ||--o| MFA_TOTP : "configura"
    APP_USER ||--o{ MFA_RECOVERY_CODE : "posee"
    APP_USER ||--o{ EMAIL_TOKEN : "recibe"
    APP_USER ||--o{ RECOVERY_KEY : "posee"
    APP_USER ||--o{ RECOVERY_REQUEST : "solicita"
    RECOVERY_KEY ||--o{ RECOVERY_REQUEST : "usa"
    APP_USER ||--o{ AUDIT_LOG : "actúa"
    APP_USER ||--o{ WEBAUTHN_CREDENTIAL : "registra"

    USER_CART {
        int id PK
        int user_id FK
        text created_at
        text updated_at
    }
    USER_CART_ITEM {
        int id PK
        int cart_id FK
        int product_id
        int variant_id
        int qty
        int position
    }
    SHOP_ORDER {
        int id PK
        text public_id
        int user_id FK
        text contact_email
        text status
        int total_clp
        text created_at
    }
    SHOP_ORDER_ITEM {
        int id PK
        int order_id FK
        int product_id
        int variant_id
        text sku
        text name
        int unit_price_clp
        int qty
    }
    SHOP_ORDER_STATUS_HISTORY {
        int id PK
        int order_id FK
        text status
        text created_at
    }
```

## 3. Tablas de carrito privado

### 3.1 `user_cart`

Un carrito activo por usuario. Si se borra el usuario, se borra el carrito.

| Columna | Tipo | Regla |
| --- | --- | --- |
| `id` | INTEGER PK | Autoincremental |
| `user_id` | INTEGER | Único, referencia lógica a `app_user.id` |
| `created_at` | TEXT | ISO-8601 |
| `updated_at` | TEXT | ISO-8601 |

### 3.2 `user_cart_item`

Una fila por producto/variante. La cola mantiene el orden con `position`.

| Columna | Tipo | Regla |
| --- | --- | --- |
| `id` | INTEGER PK | Autoincremental |
| `cart_id` | INTEGER | FK a `user_cart.id`, `ON DELETE CASCADE` |
| `product_id` | INTEGER | Producto del catálogo |
| `variant_id` | INTEGER | Nulo si no hay variante |
| `qty` | INTEGER | `> 0` |
| `position` | INTEGER | Orden de presentación |
| `added_at` | TEXT | ISO-8601 |
| `updated_at` | TEXT | ISO-8601 |

Índice único por carrito, producto y variante:

```sql
CREATE UNIQUE INDEX IF NOT EXISTS idx_user_cart_item_unique
  ON user_cart_item(cart_id, product_id, IFNULL(variant_id, 0));
```

## 4. Tablas de órdenes

### 4.1 `shop_order`

Una orden puede ser de un usuario registrado o de un invitado. No se crea `app_user` para el invitado.

| Columna | Tipo | Regla |
| --- | --- | --- |
| `id` | INTEGER PK | Autoincremental |
| `public_id` | TEXT | Único; ULID/UUIDv7 |
| `user_id` | INTEGER | Nulo para invitado; referencia lógica a `app_user.id` |
| `contact_email` | TEXT | Snapshot obligatorio del email de contacto; para invitado es el email de seguimiento |
| `status` | TEXT | pending, paid, fulfilled, cancelled, refunded |
| `currency` | TEXT | `CLP` por defecto |
| `subtotal_clp` | INTEGER | Entero |
| `shipping_clp` | INTEGER | Entero |
| `total_clp` | INTEGER | Entero |
| `tracking_token_hash` | BLOB | Hash del token de seguimiento |
| `shipping_address_json` | TEXT | Snapshot de dirección |
| `metadata` | TEXT | JSON |
| `created_at` | TEXT | ISO-8601 |
| `updated_at` | TEXT | ISO-8601 |
| `paid_at` | TEXT | Nulo hasta pago |
| `fulfilled_at` | TEXT | Nulo hasta entrega |
| `cancelled_at` | TEXT | Nulo si no se cancela |

Restricción:

```sql
contact_email TEXT NOT NULL COLLATE NOCASE
```

`contact_email` es un snapshot: se copia del usuario al crear la orden o se pide al invitado. Así la orden sobrevive si el usuario se borra o cambia de email.

### 4.2 `shop_order_item`

Guarda un snapshot del producto para que la orden no cambie si el catálogo cambia.

| Columna | Tipo | Regla |
| --- | --- | --- |
| `id` | INTEGER PK | Autoincremental |
| `order_id` | INTEGER | FK a `shop_order.id`, `ON DELETE CASCADE` |
| `product_id` | INTEGER | Producto original |
| `variant_id` | INTEGER | Nulo si no hay variante |
| `sku` | TEXT | Snapshot |
| `name` | TEXT | Snapshot |
| `unit_price_clp` | INTEGER | Snapshot |
| `qty` | INTEGER | `> 0` |
| `line_total_clp` | INTEGER | `unit_price_clp * qty` |
| `attrs_json` | TEXT | JSON de atributos |
| `created_at` | TEXT | ISO-8601 |

### 4.3 `shop_order_status_history`

Historial append-only de estados.

| Columna | Tipo | Regla |
| --- | --- | --- |
| `id` | INTEGER PK | Autoincremental |
| `order_id` | INTEGER | FK a `shop_order.id`, `ON DELETE CASCADE` |
| `status` | TEXT | Estado nuevo |
| `note` | TEXT | Nota opcional |
| `actor_user_id` | INTEGER | Nulo para sistema; `ON DELETE SET NULL` |
| `created_at` | TEXT | ISO-8601 |

## 5. SQL de referencia

```sql
CREATE TABLE IF NOT EXISTS user_cart (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id    INTEGER NOT NULL UNIQUE,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS user_cart_item (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  cart_id    INTEGER NOT NULL REFERENCES user_cart(id) ON DELETE CASCADE,
  product_id INTEGER NOT NULL,
  variant_id INTEGER,
  qty        INTEGER NOT NULL CHECK (qty > 0),
  position   INTEGER NOT NULL DEFAULT 0,
  added_at   TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_user_cart_item_cart ON user_cart_item(cart_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_user_cart_item_unique
  ON user_cart_item(cart_id, product_id, IFNULL(variant_id, 0));

CREATE TABLE IF NOT EXISTS shop_order (
  id                    INTEGER PRIMARY KEY AUTOINCREMENT,
  public_id             TEXT NOT NULL UNIQUE,
  user_id               INTEGER,
  contact_email         TEXT NOT NULL COLLATE NOCASE
                        CHECK (length(trim(contact_email)) > 0),
  status                TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending','paid','fulfilled','cancelled','refunded')),
  currency              TEXT NOT NULL DEFAULT 'CLP',
  subtotal_clp          INTEGER NOT NULL DEFAULT 0,
  shipping_clp          INTEGER NOT NULL DEFAULT 0,
  total_clp             INTEGER NOT NULL DEFAULT 0,
  tracking_token_hash   BLOB UNIQUE,
  shipping_address_json TEXT NOT NULL DEFAULT '{}',
  metadata              TEXT NOT NULL DEFAULT '{}',
  created_at            TEXT NOT NULL,
  updated_at            TEXT NOT NULL,
  paid_at               TEXT,
  fulfilled_at          TEXT,
  cancelled_at          TEXT
);
CREATE INDEX IF NOT EXISTS idx_shop_order_user ON shop_order(user_id);
CREATE INDEX IF NOT EXISTS idx_shop_order_contact_email ON shop_order(contact_email);
CREATE INDEX IF NOT EXISTS idx_shop_order_status ON shop_order(status);
CREATE INDEX IF NOT EXISTS idx_shop_order_created ON shop_order(created_at);

CREATE TABLE IF NOT EXISTS shop_order_item (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  order_id       INTEGER NOT NULL REFERENCES shop_order(id) ON DELETE CASCADE,
  product_id     INTEGER NOT NULL,
  variant_id     INTEGER,
  sku            TEXT NOT NULL,
  name           TEXT NOT NULL,
  unit_price_clp INTEGER NOT NULL,
  qty            INTEGER NOT NULL CHECK (qty > 0),
  line_total_clp INTEGER NOT NULL CHECK (line_total_clp = unit_price_clp * qty),
  attrs_json     TEXT NOT NULL DEFAULT '{}',
  created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_shop_order_item_order ON shop_order_item(order_id);

CREATE TABLE IF NOT EXISTS shop_order_status_history (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  order_id      INTEGER NOT NULL REFERENCES shop_order(id) ON DELETE CASCADE,
  status        TEXT NOT NULL,
  note          TEXT NOT NULL DEFAULT '',
  actor_user_id INTEGER,
  created_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_shop_order_history_order ON shop_order_status_history(order_id);
```

## 6. Notas de integración

- Si `Usuarios` y `backend` comparten la misma instancia rqlite, se pueden declarar FK a `app_user` y a las tablas de catálogo. Si están separados, `user_id`, `product_id` y `variant_id` son referencias lógicas y se validan por API.
- El carrito público no se guarda en la base. Al hacer login o registro, el frontend envía los ítems de IndexedDB a `POST /cart/merge`; el backend suma cantidades por SKU, capa por stock y responde con el carrito fusionado. Después, el frontend limpia IndexedDB.
- El checkout invitado envía el carrito de IndexedDB a `POST /orders` con `contact_email`; el backend crea `shop_order` y `shop_order_item`, y devuelve un token de seguimiento.
- `purchase` y `cart_event` del esquema actual quedan como tablas de analítica/eventos. `shop_order` es la fuente de verdad transaccional.
- La dirección de envío se guarda como JSON en fase 1. Si se necesita normalizar, se puede migrar a `shop_order_address` sin cambiar la orden.

## 7. Decisiones abiertas

| ID | Decisión | Opciones | Recomendación |
| --- | --- | --- | --- |
| D-09 | Beneficio por registrarse | Descuento, envío gratis, historial, favoritos | Definir campaña; empezar por historial y seguimiento |
| D-12 | Passkey del owner | Fase 1 o fase 2 | Fase 2; fase 1 con TOTP + llave maestra |
| D-13 | Aprobación de recuperación del owner | Segundo admin vs email + retraso | Segundo admin si existe; fallback email + 24 h + break-glass |
| D-20 | Reserva de stock del carrito privado | Reservar al agregar vs al pagar | Reservar al pagar en fase 1 |

## 8. Simulación y hallazgo

La simulación ejecutable está en [`simulation/simulate_db.py`](../simulation/simulate_db.py)
y [`simulation/schema/002_cart_order.sql`](../simulation/schema/002_cart_order.sql).
Se ejecuta con:

```bash
python3 simulation/simulate_db.py
```

### Hallazgo

La primera versión de `shop_order` usaba `guest_email` y la restricción:

```sql
CHECK (user_id IS NOT NULL OR guest_email IS NOT NULL)
```

Al probar el borrado de un usuario registrado, `user_id` quedaba `NULL` y `guest_email` también, así que la orden no podía sobrevivir al borrado del usuario. La simulación lo detectó y se cambió a:

```sql
contact_email TEXT NOT NULL COLLATE NOCASE
```

`contact_email` es un snapshot para **todas** las órdenes: el email del invitado o una copia del email del usuario registrado. Así la orden se conserva aunque el usuario se borre o cambie de email.