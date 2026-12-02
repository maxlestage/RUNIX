<div align="center">

<img src="public/icons/icon-192.png" width="96" height="96" alt="RUNIX"/>

# RUNIX

**BUILD. TEST. SHIP.** The Rust-native delivery engine.

[English](README.md) · [Français](README.fr.md) · **Español**

[Sitio en Heroku](https://runix-06dd8c1944df.herokuapp.com/) · [Sitio en GitHub Pages](https://maxlestage.github.io/RUNIX/)

</div>

---

RUNIX es una plataforma CI/CD completa, 100 % Rust, diseñada para automatizar todo el
ciclo de vida de un software: del commit a la compilación, los tests, la seguridad, los
artefactos y el despliegue. Una alternativa independiente a GitHub Actions y GitLab CI,
con una arquitectura distribuida, runners autónomos y una interfaz profesional.

El proyecto está en desarrollo (fase 01 de 12). Este repositorio contiene **la plataforma**,
un crate por componente, y **su sitio de presentación**: qué es RUNIX, sus veintinueve módulos, su laboratorio de simulación, su arquitectura y su hoja de ruta.

## La plataforma

RUNIX se construye fase a fase, siguiendo [su hoja de ruta](https://maxlestage.github.io/RUNIX/es/roadmap/).
Lo que existe hoy:

| Crate | Hace |
|---|---|
| [`crates/runix-workflow`](crates/runix-workflow) | el formato de los workflows (YAML), sus controles (jobs desconocidos, ciclos, matrices, recursos, reintentos, condiciones `if:`), y su plan: cada job, matrices desarrolladas, en etapas de un DAG |
| [`crates/runix-executor`](crates/runix-executor) | ejecuta un pipeline en esta máquina: un job arranca en cuanto sus dependencias pasan, varios a la vez, cada intento en un nuevo directorio de trabajo (`checkout` copia en él el proyecto); logs, códigos de salida, timeouts, reintentos, aprobaciones, artefactos con su SHA-256. Los jobs simulados nunca se ejecutan, y un job que exige otro sistema operativo se indica como no disponible. Un job con `container: <image>` corre en un nuevo contenedor Docker, destruido después, y Docker aplica sus recursos (CPU, memoria sin swap adicional, procesos, red cortada) |
| [`crates/runix-runner-agent`](crates/runix-runner-agent) | el agente de una máquina: lo que es (SO, arquitectura, CPU, memoria, disco libre) y lo que sabe ejecutar (Git, Docker, Cargo, Node, Python, Go, Java, Swift, SwiftPM; en un Mac: Xcode, SDK de iOS, simuladores, XCTest, XCUITest, archivos, exportación IPA, notarización), detectado ejecutando las herramientas. Nunca abre un llavero por sí mismo: la firma queda «no comprobada». La CI lo comprueba en un Mac real con Xcode |
| [`crates/runix-scheduler`](crates/runix-scheduler) | coloca cada job en una máquina capaz de ejecutarlo (sistema, arquitectura, pool, Docker para un contenedor), la menos cargada; un job espera cuando todas las máquinas compatibles están ocupadas, y cuando ninguna sirve, dice por qué, máquina por máquina. `runix pipeline run` comprueba cada job frente a lo que esta máquina es de verdad |
| [`crates/runix-runner`](crates/runix-runner) | el protocolo entre un servidor y los agentes (HTTP y JSON; el agente siempre habla primero, así que una máquina detrás de un cortafuegos no necesita ningún puerto abierto) y el bucle del agente: se registra con un token de registro, recibe un secreto propio, pide los jobs que su máquina sabe ejecutar, clona la fuente en el commit, los ejecuta de verdad, transmite sus líneas y entrega sus resultados |
| [`crates/runix-api`](crates/runix-api) | el servidor RUNIX (Axum, Tokio): se le envían pipelines, el scheduler entrega cada job al agente menos cargado capaz de ejecutarlo (un job para Mac solo va a un Mac; un job que ninguna máquina puede ejecutar dice por qué), los jobs de un agente que deja de responder vuelven a la cola cuando su `retry: { on: [runner_lost] }` lo permite. Los secretos de los agentes solo se guardan en SHA-256. Su interfaz web (acceso con un token: cookie de sesión `HttpOnly`, `SameSite=Strict`) muestra los pipelines, sus jobs con el motivo de cada espera, los logs y los agentes; generada por el servidor, sin JavaScript, mobile first, con una Content Security Policy estricta, páginas que se recargan mientras algo se ejecuta. Con `--database`, cada cambio se escribe en PostgreSQL y se recarga cuando el servidor vuelve a arrancar: los agentes conservan sus credenciales, los jobs su estado y sus logs |
| Git | `POST /api/v1/hooks/git` recibe los webhooks de GitHub, Gitea y Forgejo, firmados con HMAC-SHA256 (`runix server --webhook-secret`, o `RUNIX_WEBHOOK_SECRET`): para un push, el servidor lee `.runix/pipeline.yml` en el commit enviado, comprueba su `trigger:` (ramas, tags, archivos modificados, como globs: `release/*`, `src/**`) y lanza el pipeline en ese commit, o responde por qué no |
| [`crates/runix-artifacts`](crates/runix-artifacts) | los artefactos: un agente envía los archivos de los artefactos de un job que pasó (solo los que el servidor no tiene), el servidor guarda cada contenido una sola vez bajo su SHA-256 (deduplicado, en `runix server --data`), rechaza un archivo cuyo contenido no coincide con el SHA-256 anunciado, lo vuelve a comprobar en cada descarga y nunca sirve uno dañado. Listados en la API y la interfaz web, descargados con un token o una sesión |
| [`crates/runix-secrets`](crates/runix-secrets) | los secretos: cifrados en reposo en el servidor (AES-256-GCM, un nonce aleatorio cada vez, el repositorio y el nombre ligados al cifrado; la clave en `RUNIX_SECRETS_KEY` o en un archivo de la carpeta de datos legible solo por su propietario), limitados a un repositorio y a algunas de sus ramas, entregados solo a los jobs que los nombran (`secrets: [DEPLOY_TOKEN]`), enmascarados como `***` en los logs por el ejecutor y de nuevo por el servidor, nunca en una línea de comandos. `runix secret set` lee el valor de la entrada estándar; `list` nunca muestra un valor; `set` otra vez hace la rotación, `delete` revoca. En local, `runix pipeline run` los toma del entorno |
| Releases | `runix release create --pipeline ID --version 1.2.0` crea un borrador a partir de un pipeline que pasó: sus notas (escritas a partir del pipeline, o dadas), los checksums de sus archivos (los artefactos del pipeline, `SHA256SUMS` como lo escribe `sha256sum`) y su procedencia (repositorio, commit, rama, pipeline, cada job con su resultado, la máquina y las herramientas que lo ejecutaron, sus tests). `publish`, `unpublish` (nunca se borra, su historial queda), `list`, `show`; una página Releases en la interfaz web. Un pipeline fallido no da release; uno híbrido solo una release simulada, nunca publicada. `runix release simulate` muestra lo que sería una release, aquí, y no publica nada |
| Despliegues | los entornos (`runix env set production --deploy CMD --check CMD --strategy canary --instances 3 --approval --published-only --auto-rollback`) dicen cómo se despliega allí una release; `runix deploy 1.2.0 --to production --wait` la convierte en un pipeline real en el commit de la release, dividido por la estrategia (rolling: una instancia tras otra; recreate: parada, luego todas; blue-green: el color inactivo, luego el cambio; canary: una instancia, luego las demás), ejecutado por los agentes. Aprobaciones, entornos bloqueados, un diario (`runix env show`), una vuelta atrás a mano (`runix env rollback`) o sola cuando un health check falla, y lo que cambia respecto a la versión anterior. Una release simulada nunca se despliega |
| Entornos de preview | `runix env set preview --deploy CMD --preview-url 'https://pr-{number}.preview.example.org' --preview-destroy CMD --preview-expires 72h`: cada pull request cuyo pipeline pasa se despliega en su propio entorno, en su commit de cabeza (sus comandos reciben el commit, `preview-pr-N` y la dirección), la pull request recibe su dirección en un comentario propio, reemplazado sobre la marcha, y la preview se destruye al cerrarse la pull request o al expirar. Un fork nunca se despliega. `runix env previews` las lista. Probado con un agente real y un repositorio Git real: despliegue, fork descartado, destrucción al cerrar y al expirar |
| Servicios de los jobs | `services:` en un job: contenedores iniciados antes de sus pasos y eliminados después (PostgreSQL, MySQL, Redis, RabbitMQ, Elasticsearch, cualquier imagen OCI), en una red propia, con `env`, `ports`, un comando `ready` ejecutado hasta que funcione y su `timeout`. Los pasos los alcanzan con `RUNIX_SERVICE_{NOMBRE}_HOST` y `_PORT`: un puerto publicado en 127.0.0.1 en la máquina, o por su nombre desde un job en contenedor. Un servicio que se detiene o nunca está listo hace fallar el job antes de sus pasos, con sus últimas líneas; el planificador solo envía ese job a una máquina con Docker. Probado con contenedores PostgreSQL reales: una consulta desde un contenedor, una conexión desde la máquina, un servicio nunca listo, uno que se detiene, nada dejado atrás |
| Replay | `runix pipeline replay ID --wait` (o el botón de un pipeline en la interfaz web) vuelve a ejecutar un pipeline pasado en el mismo commit con el mismo plan (inputs, valores de matriz y condiciones tal como se declararon), y lo compara con el original job por job: mismo resultado, mismos artefactos byte a byte (por SHA-256), y qué herramientas o qué sistema cambiaron en la máquina (cada job los registra). Código de salida 0 si se reproduce, 1 si no, con cada diferencia |
| [`crates/runix-simulator`](crates/runix-simulator) | RUNIX LAB, el simulador de máquinas: `runix simulator run --server URL --profile mac-mini` (o `mac-pro`, `arm`, o un archivo de perfil de máquina como el de la especificación) se une a un servidor como máquina simulada. Solo toma los jobs marcados `execution: simulated` (nunca uno real, y un job real nunca va hacia él), reproduce sus pasos con duraciones deterministas, escribe logs en los que cada línea dice `[simulated]`, y puede simular fallos y códigos de salida, de forma reproducible (`--failure-rate`, `--seed`). El servidor nunca toma un éxito suyo por real: el pipeline es híbrido. Sin máquina simulada del tipo adecuado, un job simulado se marca como simulado sin ejecutarse, y lo dice. En un Mac simulado, el motor de simulación Mac responde por las herramientas de Apple: `swift build/test`, `xcodebuild` (build, test, archive, `-exportArchive`, `-showsdks`), `xcrun simctl`, `codesign`, `xcrun notarytool`, envíos a App Store Connect; comprueba sus parámetros frente a la máquina simulada (sus SDK: iOS, macOS, watchOS, tvOS, visionOS; sus dispositivos de simulador), falla con los códigos de salida de las herramientas reales (64, 70…) y dice, línea a línea, que no se compiló, firmó, notarizó ni envió nada |
| [`crates/runix-tests`](crates/runix-tests) | el motor de tests: un paso `- tests: junit.xml` (un archivo, o una carpeta de informes) lee JUnit XML, el idioma común de cargo-nextest, pytest, jest, xcodebuild…, incluso cuando un paso anterior falló; cada test se guarda con el run (suite, nombre, resultado, duración, motivo del fallo). `runix tests` da el último run, los tests fallidos y los más lentos, los **inestables** (pasaron y fallaron en el mismo commit, sin nada sin confirmar) y las regresiones de duración. Los agentes envían sus tests al servidor, que los guarda (también en la base) y hace lo mismo a través de los pipelines, por rama, runner y plataforma: `GET /api/v1/tests`, `runix tests --server URL [--branch --runner --platform]`, la página Tests de la interfaz web, y los tests de cada job en su página |
| [`crates/runix-monorepo`](crates/runix-monorepo) | la inteligencia monorepo: los paquetes de un workspace Cargo o npm y sus dependencias, leídos del repositorio (`runix affected --graph`); los paquetes que un cambio toca, directamente o por lo que depende de ellos (`runix affected --since REF`); un job con `packages: [api]` solo se ejecuta cuando un cambio toca alguno (`runix pipeline run --since REF`), y si no, dice por qué; en el servidor, un push recibido por webhook hace lo mismo con los archivos del push (una rama nueva o un push forzado lo ejecuta todo). Conservadora: un lockfile, un manifiesto de workspace, la configuración de la CI, un archivo fuera de todo paquete, o no saber qué cambió: todos los jobs se ejecutan |
| Benchmarks (RUNIX LAB) | `runix lab benchmark scheduler\|queue\|pipeline\|api\|machine` pone RUNIX bajo carga con el código real: el propio scheduler, o un servidor real iniciado en el proceso, manejado por agentes reales a través de su API (por defecto 1000 pipelines, 10000 jobs, 1000 máquinas simuladas). El informe: número, duración, rendimiento, latencias mediana, p95 y p99, memoria máxima y CPU, fallos, saturación, y la comparación con el informe anterior, guardado en `.runix/benchmarks/`. En release en un solo ordenador: 10000 jobs de 1000 pipelines a través de la API en unos 8 s, sin fallos |
| Fallos (RUNIX LAB) | solo en un servidor iniciado con `--lab`, `runix lab fault` inyecta fallos con efectos reales, cada uno un comando para guionizar y repetir: `machine offline NOMBRE` (el agente deja de oírse: sin jobs, contado como perdido, sus jobs vuelven a la cola o fallan), `machine unhealthy NOMBRE` (sin jobs nuevos), `network latency --ms 500` (cada respuesta con retraso), `job timeout --job NOMBRE`, `job fail --job NOMBRE --code 42` (el job agota de verdad su tiempo o falla), `storage disk-full` (artefactos nuevos rechazados); `--duration 30s` para que termine solo, `list`, `clear` |
| Observabilidad | `GET /metrics` en el formato de texto de Prometheus (con un token): peticiones HTTP por ruta, método y estado con un histograma de sus duraciones, agentes en línea/fuera de línea y reales/simulados con sus jobs en curso y su capacidad, jobs por estado, pipelines por resultado, asignaciones del scheduler y tiempo de espera de los jobs en la cola (un histograma), subidas de artefactos por resultado, despliegues, fallos del lab. `GET /api/v1/health` comprueba de verdad cada servicio: PostgreSQL responde a una consulta, el almacén de artefactos escribe un archivo y lo vuelve a leer, la clave de los secretos se abre, los agentes en línea (503 cuando un servicio ha caído). `GET /api/v1/alerts`: reglas integradas (un servicio caído, jobs que esperan sin agente en línea, jobs que ninguna máquina en línea puede ejecutar, la mayoría de los últimos pipelines fallidos, fallos en curso). `runix status --server URL` los muestra y falla cuando un servicio ha caído o una alerta es crítica. Con `--otlp-endpoint` (u `OTEL_EXPORTER_OTLP_ENDPOINT`), cada pipeline terminado va a un colector OpenTelemetry por OTLP/HTTP como traza: el pipeline como span raíz, cada job como span hijo desde su puesta en cola hasta su fin, con su resultado, agente, intentos y espera; probado contra el colector oficial, en Docker |
| Recuperación | un servidor que se detiene y vuelve sobre su base de datos no pierde nada de los jobs en curso: el agente sigue ejecutándolos, guarda sus líneas y sus resultados mientras el servidor no responde (o un proxy responde 502–504), y los entrega a su vuelta; las líneas se numeran por intento y un resultado nombra su intento, de modo que un lote o un resultado reenviado (su respuesta perdida) se recibe una sola vez, y el informe de otro intento se rechaza. Probado con PostgreSQL: el servidor detenido 4 s en mitad de un job, el job termina entretanto, sus 20 líneas, su artefacto y su resultado llegan una sola vez, en su primer intento |
| Pausa, reanudación, cancelación | `runix pipeline pause/resume/cancel ID --server URL` (y `--job NOMBRE` para cancelar un solo job): un pipeline en pausa no reparte ninguno de sus jobs hasta reanudarse; uno cancelado termina como cancelado lo que no había acabado, y un job en curso se detiene en su máquina, su grupo de procesos terminado, en un segundo aproximadamente (el agente lo sabe por su latido); lo que depende de un job cancelado no se ejecuta, y un pipeline cancelado no da release. Probado con un agente real: un `sleep 30` detenido en menos de 5 s, la máquina libre para el siguiente pipeline |
| Multinodo | `runix server --database URL --node NOMBRE` lanza un nodo de un clúster sobre un mismo PostgreSQL: el nodo que tiene un bloqueo consultivo de la base dirige y sirve, los demás esperan (503, diciendo qué nodo dirige) e intentan tomar el bloqueo cada medio segundo. Cuando el líder muere, PostgreSQL libera su bloqueo, un nodo en espera lo toma, carga el estado desde la base y sirve; un líder cuya conexión del bloqueo deja de responder deja de servir. `GET /api/v1/nodes`, servido por cualquier nodo: los nodos, su rol, su dirección (`--advertise`). Los agentes reciben todos los nodos (`--server URL,URL…`) y van al que responde, entregándole lo que esperaba. Los nodos comparten su carpeta `--data` (artefactos, clave de los secretos). Probado en un ordenador: dos nodos, el líder eliminado en mitad de un job, el nodo en espera dirige en pocos segundos, el job termina en su primer intento, sus líneas una sola vez, su artefacto descargable desde el nuevo líder. Activo/pasivo: un solo nodo sirve a la vez |
| Copias de seguridad | `runix backup --database URL --data CARPETA --output CARPETA` escribe cada tabla de la base, fila a fila en JSON, en una sola instantánea (el servidor puede seguir funcionando), con sus migraciones, y los archivos del servidor (artefactos, claves de los secretos y de las releases); `runix restore` los vuelve a poner en una base vacía, con el esquema de esta versión (una copia más antigua se restaura en un RUNIX más reciente), y una carpeta sin otras claves. Genérico: una tabla añadida por una migración se guarda tal cual. Probado con dos bases PostgreSQL: tras restaurar, el mismo pipeline, log, artefacto, secreto, release firmada y registro de auditoría, y el servidor numera el siguiente pipeline después de ellos |
| Diagnóstico | `runix doctor` (nombrado en la especificación) dice qué va bien y qué no, sin cambiar nada: esta máquina (sistema, CPU, memoria, disco libre donde corren los jobs, Git, Docker, las herramientas que anunciaría un agente), el workflow del proyecto, un servidor (`--server`: responde y con qué rapidez, reloj comparado, token, versión comparada con la del comando, cada servicio) y una base (`--database`: PostgreSQL y las migraciones de RUNIX, sin aplicar ninguna). Código de salida 1 ante un problema, `--json`. Probado con el binario: token correcto e incorrecto, servidor que no responde, workflow que no se sostiene, PostgreSQL vacío y luego migrado |
| Endurecimiento | cada dirección cliente tiene un presupuesto de peticiones (`--rate-limit`, 200 por segundo por defecto, el doble de golpe): más allá, 429 con `Retry-After`, que los agentes respetan; una dirección cuyas autenticaciones fallan 20 veces en un minuto (`--auth-failures`) recibe 429 hasta que acaba el minuto, de modo que tokens y secretos de agentes no se adivinan a gran velocidad. Cada acción (POST, PUT, PATCH, DELETE, salvo el tráfico de los agentes sobre sus jobs) entra en el registro de auditoría: cuándo, quién (una huella del token, nunca el token; `web`, `webhook` o `anonymous`), desde qué dirección, la ruta, el camino y la respuesta, en PostgreSQL cuando lo hay (sobrevive a los reinicios y al cambio de líder). `GET /api/v1/audit`, `runix audit --server URL`. Cada respuesta lleva `nosniff`, sin marcos, sin referrer |
| Retención de artefactos | un artefacto expira tras el `expire_in:` de su paso (`7d`, `12h`…) o la retención del servidor (`--artifact-retention`, 30 días por defecto, o `never`); más allá de `--artifact-quota`, los más antiguos expiran primero; los artefactos de una release se conservan mientras ella exista. Cada diez minutos, o con `runix artifacts collect` (`POST /api/v1/artifacts/collect`), el servidor hace expirar lo debido (diciéndolo en el log del job) y borra los archivos que ningún artefacto referencia ya, salvo los recibidos o pedidos en la última hora. Probado con un agente real: expiración, release que conserva sus archivos, cuota que retira los más antiguos, archivo recién recibido conservado |
| Firmas de las releases | una release se firma al publicarse (Ed25519, con una clave que el servidor guarda en `signing.key`, o `RUNIX_SIGNING_KEY`): su versión, repositorio, commit, pipeline, fecha de publicación y el SHA-256 de cada archivo. `runix release key` muestra la clave pública (`GET /api/v1/signing-key`); `runix release verify VERSIÓN --key CLAVE ARCHIVOS…` comprueba la firma con una clave que usted guarda, y que los archivos son los de la release, byte a byte (código de salida 1 si no). Probado: un archivo o un commit cambiado, y la firma deja de valer |
| SBOM | `runix sbom` (la nueva crate `runix-security`) escribe la lista de materiales de software de un proyecto a partir de sus lockfiles (`Cargo.lock`, `package-lock.json` versiones 2 y 3): cada paquete de terceros, su versión exacta, su package URL, su huella (SHA-256 para los crates, la integridad npm) y sus dependencias (npm resuelto como Node, desde el `node_modules` más cercano), en CycloneDX 1.6 o SPDX 2.3, en JSON. Verificada por las herramientas oficiales: el CycloneDX de este repositorio (347 crates) por `cyclonedx-cli`, en un test; CycloneDX y SPDX de un proyecto npm real por `cyclonedx-cli` y `spdx-tools` |
| Vulnerabilidades | `runix vulns` consulta OSV (osv.dev: avisos RustSec, GitHub, npm…) sobre cada paquete de los lockfiles: cada vulnerabilidad conocida una sola vez, con todos sus identificadores (RUSTSEC, GHSA, CVE), su gravedad según su vector CVSS v3 (puntuación base calculada como la especificación) o su aviso, y las versiones que la corrigen; código de salida 1 a partir de `--fail-on` (crítica por defecto), de modo que un job bloquea la release. Probado contra la base OSV real. En este repositorio encuentra 9 avisos de `heapless 0.8`, traído por el motor 3D del sitio (`parry3d` → `rstar 0.13`), cuya corrección espera a `parry3d` |
| Secretos filtrados | `runix leaks` encuentra credenciales de servicios conocidos (AWS, GitHub, GitLab, Slack, Stripe, npm, PyPI, SendGrid, Google, claves privadas) en los archivos del proyecto y, con `--history`, en cada commit de cada rama, con el commit que la añadió, aunque otro posterior la haya quitado; nunca mostradas enteras; `runix:allow` ignora una línea; código de salida 1. En el servidor, una credencial impresa en el log de un job se oculta al llegar, se indica en el log y la alerta `secrets-in-logs` la señala. Probado: una clave quitada de los archivos encontrada en el historial, una clave impresa por un job real nunca guardada. Los archivos de texto de cada artefacto se comprueban al recibirse: lo encontrado se guarda con él (ruta, línea, regla, nunca la credencial), se indica en el log, lo señala `secrets-in-artifacts`, y con `runix server --block-leaks` esa release no se publica |
| Pull requests y forks | el webhook Git también acepta las pull requests (GitHub, Gitea, Forgejo) abiertas o actualizadas: el pipeline se ejecuta en su commit de cabeza, desde el repositorio del que vienen, cuando `pull_request:` acepta su rama destino. Desde un fork, nunca se da un secreto a un job, sean cuales sean los secretos definidos para su repositorio, y con `runix server --isolate-forks` sus jobs solo se ejecutan en un contenedor, los demás no. El pipeline dice qué pull request prueba y si viene de un fork. Probado con un agente real y un fork real: la pull request del propio repositorio recibe su secreto, la del fork no |
| Status checks | con un token de la forja (`RUNIX_FORGE_TOKEN`), un pipeline iniciado por un webhook indica `pending` en su commit, luego `success`, `failure` (nombrando los jobs fallidos) o `error` (cancelado), en el contexto `runix/NOMBRE`, con un enlace al pipeline (`--public-url`): la pull request lo muestra. GitHub, Gitea y Forgejo aceptan la misma petición; los estados salen en orden. Probado con una forja sustituta y un agente real |
| Comentario de pull request | con el mismo token, el pipeline de una pull request escribe un comentario en ella al terminar, y lo reemplaza (sin repetirlo) cuando la pull request se actualiza: su resultado y enlace, cada job con sus tests y su cobertura, los tests fallidos con su mensaje, y lo que los análisis encontraron en los logs y los artefactos. Probado con una forja sustituta y un agente real: una ejecución roja y luego verde, un solo comentario |
| Cobertura | un paso `coverage:` lee un informe LCOV (cargo-llvm-cov, grcov, Istanbul/Jest, c8) o Cobertura XML (coverage.py, cargo-llvm-cov, Istanbul), incluso tras un paso fallido: las líneas ejecutadas, archivo por archivo, varios informes de un job sumados; guardada con el job (base, API) y mostrada en el comentario de pull request. Probado: los formatos tal como sus herramientas los escriben, y el informe de un job real hasta el comentario |
| Notificaciones | `runix server --notify notify.yml` (la nueva crate `runix-notifications`): canales de tipo webhook, Slack, Discord, Teams (Adaptive Card de un webhook de Workflows), Matrix o correo (SMTP, SMTPS), cada uno con sus eventos (`failed`, `passed`, `cancelled`, `approval`, `deployment`, `security`, `stuck`: un job que ninguna máquina en línea puede ejecutar desde `stuck_after`; `slow`: un job en ejecución desde `slow_after`; todos salvo éxitos y cancelaciones por defecto), o en su lugar un resumen diario o semanal (`digest:`: los pipelines terminados y los fallidos, los despliegues, las validaciones pendientes) y sus pipelines, ramas (globs) y entornos. Cada evento una vez, en orden, con un enlace al pipeline. Probado con un agente real: un fallo, un éxito, una validación y otra rama, cada canal recibiendo lo que pidió; y con un servidor SMTP real (Mailpit, en Docker): un job bloqueado y un fallo, por correo, una sola vez; y un resumen que cuenta tres pipelines, un job lento indicado una sola vez |
| Políticas de las releases | una release encuentra su SBOM entre los artefactos de su pipeline (el primer archivo JSON CycloneDX o SPDX), y su firma la cubre. `runix server --require-sbom`: sin SBOM, sin publicación. `--block-vulnerabilities critical` (o high, medium, low): sus paquetes se comprueban en OSV al publicarse, y una vulnerabilidad conocida de ese nivel la detiene, nombrada en el rechazo; con OSV inaccesible, no se publica nada. `runix release verify` muestra la SBOM firmada con ella. Probado con un agente real y un OSV sustituto: sin SBOM, con un fallo crítico y con OSV caído, rechazada; con una SBOM limpia, publicada y firmada |
| Documentación | [`docs/`](docs/README.md): un inicio rápido en un ordenador, el formato de los workflows, cada comando de `runix`, cada ruta de la API, y la operación de un servidor (base de datos, archivos, agentes, clúster, observabilidad, límites y auditoría, RUNIX LAB). Verificada por los tests: cada workflow de sus ejemplos lo lee el parser de workflows, cada línea de comandos `runix` el parser de la línea de comandos, cada comando de `runix` está documentado, y la tabla de la API nombra cada ruta del código, ni una más, cada una pedida a un servidor real. En inglés |
| [`crates/runix-cache`](crates/runix-cache) | la caché que se explica: un job con `cache: true` (o `cache: { inputs: ['src/**', Cargo.lock] }`) reutiliza su resultado anterior cuando sus pasos y sus archivos de entrada no han cambiado, en el mismo sistema y la misma arquitectura, artefactos incluidos. Cada hit y cada miss se escribe en su log, con el motivo (`src/a.rs changed`, `its steps changed since run #12`) y el tiempo ahorrado; las entradas caducan a los 30 días, se guardan 1000 como máximo |
| [`crates/runix-db`](crates/runix-db) | la base de datos del servidor: PostgreSQL 18 con SQLx, su esquema en migraciones aplicadas al conectar (agentes con solo el SHA-256 de su secreto, pipelines con su plan, jobs, líneas de log); probada contra un PostgreSQL real en Docker |
| [`crates/runix-cli`](crates/runix-cli) | el comando `runix`: `server`, `agent run --server URL`, `pipeline submit --server URL --wait` (el token en `RUNIX_TOKEN`), `agent status` (el perfil de esta máquina, también en JSON), `pipeline inspect --here` (si esta máquina puede ejecutar cada job, y si no, por qué), `init`, `validate`, `pipeline inspect` (el plan, también en JSON), `pipeline run` (código de salida 0 correcto o híbrido, 1 fallido, 3 en espera de aprobación), `pipeline list` (los runs, registrados en `.runix/runs/<n>/run.json`), `pipeline retry` (vuelve a ejecutar lo que no pasó, con el workflow tal como era, reutilizando los jobs correctos), `job logs` |

```sh
cargo run -p runix-cli -- init                       # .runix/pipeline.yml
cargo run -p runix-cli -- validate                   # ✓ workflow valid · 3 jobs · 3 stages · DAG acyclic
cargo run -p runix-cli -- pipeline inspect --branch dev
cargo run -p runix-cli -- pipeline run                 # logs en .runix/runs/, artefactos en .runix/artifacts/

# Un servidor, un agente, y el pipeline de este repositorio enviado a él
export RUNIX_TOKEN=$(openssl rand -hex 24)
cargo run -p runix-cli -- server --database postgres://… &         # http://127.0.0.1:7878, sin --database: en memoria
cargo run -p runix-cli -- agent run --server http://127.0.0.1:7878 &
cargo run -p runix-cli -- pipeline submit --server http://127.0.0.1:7878 --wait
```

Este repositorio describe su propio pipeline en el formato RUNIX, en
[`.runix/pipeline.yml`](.runix/pipeline.yml), y la CI lo comprueba con `runix validate`.

## El sitio

Escrito únicamente en Rust, con [Paquets](https://github.com/maxlestage/Paquets):

| | |
|---|---|
| Servidor | una `paquets::App`: páginas renderizadas por el servidor, con sus etiquetas SEO y una Content-Security-Policy estricta |
| Navegador | un bundle WebAssembly compilado desde la misma crate: las islas (menú, pipeline en directo, laboratorio en directo, pipeline de Apple, agente Mac, pestañas de workflow, terminal) y las animaciones |
| Estilos | escritos también en Rust (`src/server/style.rs`), servidos en `/site.css` |
| Idiomas | inglés, francés y español: una traducción que falta no compila |
| Mobile first | diseñado primero para un teléfono; nada se desplaza nunca hacia los lados |
| Instalable | una PWA: un manifiesto por idioma, un service worker sin conexión, iconos |
| Exportación estática | `runix-site export dist` escribe todo el sitio en archivos, para GitHub Pages |

| Ruta | Página |
|---|---|
| `/` | lleva a `/en/`, `/fr/` o `/es/` (el idioma del navegador) |
| `/{lang}/` | presentación: visión, pipeline en directo, workflows, runners, sandbox, caché, seguridad, funciones estrella, CLI, despliegue |
| `/{lang}/platform/` | los veintinueve módulos |
| `/{lang}/lab/` | RUNIX LAB: toda una infraestructura de CI en un ordenador, contenedores Linux reales y máquinas simuladas, con un parque en directo que romper |
| `/{lang}/apple/` | el pipeline de Apple: tres motores de ejecución, lo que se ejecuta de verdad en Linux, y lo que exige un Mac |
| `/{lang}/mac/` | el Mac Native Runner: un agente nativo convierte tu Mac en una máquina de build real, con sus pools y su seguridad |
| `/{lang}/architecture/` | servicios, stack, monorepo, principios |
| `/{lang}/roadmap/` | las doce fases |

## Ejecutarlo

```sh
./heroku-build.sh                  # el servidor y el bundle del navegador (pkg/)
target/release/runix-site          # http://localhost:3000 (PORT para cambiarlo)
```

Las comprobaciones, las de la CI:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --lib --target wasm32-unknown-unknown -- -D warnings
cargo test
```

## Todo desde un teléfono

Tres workflows de GitHub hacen el trabajo. Nada necesita un ordenador.

| Workflow | Cuándo | Hace |
|---|---|---|
| [`ci.yml`](.github/workflows/ci.yml) | en cada push | formato, Clippy (servidor y WebAssembly), tests, exportación estática; cuando todo está en verde, **fusiona la rama en `master`** (salvo las ramas llamadas `wip/...`) y lanza los dos despliegues |
| [`pages.yml`](.github/workflows/pages.yml) | tras cada fusión, en cada push a `master`, a mano | exporta el sitio y lo publica en GitHub Pages |
| [`heroku.yml`](.github/workflows/heroku.yml) | tras cada fusión, en cada push a `master`, a mano | despliega `master` en Heroku mediante la API de la plataforma Heroku |

Dos ajustes que hacer una vez, en la aplicación de GitHub o en el sitio móvil:

1. **GitHub Pages**: *Settings → Pages → Build and deployment → Source* → **GitHub
   Actions**. Luego *Actions → Deploy to GitHub Pages → Run workflow*.
2. **Heroku**: *Settings → Secrets and variables → Actions → New repository secret*,
   llamado `HEROKU_API_KEY` (Heroku → *Account settings* → *API Key* → *Reveal*). Luego
   *Actions → Deploy to Heroku → Run workflow*. La aplicación es `runix` (variable
   `HEROKU_APP_NAME` para cambiarla).

Mientras no estén hechos, los dos workflows dicen lo que falta y se detienen, en verde.

### Heroku

La aplicación la construye el [buildpack emk/rust](https://elements.heroku.com/buildpacks/emk/heroku-buildpack-rust)
sobre la pila heroku-26: [`RustConfig`](RustConfig) instala Rust,
[`heroku-build.sh`](heroku-build.sh) compila el servidor y el bundle del navegador, el
[`Procfile`](Procfile) lo arranca. [`app.json`](app.json) la describe para el botón
*Deploy to Heroku*:
`https://heroku.com/deploy?template=https://github.com/maxlestage/RUNIX`.

A mano, en una aplicación existente: *Settings → Buildpacks → Add buildpack* → `emk/rust`.

## Créditos

Diseñado y desarrollado por Maxime Nathan Lestage, en la misma familia de proyectos Rust
que [Paquets](https://github.com/maxlestage/Paquets), [Active](https://github.com/maxlestage/Active),
[Vitesse](https://github.com/maxlestage/Vitesse), [Securite](https://github.com/maxlestage/Securite),
[Memoire](https://github.com/maxlestage/Memoire) y [Nuage DB](https://github.com/maxlestage/Nuage).

La licencia de RUNIX está por definir (open source o modelo híbrido).
