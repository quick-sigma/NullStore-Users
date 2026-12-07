# Actualización de seguridad — diciembre 2026

- **Fecha:** 2026-12-07
- **Alcance:** repositorio `Usuarios` y repositorio `backend` de NullStore.
- **Estado:** aplicado y verificado.
- **Tipo de cambio:** actualización de dependencia vulnerable y documentación. Sin cambios de contrato de API.

## Resumen ejecutivo

Se actualizó `serde_json` de **1.0.154 a 1.0.157** en `Usuarios/Cargo.lock` y en `backend/Cargo.lock`.

La actualización corrige dos vulnerabilidades publicadas por RustSec el **6 de diciembre de 2026**:

| ID | Título | Impacto |
| --- | --- | --- |
| `RUSTSEC-2026-0649` | Deserializing `RawValue` from `Map` skips JSON validation | Un `RawValue` podía contener fragmentos como `1,"role":"admin"` y alterar el JSON resultante. Riesgo de bypass de validación si se usa `RawValue` para claims o roles. |
| `RUSTSEC-2026-0650` | Parsing `Value` from untrusted input can overflow stack | Un JSON anidado malicioso podía desbordar la pila y abortar el proceso. Riesgo de denegación de servicio. |

Después del cambio:

- `cargo audit` termina con código **0** en ambos proyectos.
- `cargo test` pasa en ambos proyectos.
- **No** se modificó Argon2id, SHA-256/384/512, HMAC, AES-256, los tokens de sesión ni ningún algoritmo criptográfico.
- **No** se añadió código PQC (post-quantum). La migración PQC es una acción de infraestructura y de TLS, no de hashes de contraseñas.

## 1. Contexto: el aviso criptográfico de diciembre de 2026

A finales de noviembre y principios de diciembre de 2026 coincidieron dos hechos distintos que la prensa mezcló:

1. **Un paper de Anthropic sobre lattice cryptography.** El CIRG (*Cryptography Incident Review Group*) publicó el **30 de noviembre de 2026** una evaluación inicial. El paper describe un algoritmo cuántico cuasi-polinomial contra ciertos problemas de módulo-lattice, incluidas algunas versiones de Ring-LWE y Module-LWE. Contra los estándares **ML-KEM** y **ML-DSA** el ataque, tal como está descrito, requiere un coste de cómputo **“galáctico”** comparado con los mejores ataques conocidos. Su relevancia es **asintótica**: si los estándares se escalaran, la seguridad cuántica crecería más lentamente de lo que se creía. El CIRG recomienda **seguir** con la transición a PQC, no frenarla.
2. **Un segundo hallazgo, no publicado**, de OpenAI y Anthropic. Las empresas dijeron que, mientras probaban modelos no lanzados, encontraron debilidades en “parte de la criptografía que protege Internet”. No nombraron los algoritmos, no publicaron el método y no demostraron un ataque práctico. El gobierno de EE. UU. indicó que **no es una amenaza inmediata y generalizada**. La declaración conjunta del **5 de diciembre de 2026** aclara que las debilidades son matemáticas, preexistentes, y que **no afectan a los estándares PQC del NIST**.

El **1 y 2 de diciembre de 2026** la NSA, CISA y ONCD publicaron el advisory *Immediate Actions to Push Toward Post-Quantum* (`PP-26-4956`) y una declaración conjunta. La recomendación es **acelerar la migración a PQC**, no reemplazar todos los algoritmos de golpe. El NIST reafirmó el **3 de diciembre** que sigue confiando en sus estándares PQC y que revisará el calendario de deprecación de la criptografía clásica.

### 1.1 Qué se considera afectado o a migrar

El advisory de la NSA menciona como fuera de CNSA 2.0:

- DSA.
- EdDSA, incluido Ed25519.
- Curvas elípticas distintas de P-384/P-521 para ECDH/ECDSA.
- Grupos Diffie-Hellman obsoletos.
- Pairing-based cryptography.
- RSA (según la interpretación pública del CEO de Cloudflare; no es una confirmación oficial de que RSA esté roto hoy).

La migración recomendada es a **ML-KEM** (FIPS 203), **ML-DSA** (FIPS 204) y **SLH-DSA** (FIPS 205), con esquemas híbridos durante la transición.

### 1.2 Qué no está afectado

