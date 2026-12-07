# Optimizacion para 1000 usuarios concurrentes

- Fecha: 2026-12-07
- Estado: P0 y P1 implementados y medidos el 2026-12-07 (ver Resultados P0 y P1); P2 (replicas y certificacion formal con medianas) pendiente
- Base de medicion: docs/stress-contenedor-usuarios.md (corrida final contra contenedor + rqlite)

## 1. Que significa 1000 concurrentes (definicion operativa)

1000 usuarios concurrentes NO son 1000 peticiones por segundo. Son 1000
sesiones activas simultaneas con tiempo de pensamiento entre acciones.
La tasa necesaria de peticiones es: 1000 / (think_time + tiempo_de_respuesta).

| Think time entre acciones | RPS totales necesarios | Si 10 % son escrituras |
|---|---|---|
| 5 s (navegacion intensa) | 200 rps | 20 rps de escritura |
| 15 s (navegacion normal) | 67 rps | 7 rps de escritura |
| 30 s (uso relajado) | 33 rps | 3 rps de escritura |

Hoy la escritura directa en rqlite rindio ~11.8 rps sostenidas y la API
entre 4.5 (registro/checkout) y 20.8 (auth-me) rps segun la operacion.
Con el perfil de 15 s y 10 % de escrituras estamos en el borde; con P0+P1
deberia sobrar. La afirmacion del portafolio debe citar siempre el perfil:
"1000 sesiones concurrentes, perfil de navegacion, p95 <= 500 ms en
lecturas y <= 2 s en escrituras, sin 5xx".

## 2. Foto medida hoy (contenedor 2 CPU / 512 MiB + rqlite local)

| Operacion | RPS medido | p50 | p95 | Ops DB por peticion (aprox.) |
|---|---|---|---|---|
| GET /health (sin DB) | 6085 | 6 ms | 20 ms | 0 |
| Lectura directa DB | 389 | 8 ms | 562 ms | 1 lectura |
| Escritura directa DB | 11.8 | 1229 ms (concurrencia 20) | 3245 ms | 1 escritura Raft |
| POST /auth/register | 4.5 | 3057 ms | 6277 ms | tx usuario+roles, token, auditoria + Argon2 |
| POST /auth/login (invalido) | 11.8 | 1616 ms | 2501 ms | reserva, busqueda, intento + Argon2 |
| GET /auth/me | 20.8 | 1212 ms | 2784 ms | sesion + usuario + roles + 2 escrituras (touch+CSRF) |
| POST /cart/items | 12.7 | 1345 ms | 2613 ms | carrito, upsert atomico |
| POST /orders | 4.8 | 2210 ms | 3818 ms | reclamo idempotencia, tx orden, auditoria, guardado |

Memoria del contenedor: maxima 39.3 MiB de 512 MiB (nunca fue el limite).
CPU: maxima 82.5 % del limite de 2 cores; el limite efectivo hoy es
CPU de Argon2id en login/registro mas el escritor unico de Raft en escrituras.

## 3. Cuellos de botella (en orden de impacto)

1. Escritor unico de Raft: toda escritura pasa por el lider, una a la vez
   en terminos de fsync/aplicacion. Cada peticion de API encadena varias
   escrituras secuenciales (ver tabla), y cada sentencia del cliente rqlite
   abre una conexion TCP nueva (sin keep-alive hoy).
2. Argon2id sincrono en el runtime async: hash/verify ocupan workers de
   Tokio; bajo concurrencia compiten con el accept loop y el resto de IO.
3. /auth/me escribe 2 veces por llamada (touch de sesion idle + rotacion
   CSRF) mas la auditoria fuera de camino en otras rutas: trabajo de
   escritura por una lectura conceptual.
4. Roundtrips extra de lectura: find_user hace 2 consultas (usuario + roles),
   cart_view resuelve precio por item, find_order + items son 2 consultas.
5. Falso positivo de rate limit: 20 % de 429 en logins validos simultaneos
   de la misma cuenta+IP (los tentativos cuentan antes del exito).
6. Estado en proceso: los challenges MFA viven en un HashMap en memoria;
   hoy hay una sola replica viable. Sin challenges en DB no hay escala
   horizontal real del servicio.

## 4. Optimizaciones propuestas

### P0 - victorias rapidas, sin cambios de esquema

P0-1. Pool de conexiones keep-alive + timeouts en el cliente rqlite
  Donde: src/rqlite.rs Client::request (hoy: TCP nuevo con Connection: close
  por sentencia). Pool acotado (ej. 32) con reutilizacion, descarte ante
  error y timeouts de connect/read (ej. 2 s / 5 s).
  Impacto estimado: -30 % a -60 % de latencia en operaciones con varias
  sentencias (login, me, checkout). Esfuerzo: medio. Riesgo: bajo con
  tests de reconexion ante conexion cerrada por el servidor.

