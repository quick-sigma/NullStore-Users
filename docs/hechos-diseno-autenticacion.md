# Hechos y decisiones abiertas — autenticación y visitantes

- **Fecha:** 2026-12-07
- **Estado:** hechos confirmados y decisiones abiertas para implementación.
- **Alcance:** visitantes, clientes, carrito público, checkout invitado y autenticación de administradores.

## 1. Hechos confirmados

### 1.1 Visitantes y compra

| ID | Hecho |
| --- | --- |
| H-01 | Un visitante puede navegar el catálogo completo sin crear una cuenta. |
| H-02 | Un visitante puede agregar productos a un carrito público sin autenticarse. |
| H-03 | El carrito público tiene un límite de **10 ítems distintos**; al alcanzarlo se muestra un aviso de registro. |
| H-04 | El carrito público vive en IndexedDB del navegador; el límite es una regla de producto/UX, no un control de seguridad, y no consume recursos del servidor. |
| H-05 | Un visitante puede finalizar una compra como invitado proporcionando solo un email para recibir el seguimiento. |
| H-06 | Comprar como invitado no crea una cuenta automáticamente. |
| H-07 | El registro es opcional; se ofrece para descuentos, historial, favoritos, seguimiento centralizado u otros beneficios. |
| H-08 | Si el visitante se registra o inicia sesión, el carrito público se fusiona con el carrito de la cuenta. |
| H-09 | El aviso de registro aparece al alcanzar o intentar superar el límite del carrito, no antes. |
| H-10 | Un usuario registrado no tiene el límite del carrito público. |

### 1.2 Autenticación

| ID | Hecho |
| --- | --- |
| H-11 | Los clientes usan sesiones opacas con cookie `HttpOnly`; no se les exige TOTP. |
| H-12 | Los administradores usan sesiones opacas + TOTP obligatorio. |
| H-13 | El owner tiene una llave maestra de recuperación guardada en un USB; el USB no autentica, solo almacena la llave. |
| H-14 | La llave maestra inicia un proceso de recuperación con verificación, retraso, revocación de sesiones y auditoría. |
| H-15 | El servidor guarda solo hashes de tokens, códigos de recuperación y llave maestra; los secretos TOTP se cifran. |
| H-16 | No se usa JWT en el navegador. |
| H-17 | El esquema de autenticación es aditivo sobre SQLite/rqlite. |

### 1.3 Separación de responsabilidades

| ID | Hecho |
| --- | --- |
| H-18 | El carrito y las órdenes pertenecen al backend del catálogo, no al esquema de autenticación. |
| H-19 | El email de contacto se guarda en `shop_order.contact_email`, no en `app_user`; no se crea un usuario implícito. |
| H-20 | El servicio de usuarios autentica y autoriza; el catálogo decide precios, stock, carrito y checkout. |

## 2. Flujos

### 2.1 Visitante: navegar, carrito público y registro opcional

```mermaid
flowchart TD
    A["Visitante"] --> B["Navega el catálogo"]
    B --> C{"¿Quiere agregar al carrito?"}
    C -- "No" --> B
    C -- "Sí" --> D["Agregar al carrito público"]
    D --> E{"¿Carrito por debajo del límite?"}
    E -- "Sí" --> F["Ítem agregado"]
    F --> B
    E -- "No" --> G["Aviso: regístrate para seguir agregando"]
    G --> H{"¿Quiere registrarse?"}
    H -- "Sí" --> I["Registro o login"]
    I --> J["Fusionar carrito público con la cuenta"]
    J --> K["Carrito sin límite"]
    H -- "No" --> L["Seguir navegando o vaciar el carrito"]
    L --> B
```

### 2.2 Checkout como invitado

```mermaid
flowchart TD
    A["Checkout"] --> B{"¿Tiene cuenta?"}
    B -- "No" --> C["Pedir solo email para seguimiento"]
    C --> D["Crear orden como invitado"]
    D --> E["Enviar email de confirmación"]
    E --> F["Enviar enlace de seguimiento"]
    B -- "Sí" --> G["Login con sesión opaca"]
    G --> H["Crear orden asociada a la cuenta"]
    H --> E
```

### 2.3 Límite del carrito y fusión

```mermaid
stateDiagram-v2
    [*] --> Visitante
    Visitante --> CarritoPublico: agrega el primer ítem
    CarritoPublico --> CarritoPublico: agrega mientras esté bajo el límite
    CarritoPublico --> LimiteAlcanzado: llega al límite
    LimiteAlcanzado --> Registro: acepta registrarse
    Registro --> CarritoCuenta: login/registro + fusión
    CarritoPublico --> CheckoutInvitado: decide comprar sin cuenta
    CheckoutInvitado --> [*]: orden + email de seguimiento
    CarritoCuenta --> [*]: orden asociada
```

### 2.4 Flujo completo de autenticación