- **AES-256** y **ChaCha20-Poly1305**.
- **SHA-256, SHA-384, SHA-512 y SHA-3**.
- **HMAC-SHA256**.
- **Argon2id, bcrypt, scrypt y PBKDF2**.
- **Firmas basadas en hash** (SLH-DSA, LMS, XMSS): son parte de la solución PQC, no del problema.
- **Tokens de sesión aleatorios de 256 bits**.
- **TOTP**.

## 2. Cambios aplicados

### 2.1 `Usuarios/Cargo.lock`

| Antes | Después | Motivo |
| --- | --- | --- |
| `serde_json` 1.0.154 | `serde_json` 1.0.157 | `RUSTSEC-2026-0649` y `RUSTSEC-2026-0650`. Versión corregida: `>= 1.0.157`. |

`Cargo.toml` no cambió: la dependencia sigue declarada como `serde_json = "1"` y el lockfile fija la versión corregida. El cambio se hizo con:

```bash
cargo update -p serde_json
```

### 2.2 `backend/Cargo.lock`

| Antes | Después | Motivo |
| --- | --- | --- |
| `serde_json` 1.0.154 | `serde_json` 1.0.157 | Los mismos dos advisories. El backend parsea JSON de entrada y usa `serde_json::Value` en varios puntos. |

También se ejecutó:

```bash
cargo update -p serde_json
```

No se modificó `libsqlite3-sys` 0.40.0 ni `rusqlite` 0.43.0: ya están por encima de las versiones afectadas por `CVE-2026-119375` (SQLite < 3.54.0).

### 2.3 Documentación

| Archivo | Cambio |
| --- | --- |
| `Usuarios/docs/actualizacion-seguridad-2026-12.md` | Este documento: cambios, motivos, verificación y acciones pendientes. |
| `backend/docs/actualizacion-seguridad-2026-12.md` | Nota específica del backend con el mismo cambio y su verificación. |
| `Usuarios/README.md` | Sección “Seguridad y dependencias” con enlace a este documento. |
| `backend/README.md` | Sección “Seguridad y dependencias” y corrección de la versión de `rusqlite` (0.32 → 0.43). |

### 2.4 Archivos que no se tocaron

- `.env`, `.env.example`, `.gitignore`: se conservaron los cambios locales del usuario. No se añadieron credenciales a la documentación.
- `Cargo.toml`: no fue necesario cambiar versiones declaradas.
- Código fuente: no se cambió ninguna ruta, handler, modelo ni contrato de API.
- rqlite: no se actualizó porque la instancia actual ya está parcheada (ver sección 3.3).

## 3. Motivos

### 3.1 Por qué `serde_json` y no otra dependencia

`cargo audit` identificó **dos vulnerabilidades, ambas en `serde_json` 1.0.154**. No había otras vulnerabilidades en el árbol de dependencias de ninguno de los dos proyectos. Por eso el cambio se limitó a esa crate, que es la que tiene parche disponible:

- `RUSTSEC-2026-0649`: afecta a código que deserializa `RawValue` desde un `Map<String, Value>` con datos no confiables. En una API de autenticación, un `RawValue` mal validado podría alterar campos como `role` o `permissions` si se usara para construir claims. Aunque el código actual todavía no implementa auth, es una vulnerabilidad que no conviene arrastrar.
- `RUSTSEC-2026-0650`: un JSON anidado especialmente construido podía superar el límite de profundidad y desbordar la pila. En un endpoint público es una vía de denegación de servicio.

La versión **1.0.157** corrige ambos casos.

### 3.2 Por qué no se cambió Argon2id ni ningún hash de contraseñas

El incidente de diciembre de 2026 es sobre **criptografía de clave pública**: RSA, ECC, ECDH, ECDSA, Ed25519, X25519, Diffie-Hellman, DSA y pairing. Los hashes de contraseñas no dependen de esa matemática.

- **SHA-256/384/512** son funciones simétricas. Un computador cuántico solo ofrece una ventaja cuadrática (Grover): SHA-256 pasa a ~128 bits de seguridad cuántica, lo que sigue siendo inviable. CNSA 2.0 usa SHA-384/512 para sistemas de seguridad nacional; eso no significa que SHA-256 esté roto para uso comercial.
- **Argon2id** es un KDF memory-hard. Su seguridad depende del coste de memoria/CPU y de la entropía de la contraseña, no de RSA/ECC. `argon2` 0.6.0 no tiene advisories en RustSec. OWASP sigue recomendándolo.
- **HMAC y TOTP** son simétricos. HMAC-SHA1 en TOTP no está roto en este contexto; HMAC-SHA256 sigue siendo correcto.
- **Firmas basadas en hash** (SLH-DSA, LMS, XMSS) son parte de la solución PQC, no del problema.
- **Un hash de contraseña no se “descifra”**: no hay una clave que un computador cuántico pueda recuperar. La amenaza “harvest now, decrypt later” aplica a tráfico cifrado y secretos de largo plazo, no a hashes de contraseñas.