P0-2. Argon2 fuera del runtime async + control de admision
  Donde: src/routes/auth.rs y src/routes/admin.rs (verify/hash) con
  spawn_blocking y un semaforo (ej. N = cores) que devuelva 429/503 rapido
  ante saturacion en vez de encolar segundos.
  Impacto: /health y las lecturas dejan de competir con la cripto; la cola
  se hace visible y medible. Esfuerzo: bajo-medio.

P0-3. Un solo UPDATE para touch + rotacion CSRF, y touch amortizado
  Donde: trait UserStore (nuevo metodo conjunto), src/routes/support.rs
  optional_session y src/routes/auth.rs me. Escribir el touch solo cuando
  la expiracion idle este por debajo de la mitad del TTL.
  Impacto: -1 escritura Raft por cada /me (y muchas menos en total).
  Seguridad: la rotacion CSRF se mantiene en login/step-up/cambio de password.

P0-4. Transacciones unicas por flujo
  Donde: registro (usuario + roles + token de email + auditoria en una tx
  con last_insert_rowid), login exitoso (intento exitoso + mark_login +
  auditoria en una tx tras verificar), checkout (auditoria dentro de la tx
  de la orden), sessions via NewSession ya es una sentencia.
  Impacto: -2 a -4 roundtrips Raft por peticion. Esfuerzo: medio.

P0-5. Lecturas en una sola consulta + nivel de consistencia adecuado
  Donde: src/rqlite.rs (roles con JOIN/GROUP_CONCAT en find_user*; items de
  orden con la orden). Usar level=none en lecturas calientes donde un dato
  apenas anterior es aceptable (sesion, usuario, orden, items); mantener
  lecturas fuertes en las rutas de seguridad ya cubiertas por escrituras
  del lider (reserva de rate limit, reclamo de idempotencia, consumo de token).
  Impacto: -1 roundtrip por autenticacion y menos presion al lider.

### P1 - cambios de arquitectura menores

P1-1. Group commit para escritura diferible (patron ya documentado en
  docs/base-de-datos.md): cola en proceso que agrupa auditoria, intentos
  de login exitosos y touches en lotes de 64 operaciones o 5 ms en una sola
  transaccion. La auditoria es fire-and-forget con cola acotada y metrica
  de descarte; nunca bloquea la respuesta. Impacto: escrituras diferibles
  a costo casi cero por peticion.
P1-2. Challenges MFA en base de datos (migracion 004): elimina el estado
  en proceso y habilita mas de una replica de la API.
P1-3. Catalogo: lectura product/variant con cache en memoria (TTL 30-60 s)
  e integracion del cliente de catalogo; descuento de stock condicional
  dentro de la misma transaccion de la orden (qty >= requested) para no
  sobrevender. Hoy el catalogo de produccion es EmptyCatalog y el stock
  no se descuenta: es deuda funcional ademas de performance.
P1-4. Rate limit sin falsos positivos: contar el fallo solo tras verificar
  (con el semaforo de P0-2 como proteccion anti-fuerza-bruta) o reservar
  cupo con expiracion corta renovable por el exito. Objetivo: <1 % de 429
  en logins validos concurrentes, manteniendo el bloqueo tras 5 fallos.

### P2 - escala y certificacion

P2-1. Horizontal: 2-3 replicas de la API detras de balanceador (posible tras
  P1-2; sesiones, idempotencia y rate limit ya viven en la DB). El cluster
  rqlite de 3 nodos aporta disponibilidad, NO mas escrituras por segundo:
  el techo de escritura lo sigue marcando el lider; ahi mandan P0-4 y P1-1.
P2-2. Simulacion de carga formal para certificar el claim: perfiles con
  think time (70 % lecturas, 15 % me/carrito, 10 % ordenes, 5 % auth),
  rampa 100 -> 250 -> 500 -> 1000 sesiones, soak de 30 min y tormenta de
  logins. Criterios: p95 lecturas <= 500 ms, p95 escrituras <= 2 s,
  error 5xx = 0, CPU y lag de Raft dentro del presupuesto. Extender
  simulation/stress_load.py con sesiones y think time (o k6 si se prefiere).
P2-3. Observabilidad minima para sostener el claim en el portafolio:
  histogramas por endpoint, lag de aplicacion Raft, profundidad de la cola
  de group commit, rechazos por saturacion (P0-2) y uso de CPU/memoria.

