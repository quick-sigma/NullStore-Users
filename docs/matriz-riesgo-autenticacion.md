# Matriz de riesgo y pros — autenticación de usuarios NullStore

- **Fecha:** 2026-12-07
- **Alcance:** sistema de autenticación de visitantes y administradores de NullStore.
- **Base tecnológica:** Rust/Axum, rqlite/SQLite, panel de productos propio.
- **Criterio:** solo se documentan opciones **iguales o superiores** a un JSON Web Token bien implementado. La autenticación básica, los JWT en `localStorage`, las contraseñas solas y los tokens bearer de larga duración quedan fuera.

## 0. Cómo leer esta matriz

**JSON Web Token no es un nivel de seguridad: es un formato de token.** Un JWT corto, firmado, con `aud`/`iss` validados y guardado en una cookie `HttpOnly` puede ser razonable. Un JWT en `localStorage` es peor que una sesión opaca. Para comparar, tomamos como baseline un **JWT bearer bien implementado** y evaluamos qué mecanismos reducen los riesgos que un token bearer no resuelve:

- robo y replay del token;
- exposición a XSS;
- CSRF;
- phishing;
- revocación inmediata;
- complejidad de implementación y operación;
- recuperación de cuenta o dispositivo.

**Escala de riesgo:** `Muy bajo` y `Bajo` son buenos; `Medio` exige controles; `Alto` es un riesgo importante. **Escala de pros:** en seguridad, UX, facilidad operativa, madurez y encaje, `Alto` es bueno; en coste, `Bajo` es bueno.

## 1. Modelo de amenaza

| Amenaza | Qué significa en NullStore |
| --- | --- |
| Robo de token | Un atacante obtiene la cookie o el token y lo reutiliza. |
| Replay | El token robado se usa desde otro dispositivo o momento. |
| XSS | Un script malicioso en el frontend lee o usa credenciales. |
| CSRF | Otro sitio induce acciones autenticadas en el navegador. |
| Phishing | El usuario entrega credenciales o aprueba un login falso. |
| Revocación | No poder cerrar sesiones tras un incidente o cambio de rol. |
| Recuperación | El usuario pierde el dispositivo, la clave o el segundo factor. |
| Operación | El sistema de auth se cae, se desconfigura o no se puede auditorar. |
| Escalada | Un cliente obtiene permisos de staff o un editor obtiene permisos de owner. |

## 2. Opciones evaluadas

| # | Opción | Qué es | ¿Por encima del JWT bearer? |
| --- | --- | --- | --- |
| 1 | **Sesiones opacas server-side** | Token aleatorio de referencia; el estado vive en la base; cookie `HttpOnly`. | Sí: revocación inmediata y token no legible por JS. |
| 2 | **Passkeys / WebAuthn** | Credencial FIDO2 con clave pública; el autenticador guarda la privada. | Sí: elimina el secreto compartido y resiste phishing. |
| 3 | **OIDC / SSO con IdP dedicado** | Identidad centralizada en Keycloak, Zitadel, Ory Kratos o Authentik. | Sí: política central, MFA, auditoría y ciclo de vida. |
| 4 | **BFF (Backend for Frontend)** | El servidor hace OAuth/OIDC y guarda los tokens; el navegador solo recibe cookie opaca. | Sí: los tokens no viven en el navegador. |
| 5 | **DPoP (sender-constrained tokens)** | El token va atado a una clave privada del cliente; cada request lleva una prueba firmada. | Sí: un token robado no sirve sin la clave. |
| 6 | **mTLS con certificados de cliente** | El cliente presenta un certificado X.509 en el handshake TLS. | Sí: identidad criptográfica mutua; no es un bearer token. |
| 7 | **Autenticadores hardware (FIDO2/PIV)** | Llave física o smart card con clave privada no exportable. | Sí: AAL3, phishing-resistant, clave en hardware. |
| 8 | **Proxy de identidad / Zero Trust** | Capa delante del panel admin con SSO, device posture y políticas. | Sí: reduce superficie y añade contexto de dispositivo. |
| 9 | **PASETO v4** | Formato de token alternativo a JWT, con defaults más seguros. | No sube el nivel: sigue siendo un bearer token. Se incluye como referencia. |

