# Decisión de autenticación y esquema de base de datos

- **Fecha:** 2026-12-07
- **Estado:** propuesta aceptada para implementación.
- **Alcance:** clientes, administradores y recuperación del owner de NullStore.
- **Modelo unificado:** [modelo-datos-nullstore.md](modelo-datos-nullstore.md).

## 1. Decisiones

| Perfil | Autenticación | Sesión | Segundo factor | Recuperación |
| --- | --- | --- | --- | --- |
| Visitante | Sin cuenta; email solo en checkout invitado | Carrito público, sin sesión | No | No aplica |
| Cliente | Email + contraseña (Argon2id); passkey opcional | Opaca, cookie `HttpOnly` | No obligatorio | Reset por email con token de un solo uso |
| Administrador | Email + contraseña + TOTP | Opaca, cookie `HttpOnly` | TOTP obligatorio | Códigos de recuperación; reset por owner |
| Owner | Igual que admin + llave maestra | Opaca, cookie `HttpOnly` | TOTP + step-up | Llave maestra en USB + copia impresa + break-glass |

Reglas:

- La sesión opaca es el mecanismo de sesión; no es un factor de autenticación.
- Los clientes no usan TOTP por fricción; pueden usar passkey si quieren.
- Los administradores usan TOTP; la passkey queda como mejora futura.
- La llave maestra **no autentica por sí sola**: inicia un proceso de recuperación con verificación, retraso y auditoría.
- El USB es solo un soporte; la llave es el secreto. El USB no se usa como autenticador WebAuthn.

## 2. Flujo de visitante y cliente

> El detalle de hechos y decisiones abiertas está en [hechos-diseno-autenticacion.md](hechos-diseno-autenticacion.md).

```mermaid
flowchart TD
    A["Visitante"] --> B["Navega el catálogo"]
    B --> C{"¿Agrega al carrito?"}
    C -- "No" --> B
    C -- "Sí" --> D["Carrito público"]
    D --> E{"¿Bajo el límite?"}
    E -- "Sí" --> F["Ítem agregado"]
    F --> B
    E -- "No" --> G["Aviso: regístrate para seguir"]
    G --> H{"¿Se registra?"}
    H -- "Sí" --> I["Registro / login"]
    I --> J["Fusionar carrito público"]
    J --> K["Carrito de la cuenta"]
    H -- "No" --> L["Seguir navegando o vaciar"]
    B --> M{"¿Checkout?"}
    M -- "No" --> B
    M -- "Sí" --> N{"¿Tiene cuenta?"}
    N -- "No" --> O["Pedir solo email para seguimiento"]
    O --> P["Orden de invitado"]
    N -- "Sí" --> Q["Login + orden asociada"]
    Q --> R["Sesión opaca"]
```

El checkout invitado **no crea `app_user`**: el email queda en la orden y se usa para confirmación y seguimiento. El límite del carrito es una regla de producto; si se implementa solo en el frontend, no es un control de seguridad.

## 3. Flujo de administrador con TOTP

```mermaid
sequenceDiagram
    autonumber
    participant U as Administrador
    participant B as Navegador
    participant A as API Usuarios
    participant D as rqlite
    participant E as Email

    U->>B: email + contraseña
    B->>A: POST /admin/auth/login
    A->>D: buscar app_user + verificar Argon2id
    alt credenciales inválidas
        A-->>B: 401 genérico + rate limit
    else credenciales válidas
        A-->>B: mfa_required + challenge de 5 min
        U->>B: código TOTP
        B->>A: POST /admin/auth/mfa/verify
        A->>D: verificar TOTP + last_used_step
        A->>D: crear user_session kind=admin
        A-->>B: Set-Cookie __Host-ns_admin
    end
    B->>A: GET /admin/...
    A->>D: validar sesión + permisos
    alt acción sensible
        A-->>B: step_up_required
        U->>B: contraseña + TOTP
        B->>A: POST /admin/auth/step-up
        A->>D: actualizar step_up_at
    end
```

## 4. Flujo de recuperación del owner

```mermaid
flowchart TD
    A["Owner perdió TOTP o dispositivo"] --> B["POST /admin/recovery"]
    B --> C["Ingresar llave maestra desde USB"]
    C --> D{"¿Hash válido, vigente y no usada?"}
    D -- "No" --> E["Error genérico + rate limit + alerta"]
    D -- "Sí" --> F["Verificación adicional: email + aprobación"]
    F --> G["Crear recovery_request: pending"]
    G --> H["Notificar a todos los admins"]
    H --> I["Esperar 24 h (execute_after)"]
    I --> J{"¿Cancelado por un admin?"}
    J -- "Sí" --> K["Cancelar + auditar"]
    J -- "No" --> L["Ejecutar recuperación"]
    L --> M["Revocar todas las sesiones"]
    M --> N["Forzar cambio de contraseña"]
    N --> O["Registrar nuevo TOTP"]
    O --> P["Rotar llave maestra"]
    P --> Q["Auditar + notificar"]
```