Por eso, cuando se implemente el sistema de usuarios, se seguirá usando **Argon2id** con parámetros OWASP (19 MiB, t=2, p=1 como mínimo; 64 MiB y t=3 si el servidor lo soporta), salt aleatorio, PHC string y un semáforo para limitar la concurrencia.

### 3.3 Por qué no se actualizó rqlite/SQLite

La instancia actual reporta:

```text
rqlited v10.8.1
sqlite 3.54.1
PRAGMA foreign_keys = 1
```

`CVE-2026-119375` afecta a SQLite **antes de 3.54.0**. La instancia está en **3.54.1**, así que no está afectada. El backend usa `libsqlite3-sys` 0.40.0 (SQLite 3.54.1) y `rusqlite` 0.43.0, también por encima de la versión afectada.

No se actualizó la imagen de rqlite porque no hay una versión corregida pendiente. Se recomienda mantener la imagen actualizada y **no exponer el puerto 4001**: rqlite no tiene TLS y debe quedar en loopback o red privada.

### 3.4 Por qué no se añadió código PQC

El servicio `Usuarios` no termina TLS: en producción el TLS se termina en el proxy inverso (Caddy/Traefik). Añadir PQC dentro de la aplicación ahora duplicaría responsabilidades y aumentaría la superficie de error.

La migración PQC que sí corresponde:

- Actualizar Caddy/Traefik a una versión compilada con Go 1.24+ y verificar que negocia **X25519MLKEM768**.
- Si se usa `rustls` directamente: actualizar a **>= 0.23.48**, usar el provider **`aws-lc-rs`** y activar `prefer-post-quantum`; dejar de usar `ring`, que no soporta PQC.
- Si se usa OpenSSL: actualizar a **3.5+**.
- Actualizar OpenSSH y habilitar `mlkem768x25519-sha256` o `sntrup761x25519-sha512`.
- Planificar certificados PQC (ML-DSA / Merkle Tree Certificates) para 2027.

Estas acciones están fuera del alcance de este cambio de dependencias y quedan registradas como pendientes en la sección 5.

### 3.5 Por qué no se actualizaron todas las dependencias

`cargo update --dry-run` muestra algunas actualizaciones menores opcionales, pero **no hay vulnerabilidades pendientes** después del parche de `serde_json`. Actualizar todo el árbol sin una razón de seguridad añade riesgo de regresión y hace la revisión más difícil. El criterio fue:

1. Actualizar solo lo que tenga un advisory de seguridad aplicable.
2. Verificar con `cargo audit` y `cargo test`.
3. Dejar las actualizaciones de mantenimiento para una tarea separada, con su propio análisis de cambios.

## 4. Verificación

### 4.1 Auditoría

Antes del cambio, `cargo audit` reportaba dos vulnerabilidades en `serde_json` 1.0.154 en ambos proyectos. Después del cambio:

```bash
cargo audit
# exit code: 0
```

En `Usuarios` se escanearon 74 crates; en `backend`, 146.

### 4.2 Pruebas

`Usuarios`:

```text
test result: ok. 1 passed; 0 failed
```

`backend`:

```text
test result: ok. 11 passed (unit)
test result: ok. 5 passed (concurrency)
test result: ok. 2 passed (golden)
```

Total: 18 pruebas del backend, 1 de `Usuarios`, todas en verde.

### 4.3 Versiones verificadas

```bash
# Usuarios y backend
grep -A2 '^name = "serde_json"' Cargo.lock
# version = "1.0.157"

# rqlite
podman exec nullstore-rqlite /bin/rqlited -version
# rqlited v10.8.1 ... sqlite3.54.1
```

## 5. Acciones pendientes y recomendaciones