### Opciones excluidas deliberadamente

No se evalúan porque están por debajo del baseline o no son mecanismos de autenticación de usuarios:

- HTTP Basic Auth.
- JWT en `localStorage` o en memoria sin cookie segura.
- Contraseña sola, sin MFA, para staff.
- SMS OTP como segundo factor principal.
- Magic links como único factor para administradores.
- Tokens bearer de larga duración sin rotación ni revocación.
- “Recordarme” con token eterno.

## 3. Matriz de riesgo

> La valoración es cualitativa y depende de la implementación. “Riesgo residual” es el riesgo que queda después de aplicar los controles propios de cada opción.

Como referencia, un **JWT bearer bien implementado** tendría un riesgo medio-alto en robo/replay, bajo en XSS si va en cookie `HttpOnly` y alto si va en `localStorage`, medio en CSRF, alto en phishing, alto en revocación, bajo en complejidad y operación, y medio en recuperación. No se incluye como opción porque el objetivo es superarlo; un JWT en `localStorage` está por debajo y queda excluido.

| Opción | Robo / replay | XSS | CSRF | Phishing | Revocación | Complejidad impl. | Riesgo operativo | Recuperación | Riesgo residual |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1. Sesiones opacas | Medio | Bajo¹ | Medio² | Alto³ | Bajo | Bajo | Bajo | Medio | **Medio-bajo** |
| 2. Passkeys + sesión | Bajo | Bajo | Bajo⁴ | Muy bajo | Bajo | Medio | Medio | Alto⁵ | **Bajo** |
| 3. OIDC / SSO IdP | Bajo-Medio⁶ | Bajo-Medio⁶ | Bajo-Medio | Bajo⁷ | Bajo | Medio | Alto⁸ | Medio | **Medio** |
| 4. BFF + OIDC | Bajo | Bajo | Medio² | Bajo | Bajo | Medio-Alto | Medio | Medio | **Bajo-Medio** |
| 5. DPoP | Bajo | Medio⁹ | Bajo | Depende¹⁰ | Medio | Alto | Medio | Medio | **Medio** |
| 6. mTLS cliente | Muy bajo | Bajo | Bajo | Bajo | Medio¹¹ | Alto | Alto | Alto | **Medio** (admin/servicios) |
| 7. Hardware FIDO2/PIV | Muy bajo | Bajo | Bajo | Muy bajo | Bajo | Medio | Medio | Alto⁵ | **Bajo** |
| 8. Zero Trust proxy | Bajo | Bajo | Bajo | Bajo | Bajo | Medio | Medio-Alto | Medio | **Bajo-Medio** (admin) |
| 9. PASETO v4 | Medio | Depende | Depende | Depende | Alto | Bajo-Medio | Bajo | Medio | **Medio** (no superior) |

### Notas de la matriz de riesgo

1. `HttpOnly` impide que XSS lea la cookie, pero XSS puede ejecutar acciones dentro de la sesión. Hace falta CSP estricta.
2. `SameSite` + validación de `Origin` + token CSRF. Sin esto, una cookie de sesión es vulnerable a CSRF.
3. Las sesiones opacas no resuelven phishing por sí solas: la resistencia depende del factor, no del formato de sesión.
4. La ceremonia WebAuthn está atada al origen y al challenge; la cookie de sesión posterior sigue necesitando CSRF.
5. La recuperación es el punto más débil de passkeys y llaves hardware: dispositivo perdido, sincronización rota o usuario bloqueado. Hacen falta códigos de recuperación y un procedimiento de reset administrado.
6. En OIDC, el riesgo depende de si los tokens quedan en el BFF o se exponen a una SPA. Con BFF baja; con tokens en el navegador sube.
7. El phishing baja solo si el IdP exige MFA o passkeys y aplica políticas de sesión.
8. El IdP se vuelve un punto único de fallo y un objetivo de alto valor. Requiere HA, backups, actualizaciones y auditoría.
9. DPoP ata el token a una clave del cliente, pero si el atacante controla el navegador puede firmar pruebas mientras la clave esté accesible. La clave debe estar protegida.
10. DPoP no autentica por sí solo: la resistencia al phishing depende del factor de login.
11. La revocación de mTLS depende de CRL/OCSP o de certificados de corta vida. La PKI y la renovación son el coste real.