```mermaid
flowchart LR
    subgraph Visitante
        V1["Navega"] --> V2["Carrito público"]
        V2 --> V3{"¿Límite?"}
        V3 -- "No" --> V4["Registro opcional"]
        V3 -- "Sí" --> V5["Aviso de registro"]
        V2 --> V6["Checkout invitado"]
    end
    subgraph Cliente
        C1["Sesión opaca"] --> C2["Cuenta, historial, descuentos"]
    end
    subgraph Admin
        A1["Sesión opaca + TOTP"] --> A2["Panel y catálogo"]
        A2 --> A3["Step-up para acciones sensibles"]
    end
    V4 --> C1
    V6 --> C2
```

## 3. Decisiones

### 3.1 Decisiones cerradas del modelo de carrito y checkout

| ID | Decisión cerrada | Detalle |
| --- | --- | --- |
| D-01 | Límite del carrito público: **10** | 10 SKUs distintos por carrito de navegador. |
| D-02 | Unidad del límite: **SKU distinto** | 10 SKUs; el máximo por línea depende del stock. No son 10 unidades totales. |
| D-03 | Persistencia: **IndexedDB** | El carrito público vive en IndexedDB del navegador; no se envía al servidor hasta login o checkout. |
| D-04 | Enforcement: **frontend** | Es un límite de UX, no un control de seguridad; no consume recursos del servidor. |
| D-05 | Checkout: **invitado con email** | El invitado compra sin cuenta; el email es solo para confirmación y seguimiento. |
| D-06 | Email de contacto: **`shop_order.contact_email`** | Snapshot obligatorio para todas las órdenes; no se crea `app_user` para invitados. |
| D-07 | Seguimiento: **token firmado** | Link de seguimiento firmado; no se exige verificar el email para comprar como invitado. |
| D-08 | Fusión del carrito: **sumar por SKU** | Al login o registro, se suman cantidades por SKU, se capa por stock y se limpia IndexedDB. |
| D-10 | Aviso de registro: **al llegar a 10** | Se muestra al agregar el décimo y al intentar el undécimo; se refuerza en checkout. |
| D-11 | Límite: **por carrito de navegador** | No por IP; no hay carrito público en el servidor. |
| D-14 | Retención del carrito público: **sin retención en servidor** | Vive en IndexedDB. El carrito privado se borra al checkout o al desactivar la cuenta. |
| D-15 | Descuentos: **requieren cuenta** | Las campañas y códigos públicos quedan fuera de la fase 1. |
| D-16 | Seguimiento: **email por orden** | El invitado recibe link; la cuenta sirve para historial centralizado. |
| D-17 | Registrados: **sin límite práctico de 10** | Solo aplican stock y controles de abuso. |
| D-18 | Reclamo de órdenes de invitado: **vincular tras verificar email** | Al crear cuenta, ofrecer vincular órdenes con el mismo `contact_email`; no hacerlo automáticamente sin verificación. |
| D-19 | Dirección de envío: **JSON snapshot en la orden** | `shop_order.shipping_address_json` en fase 1; normalizar solo si hace falta. |

### 3.2 Decisiones abiertas para implementación

| ID | Decisión | Opciones | Recomendación inicial | Impacto |
| --- | --- | --- | --- | --- |
| D-09 | Beneficio por registrarse | Descuento, envío gratis, historial, favoritos | Definir campaña; empezar por historial y seguimiento | Marketing |
| D-12 | Passkey del owner | Fase 1 o fase 2 | Fase 2; fase 1 con TOTP + llave maestra | Alcance |
| D-13 | Aprobación de recuperación del owner | Segundo admin vs email + retraso | Segundo admin si existe; fallback email + 24 h + break-glass | Operación |
| D-20 | Reserva de stock del carrito privado | Reservar al agregar vs al pagar | Reservar al pagar en fase 1 | Inventario |

## 4. Supuestos a confirmar

- El catálogo, el carrito privado y las órdenes se implementarán en el backend del catálogo.
- El checkout no requiere pago en línea en la primera fase.
- El email del invitado es suficiente para enviar confirmación y seguimiento.
- El carrito público vive en IndexedDB; el carrito privado vive en `user_cart`/`user_cart_item`.
- El owner tendrá al menos una copia física de la llave maestra.
- Los administradores aceptan TOTP como segundo factor en la fase 1.

## 5. Criterios de aceptación

- Un visitante puede ver el catálogo y agregar ítems sin cuenta.
- Al llegar al límite, el frontend muestra el aviso de registro y no permite agregar más.
- El registro o login fusiona el carrito y elimina el límite.
- El checkout invitado pide solo email y envía confirmación + seguimiento.
- El email del invitado no crea un usuario.
- El carrito privado se guarda en `user_cart`/`user_cart_item` y sobrevive a otro dispositivo.
- Los clientes no reciben un challenge TOTP.
- Los admins no pueden entrar sin TOTP.
- La recuperación del owner no crea una sesión directamente.
- Toda recuperación queda auditada.

## 6. Referencias

- `docs/decision-autenticacion.md` — flujos de autenticación, ER y esquema.
- `docs/modelo-datos-nullstore.md` — modelo unificado de auth, carrito y órdenes.
- `migrations/001_auth.sql` — tablas de identidad, sesiones, MFA y recuperación.
- `docs/matriz-riesgo-autenticacion.md` — comparación de opciones.