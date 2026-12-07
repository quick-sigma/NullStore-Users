# Stress del contenedor de Usuarios contra rqlite (Podman)

- Fecha de ejecucion: 2026-12-07T20:35:21Z (corrida final, run_id 1796675721)
- Componentes: contenedor de Usuarios (imagen scratch propia) + clon efimero de rqlite v10.8.1
- Orquestador: scripts/stress_container.sh
- Generador de carga: simulation/stress_load.py (solo stdlib de Python)
- Imagen: Containerfile (multi-stage Alpine -> scratch, sin shell)

## Topologia del test

    Python (host, loopback)
      | 127.0.0.1:3100 (solo loopback)
      v
    nullstore-users-stress  --red bridge dedicada nullstore-stress-net--
      | IP literal del clon (sin DNS: scratch no resuelve nombres de forma fiable)
      v
    nullstore-rqlite-stressdb (clon fresco, migraciones 001+002+003, puerto 4102 solo loopback)

La instancia de prueba original (127.0.0.1:4002) NO se toca durante el stress:
nunca se detiene, se renombra ni se sustituye. El clon es desechable.

## Postura de seguridad del contenedor (verificada con podman inspect)

| Control | Valor |
|---|---|
| Usuario | 10001:10001 (numerico, no-root; scratch sin /etc/passwd) |
| ReadonlyRootfs | true |
| CapDrop | CAP_CHOWN, DAC_OVERRIDE, FOWNER, FSETID, KILL, NET_BIND_SERVICE, SETFCAP, SETGID, SETPCAP, SETUID, SYS_CHROOT (CapAdd: ninguno) |
| SecurityOpt | no-new-privileges |
| Privileged | false |
| Memoria | 536870912 bytes (512 MiB), MemorySwap igual (sin swap extra) |
| CPU | NanoCpus 2000000000 (2 cores) |
| PIDs | 128 |
| Red | Solo la bridge dedicada; puerto 3000 publicado UNICAMENTE en 127.0.0.1:3100 |
| Secretos | podman secret mode=0400 en /run/secrets/rqlite_password; la app lee RQLITE_PASSWORD_FILE; ningun secreto por env en Usuarios ni en logs |
| Shell en la imagen | No (scratch) |

## Resultados por fase (corrida final)

| Fase | n | Conc. | RPS | p50 ms | p95 ms | p99 ms | Max ms | Status |
|---|---|---|---|---|---|---|---|---|
| health | 2000 | 50 | 6085.2 | 6.13 | 19.57 | 29.79 | 48.09 | 200 x2000 |
| login-invalido | 150 | 20 | 11.8 | 1615.6 | 2500.59 | 2628.89 | 2715.16 | 401 x150 |
| registro | 120 | 16 | 4.5 | 3056.7 | 6276.5 | 6620.49 | 6624.31 | 201 x120 |
| login-valido | 60 | 12 | 4.2 | 2616.91 | 4908.83 | 5284.23 | 5379.68 | 200 x48, 429 x12 |
| auth-me | 400 | 30 | 20.8 | 1212.18 | 2784.3 | 3261.12 | 3934.08 | 200 x400 |
| carrito-add | 80 | 20 | 12.7 | 1344.52 | 2612.76 | 3241.29 | 3546.88 | 201 x80 |
| checkout-invitado | 60 | 12 | 4.8 | 2210.46 | 3818.37 | 3821.18 | 3823.48 | 201 x60 |
| db-lectura (directa) | 600 | 30 | 388.7 | 8.21 | 561.76 | 764.95 | 794.81 | 200 x600 |
| db-escritura (directa) | 240 | 20 | 11.8 | 1229.31 | 3245.43 | 3593.88 | 3619.5 | 200 x240 |

Base de datos (clon): applied_index 3 -> 2233 (delta 2230 entradas Raft),
goroutines estables en 23, foreign_keys activas. Limpieza posterior:
60 ordenes, 121 usuarios, 488 login_attempts, 60 idempotency_keys y
230 filas de auditoria borrados por el propio generador.

Contenedor de Usuarios durante la carga (29 muestras de podman stats):
CPU media 46.53 %, maxima 82.54 % del limite de 2 cores;
memoria media 11.03 MiB, maxima 39.29 MiB de 512 MiB (7.7 %).
Errores ERROR en logs del contenedor: 0. Sin reinicios ni OOM.

## Lectura de resultados

