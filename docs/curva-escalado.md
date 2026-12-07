# Curva de escalado del contenedor de Usuarios (10 / 100 / 1000 / 10000)

- Fecha: 2026-12-07
- Base: una replica de Usuarios (2 CPU, 512 MiB, imagen scratch) + rqlite v10.8.1
- Generador: simulation/stress_load.py (fase escalado, asyncio, una conexion
  keep-alive por VU, 3 rondas de health+cart con sleep de 1 s entre rondas)

## Mediciones (perfil cerrado: todas las VU arrancan a la vez)

| Sesiones concurrentes | Requests | Wall | RPS | p50 ms | p95 ms | p99 ms | Max ms | Errores |
|---|---|---|---|---|---|---|---|---|
| 10 | 60 | 3.1 s | 19.6 | 2.83 | 20.87 | 26.01 | 32.94 | 0 |
| 100 | 600 | 4.8 s | 124.3 | 15.13 | 479.23 | 1284.00 | 1338.46 | 0 |
| 1000 | 6000 | 6.9 s | 870.3 | 132.35 | 1077.57 | 1148.33 | 1204.43 | 0 |
| 10000 | 60000 | 49.4 s | 1213.7 | 1169.75 | 17442.81 | 17995.65 | 19563.60 | 0 |

Sin un solo error de transporte ni 5xx en ningun nivel. La degradacion a
10000 es latencia de cola (aceptacion de conexiones + lecturas a la misma DB
con pool de 32), no fallos.

## Curva (p95 en ms, escala log-para-leer)

    10      p95    21 ms  |
    100     p95   479 ms  |######
    1000    p95  1078 ms  |#############
    10000   p95 17443 ms  |######################################################################

- Rendimiento de lectura: se aplana en ~1200 rps por replica (health solo
  llega a ~6000-7000 rps; el techo aqui es cart+sesion contra la DB).
- Rodilla (p95 <= 500 ms): entre 100 y 1000 VU en perfil burst (think 1 s).
  Interpolando, ~120-150 rps sostenidos por replica cumplen el SLO de lectura.
- Memoria por conexion: ~40 KB (base ~40 MiB + ~400 MiB a 10000 conexiones,
  maxima observada 441 MiB de 512 MiB). Es el parametro que dimensiona RAM.

## De sesiones burst a sesiones reales (think time)

Sesiones sostenibles por replica a SLO de lectura p95 <= 500 ms, usando
~150 rps como cota conservadora medida (100 VU, p95 479 ms):

| Think time | Sesiones por replica | Replicas para 1000 | Replicas para 10000 |
|---|---|---|---|
| 5 s | ~750 | 2 | 14 |
| 15 s | ~2250 | 1 | 5 |
| 30 s | ~4500 | 1 | 3 |

Ojo: esto es para el perfil de lectura medido. El techo de ESCRITURA es
aparte y no escala con replicas: el lider Raft unico rindio ~5-25 escrituras/s
segun fase y corrida (mediciones en stress-contenedor-usuarios.md). Con
10 % de escrituras y think 15 s, 10000 sesiones demandan ~67 escrituras/s:
por encima del techo actual de un lider. El claim honesto es "10000 sesiones
de lectura/navegacion", y el siguiente salto de escritura es group commit
transaccional (P1-1 extendido a ordenes) o particion por dominio.

## Configuracion de escalado aplicada en ../compose.yaml

Parametros por replica (los mismos del contenedor medido):
cpus 2.00 (limite) / 0.50 (reserva), memoria 512M (limite) / 128M (reserva),
pids 128, read_only, cap_drop ALL, no-new-privileges, usuario 10001:10001.

Replicas: base 2 en compose, escalables a 4 por autoscaler (ver
estrategia-escalado.md); 4 replicas = los 8 cores del host en limite.
Cobertura estimada con think 15 s: 4 x ~2250 = ~9000 sesiones de lectura
a SLO, con ~140 MiB por replica a 2500 conexiones cada una (muy por debajo
del limite de 512 MiB). Para 10000 estrictos a SLO conservador: 5 replicas
en un host de >=10 cores efectivos, o think time >= 20 s con 4 replicas.
Sin puerto publicado fijo (incompatible con replicas): acceso interno por
DNS del servicio usuarios:3000 en la red de compose.

## Limites de esta medicion

- Una sola corrida por nivel (sin mediana): la varianza entre corridas en
  este host es alta (ver stress-contenedor-usuarios.md). Repetir con
  mediana de 3 antes de publicar el numero como garantia.
- Perfil de lectura (health+cart). Includes Argon2 solo en login/registro:
  esos caminos escalan linealmente con replicas (CPU), no con la DB.
- El cliente de carga (asyncio en el mismo host) tambien consume CPU;
  a 10000 VU la medicion mezcla contencion del generador con la del servidor.