## 4. Matriz de pros

| Opción | Seguridad | UX | Facilidad operativa | Coste | Madurez | Encaje NullStore | Comentario |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1. Sesiones opacas | Alta | Alta | Alta | Bajo | Alta | **Muy alto** | Base ideal: revocación inmediata, sin tokens en JS, encaja con rqlite. |
| 2. Passkeys + sesión | Muy alta | Alta | Media | Bajo | Alta | **Muy alto (admin)** / Alto (clientes) | Phishing-resistant; el reto es recuperación y soporte. |
| 3. OIDC / SSO IdP | Alta | Media | Baja | Medio | Alta | Medio | Mucho valor si hay varias apps o un equipo; pesado para 1–5 admins. |
| 4. BFF + OIDC | Muy alta | Alta | Media | Medio | Alta | Alto | Tokens fuera del navegador; añade un componente y sesión server-side. |
| 5. DPoP | Alta | Media | Media | Bajo | Media | Medio | Sender-constrained; complejo para una web tradicional. |
| 6. mTLS cliente | Muy alta | Baja | Baja | Alto | Alta | Bajo (clientes) / Alto (servicios) | Excelente para service-to-service y admin técnico; no para visitantes. |
| 7. Hardware FIDO2/PIV | Muy alta | Media | Media | Medio | Alta | **Alto (admin)** | AAL3; coste por llave y recuperación. |
| 8. Zero Trust proxy | Alta | Media | Media | Medio | Alta | Medio | Muy bueno para el panel admin; cuidado con el bypass del origen. |
| 9. PASETO v4 | Media-Alta | Alta | Alta | Bajo | Media | Medio | Más seguro que JWT por diseño, pero sigue siendo bearer. No sube el nivel. |

## 5. Análisis por opción

### 5.1 Sesiones opacas server-side

**Qué resuelve:** revocación inmediata, rotación, lista de sesiones, cierre global, expiración idle y absoluta. El navegador solo guarda un identificador aleatorio; la base guarda su hash. Un XSS no puede leer la cookie si está en `HttpOnly`.

**Qué no resuelve:** phishing, malware en el endpoint, CSRF si se configura mal, y el coste de consultar el store en cada request. En rqlite conviene cachear 30–60 segundos y actualizar `last_seen` con throttling.

**Veredicto:** es la **base** del sistema. No es la opción “más fuerte” en phishing, pero sí la más equilibrada para visitantes y admin.

### 5.2 Passkeys / WebAuthn

**Qué resuelve:** elimina el secreto compartido y el phishing. La clave privada queda en el autenticador; el servidor solo guarda la pública. La ceremonia está atada al origen, así que una web falsa no puede completarla.

**Qué no resuelve:** la recuperación. Si el usuario pierde el dispositivo o la passkey sincronizada, necesita un camino de recuperación seguro. También hay que decidir entre passkeys sincronizadas (AAL2) y device-bound (AAL3), y soportar navegadores antiguos.

**Veredicto:** **obligatorio para staff** y opcional para clientes. Con TOTP como fallback y códigos de recuperación.

### 5.3 OIDC / SSO con IdP dedicado

**Qué resuelve:** centraliza login, MFA, passkeys, bloqueo, auditoría, altas y bajas. Es la opción correcta si NullStore crece a varias aplicaciones o si hay más de un administrador con necesidades de gobierno.