## 5. Capacidad esperada tras P0+P1 (estimacion a validar)

Escenario base con perfil de 15 s y 10 % de escrituras (1000 sesiones =
67 rps totales, ~7 rps de escritura): sobrado incluso duplicando la mezcla
de escrituras. El limite pasaria a ser la tormenta de logins (Argon2):
1000 verificaciones en una oleada son ~250 segundos-CPU; con 8 cores son
~31 s de drenaje con semaforo, sin tumbar el resto del servicio.
La escritura sigue acotada por Raft: con group commit el techo efectivo
deberia pasar de ~12 escrituras/s sueltas a cientos por segundo en lote,
siempre que el fsync del disco acompane (medir en ext4, no en NTFS/fuseblk).

## 6. Orden de ejecucion sugerido

1. P0-1 y P0-2 (cliente y Argon2): mayor reduccion de latencia por esfuerzo.
2. P0-3 y P0-4 (menos escrituras por peticion).
3. P0-5 (roundtrips y consistencia).
4. Re-medir con el mismo stress; recien ahi P1-1 (group commit) si el
   escritor unico sigue siendo el cuello.
5. P1-2/P1-3 para habilitar replicas y catalogo real.
6. P2: certificacion de carga a 1000 sesiones y claim publico con numeros.

## 7. Redaccion honesta del claim para el portafolio

Hoy (medido): "Backend de usuarios y punto de venta sobre Axum + rqlite:
salud a ~6000 rps, lecturas en milisegundos, escrituras transaccionales
seguras e idempotentes; probado con hasta 50 conexiones concurrentes por
operacion sin errores 5xx."
Meta tras esta optimizacion (solo afirmar despues de certificar con P2-2):
"1000 usuarios concurrentes (perfil de navegacion, 15 s de think time)
con p95 de lecturas <= 500 ms, escrituras <= 2 s y cero 5xx, sobre un
contenedor endurecido y una base Raft tolerante a fallos."

## Resultados P0 (medido, misma fecha)

Comparacion contra la corrida base (detalle en
stress-contenedor-usuarios.md, seccion post-P0):

- Registro: 4.5 -> 25.3 rps (5.6x), p95 6277 -> 867 ms.
- Login invalido: 11.8 -> 28.1 rps (2.4x), p50 1616 -> 658 ms.
- GET /auth/me: 20.8 -> 39.1 rps (1.9x), p50 1212 -> 705 ms.
- Carrito: 12.7 -> 18.3 rps. Checkout: 4.8 -> 5.5 rps (mejora leve:
  reclamo y guardado de idempotencia siguen siendo escrituras separadas).
- Entradas Raft por corrida: 2230 -> 1340 (-40 % de operaciones).
- Pendiente confirmado: falsos 429 en login valido concurrente
  (17 de 60 en la corrida post-P0). Es el siguiente fix de la lista (P1-4),
  junto con group commit (P1-1), challenges en DB (P1-2) y catalogo real (P1-3).
- Suite completa verde: 70/70, clippy limpio, e2e rqlite en verde.

## Resultados P1 (medido, misma fecha)

- Group commit de auditoria activo (lotes de 64 o 5 ms, cola acotada,
  escritura directa de respaldo si la cola se llena).
- Challenges MFA persistidos en DB (migracion 004 aplicada en 4001 y en la
  instancia de prueba); el estado en memoria desaparecio del AppState.
- Catalogo real sobre product/variant con cache TTL 30 s (precio_clp de la
  variante principal; la fuente no publica stock y se trata como sin
  limite hasta que el backend lo exponga) y descuento de stock compensable
  en checkout para catalogos que si lo controlan (fixtures en el stress).
- Rate limit con reserva liberable: los logins validos concurrentes ya no
  reciben el falso 429 en masa (17/60 -> 2-5/60 en dos corridas), a cambio
  de esperar su turno (p50 del login valido sube a 6.8-8.0 s en oleada).
- Sesiones concurrentes: 1000 hilos x 3 rondas health/cart con think time,
  6000/6000 respuestas 200 en dos corridas (6.4-8.9 s).
- Rendimiento comparativo: las corridas P1 muestran varianza alta de
  entorno (la escritura directa a DB tambien bajo de ~13 a ~5 rps sin pasar
  por la API). No se atribuye regresion a P1 con un solo par de corridas;
  la certificacion formal exige mediana de >=3 corridas (P2-2).
- Suite completa verde: 70/70, clippy limpio, e2e rqlite con catalogo
  sembrado en verde. Migraciones 1-4 validadas 21/21 en 4001 y 4002.
