# Estrategia de escalado del servicio Usuarios

- Fecha: 2026-12-07
- Politica declarativa: config/escalado.yaml
- Ejecutor: scripts/autoscaler.py (dry-run por defecto; --apply para actuar)
- Evidencia base: docs/curva-escalado.md (una replica de 2 CPU / 512 MiB medida)

## Principio

Escalar por senal observada, no por calendario ni por intuicion: cada
umbral de la politica viene de un numero medido en la curva de escalado.
Las replicas de la API escalan CPU (Argon2) y conexiones; NO escalan la
escritura, acotada por el lider Raft unico de rqlite (~5-25 escrituras/s
agregadas medidas). Si la latencia sube con CPU y memoria bajas, el cuello
es la DB y agregar replicas de API no lo arregla: ese caso se reporta en
vez de escalar en falso.

## Senales y umbrales (con su evidencia)

| Senal | Umbral salida | Umbral entrada | Evidencia |
|---|---|---|---|
| CPU (podman stats, 100 = 1 core) | > 150 % (1.5 de 2 cores) | < 40 % sostenido | Saturacion de Argon2 en login/registro; CPU media 46-76 % del limite en stress completo |
| Memoria (% del limite 512 MiB) | > 70 % | < 30 % sostenido | 441 MiB (86 %) con 10000 conexiones en 1 replica; ~40 KB por conexion |
| Latencia p95 de GET /health por replica | > 500 ms | < 200 ms sostenido | Rodilla medida: p95 479 ms a 100 sesiones burst, 1078 ms a 1000 |

Condiciones de entrada (scale-in) ademas exigen 5 muestras bajas seguidas
y 300 s desde la ultima accion; la salida exige 60 s de enfriamiento.
Esto evita flapping: subir es rapido, bajar es lento y solo sostenido.

## Replica unitaria y topes

- Unidad de replica = la medida: 2.00 CPU de limite, 512M de memoria,
  reservas 0.50 CPU / 128M, 128 PIDs, read_only, cap_drop ALL,
  no-new-privileges, usuario 10001:10001 (identico en el stress).
- Maximo de replicas en este host: 4 (= 8 cores / 2 por replica).
- Base en compose: 2 replicas (~4500 sesiones a think 15 s para lecturas).
- Pool rqlite por replica: RQLITE_POOL_MAX=64 (defecto del codigo: 32;
  el pool era parte de la cola a 10000 sesiones).

## Decisiones por nivel (simulacion con datos de la curva)

    python3 scripts/autoscaler.py --simulate

    nivel 10 sesiones:    2 replicas (sin cambios)
    nivel 100 sesiones:   2 replicas (p95 479 ms aun bajo el umbral)
    nivel 1000 sesiones:  2 -> 4 replicas (p95 1078 ms dispara la salida)
    nivel 10000 sesiones: 4 replicas, maximo del host (p95 residual alto:
                          ahi manda la DB/limite de conexiones, no la API)

## Operacion

    python3 scripts/autoscaler.py --simulate   # ver decisiones sin tocar nada
    python3 scripts/autoscaler.py --once       # evaluar una vez (dry-run)
    python3 scripts/autoscaler.py --once --apply
    python3 scripts/autoscaler.py --loop       # continuo (o via cron/systemd)

Ejemplo de timer systemd de usuario (periodico, dry-run con log):
agrega una unit con ExecStart que ejecute --once --apply cada minuto y
OnCalendar=minutely; el estado y los enfriamientos persisten en
/tmp/opencode/autoscaler-state.json entre corridas --once.

Rollback manual en cualquier momento:
    podman-compose -f ../compose.yaml up -d --scale usuarios=2

## Readiness

La imagen scratch no tiene shell ni curl: el propio binario implementa
--healthcheck (GET /health, exit 0/1), usado por el healthcheck del
compose (intervalo 10 s, timeout 3 s, 3 reintentos, start_period 5 s).
Verificado con podman exec: puerto correcto sale 0, puerto erroneo sale 1.
Las replicas recien creadas por el autoscaler no reciben trafico de la red
de compose hasta que su healthcheck pasa a healthy.

## Limites honestos de esta estrategia

- CPUPerc de podman stats se interpreta como 100 = 1 core; si otra version
  lo reporta relativo al limite, el umbral de CPU debe recalibrarse
  (las otras dos senales, memoria y latencia, no dependen de esa lectura).
- El autoscaler escala contenedores; no resuelve el techo de escritura
  Raft ni reemplaza un balanceador real si se publican replicas al host
  (el acceso entre servicios es por DNS interno usuarios:3000).
- Los umbrales vienen de corridas unicas por nivel con varianza de entorno
  conocida; recalibrar con la mediana de 3 corridas de la certificacion P2-2
  antes de tomarlos como garantia contractual.