**Qué no resuelve:** la operación. Keycloak, Zitadel o Authentik añaden un servicio, una base, backups, actualizaciones y un objetivo de alto valor. Un IdP comprometido es “la llave del reino”.

**Veredicto:** **fase 2** si el equipo crece. Para 1–5 admins y una sola tienda, es más coste que beneficio. Ory Kratos es la alternativa más liviana si se quiere un IdP self-hosted.

### 5.4 BFF (Backend for Frontend)

**Qué resuelve:** el navegador nunca ve access tokens ni refresh tokens. El BFF hace el flujo OIDC/OAuth, guarda los tokens y entrega una cookie opaca. Es la recomendación de RFC 10017 para aplicaciones en navegador.

**Qué no resuelve:** sigue habiendo cookie de sesión, así que CSRF y XSS de acciones siguen existiendo. Añade un componente y un store de sesiones.

**Veredicto:** **la mejor forma de usar OIDC si el frontend es una SPA**. Para NullStore, se puede implementar más adelante sin rehacer la base de sesiones opacas.

### 5.5 DPoP

**Qué resuelve:** un token robado no sirve sin la clave privada del cliente. Es la alternativa a mTLS cuando no hay PKI. FAPI 2.0 lo recomienda para APIs de alto valor.

**Qué no resuelve:** no autentica por sí solo; la resistencia al phishing depende del login. La clave del cliente debe protegerse; si el atacante controla el navegador, puede firmar mientras la clave esté disponible. La implementación es más compleja: nonces, `jti`, replay, relojes.

**Veredicto:** útil para **APIs y apps nativas** o si en el futuro se abre una API de partners. Para la web propia con cookies opacas, no es necesario al principio.

### 5.6 mTLS con certificados de cliente

**Qué resuelve:** identidad criptográfica mutua en el handshake. Es excelente para **service-to-service**, administración técnica y dispositivos corporativos. No hay bearer token que robar.

**Qué no resuelve:** la PKI. Distribución, renovación, revocación, recuperación y soporte. Además, en 2026–2027 los CAs públicos están dejando de emitir certificados con `clientAuth`; hay que usar una **CA privada** y certificados de corta vida.

**Veredicto:** **sí para servicios internos y admin técnico**, no para visitantes.

### 5.7 Autenticadores hardware FIDO2/PIV

**Qué resuelve:** clave privada no exportable en hardware, phishing-resistant, AAL3 si el dispositivo es device-bound. Es la opción más fuerte para el owner y para acciones críticas.

**Qué no resuelve:** coste, provisioning, pérdida y recuperación. Hay que comprar al menos dos llaves por administrador y definir un proceso de reemplazo.

**Veredicto:** **recomendado para owner/admin** si el presupuesto lo permite. Si no, passkeys device-bound en el dispositivo del admin es el siguiente mejor nivel.

### 5.8 Proxy de identidad / Zero Trust

**Qué resuelve:** pone el panel admin detrás de un SSO con MFA/passkeys, políticas por dispositivo, IP o grupo, y evita exponer el origen. Puede usar JWT internamente, pero la propiedad de seguridad es la capa de acceso y el contexto.

**Qué no resuelve:** si el origen sigue accesible directamente, el proxy es decorativo. Hay que cerrar el puerto público y permitir solo tráfico del proxy. Añade dependencia y un punto de fallo.

**Veredicto:** **capa extra para `/admin`** si se despliega en un VPS o si hay varios administradores. No sustituye el auth de la aplicación.

### 5.9 PASETO v4 (referencia)

PASETO evita los defectos de diseño de JOSE: no hay `alg` negociable, hay versiones y propósitos explícitos, y los defaults son más seguros. Un PASETO bien implementado reduce el riesgo de confusión de algoritmos y de tokens “none”.

Pero **sigue siendo un bearer token**. Si lo roban, lo pueden usar. La revocación sigue necesitando estado o tokens cortos. Por eso no es un nivel superior al JWT en el modelo de amenaza; es un **JWT más seguro por diseño**.