| Prioridad | Acción | Motivo |
| --- | --- | --- |
| Alta | Añadir `cargo audit` y `cargo deny check advisories` a CI. | Evitar que una dependencia vulnerable vuelva a entrar sin que nadie lo note. |
| Alta | Terminar TLS en Caddy/Traefik actualizado y verificar X25519MLKEM768. | La migración PQC empieza por el intercambio de claves de TLS. |
| Media | Si se usa `rustls` directamente, migrar a 0.23.48 + `aws-lc-rs`. | `ring` no soporta PQC y está deprecado. |
| Media | Actualizar OpenSSH y habilitar el KEX híbrido. | Proteger accesos administrativos y “harvest now, decrypt later”. |
| Media | Al implementar email, usar `lettre >= 0.11.24` y TLS implícito. | Evita los advisories de STARTTLS/injection de noviembre de 2026. |
| Media | Planificar certificados PQC (ML-DSA/MTC) para 2027. | Let’s Encrypt apunta a principios de febrero de 2027. |
| Baja | Revisar passkeys/WebAuthn cuando FIDO publique un perfil PQC. | Hoy siguen siendo la mejor defensa contra phishing; el riesgo es a largo plazo. |
| Baja | Evaluar actualizaciones menores del resto del árbol. | Mantenimiento, no seguridad inmediata. |

### 5.1 Dependencias que habrá que vigilar cuando se añadan

| Crate | Versión mínima recomendada | Motivo |
| --- | --- | --- |
| `argon2` | 0.6.0 | Sin advisories; parámetros OWASP. |
| `rustls` | 0.23.48 | Advisories 2026 y preferencia PQC. |
| `lettre` | 0.11.24 | STARTTLS injection, dot-stuffing y direcciones con quoted local part. |
| `bcrypt` | 0.19.2 | Panic con hash no-ASCII. Preferir Argon2id. |
| `libsqlite3-sys` | 0.39.0 | SQLite >= 3.54.0. |
| `cookie` | 0.18.3 | Nonce reuse en procesos que hacen fork, si se usan cookies cifradas. |
| `rand` | 0.10.1 | Unsoundness con logger personalizado. |
| `totp-rs` | 1.1.0 | Timing attack corregido. |
| `webauthn-rs` | 0.6.2 | Sin advisories; revisar soporte PQC cuando exista. |

## 6. Referencias

- CIRG, *Initial Assessment of Anthropic’s Findings on Lattice Cryptography* (30 nov 2026): <https://cirg.org/statements/1/>
- NSA, *Immediate Actions to Push Toward Post-Quantum* (`PP-26-4956`, dic 2026): <https://media.defense.gov/2026/Dec/01/2004039413/-1/-1/0/CSA_Immediate_Actions_Push_Toward_PQC.PDF>
- NSA/CISA/ONCD, *Joint Statement on Recent Advances in Cryptographic and Cybersecurity Capabilities* (2 dic 2026): <https://www.cisa.gov/news-events/news/joint-statement-recent-advances-cryptographic-and-cybersecurity-capabilities>
- NIST, *Statement on Implications of Recent Research on Cryptographic Security* (3 dic 2026): <https://www.nist.gov/pqc/nist-statement-implications-recent-research-cryptographic-security>
- OpenAI/Anthropic, *Joint statement on recent advances in cryptography* (5 dic 2026): <https://www.anthropic.com/news/joint-statement-cryptography>
- Sophos, *AI and cryptography: What we know, what we don’t, and what to do next* (3 dic 2026): <https://www.sophos.com/en-us/blog/ai-and-cryptography-what-we-know-what-to-do>
- Rust Foundation, *Rust, Post-Quantum Cryptography, and You* (4 dic 2026): <https://rustfoundation.org/media/rust-post-quantum-cryptography-and-you/>
- RustSec, `RUSTSEC-2026-0649`: <https://rustsec.org/advisories/RUSTSEC-2026-0649>
- RustSec, `RUSTSEC-2026-0650`: <https://rustsec.org/advisories/RUSTSEC-2026-0650>
- RustSec, `RUSTSEC-2026-0459`: <https://rustsec.org/advisories/RUSTSEC-2026-0459>
- Let’s Encrypt, *Cryptographic Algorithm Plans and Recommendations* (3 dic 2026): <https://letsencrypt.org/2026/12/03/crypto-algorithms>
- OpenSSH, *Post-Quantum Cryptography*: <https://www.openssh.org/pq.html>
- NSA, *CNSA 2.0 FAQ*: <https://media.defense.gov/2022/Sep/07/2003071836/-1/-1/0/CSI_CNSA_2.0_FAQ_.PDF>
- OWASP, *Password Storage Cheat Sheet*: <https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html>