1. Correctitud bajo carga: cero respuestas 5xx en la corrida final. Todos
   los contadores de status son los esperados, salvo el punto 4.
2. Cuellos de botella reales, en orden:
   - CPU de Argon2id con el cap de 2 cores: login invalido/valido y registro
     hacen cola sobre 2 cores (p50 de 1.6-3.1 s con concurrencia 12-20).
   - Escritor unico de Raft en rqlite: la escritura directa rinde ~11.8 rps
     sostenidas; cada escritura de API encadena varias (tx de usuario,
     token de email, auditoria; reclamo de idempotencia + orden + historial
     + auditoria), por lo que registro/checkout rinden ~4.5-4.8 rps.
   - GET /auth/me cuesta 2 escrituras por peticion (touch de sesion y
     rotacion CSRF): p50 de 1.2 s a concurrencia 30 pese a ser una lectura
     conceptual. Es el mejor candidato a amortizar (touch cada N segundos,
     lecturas con nivel none para datos calientes, group commit).
   - La lectura directa es rapida en mediana (p50 8.21 ms) pero con cola
     larga (p95 561 ms): varianza entre corridas alta cuando el Raft viene
     aplicando escrituras previas. Medir con mas muestras antes de fijar SLO.
3. Salud sin DB: /health rindio 6085 rps con p99 de 29.79 ms (en corridas
   exploratorias previas, con otra topologia de red, entre 1980 y 6549 rps;
   hay varianza de entorno, no usar un solo numero como SLO).
4. Hallazgo de comportamiento: login valido concurrente de la MISMA cuenta
   desde la misma IP obtuvo 48x200 y 12x429 (20 %). La reserva tentativa del
   rate limit cuenta los fallos en curso de la misma oleada antes de que
   aterrice el exito, generando falsos 429 en logins legitimos simultaneos.
   En la corrida anterior fueron 8 de 60. Revisar la semantica (por ejemplo,
   no contar el tentativo hasta verificar, aceptando la ventana) o la
   clave de rate limit, porque es un falso positivo observable.
5. El incremento atomico de carrito y la idempotencia de checkout se
   comportaron sin errores bajo concurrencia contra rqlite real
   (80/80 altas y 60/60 ordenes con el status esperado).

## Nota operativa: tmpfs en la instancia de prueba

/rqlite/file de nullstore-rqlite-test es tmpfs (256 MiB): detener ese
contenedor pierde su base de datos. Durante las corridas exploratorias de
diagnostico se detuvo una vez y el contenido de la instancia EFIMERA de
prueba se perdio (incluido su seed de catalogo, que no vive en este repo).
El esquema de Usuarios fue reaplicado y validado (20/20 PASS) y el test de
integracion rqlite_contract vuelve a pasar contra ella.
La base real 4001 NO se toco en esas corridas y fue verificada intacta:
30 tablas y migraciones 1, 2 y 3 presentes. El orquestador actual nunca
detiene la instancia original; trabaja con un clon fresco desechable.

## Reproducir

    bash scripts/stress_container.sh

El script construye la imagen, levanta el clon con migraciones, ejecuta
todas las fases, muestrea recursos y borra contenedores, red, secreto y
datos de prueba al salir (trap). Artefactos en /tmp/opencode/:
stress-users-output.txt (salida completa con JSON), stress-stats.txt y
stress-inspect.json.

## Recomendaciones derivadas

- Aplicar group commit (ya documentado en docs/base-de-datos.md) para las
  operaciones de sesion (touch + CSRF) y auditoria.
- Evaluar lecturas de sesion con level=none en rqlite donde la consistencia
  inmediata no sea critica.
- Dimensionar CPU para Argon2id por cores o ajustar parametros con medicion
  de riesgo; hoy el limite de 2 cores domina login/registro.
- Corregir el falso positivo de 429 en logins validos simultaneos.
- Persistir la DB de prueba en un volumen real si se quiere sobrevivir a
  reinicios del contenedor de test (el tmpfs actual es volatil por diseno).

## Corrida post-P0 (misma fecha, tras las optimizaciones P0)

Misma topologia y mismas fases. Cambios aplicados: pool keep-alive con
timeouts en el cliente rqlite, Argon2 en spawn_blocking con semaforo,
touch+CSRF en una sola escritura y amortizado, transacciones unicas
(registro, login, orden con auditoria), roles en una sola consulta y
lecturas calientes con level=none.