**Veredicto:** buena alternativa si se decide usar tokens autocontenidos; no cambia la recomendación de sesiones opacas para el navegador.

## 6. Recomendación para NullStore

### 6.1 Arquitectura recomendada

**Base:** sesiones opacas server-side + Argon2id + RBAC + auditoría.

**Clientes:**
- passkeys opcionales;
- contraseña + verificación de email como fallback;
- MFA opcional (TOTP o passkey);
- sesión de 30 días absoluta / 7 días idle;
- sin JWT en el navegador.

**Administradores:**
- passkeys **obligatorias** (device-bound para owner);
- TOTP + códigos de recuperación como fallback;
- sesión de 8 horas absoluta / 20–30 minutos idle;
- step-up auth para borrar productos, cambiar roles o tocar ajustes;
- RBAC con `catalog:write`, `catalog:delete`, `users:manage`, `audit:read`;
- auditoría append-only;
- opcional: Zero Trust proxy delante de `/admin`.

**Servicios internos:**
- mTLS/SPIFFE o HMAC corto; no reutilizar sesiones de usuario;
- el backend del catálogo no lee la base de auth.

### 6.2 Fases

| Fase | Qué se implementa | Por qué |
| --- | --- | --- |
| 1 | Sesiones opacas, Argon2id, RBAC, auditoría, CSRF, rate limit. | Es la base segura y resuelve el 80% del riesgo. |
| 2 | Passkeys para staff, TOTP fallback, recovery codes, step-up. | Sube el admin a AAL2/AAL3 y elimina phishing. |
| 3 | Passkeys opcionales para clientes, email verification, reset. | Mejora UX y seguridad sin bloquear a quien no las use. |
| 4 | BFF/OIDC si hay varias apps o equipo. | Centraliza identidad sin rehacer la base. |
| 5 | mTLS/SPIFFE para servicios, Zero Trust para admin. | Cierra el acceso interno y el panel. |

### 6.3 Lo que no haría

- JWT en `localStorage`.
- Basic Auth para el panel.
- Contraseña sola para staff.
- SMS OTP como segundo factor principal.
- Tokens bearer de larga duración sin revocación.
- Exponer rqlite o el backend sin TLS/proxy.

## 7. Conclusión

Para NullStore, la opción con mejor relación seguridad/complejidad **no es JWT ni un IdP pesado**: es una **sesión opaca server-side** con **passkeys para administradores** y **TOTP/recovery como fallback**. Eso deja el sistema por encima de un JWT bearer en los riesgos que importan: revocación, robo de token y phishing.

OIDC/SSO y BFF son la evolución natural si el proyecto crece a varias aplicaciones. mTLS, DPoP y Zero Trust son capas para servicios internos o admin técnico, no para el visitante promedio.

## 8. Referencias

- OWASP ASVS 5.0, V6 Authentication y V7 Session Management: <https://asvs.owasp.org/>
- OWASP Session Management Cheat Sheet: <https://cheatsheetseries.owasp.org/cheatsheets/Session_Management_Cheat_Sheet.html>
- NIST SP 800-63B-4, Authentication and Authenticator Management: <https://pages.nist.gov/800-63-4/sp800-63b.html>
- FIDO Alliance, Passkeys: <https://fidoalliance.org/passkeys/>
- RFC 9700, OAuth 2.0 Security Best Current Practice: <https://www.rfc-editor.org/rfc/rfc9700>
- RFC 10017, OAuth 2.0 for Browser-Based Applications (BFF): <https://www.rfc-editor.org/rfc/rfc10017>
- RFC 9449, OAuth 2.0 DPoP: <https://www.rfc-editor.org/rfc/rfc9449>
- OAuth.net, Mutual TLS: <https://oauth.net/2/mtls/>
- PASETO: <https://paseto.io/>
- SPIFFE/SPIRE: <https://spiffe.io/>