## 5. Ciclo de vida de la sesión

```mermaid
stateDiagram-v2
    [*] --> Activa: login
    Activa --> Inactiva: sin actividad
    Inactiva --> Activa: request
    Activa --> Revocada: logout / admin revoca
    Activa --> Expirada: TTL absoluto
    Inactiva --> Expirada: TTL idle
    Revocada --> [*]
    Expirada --> [*]
```

## 6. Diagrama entidad-relación

```mermaid
erDiagram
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

    APP_USER {
        int id PK
        text public_id
        text email
        text password_hash
        text kind
        text status
    }
    USER_SESSION {
        int id PK
        int user_id FK
        blob token_hash
        text kind
        text expires_at
        text revoked_at
    }
    MFA_TOTP {
        int user_id PK
        blob secret_encrypted
        text confirmed_at
        int last_used_step
    }
    RECOVERY_KEY {
        int id PK
        int user_id FK
        blob key_hash
        text key_prefix
        text expires_at
        text used_at
    }
    RECOVERY_REQUEST {
        int id PK
        int user_id FK
        int recovery_key_id FK
        text status
        text execute_after
        int approved_by
    }
```

## 7. Tablas

### 7.1 Identidad y autorización

| Tabla | Rol |
| --- | --- |
| `app_user` | Cuenta de cliente o staff. Email único, hash de contraseña, estado, tipo. |
| `role` | Roles: customer, editor, manager, admin, owner. |
| `permission` | Permisos atómicos: `catalog:read`, `catalog:write`, etc. |
| `role_permission` | Permisos por rol. |
| `user_role` | Roles por usuario. |

### 7.2 Sesiones y factores

| Tabla | Rol |
| --- | --- |
| `user_session` | Sesión opaca: hash del token, tipo, expiración idle/absoluta, revocación, step-up. |
| `mfa_totp` | Secreto TOTP cifrado, confirmación y último paso usado. |
| `mfa_recovery_code` | Códigos de recuperación de un solo uso, hasheados. |
| `email_token` | Verificación de email, reset de contraseña e invitación de staff. |
| `webauthn_credential` | Passkeys opcionales; tabla preparada para el futuro. |

### 7.3 Recuperación del owner

| Tabla | Rol |
| --- | --- |
| `recovery_key` | Llave maestra del owner: solo hash, prefijo, caducidad, uso y rotación. |
| `recovery_request` | Solicitud de recuperación: estado, retraso de 24 h, aprobación, cancelación y ejecución. |

### 7.4 Operación y auditoría

| Tabla | Rol |
| --- | --- |
| `login_attempt` | Intentos de login por email hasheado e IP, para rate limiting. |
| `audit_log` | Registro append-only de acciones sensibles. |
| `schema_migration` | Versión del esquema aplicada. |

## 8. Reglas de la llave maestra

- Se genera una llave aleatoria de 256 bits.
- El servidor guarda **solo SHA-256** de la llave, más un prefijo corto para identificarla.
- El texto plano se guarda en un archivo cifrado con `age` o GPG dentro del USB.
- Debe existir una copia impresa en sobre sellado, en una ubicación distinta.
- Es de un solo uso: `used_at` y rotación inmediata después de la recuperación.
- Caduca a los 12 meses; se revisa y rota anualmente.
- Solo aplica al owner. Los admins usan códigos de recuperación.
- No crea una sesión directamente: crea un `recovery_request` con retraso de 24 h.
- Requiere verificación adicional y, si hay más de un admin, aprobación de un segundo admin.
- Cada intento, aprobación, cancelación y ejecución se audita.
- Si el USB se pierde, se rota la llave y se revisa la auditoría.

## 9. Aplicación del esquema

El esquema está en `migrations/001_auth.sql`. No se aplica automáticamente al arrancar.

Para revisarlo en local:

```bash
sqlite3 /tmp/nullstore-auth.db < migrations/001_auth.sql
sqlite3 /tmp/nullstore-auth.db ".tables"
```

Para rqlite, convertir las sentencias al formato JSON de `POST /db/execute?transaction` y aplicar con Basic Auth. No aplicar sobre la base real hasta revisar el esquema y hacer backup.

## 10. Preguntas abiertas

1. ¿El owner tendrá un segundo admin que apruebe la recuperación, o se usará solo email + retraso de 24 h?
2. ¿La copia impresa de la llave maestra vive en caja fuerte, con un abogado o en otra ubicación?
3. ¿Se implementa passkey para el owner en la fase 1 o se deja para la fase 2?
4. ¿La tienda permite checkout como invitado, o exige cuenta para comprar?