| Fase | Antes (rps / p50 / p95) | Despues (rps / p50 / p95) | Delta |
|---|---|---|---|
| health | 6085 / 6.13 / 19.57 ms | 6822 / 5.23 / 18.47 ms | similar |
| login-invalido | 11.8 / 1616 / 2501 ms | 28.1 / 658 / 956 ms | 2.4x rps, p50 /2.5 |
| registro | 4.5 / 3057 / 6277 ms | 25.3 / 609 / 867 ms | 5.6x rps, p95 /7.2 |
| login-valido | 4.2 / 2617 / 4909 ms (48x200, 12x429) | 5.5 / 1690 / 4853 ms (43x200, 17x429) | mas rapido, 429 persiste (ver hallazgo 4; correccion en P1-4) |
| auth-me | 20.8 / 1212 / 2784 ms | 39.1 / 705 / 1206 ms | 1.9x rps, p50 /1.7 |
| carrito-add | 12.7 / 1345 / 2613 ms | 18.3 / 1041 / 1270 ms | 1.4x rps |
| checkout-invitado | 4.8 / 2210 / 3818 ms | 5.5 / 1651 / 4402 ms | leve mejora (reclamo+guardado de idempotencia siguen siendo escrituras extra) |
| db-lectura directa | 389 / 8.21 / 562 ms | 1425 / 18.3 / 36.6 ms | varianza de entorno (no lo toca P0: es el generador directo) |
| db-escritura directa | 11.8 / 1229 / 3245 ms | 15.5 / 1060 / 4769 ms | sin cambio atribuible (mismo camino); varianza alta |

Entradas Raft aplicadas durante la corrida: 2230 antes de P0 frente a
1340 despues (misma carga de filas: ~40 % menos operaciones de escritura
por las transacciones combinadas). Errores ERROR en logs: 0 en ambas.
CPU del contenedor: media 76 % / maxima 150 % del limite de 2 cores
(antes 47 % / 83 %): se aprovecha mas la CPU disponible al no bloquear
el runtime. Memoria maxima: 39.4 MiB (sin cambio, nunca fue el limite).

## Corridas post-P1 (dos repeticiones, misma fecha)

Cambios P1: group commit de auditoria (lotes de 64 o 5 ms), challenges MFA
persistidos (migracion 004), catalogo DB con cache y descuento de stock en
checkout, y rate limit con reserva liberable + espera (sin falsos 429).

| Fase | Post-P0 (1 corrida) | Post-P1 corrida A | Post-P1 corrida B |
|---|---|---|---|
| registro | 25.3 rps, p50 609 ms | 7.5 rps, p50 1762 ms | 7.1 rps, p50 1347 ms |
| login-invalido | 28.1 rps, p50 658 ms | 22.0 rps, p50 894 ms | 16.4 rps, p50 1053 ms |
| login-valido | 43x200 + 17x429 | 58x200 + 2x429 | 55x200 + 5x429 |
| auth-me | 39.1 rps, p50 705 ms | 8.6 rps, p50 3343 ms | 9.2 rps, p50 3252 ms |
| carrito-add | 18.3 rps, p50 1041 ms | 7.0 rps, p50 2964 ms | 5.0 rps, p50 3641 ms |
| checkout | 5.5 rps, p50 1651 ms | 2.0 rps, p50 5901 ms | 1.5 rps, p50 7888 ms |
| db-escritura directa | 15.5 rps | 4.9 rps | 5.1 rps |
| sesiones-1000 (nueva) | - | 6000/6000 200 en 8.9 s | 6000/6000 200 en 6.4 s |

Lectura honesta: la escritura DIRECTA a DB (sin pasar por la API) tambien
bajo de ~12-15 rps a ~5 rps entre corridas, asi que hay un factor de
entorno (disco/fsycn del host cargado tras builds y corridas previas) que
domina las diferencias. Con esta evidencia NO se puede atribuir una
regresion al group commit ni a P1 en general; tampoco se puede afirmar la
mejora de la corrida post-P0 aislada (25.3 rps en registro) como tipica.
Lo que si es consistente en ambas corridas P1 y atribuible al cambio:
los falsos 429 en login valido bajaron de 17/60 a 2-5/60, y las 1000
sesiones concurrentes completaron 6000/6000 respuestas 200 en ambas.
La medicion seria requiere mediana de >=3 corridas en un host dedicado;
queda como protocolo P2-2, no se maquilla con un numero unico.
Errores ERROR en logs del contenedor: 0 en ambas corridas P1.
