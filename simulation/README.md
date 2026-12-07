# Simulación de la base NullStore

Esta simulación valida los supuestos del modelo de datos de auth, carrito público, carrito privado y checkout invitado **sin tocar rqlite**.

## Qué aplica

- `migrations/001_auth.sql` — identidad, roles, sesiones, TOTP, recuperación y auditoría.
- `simulation/schema/002_cart_order.sql` — carrito privado, órdenes, ítems e historial.

Ambos esquemas se aplican en una base SQLite temporal.

## Cómo ejecutar

```bash
python3 simulation/simulate_db.py
```

Salida esperada:

```text
RESULTADO: 58 PASS / 0 FAIL
```

La ruta de la base temporal se imprime al inicio. Puedes abrirla con `sqlite3` para inspeccionar los datos.

## Validación del contenedor rqlite

`simulate_db.py` valida el esquema en SQLite local. Para comprobar el
contenedor rqlite real sin escribir ni aplicar migraciones:

```bash
python3 simulation/apply_db_container.py
python3 simulation/validate_db_container.py
```

Por defecto usa la instancia de prueba documentada en `.env.example`
(`http://127.0.0.1:4002`). Para apuntar a otra instancia, exporta
`RQLITE_URL`, `RQLITE_USER` y `RQLITE_PASSWORD`; el script nunca imprime la
contraseña ni ejecuta `/db/execute`.

Comprueba: autenticación del API, las 21 tablas de las migraciones 001, 002 y 003,
`schema_migration` con versiones 1 y 2, columnas clave, `foreign_key_check`
sin violaciones y la presencia (o ausencia) de un cliente rqlite en `src/`.

## Qué prueba

### Identidad

- Email único sin distinguir mayúsculas/minúsculas.
- `kind` y `status` inválidos rechazados.
- `public_id` único.
- Roles sembrados: customer, editor, manager, admin, owner.

### Sesiones y factores

- Token de sesión único.
- Tipo de sesión `customer`/`admin`.
- Un TOTP por usuario.
- Códigos de recuperación.
- Tokens de email únicos y con tipo válido.
- `credential_id` de passkey único.

### Recuperación del owner

- Hash de llave maestra único.
- Estado de recuperación válido.
- `approved_by` se anula si se borra el aprobador.
- `created_by` se anula si se borra el creador.

### Carrito público

- Máximo 10 SKUs en IndexedDB.
- El SKU 11 se rechaza.
- Al quitar uno, se puede agregar otro.
- No crea filas en `user_cart`: no ocupa recursos del servidor.

### Carrito privado

- Un carrito por usuario.
- No aplica el límite de 10: un usuario registrado puede tener más.
- Ítem duplicado rechazado por el índice único.
- Cantidad cero rechazada.
- Borrar el usuario borra su carrito e ítems.

### Fusión

- Suma cantidades por SKU.
- Capa por stock.
- Respeta variantes.
- Limpia el carrito público después del merge.

### Checkout invitado

- Crea `shop_order` con `contact_email` y sin `app_user`.
- `contact_email` vacío o nulo rechazado.
- `tracking_token_hash` único.
- Estado inválido rechazado.
- `line_total_clp` debe ser `unit_price_clp * qty`.
- Cantidad cero rechazada.
- El historial de estado se crea.
- La orden se puede vincular a una cuenta con el mismo email.
- Borrar el usuario no borra la orden: `user_id` queda `NULL` y `contact_email` se conserva.

### Auditoría y cascadas

- `audit_log` conserva la fila y anula `actor_user_id`.
- `PRAGMA foreign_key_check` sin violaciones.

## Hallazgo importante

La primera versión de `shop_order` usaba `guest_email` y la restricción:

```sql
CHECK (user_id IS NOT NULL OR guest_email IS NOT NULL)
```

Al borrar un usuario registrado, `user_id` quedaba `NULL` y `guest_email` también, así que la orden no podía sobrevivir. La simulación lo detectó y el modelo se corrigió a:

```sql
contact_email TEXT NOT NULL COLLATE NOCASE
```

`contact_email` es un snapshot para todas las órdenes: el email del invitado o una copia del email del usuario registrado.

## Limitaciones

- IndexedDB se simula con un diccionario en Python, no con un navegador real.
- El stock se simula con un diccionario; no hay tabla de inventario.
- No hay pruebas de concurrencia, HTTP ni frontend.
- No se aplica a rqlite.
- La base temporal no se borra automáticamente; se imprime la ruta para inspección.