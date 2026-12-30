# vink — Roadmap v2

## Objetivo de producto

Que una persona o un agente pueda probar dos builds de una aplicación de Windows con GPU mientras sigue usando su escritorio, localizar la primera regresión y verificar la corrección con la misma prueba. Los primeros usuarios son desarrolladores que trabajan con agentes, autores de mods, estudios pequeños y equipos de QA de aplicaciones nativas.

**Prueba de extremo a extremo.** Lanzar dos versiones desde la misma partida de prueba. Detectar la primera divergencia, reproducir el fallo en otro equipo y acotar el cambio. Aplicar la corrección en una generación nueva y repetir el caso. El informe debe permitir revisar el fallo original, la evidencia de la corrección y cualquier límite de la comparación. Los archivos originales y el escritorio de la persona deben quedar intactos.

## Estado y orden de trabajo (11-dic-2026)

Esta sección fija la secuencia. Los identificadores E0–E8 y 2c.x siguen siendo las referencias de los PR. Actualizar el estado y las pruebas en el mismo PR que cierre o añada un punto. Los comandos de las casillas abiertas son propuestas.

### Dónde estamos

| Referencia | Alcance comprobado |
|---|---|
| Publicado hasta `v0.1.0-alpha.16` | Plan v1, E0–E5 y bloque A. `alpha.16` incorpora 2c.1–2c.5, `compare`, menú, espejo y mosaico, entrada por proceso y control desde la vista, E6.1, el inicio del agente estándar por tarea (8.9) y los botones X1/X2 (8.10). Dos FL27 y dos Big Ambitions recibieron órdenes independientes. El control desde la vista se probó con un script. |
| Publicado en `v0.1.0-alpha.17` | Las generaciones de E6.2a, E6.2b y E6.2c. El replay por condiciones de E6.3a y los casos de E6.3b. `vink shadow` de E7.7. Grabar desde `vink view` de E7.1a y convertir grabaciones en tests de E7.1b. `vink repeat` de E6.5, los informes de E6.6, `vink bisect` de E7.2a y los límites de rendimiento de E7.9. La interfaz de E8.8a, con nombres cambiados sin alias. El historial de ejecuciones de E6.4. Los turnos entre persona y agente de E7.8. El aviso de `vink update` sobre los procesos que siguen con la versión anterior. |
| Publicado en `v0.1.0-alpha.18` | Las claves de perfil de 8.8a, que ahora se rechazan si no existen. De 8.10: `vink up` reconecta una sesión desconectada y el agente vuelve a empezar sus capturas, la entrada se reintenta mientras Windows muestra su escritorio de inicio de sesión, y la vista avisa sobre la imagen y tiene un panel de detalles. |
| Publicado en `v0.1.0-alpha.19` | De 8.10: una tecla con la sesión desconectada dice que hay que ejecutar `vink up`, la matriz de modos de input y dos pruebas de entrada que fallaban a veces. De 8.4: `vink doctor --report` da el controlador de la GPU y el modo del agente, la plantilla de issue pide un resultado por prueba y COMPATIBILITY.md explica cómo probar una app. |
| Publicado en `v0.1.0-alpha.20` | De 8.11: el agente elevado arranca las apps con los permisos normales del usuario, salvo `elevated = true`, y así los juegos de Steam vuelven a funcionar con él. De 8.6: los perfiles `beamng` y `vlc` en la galería. |
| Límites comprobados | Sigue habiendo una sola Child Session conectada. Comparte la cuenta y sus permisos. El registro sigue compartido entre copias, y también los ejecutables de 32 bits y todos los que arranca el agente elevado. La protección frente al inicio de otras apps se probó con agente elevado. Con el agente elevado, los juegos de Steam necesitan [8.11](#validación-desde-ahora), que llega con `alpha.20`; el overlay de Steam y Steam Input siguen sin probar. Faltan las [pruebas de 2c.6](PLAN-SESSION-BACKENDS.md#para-cerrarla-en-este-orden). |
| Medición de referencia | En [cuatro tareas locales](../benchmarks/baseline.md#e3-bucle-de-agente-2026-12-10), las llamadas MCP bajaron de 24 a 7 y los tokens de imagen estimados de 5259 a 2277. Conservar por tarea los tiempos y las condiciones de espera. En dos tareas la comprobación tardó más. |

### Orden de trabajo

**Siguiente · bloque B.** El bloque A se cerró el 11-dic-2026 con `alpha.16`. E6.2, E6.3, E6.4 y E7.8 están hechas. E6.5, E6.6, E7.7, E7.1a, E7.1b, E7.2a y E7.9 también. [E8.8a](#e88--salida-de-010) también. `alpha.17` publica los bloques B y C, y `alpha.18` los arreglos de la prueba de la vista con una persona (8.10). Después quedan las pruebas fuera de este equipo, los pilotos y la demo.

| Bloque | Orden y dependencias | Criterio de cierre |
|---|---|---|
| [A · Consolidación](#a-consolidación-y-alpha16) | A1–A3 protegen los datos. A4 puede avanzar en paralelo. A5 publica `alpha.16`. | Probar fallos de parada y copia, y una actualización desde `alpha.15`. |
| [B · Reproducibilidad](#b-reproducibilidad) | Tras A, E6.2 → E6.4 → E6.3a → E6.3b. E6.5 y E6.6 reutilizan el mismo caso. | Otro desarrollador reproduce el fallo desde el paquete y revisa el resultado sin instalar vink para leer el informe. |
| [C · Diagnóstico de regresiones](#c-diagnóstico-de-regresiones) | E7.2a y E7.7 son prioritarios tras B. E7.8 precede al control manual compartido. E7.9 y E7.1 completan la prueba. | Un cambio conocido se detecta, se acota y se vuelve a probar tras corregirlo. Un resultado incierto queda identificado. |
| [D · Producto y distribución](#d-producto-y-distribución) | Empieza ahora con E8.4, E8.5, E8.7 y E8.9. La demo final depende de C. E8.8 reúne los criterios para `0.1.0`. | Compatibilidad y pilotos documentados, instalación verificada, contrato congelado y versión estable publicada. |
| [E · Investigación](#e-investigación-y-demanda) | Tras la estable, seleccionar según fallos observados y demanda. | Cada investigación termina con mediciones y una decisión de continuar, reutilizar o descartar. |

### Regla de trabajo

- Cada PR identifica el punto, su tamaño (S pequeño, M mediano, L grande), las dependencias y las pruebas que lo cierran. Registrar las ideas nuevas antes de programarlas.
- La configuración propia de cada app va en perfiles o argumentos. Mantener el comportamiento compartido entre CLI y MCP y comprobar el [contrato](../PROTOCOL.md) cuando cambien las interfaces.
- **En alpha se pueden romper los nombres antiguos** (decidido el 12-dic-2026). Al cambiar un comando, una opción, una herramienta MCP o un campo, elegir el mejor nombre y quitar el anterior, sin alias ni código de compatibilidad. Anotarlo en las notas de la versión. La compatibilidad se promete desde `0.1.0`.
- Distinguir pruebas unitarias, pruebas en sesión real y validación por otra persona. Anotar versión, entorno, resultado y lo que quedó sin probar. Conservar los casos incompatibles.
- Para cada bloque ejecutable, volver a medir los escenarios afectados de [la línea base](../benchmarks/baseline.md). Incluir errores, tiempos y coste del agente. Evitar comparar flujos con esperas o criterios de éxito diferentes sin explicarlo.

## A. Consolidación y alpha.16

Los riesgos A1–A3 se identificaron al revisar el código. Las pruebas deben reproducirlos con archivos desechables y comprobar la recuperación.

- [x] **A1 · Confirmar la parada (S).** En [`run_profile` y `stop_profile_runs`](../../src/ops.rs), propagar errores y esperar hasta un plazo límite a que termine la instancia seleccionada. Sustituir la espera fija de 500 ms. Si se desconoce su estado, abortar antes de `--fresh`, `--clean-state`, `--state` o de sobrescribir archivos en un reinicio. Comprobar también las operaciones directas sobre una instancia.
  - **Prueba.** Simular una parada rechazada, un agente sin respuesta y una salida lenta con dos copias activas. Ante un fallo, las huellas de los archivos deben permanecer intactas y la segunda copia debe seguir en marcha.
  - *Hecho (11-dic-2026):*
    - `stop_profile_runs` devuelve error si el agente rechaza la parada, no responde o no puede consultarse. Después pregunta hasta que el run ya no está en marcha, con un plazo de `[app] stop_timeout_ms` (10000 ms por defecto). Esto sustituye la espera fija de 500 ms.
    - Si no hay agente, se considera que no corre nada en la sesión.
    - La parada por nombre también espera a que los procesos desaparezcan.
    - `vink stop` falla en lugar de devolver un JSON con `error`.
  - *Operaciones directas revisadas:*
    - `vink state restore` e `instances rm` ya se negaban si no se sabe qué corre.
    - `vink deploy` y `run --deploy` sin `--restart` no paran la app. Es así a propósito (recarga en caliente) y no cambia.
  - *Probado:*
    - **Pruebas unitarias:**
      - una salida lenta que termina, con la otra copia en marcha;
      - un plazo agotado, que nombra la copia;
      - un agente sin respuesta;
      - un agente que desaparece;
      - qué runs cuentan.
    - **En vivo** (agente elevado, dx11-spin `x` e `y` con carpetas propias):
      - `run --instance y --fresh --deploy` tardó 535 ms. `x` siguió en marcha y las huellas SHA-256 de sus archivos no cambiaron.
      - Con un pipe falso que acepta la conexión y nunca responde, `run --instance x --fresh` falló a los 6 s con «Could not tell whether spinstate@x is running», y los archivos de `x` siguieron iguales. `vink stop` falló igual.
  - *Sin probar en vivo:* una parada rechazada por el agente y una app que tarda en salir más que el plazo. Solo se probaron en las pruebas unitarias, porque dx11-spin sale enseguida y el agente real no rechaza.
- [x] **A2 · Restaurar sin perder datos (M, tras A1).** En [`state.rs`](../../src/state.rs), validar el inventario y preparar todas las rutas en una zona temporal. Conservar la versión anterior y registrar cómo recuperar una sustitución interrumpida, incluido `save --force`. Distinguir borrados intencionales, archivos omitidos y errores de copia. Mantener la copia en el cliente sin seguir enlaces.
  - **Prueba.** Simular archivos bloqueados o ausentes, espacio agotado, fallo a mitad del reemplazo y reinicio. Debe recuperarse la versión completa anterior o la nueva, incluso con varias rutas. Un estado incompleto nunca se presenta como restaurado.
  - *Hecho (11-dic-2026):*
    - **Guardar es todo o nada.** Un archivo que no se puede copiar es un error, y con `--force` queda el estado anterior. Solo los enlaces se omiten, y se listan. Los borrados siguen como marcas `.vink-deleted`.
    - **Inventario.** Cada estado lleva `files.json` con tamaño y SHA-256 de sus archivos, y `state.json` guarda la huella de esa lista. Se comprueba antes de parar o borrar nada, y otra vez en lo ya copiado. Los estados anteriores se comprueban por número de archivos y bytes.
    - **Sustitución (`src/swap.rs`).** `--state`, `state restore` y `--clean-state` preparan todas las rutas en `.vink-swap` dentro de la instancia, escriben un diario y solo renombran. Si algo falla, se deshace en el momento. Si vink muere, lo deshace la siguiente orden que use la instancia.
    - **`save --force`** conserva el estado anterior hasta que el nuevo está en su sitio.
    - Un bloqueo evita que dos vink cambien a la vez la misma instancia o los mismos estados. El agente se niega a lanzar una instancia a medias, y no mueve nada él mismo.
    - Encontrado al probar: `run --fresh`, `--clean-state` y `--state` solo paraban los runs del perfil. Si `vink launch` había abierto otra copia con la misma instancia, le cambiaban los archivos en marcha. Ahora se niegan.
  - *Probado:*
    - **Pruebas unitarias:**
      - un fallo y un corte en cada paso de una sustitución con varias rutas;
      - un archivo en uso al guardar, al restaurar y al limpiar;
      - un estado con un archivo cambiado, ausente o añadido, o con la lista cambiada;
      - un estado sin inventario;
      - un corte al reemplazar un estado;
      - enlaces, rutas solapadas y el bloqueo.
    - **En vivo** (agente elevado, dx11-spin `x` con carpetas propias):
      - Con 1501 archivos, se mató `state restore` en 40 momentos distintos y `state save --force` en 30. La instancia quedó siempre con la versión anterior completa o la nueva, y el estado siempre se pudo restaurar.
      - Un cambio a medias preparado a mano se deshizo con `vink run` y con `vink launch`.
      - `--fresh --state` con un estado dañado falló sin parar la app ni cambiar sus archivos.
      - Guardar con un archivo bloqueado falló y dejó el estado anterior.
  - *Sin probar en vivo:* el disco lleno (sigue el mismo camino que cualquier error de copia), un corte de luz, y la negativa del agente a lanzar una instancia a medias (solo en las pruebas unitarias, porque el agente instalado es anterior).
- [x] **A3 · Proteger la evidencia del crash (S, tras A2).** Si está activa la conservación de fallos, distinguir «sin crash» de «no se pudo consultar o guardar». Ante un fallo de protección, conservar la instancia y explicar cómo reintentar. Respetar `keep_failures = 0`.
  - **Prueba.** Provocar el fallo de copia, reintentar y obtener un único `failed-<run>` íntegro antes de limpiar. Verificar retención y repetir con `{instance_dir}`. La persistencia tras reiniciar el agente corresponde a E6.4.
  - *Hecho (11-dic-2026):*
    - Si no se puede guardar lo que dejó el crash, o el agente no contesta a la pregunta, `vink run` y `state restore` se detienen sin cambiar ni lanzar nada. El error dice la causa, que se repita la orden y cómo seguir sin guardarlo (`keep_failures = 0`). Que no haya agente sigue contando como «sin crash».
    - Una copia que falla no borra ningún `failed-<run>` anterior.
    - También cuentan los crashes de copias abiertas con `vink launch --instance`, que no llevan el nombre del perfil.
    - Un `failed-<run>` dañado ya no ocupa el nombre del siguiente.
  - *Probado:*
    - **Pruebas unitarias:** un archivo bloqueado en las carpetas de la instancia y en `{instance_dir}`, el reintento con un único estado íntegro, la retención, y un agente que no contesta, que responde con error o que da una lista inválida.
    - **En vivo** (agente elevado, dx11-spin con un crash real, `0xC0000005`): con un archivo bloqueado, `--clean-state`, `--fresh` y `--restart` fallaron sin lanzar nada ni cambiar el archivo. Al liberarlo, `--clean-state` guardó un único `failed-<run>` y después limpió. Con `keep_failures = 0` no se guardó nada.
  - *Sin probar en vivo:* `{instance_dir}`, porque el agente elevado no acepta perfiles con `env`, y un agente que no contesta.
  - *Límite:* Windows tardó unos 6 s en cerrar la app después del fallo. Si se para en ese intervalo, el agente la ve como parada y no como crash, y no se guarda nada. Se tratará en E6.4.
- [x] **A4 · Instalación verificable (M).** Alinear [el instalador](../../install.ps1), [el actualizador](../../src/update.rs) y [la publicación](../../.github/workflows/release.yml). Distribuir un instalador versionado y documentar cómo comprobarlo desde una referencia de confianza independiente antes de ejecutarlo. Verificar la firma minisign de las sumas y el SHA-256 del ZIP antes de sustituir archivos. Conservar las atestaciones y revisar las instrucciones de Defender con E8.7.
  - **Prueba.** Completar una instalación limpia y una actualización válida. Rechazar una firma ausente o incorrecta y un archivo alterado sin modificar la instalación anterior.
  - *Hecho (11-dic-2026):*
    - `install.ps1` comprueba la firma minisign de las sumas antes de descargar el ZIP, y el SHA-256 del ZIP antes de tocar la instalación. Si la copia falla a medias, vuelven los archivos anteriores. `vink update` sigue el mismo orden.
    - El verificador va dentro del script (Ed25519 y BLAKE2b en C#), porque .NET no los trae y bajar una herramienta obligaría a confiar en ella sin comprobarla.
    - Cada versión publica también `vink-<tag>-install.ps1`, con su línea en las sumas firmadas y su atestación. El README explica cómo comprobarlo antes de ejecutarlo.
    - Se rechazan las versiones sin firma (hasta `alpha.3`).
  - *Probado:* en PowerShell 5.1 y 7 con claves de usar y tirar: instalación limpia, actualización, firma ausente, incorrecta o de otra clave, comentario firmado alterado, ZIP alterado y fallo de copia. La `alpha.15` publicada se instaló en una carpeta temporal y la `alpha.2` se rechazó.
  - *Sin probar:* el flujo de publicación completo y `vink update` por la red, que se ensayan en A5.
  - *Límite:* quien controle las publicaciones de GitHub, pero no la clave, aún puede ofrecer una versión antigua firmada como si fuera la última. `vink update` no baja de versión, pero `install.ps1` sí la aceptaría.
- [x] **A5 · Publicar `0.1.0-alpha.16` (S, tras A1–A4).** Revisar las notas desde `alpha.15`, las limitaciones y los dos roadmaps. Ejecutar formato, Clippy, pruebas del workspace, del contrato y de extremo a extremo con dx11-spin. Ensayar la actualización y la convivencia de cliente y agente de versiones distintas. Publicar, verificar los artefactos descargados y actualizar la CLI y la copia elevada de prueba. Confirmar versiones con `vink doctor` y registrar el resultado.
  - *Preparado (11-dic-2026):* versión, notas y documentos. Pasan formato, Clippy, las pruebas del workspace y del contrato.
    - **Versiones mezcladas, en vivo.** El cliente `alpha.16` pasó los e2e con un agente elevado anterior (dx11-spin con una y dos copias, y Notepad). El cliente `alpha.15` publicado lanzó, escribió, hizo clic, capturó y paró Notepad con un agente `alpha.16`.
    - El actualizador de `alpha.15` lee las sumas por nombre de archivo, así que admite las líneas nuevas del instalador.
  - *Publicado y comprobado (11-dic-2026):*
    - Lo descargado coincide con `SHA256SUMS.txt`. La procedencia de GitHub valida el ZIP y los dos instaladores.
    - `vink update` llevó por la red una `alpha.15` publicada a `alpha.16`, con firma y SHA-256 correctos. El instalador publicado funcionó en PowerShell 5.1 y 7, en carpetas temporales.
    - La CLI y la copia elevada de prueba son los binarios publicados. La lista de apps permitidas no cambió y `vink doctor` no da avisos. Con esa instalación se abrió la sesión, se escribió en Notepad, se capturó y se cerró.
    - *Encontrado:* `vink update` no avisaba de los `vink mcp` que seguían con la versión anterior. Los buscaba por la ruta de `vink.exe` después de renombrarlo. Corregido en `main`.
    - *Sin probar:* el inicio del agente elevado tras reiniciar Windows con esta versión.
  - **Mantenimiento local independiente de la publicación.** Las entradas de `spinstate` se conservan porque las pruebas de E6 las usan. Queda por retirar la copia `.old`.

## Historial de E0–E5

El plan v1 se integró en `fd18c1b`. La revisión de Claude Fable 5.2, GPT-6.2 Sol, Gemini 4 Neon y DeepSeek V4 Pro dio origen a este roadmap. Las etapas siguientes documentan la propuesta original, lo comprobado y sus límites. Las prioridades vigentes están en el [orden de trabajo](#orden-de-trabajo).

---

## E0 — Reconciliación y línea base (S, 1–2 días)

El plan v1 cambió mucho código (diff, observe, OCR, UIA, record, `cli/`, `mcp/tools.rs`). Antes de tocar nada:

- [x] **0.1** Revisar cada hallazgo de E1 contra el código fusionado y marcar los que ya estén resueltos (p. ej. `hide_rdp` ya parece `false` por defecto en MCP).
- [x] **0.2** (definidos en [baseline.md](../benchmarks/baseline.md); el sample es [`examples/dx11-spin`](../../examples/dx11-spin)) Definir tres **escenarios de referencia** que se usarán para medir todo el plan:
  - `notepad`: escribir, guardar, verificar texto.
  - Una app DX11 de ejemplo (sample propio o de Microsoft) con animación continua.
  - `fl27`: navegar menús e iniciar un partido (juego de mando).
- [x] **0.3** (medidos `desktop` 720p/1080p, `notepad`, `dx11` y `fl27` con `bench/baseline.ts`) Medir y guardar la **línea base** en `docs/benchmarks/baseline.md`:
  - latencia de captura p50/p95 (1080p y 720p);
  - tiempo clic → frame observado;
  - llamadas MCP y tokens de imagen por escenario;
  - tasa de clics fallidos por coordenadas.

**Hecho cuando:** existe la tabla de línea base y la lista de E1 está depurada.

---

## E1 — Confianza: fallos que rompen la promesa (S, ~1 semana)

Todos encontrados leyendo el código. **E0.1 (2026-12-09, alpha.9 `fd18c1b`):** se revisaron uno por uno y siguen abiertos todos salvo 1.14; las referencias de línea están actualizadas a ese commit.

**Cerrada el 2026-12-09** en `feat/roadmap-v2`. Los cambios del agente (1.1, 1.2, 1.5, 1.6, 1.7) necesitan reinstalar el agente elevado para verse en vivo.

**Aislamiento**
- [x] **1.1** ✅ (hecho en `a75cfa3`: sesión por `WTSEnumerateProcessesW`) `find_pids_by_name` (`src/process.rs:251`) busca en todas las sesiones. Filtrar por `ProcessIdToSessionId == sesión actual` en `kill_process`, `launch_app`, `query_process_status` y `scaffold --detect`. `vink stop --profile notepad` hoy cierra el Bloc de notas del escritorio principal.
- [x] **1.2** (hecho en `a75cfa3`: nombre exacto y foco verificado) `find_window` usa `contains` en el nombre de proceso (`"code"` casa con `"codec.exe"`): comparar nombre exacto. Comprobar el resultado de `SetForegroundWindow` y no enviar teclado si la ventana pedida no existe.
- [x] **1.3** (hecho en `ebec061`) `shutdown` cierra sesiones por `USERNAME` sin dominio (`src/setup.rs:67`, `cur_user = USERNAME`): comparar por SID.

**Seguridad**
- [x] **1.4** ✅ (hecho en `1d27d07`: copia nombrada por SHA-256 y verificada; elevado carga solo desde Program Files) `resolve_shim_dll_path` (`src/process.rs:283`) reutiliza `%TEMP%\vink\vink_shim_{size}_{mtime}.dll` si existe, sin verificarlo. Nombre predecible + carpeta escribible = DLL arbitraria inyectada por el agente elevado. Verificar hash siempre y, en modo elevado, cargar solo desde la carpeta protegida.
- [x] **1.5** (hecho en `230adb6`: capturas en línea (base64), `args`/`working_dir` en la allowlist) Agente elevado: restringir `out_path` de capturas a la carpeta de vink; `kill` solo a procesos de la sesión; `args` y `working_dir` dentro de la allowlist (hoy permiten DLL hijacking sobre un exe permitido).
- [x] **1.6** (hecho en `230adb6`: exe abierto con `FILE_SHARE_READ` hasta lanzar) TOCTOU en la verificación SHA-256 de la allowlist (`src/policy.rs`): mantener el exe abierto sin `FILE_SHARE_WRITE` entre la verificación y `CreateProcessW`.
- [x] **1.7** (hecho en `1945ec1`) `__COMPAT_LAYER` se pone con `std::env::set_var` global: pasarlo en el bloque `lpEnvironment` de `CreateProcessW`.
- [x] **1.8** (hecho en `6cdc233`) Documentar en `SECURITY.md` que la contraseña se guarda como credencial genérica, legible por cualquier proceso del usuario (con cuenta Microsoft es la contraseña de la cuenta).

**Compatibilidad futura**
- [x] **1.9** ✅ (hecho en `d934460`: clave Run con `vinkw.exe`; `doctor` avisa del VBScript antiguo) El autostart estándar sigue escribiendo `vink-child-agent.vbs` (`src/autostart.rs:72`). Usar `vinkw.exe` (clave Run o tarea no elevada). Microsoft desactiva VBScript por defecto hacia 2027.
- [x] **1.10** (hecho en `01dada4`; el soporte de 2026-07-28 queda en E2.3) MCP `initialize` devuelve la versión que pida el cliente: negociar solo versiones soportadas. Revisar el changelog de la especificación MCP 2026-07-28 (Fable indica que cambia `initialize`).

**Agentes**
- [x] **1.11** ✅ (hecho en `ee5f407`: `coordinates` en cada captura y `coord_space`; 0 % de clics fallidos medido) Captura reducida a 1024 px por defecto (`src/frames.rs:36`) pero clic en píxeles reales (`src/input.rs:285`). Arreglo inmediato: devolver `scale_x/scale_y/origin` en cada captura y aceptar `coord_space: "image" | "window"` en clic/arrastre. (El contrato completo con `frame_id` llega en E2.5.)

**Recursos**
- [x] **1.12** (hecho en `8e0e0bc`: 1 h / 200 archivos) Los PNG de `%TEMP%\vink\mcp_frames` nunca se borran: limpieza por antigüedad/tamaño (desaparecerá con E2.4).
- [x] **1.13** (hecho en `d97d483`: cola por bloques (4 MiB), deltas de `observe` por bytes, `exec` con 1 MiB por flujo) `read_profile_logs` carga el archivo entero: leer la cola con seek. `exec` sin tope de bytes en stdout/stderr: añadir tope.

**Producto**
- [x] **1.14** ✅ Licencia decidida en `main`: AGPL-3.0-or-later para vink y MIT para los SDK (`572024d`, `d0dfff9`).
- [x] **1.15** (hecho: `docs/TROUBLESHOOTING.md`) Documentar limitaciones nuevas: juegos lanzados por Steam/Epic se abren en la sesión del launcher; apps de Store/Game Pass no se lanzan por ruta; cuentas con PIN/Entra sin contraseña probablemente fallen.
- [x] **1.16** (hecho en `edc9b7a`: `up` y `run --up` devuelven `warning`) `vink up --width/--height` ignora la resolución sin avisar cuando queda una Child Session desconectada (se reconecta a la anterior; hallazgo de E0.3). Avisar o cerrar la sesión antes de aplicar la nueva resolución.
- [x] **1.17** (hecho en `d757557`: `init` pone 15 ms si no hay valor (`--frame-interval-ms`), `doctor` avisa) La sesión va a ~30 FPS por defecto (`DWMFRAMEINTERVAL` sin configurar; dx11-spin con vsync da 32 FPS). Que `vink init` ofrezca 15 ms (~60 FPS) y que `vink doctor` avise si no está puesto.

**Hecho cuando:** cada punto tiene test de regresión (unitario o e2e opt-in) y la tasa de clics fallidos del escenario `notepad` es 0.

---

## E2 — Cimientos del runtime (M, 3–5 semanas)

Todo lo demás se apoya aquí. Hacerlo antes evita seguir construyendo sobre la captura "de un disparo".

- [x] **2.1 Identidad de ejecución (`run_id`).**
  - Cada lanzamiento crea un **Job Object** (`AssignProcessToJobObject` + puerto de finalización) y conserva los handles.
  - Código de salida real (hoy se pierde: `src/process.rs:540`), stdout/stderr en buffer circular, árbol de procesos descendientes.
  - `stop`, `kill`, `status` y `logs` operan sobre un `run_id`, no sobre un nombre.
  - Para launchers que delegan en otro proceso: asociar por sesión + hora de creación y avisar cuando no se pueda demostrar la propiedad.
  - **Hecho** (`src/runs.rs`):
    - El proceso se crea suspendido, entra en un job nuevo y solo entonces arranca, así que ningún hijo escapa del job.
    - Un único puerto de finalización recibe los eventos de todos los jobs (proceso nuevo, salida, job vacío).
    - `--capture-output` hereda solo los extremos de los pipes (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), da stdin `NUL` y guarda 256 KB por flujo.
    - `stop` envía `WM_CLOSE` a las ventanas del run, espera `grace_ms` y después `TerminateJobObject` más `TerminateProcess` para los procesos inferidos.
    - `--wait-process` prefiere procesos o ventanas nuevos frente a los que ya existían antes del lanzamiento.
    - `stop --profile` detiene los runs con la etiqueta del perfil. Solo cae a nombres de proceso, con una nota, si el agente no conoce ningún run de ese perfil.
    - Expuesto en la CLI (`launch --capture-output --label`, `runs`, `stop|kill|process-status|logs --run`) y en MCP (`run_id`/`label` en `vink_launch`, `vink_stop`, `vink_kill`, `vink_process_status` y `vink_logs`).
  - **Verificado en la Child Session:**
    - `cmd /c ... exit 7` devuelve `exit_code: 7` con stdout y stderr separados.
    - `cmd` sin argumentos termina por EOF.
    - dx11-spin se cierra con `WM_CLOSE`.
    - Notepad con cambios sin guardar se termina tras el plazo.
    - Lanzar vía `explorer.exe` da `target_ownership: inferred` con aviso, y `kill --run` lo termina.
    - Un dx11-spin arrancado fuera de vink sobrevivió a `stop --run`, `stop --profile` (dos veces) y `kill --run` de los demás.
- [x] **2.2 Concurrencia y recibos.**
  - Sustituir el mutex único `busy` (`src/agent.rs:144`) por: lock de input, captura sin lock sobre el último frame, pool de `exec`, `kill` prioritario.
  - Cada operación lleva un ID y un plazo comprobado al salir de la cola. Estados: `queued → started → done | expired | indeterminate`.
  - Reintentar con el mismo ID consulta el recibo en vez de repetir la acción.
  - **Hecho** (`src/dispatch.rs`):
    - Tres carriles. **input**: uno a la vez. **exec**: pool de 4. **free**: capturas, consultas, `wait_window`, `launch`, `kill` y `stop`, que no esperan a nadie.
    - `id` y `deadline_ms` son campos opcionales del sobre, compatibles con el protocolo v2.
    - El fallo con pánico se captura como `indeterminate`; la release usa unwind.
    - Nueva op `receipt` y error `id_reused`. `status` muestra la ocupación de cada carril.
    - La CLI y MCP dan id a cada acción y un plazo de 15 s a input y exec. Si se pierde la respuesta, leen el recibo en vez de reenviar.
  - **Verificado en la Child Session:**
    - Con un `wait_window` de 4 s en curso, `mouse_move` tardó 3 ms y la captura 238 ms. Antes ambos esperaban al mutex.
    - Cinco `exec` de 3 s: cuatro en paralelo y el quinto en cola 3,3 s.
    - Con el pool lleno, `status` respondió en 2 ms y `kill` en 28 ms.
    - El mismo id enviado tres veces (una de ellas mientras el primero corría) ejecutó el comando una sola vez. El reintento esperó al primero y devolvió `replayed`.
    - Un `mouse_move` con `deadline_ms: 500` detrás de un `type_text` largo quedó `expired` a los 512 ms sin ejecutarse.
    - Sin probar en vivo: la recuperación por recibo de una respuesta perdida en el cliente. Requiere que venza el timeout de lectura (60 s o más).
- [x] **2.3 Protocolo v3.**
  - Conexión persistente con framing por longitud (hoy: una petición por conexión, `src/agent.rs:219`).
  - Cargas binarias en banda (frames) para no depender de disco compartido.
  - Negociación de **capacidades** en vez de igualdad exacta de versión.
  - Suscripción a eventos: ventana creada/destruida/en primer plano (`SetWinEventHook`), proceso terminado (Job), línea de log nueva, pantalla estable.
  - **MCP 2026-07-28:** sin `initialize`; versión por petición en `_meta`, descubrimiento con `server/discover` y error `UnsupportedProtocolVersionError`. Mantener las versiones actuales (2025-11-25, 2025-06-18, 2025-03-26, 2024-11-05) mientras los clientes migran.
  - **Hecho (2026-12-09):**
    - **MCP** (`c42cd9e`): solo 2026-07-28, sin compatibilidad con las versiones con `initialize` (decisión: estamos en alfa). `server/discover`, `_meta` validado por petición (-32022 con las versiones soportadas, -32602 si falta), `resultType`, `ttlMs` y `cacheScope`; herramienta desconocida → -32602. `initialize` responde -32022.
    - **Protocolo 3** (`b95814b`): `VNK3\n` + hello con features (`receipts`, `lanes`, `attachments`, `events`). Frames `[u32 json][u32 bin][json][bin]` con `seq`; respuestas fuera de orden. Pipe overlapped en ambos extremos. Un cliente v2 recibe un error legible en su formato. La captura viaja como adjunto binario: el agente ya no escribe archivos y `base64` sale del protocolo del agente.
    - **Eventos** (`src/events.rs`): `subscribe`/`unsubscribe`, `window_shown`/`window_closed`/`foreground` (WinEvent), `process_exited`/`run_ended` (Job), `log_line`, `screen_stable`/`screen_changed` (huella de miniatura que no registra frames). Últimos 1024 eventos con `after_seq`. CLI `vink events`, MCP `vink_wait_event`.
  - **Verificado en la Child Session:**
    - Claude Code 2.1.339 conecta y llama herramientas con el servidor MCP solo-2026-07-28, incluida `vink_screenshot` con imagen.
    - Seis peticiones a la vez en una conexión: `ping` 1 ms, `mouse_move` 1 ms, `status` 3 ms y captura JPEG 14 ms (35 KB binarios, sin base64), mientras `wait_window` (2 s) y `exec` (2,1 s) seguían.
    - Un cliente v2 recibe `Protocol mismatch` como línea JSON; un feature desconocido (`warp`) queda fuera de la negociación.
    - Notepad lanzado como run: `process_exited` del stub (código 0), `window_shown` y `foreground` de la ventana real, `window_closed` al pararlo.
    - `--after 0` reproduce los cuatro eventos en 39 ms; `log_line` llega sin `\r`; `screen_stable` a los ~1,1 s con `--quiet-ms 800`; `screen_changed` al abrir Notepad.
    - `vink_wait_event` por MCP: reproduce con `after_seq`, el cursor avanza evento a evento y el timeout indica el último seq.
- [x] **2.4 Motor de captura persistente.**
  - `CaptureEngine` vivo en el agente: **Windows.Graphics.Capture** por HWND como vía principal; `IDXGIOutputDuplication` persistente como respaldo.
  - Usar `DirtyRects`, `MoveRects`, `LastPresentTime` y `AccumulatedFrames` (hoy se ignoran).
  - Reescalado en GPU; JPEG/WebP vía WIC además de PNG; sin archivos temporales.
  - Cada frame lleva **procedencia**: `frame_id`, origen, escala, HWND, timestamp QPC, generación de ventana.
  - Sustituir la heurística `non_black_ratio` (falla con escenas oscuras).
  - **Migrar** diff, observe y vídeo en bucle del plan v1 a este motor.
  - **Avance (2026-12-09, `8c6dcc3`):** motor WGC persistente por ventana o monitor (`src/wgc.rs`), primero en `auto` con PrintWindow → GDI → DXGI de respaldo; PNG `Fast` en RGB y reescalado en punto fijo. Captura de ventana 18–21 ms p50 (antes 165–219).
  - **Hecho (2026-12-09):**
    - Procedencia en cada captura (`frame`: id, HWND, PID, hora de inicio del proceso, sesión, origen, escala, QPC y contador de frames de WGC) y registro de los últimos 256 frames en el agente (`src/provenance.rs`).
    - `since_frame`: si no hubo frame nuevo, responde `unchanged` sin capturar; los números de frame son únicos aunque se reabra la captura.
    - `DirtyRegions` de WGC como `changed_region`.
    - JPEG vía WIC (`src/wic.rs`). Windows no trae codificador WebP.
    - `blank` sustituye a `non_black_ratio`, también en la elección del respaldo.
    - `diff` y `observe` del servidor MCP migrados a `since_frame`: un `diff` sin cambios pasa de 24 a 3 ms.
    - Decisiones: el reescalado sigue en CPU (2,4 ms, no compensa la GPU) y no se hace DXGI persistente (WGC lo sustituye y DXGI sale negro en la sesión). El "vídeo en bucle" del v1 no existe en el código, así que no había nada que migrar. Cifras en `docs/benchmarks/baseline.md`.
    - **WGC probado con el agente elevado** (reinstalado en Program Files):
      - Captura el escritorio, dx11-spin y Notepad con imagen correcta, en 7–8 ms p50.
      - JPEG, `since_frame` y las acciones con `frame_id` funcionan igual.
      - DXGI tampoco salió negro esta vez (44 ms), así que el negro de antes no depende de estar elevado.
- [x] **2.5 Contrato de coordenadas y precondiciones.**
  - Las acciones aceptan `frame_id`; el agente deshace recorte y escala.
  - Antes de inyectar input se comprueba: misma sesión, PID, HWND, geometría, primer plano y `WindowFromPoint`. Si algo cambió, se devuelve `stale_frame` y se pide nueva observación.
  - Opcional: marcas numeradas sobre la captura y `click { mark: 7 }`.
  - **Hecho (2026-12-09):**
    - `click`, `drag`, `scroll` y `mouse_move` aceptan `frame_id` con x/y en píxeles de esa imagen. El agente los lleva a pantalla con el origen y la escala del frame. `coord_space: "image"` del MCP usa el último `frame_id` del objetivo.
    - Antes de enviar input, el agente comprueba:
      - que la ventana sigue abierta;
      - que son el mismo PID, la misma hora de inicio del proceso y la misma sesión;
      - que la geometría es la misma;
      - que la ventana está en primer plano, en las acciones que enfocan;
      - y con `WindowFromPoint`, que nada tapa el punto.
    - Si algo cambió, devuelve el error `stale_frame` (con `code` en el protocolo) diciendo qué cambió, y no envía nada.
    - `key` y `type` aceptan `frame_id` para escribir solo en esa ventana. En el CLI es `--frame`.
    - `vink record` guarda las acciones hechas sobre un frame con las coordenadas ya resueltas.
    - Las marcas numeradas quedan para E3.7.

**Hecho cuando:** captura p95 al menos 10× más rápida que la línea base; un `wait_window` largo no bloquea capturas ni `kill`; `stop` nunca toca procesos fuera del run.

---

## E3 — Bucle de agente eficiente (M, 2–3 semanas)

Objetivo: menos idas y vueltas, menos tokens, menos `sleep` a ciegas.

- [x] **3.1 `vink_wait_visual`**: esperar a `stable` (N ms sin cambios), `changed` (> umbral) o `non_black`, guiado por eventos de E2.4. *Hecho:* op `wait_visual`; copia en gris de 384 px cada 50 ms, saltándose los frames que WGC no redibujó (`content_seq`); `changed` devuelve cuánto y dónde; `screenshot: true` adjunta el frame final en la misma llamada MCP. Notepad: 4 caracteres tecleados se detectan en ~220 ms, y el cursor parpadeando no cuenta.
- [x] **3.2 `vink_act`**: micro-plan atómico en un solo round-trip (`focus → click → wait changed → type → key → wait stable → screenshot`), con `stop_on_error`. *Hecho:* op `batch` (pasos = peticiones de entrada, esperas y `clipboard_set` de texto) que retiene el carril input durante todo el plan; `src/plan.rs` traduce pasos (`click`, `paste`, `wait`...) para `vink act` y `vink_act`; el grabador guarda los pasos exitosos uno a uno. Notepad: plan de 7 pasos + captura en una llamada MCP (2,0 s); un `wait` fallido detiene el plan.
- [x] **3.3 Portapapeles**: `vink_clipboard get/set` (texto e imagen) para pegar bloques largos en vez de teclearlos. *Hecho:* ops `clipboard_get`/`clipboard_set` (texto Unicode, imagen CF_DIB + formato "PNG"); la imagen viaja como adjunto binario en ambos sentidos (el agente no lee archivos); `paste: true` pega con Ctrl+V en la ventana en la misma llamada. 3771 caracteres con acentos y emoji pegados en Notepad en 190 ms.
- [x] **3.4 `vink_verify_change`**: el bucle del agente de código en una llamada: `stop → deploy → marcar offsets de log → launch → wait stable → captura + log delta + estado + métricas`. *Hecho:* `vink verify` / `vink_verify_change`: `run --restart --deploy` (los offsets los marca el agente al lanzar), `wait_visual` non_black y luego stable, estado del run con memoria y CPU por proceso (nuevo en `runs`), log delta, líneas con pinta de error y tiempos por fase; `ok`/`problems` resumen el veredicto. Perfil de prueba: deploy + launch + espera + informe + captura en una llamada MCP de 1,8 s.
- [x] **3.5 Logs por ejecución**: `vink_logs` devuelve solo lo nuevo desde el inicio del run (offsets por `run_id`), no líneas de ejecuciones anteriores. *Hecho:* `Launch.log_files`; el agente marca inicio y fin de cada log por run (detecta logs reescritos al arrancar o por el run siguiente); `vink_logs {profile}` lee el run más reciente, `history` para la cola completa.
- [x] **3.6 MCP Resources**: `vink://session/status`, `vink://run/<id>/logs`, `vink://windows`, con notificaciones de cambio. *Hecho:* `resources/list`, `resources/templates/list` (`vink://run/{run_id}/logs`), `resources/read` (desconocido → -32602 con `uri`); en la revisión 2026-07-28 las suscripciones van por `subscriptions/listen` (sin `resources/subscribe`): acuse con solo lo soportado, `notifications/resources/updated` a partir de los eventos del agente (ventanas, procesos, líneas de log) agrupados en 250 ms, y resultado final al cancelar. De paso: `vink_launch` de `C:/Windows/System32/cmd.exe` rompía las comillas (cmd lee `/S` en la ruta); ahora la ruta va con barras invertidas.
- [x] **3.7 Observación fusionada**: un único `observe` que devuelve estructura (árbol UIA + OCR con cajas + región cambiada) y solo adjunta imagen cuando hace falta. Se apoya en OCR/UIA del v1. *Hecho:* `vink_observe`: controles con nombre dentro del área cliente `[tipo, nombre, cx, cy]`, líneas OCR `[texto, x, y, w, h]` sin repetir nombres de controles, cambio frente al último observe (con `since_frame`: sin captura si no se redibujó), JSON compacto; imagen `auto`: región cambiada pequeña, o el frame entero si la estructura es pobre (juegos). Notepad: ~1,7 K caracteres y sin imagen (frente a ~700 tokens de imagen); dx11-spin: sin estructura, adjunta el frame.

**Hecho cuando:** en los escenarios de referencia, llamadas MCP y tokens de imagen bajan al menos un 50 % frente a la línea base.

*Resultado (2026-12-10, `bench/e3.ts`):* llamadas MCP 24 → 7 (−71 %) y tokens de imagen 5259 → 2277 (−57 %) en `notepad`, `dx11`, `verify` y `fl27`. Por escenario: llamadas −50 %, −71 %, −83 % y −80 %; tokens de imagen −100 %, −67 %, 0 % y 0 %, porque `verify` y `fl27` conservan su única captura como prueba. `fl27` se midió con el agente elevado. Detalle en [baseline.md](../benchmarks/baseline.md#e3-bucle-de-agente-2026-12-10).

---

## E4 — Entrada de juego (M, 3–4 semanas)

- [x] **4.0 Endurecer el shim** (prerrequisito de 4.2 y del plan de tiempo):
  - sustituir el desensamblador de prólogos hecho a mano (`crates/vink-shim/src/lib.rs:374`) por una librería de hooks probada (MinHook o un crate tipo `retour`), o evaluar la vía AppCompat (`sdbinst`) para el caso `hide_rdp`;
  - sacar la instalación de hooks de `DllMain` (loader lock);
  - trampolines RW → RX, nunca RWX;
  - decidir soporte WoW64 (32 bits) según lo que necesiten los launchers reales.
  - *Hecho:* se evaluaron `retour` (0.4.0-alpha.4, BSD-2-Clause) y `minhook` (0.9.0, MIT/BSD-2-Clause), que dejan los trampolines permanentemente RWX, `minhook-detours-sys` (arrastra `bindgen`/libclang en runtime deps) y `sdbinst` (requiere admin y no cubre `WTSQuerySessionInformation`, XInput ni control de tiempo). Se sustituyó el desensamblador manual por **`iced-x86`** 1.22 (MIT, Rust puro, compila offline en MSVC estable) con `Decoder` + `BlockEncoder` en `crates/vink-shim/src/hook.rs`, reservando páginas de trampolín/relay por hook dentro de ±2 GiB como `PAGE_READWRITE` y pasándolas a `PAGE_EXECUTE_READ` (W^X estricto, nunca RWX; verificado con `VirtualQuery`). `DllMain` solo guarda el handle y desactiva notificaciones de hilo; los hooks se instalan en el export `VinkShimInit(flags)` vía `CreateRemoteThread` (`src/shim.rs`) fuera del *loader lock* y antes de `ResumeThread`. **Decisión WoW64:** solo x64 (sin `vink_shim32.dll`); procesos 32 bits se omiten con aviso claro en `shim_note` (documentado en `docs/ARCHITECTURE.md`). Verificado en vivo en la Child Session con `dx11-spin`: `SM_REMOTESESSION` pasa de `1` sin shim a `0` con `--hide-rdp`.
- [x] **4.1 Teclado y ratón completos**: `key_down`/`key_up` con *lease* (se sueltan solos si el agente muere), ratón relativo (`MOUSEEVENTF_MOVE` sin `ABSOLUTE`) para cámaras 3D, tabla de teclas completa (numpad, puntuación, scancodes).
  - *Hecho:* ops `key_down`, `key_up` y `mouse_move_relative` en protocolo 3 (feature `game_input`, carril input y pasos de `batch`/`vink act`). `src/keys.rs` mantiene *leases* de 100–60 000 ms (5 000 ms por defecto) con hilo *watchdog* de liberación automática, liberación inmediata al cerrar la conexión en clientes persistentes (`vink mcp`) y al apagar el agente. `src/input.rs` añade `send_mouse_move_relative` con reparto exacto sin pérdida por redondeo y completa la tabla de scancodes (numpad, puntuación, F13–F24, bloqueos, multimedia, `0xE0xx`/`ext:`/`sc:` y combos con `Num+`). Expuesto en CLI (`key-down`, `key-up`, `mouse-move-relative`), MCP (`vink_key_down`, `vink_key_up`, `vink_mouse_move_relative`) y `vink act`. Verificado en vivo con `dx11-spin`: teclas `Numpad5`/`;`/`[`, `key-down W Shift --lease-ms 1000` (`held 2` → `held 0` al vencer el *lease*), `key-down`/`key-up A` y `mouse-move-relative 150 -80 --steps 5` recibidos exactamente como `raw 150,-80` vía `WM_INPUT`.
- [x] **4.2 Gamepad virtual.**
  - *Spike (2–3 días)* comparando: hook de `XInputGetState/Ex` en el shim (`xinput1_4`, `xinput1_3`, `xinput9_1_0`) alimentado por memoria compartida `Local\vink-xinput-<pid>` (sin driver); `InputInjector.InjectGamepadInput` (¿llega a juegos XInput?); VIIPER. ViGEmBus está archivado desde nov-2023: descartado como base.
  - Implementar la vía ganadora + herramienta `vink_gamepad` (botones, sticks, gatillos, duraciones, secuencias).
  - *Hecho:* comparativa en [virtual-gamepad.md](../research/virtual-gamepad.md): `InputInjector.InitializeGamepadInjection()` en Win32 no empaquetado sobre Windows 11 Pro x64 se bloquea 121 s y falla con `CO_E_SERVER_EXEC_FAILURE` (`0x80080005`, requiere MSIX + `inputInjectionBrokered` y no aísla por PID); VIIPER/ViGEmBus requieren driver kernel con admin y fugan al escritorio principal. Ganador implementado: hooks en `crates/vink-shim/src/xinput.rs` sobre `xinput1_4`, `xinput1_3` y `xinput9_1_0` (`XInputGetState`, `XInputGetStateEx` ordinal 100, `XInputGetCapabilities`, `XInputSetState`, `XInputGetBatteryInformation`, `XInputGetKeystroke`) + `LoadLibraryExW` para carga dinámica, leyendo estado por *seqlock* sin bloqueos desde `Local\vink-xinput-<pid>`. Lado agente en `src/gamepad.rs` (pre-adjunto en `launch --gamepad` / perfil `gamepad = true` o al vuelo por `vink gamepad`, con secuencias y *leases* de retención). Expuesto en CLI (`vink gamepad`), MCP (`vink_gamepad`) y `vink act`. Verificado en vivo con `dx11-spin` leyendo `xinput1_4.dll`: adjunte al vuelo (`a,rb`, `lx=1.0`, `rt=1.0` → `0x1200`, `lx=32767`, `rt=255`, `player 200→220`), secuencia de 3 pasos en 495 ms, retención con *lease* de 1000 ms (`0x8000` → `0x0000`), plan `vink act` de 5 pasos en 400 ms y llamada MCP `vink_gamepad`.
- [x] **4.3 Validación con FL27**: navegar menús, pasar, tirar, todo con mando. *Hecho (2026-12-10, agente elevado):* con `gamepad = true` en el perfil, solo con `vink gamepad` se fue del título («ENTER», botón A) al menú principal, se navegó con la cruceta (resaltó «Modos carrera» y volvió), se entró en Partido rápido → Partido local, el juego asignó el mando virtual como «Usuario 1», se eligieron los equipos (AF Elbasani contra FC Dinamo City) y se llegó al saque inicial. El saque con A puso el reloj en marcha y pasó el control a otro jugador. Las órdenes de carrera (RB + stick) y tiro (B) llegaron sin error, pero las capturas no bastan para confirmar su efecto. FL27 lee XInput y no hace falta lanzar `FL_2027.exe` directamente: el shim pasa del lanzador al juego.

**Hecho cuando:** el escenario `fl27` se completa de principio a fin solo con gamepad virtual.

---

## E5 — Oráculos: "DevTools" para apps nativas (M–L, 4–6 semanas)

Lo que convierte a vink en herramienta de diagnóstico y habilita la demo viral.

- [x] **5.1 Crash forensics**: minidump (WER `LocalDumps` por exe o mini-depurador en el agente) + módulo y offset de la excepción + **el último frame antes del crash**. Detección de cuelgues con `IsHungAppWindow`. *Hecho:* `src/crash.rs` implementa un mini-depurador dentro del agente (`DEBUG_PROCESS` cuando `hide_rdp = false`, `DebugActiveProcess` tras inyectar el shim cuando `hide_rdp = true`, `DebugSetProcessKillOnExit(false)`). **Compromiso elegido frente a WER `LocalDumps`:** `LocalDumps` vive en `HKLM\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps` y exige privilegios de administrador; el mini-depurador funciona sin elevación, captura la excepción de segunda oportunidad en el acto, escribe el minidump con `MiniDumpWriteDump` en `%LOCALAPPDATA%\vink\dumps\<run_id>-pid<pid>.dmp`, resuelve `<módulo>+0x<offset>` (vía `EnumProcessModulesEx` con respaldo de `LOAD_DLL_DEBUG_EVENT`), guarda el último frame de WGC en `%LOCALAPPDATA%\vink\dumps\<run_id>-last-frame.png` (con respaldo de captura directa), emite el evento `process_crashed` y es opcional con `--crash-monitor` / `crash_monitor = true`. Sin él queda la detección de respaldo por código de salida NTSTATUS y el último frame. **Desactivado por defecto tras validar con FL27:** con el depurador enganchado, FL27 moría con `0xC000041D` en `sider.dll`. En x64, Windows ignora una excepción que escapa de un procedimiento de ventana si no hay depurador, pero con depurador es fatal. Detección de cuelgues con `IsHungAppWindow` por ventana del run.
- [x] **5.2 Rendimiento por run**: FPS, frametime p95/p99 y parones vía **PresentMon** (ETW) filtrado por PID; VRAM y uso de GPU con PDH (`GPU Engine`, `GPU Process Memory`). Correlacionar input aceptado → present → frame observado para distinguir "la app dejó de presentar" de "vink dejó de capturar". *Hecho:* `src/perf.rs` y op `run_perf`. Sesión ETW en tiempo real sobre `Microsoft-Windows-DXGI` cuando el agente tiene permisos (administrador o grupo *Performance Log Users*); sin permisos se degrada con nota explícita (`etw_note`) al respaldo sin elevación basado en marcas `SystemRelativeTime` del motor WGC (`src/wgc.rs`, hasta ~33 Hz en el compositor RDP a 66 Hz) más `DwmGetCompositionTimingInfo`. PDH sin elevación con contadores en inglés (`PdhAddEnglishCounterW`) para `\GPU Process Memory(*)\Dedicated Usage`/`Shared Usage` y `\GPU Engine(*)\Utilization Percentage` filtrados por PID del run. Diagnóstico `present_vs_capture` (`presenting`, `app_hung`, `app_stopped_presenting`, `capture_stalled`, `capture_inactive`, `no_frames`) correlacionando última entrada, último present/frame, `IsHungAppWindow` y refresco DWM.
- [x] **5.3 Salida de depuración**: `OutputDebugString` (DBWIN) además de stdout/stderr de E2.1. *Hecho:* captura dual por PID en buffer circular de 256 KB por run (`debug_output` junto a stdout/stderr en `vink logs --run` y `vink health`): vía `OUTPUT_DEBUG_STRING_EVENT` cuando el mini-depurador está adjunto y vía `src/dbwin.rs` (`DBWIN_BUFFER` / `DBWIN_BUFFER_READY` / `DBWIN_DATA_READY` de la Child Session, sin elevación) cuando no hay depurador (por defecto, sin `--crash-monitor`, o en procesos hijos inferidos).
- [x] **5.4 `vink_health`**: resumen de un run (vivo, colgado, crash, FPS, VRAM, últimas líneas, último frame). *Hecho:* `src/health.rs`, op `run_health` (con frame como adjunto binario), CLI `vink health` (`--out`, `--no-frame`, `--tail`) y MCP `vink_health` (devuelve texto + bloque de imagen `image/png` con el último frame antes del crash o el frame actual). `vink_verify_change` también integra resumen de crash y ventanas colgadas.
- [x] **5.5 `vink bench`**: correr un perfil N segundos y exportar FPS medio, 1 % low, VRAM, a JSON. *Hecho:* `src/bench.rs`, CLI `vink bench` y MCP `vink_bench` (`--seconds`, `--warmup`, `--out`, `--compare <baseline.json>` para delta de FPS medio, 1 % low y pico de VRAM dedicada).
- [x] **5.6 Audio (opcional)**: WASAPI *process loopback* (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`) para comprobar silencio, clipping o sincronía. Verificar disponibilidad dentro de la Child Session. *Hecho (viabilidad verificada):* probado en la Child Session sin elevación con `ActivateAudioInterfaceAsync("VAD\\Process_Loopback")` (requiere hilo MTA y manejador que implemente `IAgileObject`). `ActivateAudioInterfaceAsync`, `IAudioClient::Initialize(AUDCLIENT_STREAMFLAGS_LOOPBACK, 48 kHz / 16 bit / 2 ch)`, `GetService(IAudioCaptureClient)` y `Start()` devolvieron `S_OK` (`bufferFrames = 480`) tanto con audio desactivado como con `vink up --audio`. Con audio desactivado por defecto no hay endpoint de render activo (`EnumAudioEndpoints(eRender, ACTIVE) = 0`), por lo que la app necesita `--audio` (1 endpoint RDP remoto activo) para emitir audio; el bucle de captura de audio queda como viable sin elevación para cuando se necesite.

**Hecho cuando:** se puede grabar la demo: el agente edita un mod, el juego crashea en segundo plano, vink devuelve *"excepción en `my_mod.dll+0x…`"* con el último frame, el agente corrige y muestra el delta de FPS.

*Resultado (2026-12-10, agente estándar sin elevación, Windows 11 Pro 26300, RTX 4060 Ti):* reproducido de extremo a extremo con `examples/dx11-spin` + `crash_mod.dll`. Con `--crash-after-ms 2500 --debug-log e5demo`, `vink health` y `vink_health` (MCP) devolvieron `state: "crashed"`, `exception_code: "0xC0000005"`, `location: "crash_mod.dll+0x1060"`, `access_violation: "write to 0x0000000000000000"`, minidump de 99,8 KB, último frame antes del crash de 1282×733 (25,6 KB PNG, fotograma 164 justo antes del crash en el 169) y las líneas `OutputDebugString`. También verificados en vivo: cuelgue (`--hang-after-ms 1000` → `hung: true`, `app_hung`), parada de presents (`--stop-present-after-ms 1500` → `app_stopped_presenting`, `capture_active: true`), DBWIN sin depurador (10 líneas capturadas), PDH sin elevación (15,7 MB VRAM dedicada, 0,2–39,5 % GPU) y `vink bench --compare` entre `--frame-delay-ms 60` y `0 ms` (16,6 → 33,3 FPS medios, +100,6 %; 13,2 → 33,0 FPS 1 % low, +150,0 %). Pendiente de probar con permisos elevados o grupo *Performance Log Users*: la ruta real-time de DXGI ETW (sin la cuantización a ~33 Hz del respaldo WGC).

*Con el agente elevado (2026-12-10, FL27):* DXGI ETW da `timing_source: "etw_dxgi"` con 66 FPS medios, 60,3 de 1 % low y p99 de 16,2 ms (`vink bench --run`). PDH mide 1,69 GB de VRAM dedicada. El monitor de crashes ahora también vigila los procesos que el lanzador crea después (el juego, no solo `FL 2027 start.exe`), y `vink health` lista los vigilados en `crash_monitor_pids`. Con él activo, FL27 murió por `0xC000041D` en `sider.dll+0xfffdd`: vink lo capturó con minidump (1,5 MB) y último frame, pero ese crash solo existe con depurador. Por eso el monitor pasa a ser opcional (`--crash-monitor`).

---

## B. Reproducibilidad

### E6.1 · Estado guardado por nombre

- [x] **6.1 Archivos de estado (PR #45).** Se pueden guardar, listar, restaurar y borrar estados, lanzar con `--state` o `--clean-state` y conservar lo que dejó un crash. A1–A3 cubren la recuperación ante errores. Las claves `HKCU` siguen pendientes de 2c.8.
  - *Diseño (11-dic-2026):*
    - **Solo sobre instancias con carpetas propias.** vink nunca escribe en los archivos originales del usuario. Sin `--instance` y sin `[instances] folders` (o `{instance_dir}`), los comandos de estado se niegan y dicen por qué.
    - **`[state] paths`** dice qué parte de la instancia es estado: saves, `.ini`, cachés. Acepta las mismas variables que `folders`, más `{instance_dir}`. Cada ruta tiene que caer dentro de una carpeta separada o de `{instance_dir}`. Sin `paths`, el estado es toda la instancia: entonces `--clean-state` hace lo mismo que `--fresh`, y restaurar también quita lo desplegado.
    - **`vink state save|restore|list|rm`** (MCP `vink_state`). Un estado guardado es la copia de lo que la instancia tiene en esas rutas: los archivos cambiados y las marcas de borrado, no el juego. Vive en `%LOCALAPPDATA%\vink\states\<app>\<nombre>`, con un `state.json` (de qué instancia salió, cuándo, rutas, archivos y bytes). Un estado de una instancia se puede restaurar en otra de la misma app.
    - **`vink run --state <nombre>`** restaura antes de lanzar; **`vink run --clean-state`** borra solo las rutas de estado y deja lo desplegado. `vink_run` gana `state` y `clean_state`.
    - Restaurar y limpiar piden la instancia parada. Guardar con la instancia en marcha se permite, con aviso, y lista los archivos bloqueados que no pudo copiar.
    - **Snapshot tras un fallo:** lo que un crash deja en la instancia no cambia hasta que algo la vuelve a tocar. Antes de eso (`vink run` de esa instancia y `vink state restore`), vink pregunta al agente si el último run de la instancia acabó en crash y, si es así, guarda su estado como `failed-<run>`. `[state] keep_failures` (por defecto 5, `0` lo apaga) limita cuántos quedan por app. Así copia siempre el cliente, con los permisos del usuario. El agente elevado no copia nada dentro de carpetas que el usuario controla, donde un enlace le haría leer o escribir como administrador. La copia nunca sigue enlaces ni uniones.
    - *Límites:* si el agente se reinició después del crash, ya no lo sabe y no hay snapshot. Los comandos de estado van por perfil: sin perfil no hay `[state]`.
    - *Fuera por ahora:* las claves `HKCU` (esperan a 2c.8) y el snapshot cuando la app se cuelga sin cerrarse.
  - *Probado (11-dic-2026, agente elevado, Windows 11 Pro 26300):*
    - Con dx11-spin como instancia `b`, `[instances] folders = ["{app_dir}"]`, `[state] paths = ["{app_dir}/saves"]` y un `[[deploy]]`:
      - `vink state save` con la instancia en marcha copió 1 archivo y avisó.
      - Con la partida cambiada y otra nueva, `vink run --state` paró `b`, devolvió `slot1.sav` a su contenido, quitó la partida nueva y dejó lo desplegado.
      - `--clean-state` borró solo `saves`, y lo desplegado siguió ahí.
      - `state list` y `state rm` funcionaron.
      - Se negaron, diciendo por qué: `restore` con la instancia en marcha, `--state` con un nombre que no existe, y una instancia sin archivos propios.
    - Pruebas unitarias:
      - ida y vuelta con marcas de borrado;
      - un estado vacío devuelve los originales;
      - qué rutas forman el estado;
      - una unión dentro de la instancia no se sigue;
      - nombres y partes que se salen;
      - cuántos `failed-<run>` quedan;
      - qué run cuenta como crash.
    - Crash real: con la copia `b` permitida con `--crash-after-ms 3000`, la app murió con `0xC0000005`. Al relanzar `b` con `--clean-state`, vink guardó antes `failed-<run>` con la partida que dejó el crash y el resumen de la excepción, y `state list` lo mostró. Un segundo relanzamiento no repitió el snapshot.
  - *Probado con un juego real (13-dic-2026, `alpha.19`, agente elevado):* BeamNG.drive con el perfil de la galería, `[instances] args = ["-userpath", "{instance_dir}/user"]` y `[state] paths = ["{instance_dir}/user"]`.
    - La copia `b` empezó en la pantalla de privacidad de la primera vez. Se respondió con teclas y llegó a la bienvenida.
    - Con `b` parada, `vink state save privacy-done` guardó 198 archivos (11,7 MiB).
    - `vink run --clean-state` volvió a mostrar la pantalla de privacidad, y `--state privacy-done` empezó en la bienvenida.
    - La copia `c` con `--state privacy-done`, a la vez que `b`, también empezó en la bienvenida. `vink compare`: unos 1016 MB de VRAM cada una y ninguna línea de error.
    - La carpeta de usuario original del juego no cambió.

### E6.2 · Generaciones inmutables

Una **generación** identifica los archivos desplegados. Un **estado inicial** identifica las partidas, ajustes y cachés al arrancar. Una **instancia** recibe ambos y guarda sus propias escrituras. Cada **ejecución** registra las identidades exactas que utilizó. Guardar los identificadores por contenido aunque un alias como `stable` pase a apuntar a otra generación.

```text
Instalación base comprobada
  ├─ generación 12 + estado «partido» → instancia A → cambios de A
  └─ generación 13 + estado «partido» → instancia B → cambios de B
```

**Identidades (definidas el 11-dic-2026; las comparten 6.2, 6.3b, 6.4, 6.5 y 6.6).** Los nombres y alias son para las personas. Lo que se guarda y se compara son estos identificadores:

| Qué | Identificador | Qué lo determina |
|---|---|---|
| Generación | `g-` + SHA-256 del manifiesto canónico (se muestra abreviado) | Rutas relativas, tamaño y SHA-256 de cada archivo desplegado, eliminaciones y base requerida. No entran la fecha, el alias, el perfil ni la revisión de origen: se anotan aparte. |
| Estado | `s-` + SHA-256 de su lista de archivos (`files_sha256`, que ya existe) | El contenido guardado, no su nombre. Los estados sin esa lista no tienen identificador, y se dice. |
| Ejecución | `run_id`, único también tras reiniciar el agente | Arranque del agente y contador. Hoy usa el PID del agente y puede repetirse. Para los clientes es texto opaco. |

- Cada ejecución anota la generación, el estado inicial, el SHA-256 del perfil efectivo y la versión de vink.
- El estado inicial es uno de estos: un estado guardado, vacío (`--clean-state`), heredado de lo que ya tenía la instancia, o desconocido. Solo los dos primeros permiten afirmar que dos ejecuciones partieron de lo mismo.
- Sin generaciones, la ejecución lo indica y sigue funcionando como hasta ahora.
- Un identificador abreviado que coincide con varios se rechaza.

- [x] **6.2a · Crear y elegir una generación (M).** Preparar el despliegue aparte. Publicar el manifiesto y su identificador solo al completar la copia y verificar los SHA-256 de binarios, recursos y configuración declarados. Registrar la base requerida, las eliminaciones, el perfil efectivo y la revisión de origen si existe. Proponer `run --generation` y `rollback` para seleccionar una generación anterior. Mantener el flujo actual de perfiles sin generaciones.
  - **Prueba.** Interrumpir un deploy y verificar que sigue disponible la última generación completa.
  - **Hecho.** `vink generation create|use|rollback|list|alias|rm`, `vink run --generation` y la herramienta MCP `vink_generation`. El perfil admite `[generations] base` y `source`, y pasos `[[deploy]] remove`. Sin generaciones, nada cambia.
  - **Comprobado el 12-dic-2026**, con `dx11-spin`, dos generaciones de 80 MiB y el agente elevado de `alpha.16`. De 25 `create`, 19 se interrumpieron matando el proceso: la generación anterior se pudo usar siempre. De 40 cambios de generación, 19 se interrumpieron: ninguna instancia quedó con archivos mezclados. Dos copias corrieron a la vez con generaciones distintas. Al cambiar y al volver atrás se conservó la partida de `[state] paths`. Se rechazó una generación dañada, una en uso al borrarla y un identificador desconocido, sin parar la copia abierta. La carpeta original no cambió. Las pruebas automáticas cubren además el rechazo cuando cambió la base.
  - **Sin comprobar.** Un corte de luz y un juego real.
- [x] **6.2b · Separar las escrituras (M).** Definir qué rutas pertenecen al deploy y cuáles al estado. Rechazar solapamientos ambiguos, incluidos los perfiles cuyo estado abarca toda la instancia. Detectar cambios de base, ejecutables que sigan compartidos y scripts que escriban fuera del destino preparado. Explicar qué impide reproducir el caso.
  - **Prueba.** Abrir dos copias de la misma generación, modificar y limpiar una, alternar entre dos generaciones y verificar por hash el original, la otra copia, las generaciones y la partida inicial.
  - **Decisión: un archivo es del despliegue o es del estado.** Lo dice el registro de la generación que tiene la instancia. Guardar, restaurar o limpiar un estado que incluya uno de esos archivos se rechaza antes de parar nada. Sin `[state] paths` el estado es toda la instancia, así que con una generación siempre se rechaza. La copia que se guarda tras un crash no se bloquea nunca.
  - **Decisión: el `.exe` de la generación es el que se ejecuta.** vink lo arranca desde la instancia y le hace creer que está en la carpeta original. Vale también para los programas que abre la app. Límites: solo programas de 64 bits (x64) y solo con un agente que acepte cualquier app. El agente elevado con lista de permitidos no lo hace, porque la lista fija el archivo exacto: `vink run` rechaza una generación que trae el ejecutable de la app. Un `.exe` propio deja de atar la generación al original.
  - **Hecho.** `create`, `use` y `run` devuelven `limits`, lo que impide reproducir el caso: scripts que cambiaron la carpeta original o escribieron la ruta temporal en un archivo, programas que siguen compartidos, y perfiles sin `[generations] base` o sin `[state] paths`. `run` cuenta además los archivos que no son de la generación ni del estado.
  - **Comprobado el 12-dic-2026**, con pruebas automáticas: la prueba de arriba por hash, los rechazos, los avisos y, con procesos de consola reales, que arrancan el programa de la instancia y el que este abre.
  - **Comprobado en vivo el mismo día**, con `dx11-spin`. Agente estándar nuevo: dos copias abiertas de la misma generación, cada una con su propio `.exe` según Windows. Se modificó una, se alternó entre dos generaciones y se limpió. El original, la otra copia, las dos generaciones y la partida guardada conservaron sus hashes, y la otra copia no se cerró. Agente elevado de `alpha.16`: rechazó la generación con `.exe` sin parar la copia abierta y ejecutó la que solo trae datos.
  - **Sin comprobar.** Un juego real. En vivo, un programa abierto por la app: lo cubre la prueba con procesos de consola.
- [x] **6.2c · Limitar el almacenamiento (M).** Reutilizar archivos idénticos por contenido manteniendo las escrituras separadas. Añadir cuota, vista previa de limpieza y protección de generaciones referenciadas por instancias, estados y casos conservados.
  - **Prueba.** Dos generaciones comparten recursos, se elimina una y la otra sigue siendo reproducible. Una cuota insuficiente se informa antes de sustituir datos.
  - **Hecho.** `vink generation create` enlaza los archivos que otra generación ya tiene y dice cuánto ahorra. `vink generation clean` borra las que nada necesita, y con `--dry-run` enseña lo mismo sin borrar: qué se iría, qué se queda y por qué. La cuota es `VINK_GENERATIONS_MB` para todas las apps y `[generations] max_mb` para una. La herramienta MCP `vink_generation` tiene la acción `clean`.
  - **Decisión: enlaces duros solo entre generaciones.** No hay un almacén aparte ni un contador de usos que una interrupción pueda dejar mal: NTFS conserva el archivo hasta que se borra su último nombre. Cada enlace se lee y se comprueba por hash antes de aceptarlo. Las instancias reciben siempre copias, así que una app no puede cambiar una generación. Si el script de deploy dejó enlaces a la compilación, se copian antes. Los identificadores y las carpetas no cambian, y una versión anterior de vink las sigue leyendo.
  - **Decisión: sin bloques compartidos de ReFS.** Solo serviría para las copias de las instancias y en discos ReFS. No se pudo comprobar, porque no hay uno a mano.
  - **Decisión: sin cuota por defecto.** Una cifra fija rechazaría compilaciones grandes que hoy caben. Por defecto solo se avisa a partir de 20 GiB (`VINK_GENERATIONS_WARN_MB`). Una cuota que no es un número es un error. vink nunca borra para hacer sitio.
  - **Decisión: qué protege una generación.** Un alias, la instancia que la tiene y el estado guardado que se hizo con ella: `rm` y `clean` la conservan. `clean` conserva además la que daría `rollback` y la última de cada app (`--keep`). Si no se puede leer algo que podría necesitarla, no se borra nada de esa app. El estado guarda ahora su generación en `state.json`. Los anteriores no la tienen y no protegen.
  - **Decisión: el historial no protege.** Cada ejecución añade un registro, así que casi nada se podría borrar en un mes. El registro sigue diciendo qué generación era. Lo que interesa repetir tras un crash es su estado `failed-<run>`, y ese sí protege.
  - **Para E6.3b.** Los casos se añaden en un solo sitio: `Holders::of`, en `src/generation/storage.rs`. `rm`, `clean` y sus motivos salen de ahí.
  - **Comprobado en vivo el 12-dic-2026**, con `dx11-spin`, un agente estándar y compilaciones de 80 MB: la segunda ocupó 9 bytes más. Escribir encima de un archivo en una instancia abierta no cambió ninguna generación. Las dos cuotas rechazaron la compilación nueva con una instancia en marcha, sin tocarla. Un estado guardado, un alias, una instancia y el paso atrás protegieron su generación. La vista previa y la limpieza coincidieron, y otra instancia arrancó después con la que quedaba. También por MCP.
  - **Comprobado con pruebas automáticas** y archivos reales en NTFS: la prueba de arriba por hash; escribir en una instancia no cambia ninguna generación; un archivo dañado no se comparte; la cuota rechaza sin tocar generaciones, alias ni instancias; dos `create` a la vez no ocupan el mismo hueco; la vista previa y la limpieza dan el mismo resultado; una generación en uso no se borra. Se mató un proceso que creaba y borraba generaciones al menos doce veces por pasada: todas las que quedaron estaban completas. El identificador de un mismo despliegue es el mismo que daba la versión anterior.
  - **Sin comprobar.** Un juego real, con muchos archivos grandes: comparar cada archivo compartido exige leerlo otra vez. Discos sin enlaces duros, donde cada generación debería quedarse con su copia. Un corte de luz.
  - **Límites.** El deploy escribe una copia entera antes de compartir, así que necesita ese espacio durante un momento. Los archivos compartidos tienen la misma fecha y los mismos atributos. Si el disco daña uno, afecta a todas las generaciones que lo usan. Las generaciones que ya existían no se juntan entre sí, pero las nuevas aprovechan sus archivos.

### E6.4 · Historial local

- [x] **6.4 · Conservar ejecuciones al reiniciar (M).** Separar el registro de procesos vivos del historial persistente. Guardar un identificador estable, generación, estado inicial, resultado, entorno y referencias a la evidencia. Registrar el cierre inesperado sin depender de que un cliente siga conectado. Distinguir también una app que ya había fallado cuando se la paró (límite de A3). Limitar por edad y espacio, permitir borrar y decidir qué imágenes o logs conservar.
  - **Prueba.** Superar las 64 ejecuciones en memoria, reiniciar el agente y recuperar un crash sin confundirlo con una ejecución nueva ni duplicar el snapshot. Una ejecución interrumpida sin diagnóstico queda como desconocida.
  - **Hecho.** Un archivo por ejecución, escrito por el agente: cómo terminó, generación, estado inicial, perfil, entorno y dónde quedó la evidencia. `vink runs --history`, `vink runs rm` y la herramienta MCP `vink_history`. Los identificadores ya no se repiten al reiniciar. `[history] keep` en el perfil y `VINK_HISTORY*` en el agente eligen qué se guarda y cuánto: 30 días y 512 MB por defecto.
  - **Decisiones.** El agente elevado guarda su historial y sus volcados en `%ProgramFiles%\vink\history`, que el usuario puede leer y no cambiar: antes escribía los volcados en una carpeta del usuario. Los argumentos se guardan tal cual. De las variables de entorno, solo los nombres. Un crash se guarda como `failed-<run>` una sola vez, aunque se borre.
  - **Comprobado en vivo el 12-dic-2026**, con `dx11-spin` y un agente estándar: 73 ejecuciones seguidas con identificadores distintos, 64 en memoria y todas en el historial. Al matar el agente, el crash anterior se recuperó una sola vez, la app abierta siguió con el mismo identificador y se pudo parar, y la interrumpida quedó como desconocida. Una app que Windows estaba dando por fallida contó como crash en cinco de cinco paradas. También el estado inicial con y sin generación, los volcados, el borrado, la consulta sin agente y por MCP.
  - **Sin comprobar.** El agente elevado con su carpeta en Archivos de programa, que exige instalar la próxima alpha. En vivo, los límites y `VINK_HISTORY=off`: los cubren las pruebas automáticas. Un juego real.
  - **Corregido después.** Cada ejecución que terminaba releía todo el historial para limpiarlo antes de escribir la siguiente. Con muchas seguidas, un agente que se cerraba podía perder los últimos registros. Ahora escribe primero lo pendiente, de cada ejecución solo su registro más nuevo, y limpia una sola vez. Al cerrarse espera mientras se sigan escribiendo registros, y no 3 s en total: en el servidor de pruebas cada uno tardaba unos 90 ms y solo llegaron 39 de 67.
  - **Límites.** Una ejecución recuperada tras reiniciar el agente pierde la salida anterior y solo se siguen los procesos que ya tenía. Si se para la app antes de que Windows empiece a informar del fallo (entre 0,1 y 1,4 s), cuenta como parada.

### E6.3 · Caso reproducible

- [x] **6.3a · Replay por condiciones (M).** Enlazar cada objetivo lógico con su nuevo run y ventana. Usar condiciones de UIA, OCR, imagen o salud con plazos acotados y conservar los tiempos originales como referencia. Detectar la primera desviación y detenerse si el objetivo es ambiguo. Mantener la lectura de grabaciones JSONL anteriores y señalar sus límites.
  - **Prueba.** Variar PID, posición de ventana y tiempo de carga con dos copias abiertas. Ninguna acción debe terminar en la copia equivocada.
  - **Hecho.** `vink replay` enlaza cada paso con su nuevo run y ventana, espera a sus condiciones y se detiene en la primera diferencia (`deviation`). `vink record expect` añade comprobaciones. `--link`, `--any-title`, `--size-tolerance` y `--allow-unlinked` resuelven los casos dudosos. Las grabaciones anteriores se leen y el resultado explica sus límites.
  - **Comprobado el 12-dic-2026** con `dx11-spin` y el agente elevado de `alpha.16`. Con PID nuevos y dos o tres copias abiertas, cada clic y tecla llegó a su copia. Dos runs con el mismo nombre detienen la reproducción hasta elegir uno con `--link`. También se probaron una app que abre 4 s tarde, otra que no abre, otro tamaño, un crash, controles, imagen, salud y una grabación en el formato anterior.
  - **Solo en pruebas automáticas.** Ventanas en otra posición: la app de prueba ocupa toda la sesión y no se pudo mover. Las comprobaciones de texto que se cumplen: en vivo solo se vio el rechazo. Falta un juego real.
- [x] **6.3b · Exportar e importar (M).** Versionar el paquete con manifiesto, estado **previo** al arranque, acciones, comprobaciones, entorno, frames y diagnóstico final. Distinguirlo del snapshot posterior al crash. Referenciar los archivos que deba aportar el destinatario. Excluir secretos, partidas personales y volcados salvo selección y revisión explícitas. Verificar integridad y rutas antes de importar. Abrir un paquete solo muestra su contenido. Exigir una decisión explícita antes de ejecutar acciones importadas.
  - **Prueba.** Otra persona con la base compatible reproduce el mismo fallo sin reconstruir el perfil a mano. Una base distinta o un paquete dañado se detecta antes de lanzar nada.
  - **Hecho.** `vink case export`, `show`, `import`, `trust`, `run`, `list` y `rm`, y la herramienta MCP `vink_case`. El paquete es un ZIP con un `case.json` versionado y el tamaño y el SHA-256 de cada archivo. `case run` repite los pasos en una instancia propia y responde igual, distinto o no concluyente. Con `--generation` repite lo mismo con un arreglo. Un crash es el mismo si coinciden la excepción, el módulo y el desplazamiento.
  - **Decisión: exportar en dos pasos.** La primera llamada no escribe nada: enseña todo el contenido y su identificador. La segunda lo escribe con `--reviewed <id>`, y falla si algo cambió. Sirve porque el mismo contenido da siempre el mismo identificador.
  - **Decisión: qué queda fuera.** El estado, la compilación, los valores de las variables, el volcado, la salida y los logs solo entran si se piden uno a uno (`--include`). Si no, se nombran y quien recibe pone los suyos. Las carpetas se escriben como `<vink:user>` o `<vink:app_dir>`. vink avisa si el nombre de la cuenta o del equipo sigue en algún texto, pero no puede saber qué más es privado: el texto tecleado, los comandos, los títulos y la última imagen van tal cual.
  - **Decisión: el permiso lo da una persona.** Importar no ejecuta nada. `case run` se niega hasta `vink case trust`, que no existe por MCP. El permiso está fuera del paquete y vale para ese contenido y esa app.
  - **Decisión: un caso importado protege su generación** frente a `rm` y `clean` (E6.2c), y deja de hacerlo con `vink case rm`.
  - **Comprobado con pruebas automáticas:** el ciclo entero entre dos carpetas que hacen de equipos distintos, con la compilación y el estado iguales por contenido; qué falta cuando no se incluyen; archivos alterados, rutas que se salen y pasos que una grabación no tiene; otra versión de la app; el permiso, y los tres veredictos.
  - **Comprobado en vivo el 12-dic-2026**, con `dx11-spin`, un agente estándar y otra carpeta como si fuera otro equipo. Un crash grabado con su compilación y su partida se exportó en dos pasos, sin el valor de la variable ni el nombre de la cuenta. Importado, se negó a ejecutarse sin permiso y sin la variable. Con ambos repitió el mismo crash (módulo y desplazamiento), y con otra generación salió distinto. La carpeta de la app no cambió. Se rechazaron un archivo alterado y otra versión de la app. Un cierre normal también se repitió, por línea de comandos y por MCP.
  - **Corregido al probarlo.** `vink run` para la copia que hubiera antes de abrir otra, y ese paso quedaba en el caso: al repetirlo podía parar una copia que la otra persona tuviera abierta con el mismo nombre. Ahora exportar lo deja fuera y lo dice, y un paquete que pare algo que no abrió se rechaza. Los pasos sobre una copia que ya estaba abierta se avisan. Si no se sabe dónde fue un crash, el caso y el veredicto lo dicen. Las carpetas conocidas se ocultan también escritas con su nombre corto de Windows (`RUNNER~1`): lo vio el servidor de pruebas.
  - **Sin comprobar.** Otro equipo de verdad. Un juego real. El agente elevado.
  - **Límites.** vink no juzga si los pasos son inofensivos: pueden incluir comandos, y la Child Session no es un sandbox. Un fallo que depende del momento puede necesitar varios intentos.

### E6.5 y E6.6 · Repetición e informes

- [x] **6.5 · `vink repeat` (M).** Reponer los mismos datos antes de cada intento. Clasificar éxito, fallo de la app, timeout, desviación y error de infraestructura. Guardar frecuencia, firma del fallo y enlace a cada ejecución.
  - **Prueba.** Un escenario controlado falla en intentos conocidos y el resumen refleja exactamente esos intentos. Los errores de entorno no se atribuyen a la build.
  - **Hecho.** `vink repeat CASO --times N` y la herramienta `vink_repeat`. Cada intento es un `vink case run`, que repone el estado y la generación. Clases: `passed`, `app_failed`, `timed_out`, `deviated` y `setup_failed`. Los fallos se agrupan por firma, con sus intentos y sus `run_id`. Se guardan `summary.json` y un `attempt-NNNN.json` por intento.
  - **Decisiones.** Los intentos que no se pudieron hacer no entran en las frecuencias, y tres seguidos terminan la orden. `--expect passed` sirve para probar un arreglo. La generación se elige una sola vez, aunque `latest` cambie. Una app que Windows no puede arrancar cuenta como `setup_failed`.
  - **Corregido de paso.** `vink case run` daba `different` si el agente no respondía, si una persona tomaba el control, si alguien cerraba la app o si la grabación ocultaba un texto. Ahora da `inconclusive`.
  - **Comprobado.** Pruebas automáticas con resultados conocidos. En vivo, con `dx11-spin` y un agente sin permisos de administrador: un caso que falla en los arranques 4 y 6 dio exactamente los intentos 3 y 5, con la firma del fallo original. También un cuelgue en un arranque conocido, una app cerrada desde fuera, el agente apagado durante un intento y antes de empezar, `--until-failure`, `--expect passed`, `--max-ms`, `--up`, los códigos de salida, los archivos y la herramienta MCP.
  - **Corregido en la prueba en vivo.** Si el caso terminó con la app colgada, vink no esperaba a que se colgara otra vez y el intento contaba como bueno.
  - **Sin comprobar.** En vivo, una persona que toma el control durante un intento y Ctrl+C: lo cubren las pruebas automáticas. Un juego real. El agente elevado.
- [x] **6.6 · `vink report` (M).** Generar HTML autónomo y datos estructurados a partir del caso. Incluir acciones, primera diferencia, capturas, logs, tiempos de frame, FPS, VRAM, fallos y datos ausentes. Aplicar la revisión de privacidad de E6.3 y tratar títulos y logs como texto sin ejecutar.
  - **Prueba.** Abrir sin conexión ni instalación de vink, localizar el primer paso fallido y comparar con la ejecución corregida.
  - **Hecho.** `vink report <caso o .zip> [--with <resultado>]... --out report.html [--json report.json]` y la herramienta MCP `vink_report`. La página lleva todo dentro: no tiene scripts y no carga nada de fuera. Arriba está el resultado de cada ejecución. Después, la primera diferencia, los pasos en paralelo, las pruebas y lo que falta. `--with` acepta lo que escriben `vink case run`, `vink repeat`, `vink shadow` y `vink bench`. De `vink repeat` dice cuántos intentos fallaron y cómo. Sin él, el informe es de la ejecución original.
  - **Decisión: la página sale del JSON.** `--json` escribe el mismo contenido, con un número `format`. Lo mismo a la entrada da siempre los mismos bytes.
  - **Decisión: el informe dice si el fallo sigue, no solo el veredicto.** Para `case run`, un arreglo y un fallo nuevo son los dos `different`. El informe mira cómo terminó la app y dónde se pararon los pasos. Solo dice que no falla si todos los pasos fueron como en la grabación y la app no terminó con un error.
  - **Decisión: sin revisión en dos pasos.** Exportar la necesita porque un ZIP no se lee de un vistazo. El informe es un archivo local que se abre y se lee antes de enviarlo. El comando avisa si el nombre de la cuenta o del equipo sigue en algún texto. Las carpetas conocidas se ocultan también en los resultados, la salida y los logs. El volcado nunca entra.
  - **Decisión: solo PNG.** Es lo único que guardan los casos y `vink shadow`. Se comprueba el tamaño antes de decodificar y la imagen se escribe de nuevo, así que sus metadatos no pasan. Las imágenes de una comparación se buscan junto a su `report.json`, nunca en la ruta que diga el archivo.
  - **Decisión: no se calcula lo que nadie midió.** Los tiempos de frame, los FPS y la VRAM solo salen de `vink bench`. El paso del crash original solo se dice si las horas del caso lo dejan claro.
  - **Comprobado con pruebas automáticas:** un caso con crash junto a la compilación que falla, la corregida, una comparación y dos mediciones; textos hostiles en títulos, logs, notas y nombres de archivo; imágenes falsas, dañadas o enormes; resultados de otro caso, dañados o guardados por PowerShell en UTF-16; carpetas y nombres privados, y que no se sobrescriba nada sin `--force`. Las réplicas usan un agente simulado. El aspecto se miró sin abrir un navegador, con parte de la página: en claro y ancho, y en oscuro con el ancho de un teléfono.
  - **Comprobado en vivo** con `dx11-spin`: una generación que falla y otra corregida, con los resultados de `case run`, `repeat`, `shadow` y `bench`, la salida y un log. El informe dice cuál falla y cuál no. Con `--force` da los mismos bytes, rechaza el resultado de otro caso y no sobrescribe. El HTML del log y de la salida se muestra como texto, la carpeta del usuario se oculta y el comando avisa del nombre que queda. También la herramienta MCP.
  - **Corregido en la prueba en vivo.** Los mensajes cuando no existe el archivo del caso y cuando falta la salida, que solo se guarda con `[history] keep`.
  - **Sin comprobar.** Un juego real. Otro navegador que no use Chromium, la impresión y un lector de pantalla.
  - **Límites.** `vink case run` no guarda imágenes ni logs, así que los del informe son de la ejecución original. vink no sabe qué compilación midió cada `bench` ni si una comparación usó los pasos del caso, y el informe lo dice. Los logs de un caso hecho en otro equipo pueden conservar carpetas de ese equipo.

## C. Diagnóstico de regresiones

Conservar la numeración de E7. Antes de cada iniciativa comprobar qué se puede reutilizar de `act`, `compare`, `bench`, `test` y del grabador. Registrar qué merece seguir y qué queda experimental. Los nombres nuevos son provisionales hasta E8.8.

### E7.2 · Localizar el cambio con `vink bisect`

- [x] **7.2a · Primera generación defectuosa (M, tras E6.5).** Revalidar los extremos bueno y malo con el mismo caso. Buscar por bisección si la secuencia admite una transición estable y confirmar las generaciones adyacentes. Si hay fallos intermitentes o evidencia de varias transiciones, ampliar las muestras o devolver candidatos y un resultado inconcluso.
  - **Prueba.** Localizar una regresión conocida, rechazar extremos inválidos y evitar un falso culpable en un caso intermitente.
  - **Hecho.** `vink bisect CASO --good GEN [--bad GEN]` y la herramienta `vink_bisect`. Cada intento es uno de `vink repeat` con otra generación. Resultados: `found`, `not_between`, `came_and_went`, `too_rare`, `unsure`, `not_done` y `out_of_time`. Se guardan `bisect.json` y una carpeta por generación con su `summary.json`.
  - **Decisiones.** Un intento con el fallo basta para dar por mala una generación. Para darla por buena hacen falta al menos tres limpios, o más según la frecuencia del fallo en las malas, y la última buena necesita el doble. El fallo se compara sin la posición dentro del módulo, que cambia en cada build. Una generación con otro fallo se aparta. El orden es el de creación; las que llegaron con un caso de otro equipo solo entran si son un extremo o se nombran con `--among`.
  - **Comprobado.** Pruebas automáticas con resultados conocidos y 1200 búsquedas con fallos al azar (30, 50 y 80 %), con un 5 % de culpables equivocados como mucho. En vivo, con `dx11-spin` y un agente sin permisos de administrador: un fallo que entra en la cuarta de siete generaciones, también con la DLL en otra posición; un fallo que solo sale uno de cada cuatro arranques (79 intentos, sin culpar a otra); extremos equivocados, otro fallo en medio, un fallo que va y viene, `--any-failure`, `--max-ms`, `--max-times`, `--up`, sin agente, una app cerrada desde fuera, los códigos de salida, la herramienta MCP y el resumen en `vink report`.
  - **Corregido en la prueba en vivo.** Tras un crash, Windows puede tardar un momento en soltar las DLL de la app. El siguiente intento no podía borrar la copia anterior y fallaba enseguida. Ahora vink espera hasta 10 segundos. También vale para `vink repeat` y `--fresh`.
  - **Sin comprobar.** Un juego real. El agente elevado. Un caso llegado de otro equipo, que cubren las pruebas automáticas.
- [ ] **7.2b · Reducir los candidatos (L, ampliación opcional tras 7.2a).** Aplicar `ddmin` a grupos compatibles de archivos declarados en el perfil, en copias desechables. Distinguir una combinación inválida del fallo buscado.
  - **Prueba.** Aislar dos archivos que solo fallan juntos y reproducir el resultado. Evaluar después la integración con `git bisect`.

### E7.7 y E7.8 · Comparar y compartir el control

- [x] **7.7 · `vink shadow` (L, tras E6.3a).** Enviar las mismas acciones lógicas a dos instancias con entrada independiente. Esperar a ambas en cada punto de control, con plazo, tolerancias y regiones ignoradas por perfil. Conservar la primera diferencia de imagen, ventana, error o respuesta con las acciones previas.
  - **Prueba.** Dos copias equivalentes con animación y cargas desiguales pasan. Un cambio conocido en B queda localizado en el paso correcto. Si una se cierra, cancelar y soltar los controles de ambas.
  - **Hecho**, con nombre y opciones experimentales hasta E8.8. `vink shadow` y la herramienta MCP `vink_shadow` hacen los pasos de una grabación en dos copias abiertas y encuentran el primero tras el que difieren. Dicen el tipo (imagen, ventana, error o respuesta) y guardan las dos capturas, su diferencia y las acciones previas en una carpeta. `[shadow]` en el perfil fija regiones ignoradas, tolerancias y plazos.
  - **Reutilizado.** Los pasos los hace el motor de `replay`: una grabación ya dice el run, la ventana y las condiciones de cada acción. De `compare` salen la elección de las copias y las líneas de error, y de `imagediff`, las imágenes. Los escenarios no se usan, porque su ejecutor solo habla con el agente real. El agente no cambia.
  - **Decisiones.** Ninguna copia recibe un paso hasta que las dos están listas. Se compara tras cada paso, cuando las dos llevan medio segundo iguales, salvo mientras hay algo pulsado. Se rechaza antes de enviar nada si una copia no tiene entrada propia, si varias encajan o si un paso llegaría a las dos (comandos, portapapeles, clic de UIA). Si un paso cierra la primera copia, la segunda recibe ese mismo paso para saber si también se cierra, y ninguno más. Una captura que falta, o todas de un solo color, da `not_comparable`, nunca `equal`. El servidor MCP queda ocupado mientras dura, 10 minutos como máximo por defecto.
  - **Comprobado** con pruebas automáticas sobre el agente simulado: animación y cargas desiguales, un cambio en un paso conocido, cada tipo de diferencia, el cierre de una copia con teclas y mando pulsados, Ctrl+C, control de una persona, plazos, copias ambiguas, entrada compartida, capturas que faltan y una tercera copia que no recibe nada.
  - **Comprobado en vivo el 12-dic-2026** con dos `dx11-spin` y un agente estándar. Dos copias iguales, y una que responde 1,2 s más tarde, salen iguales. Una que cambia en su cuarta acción sale distinta justo en ese paso, con las dos capturas y la diferencia. Con animación hace falta `--no-image`. Al matar, parar o fallar B con una tecla y un botón del mando pulsados, la comparación se detuvo en ese paso, A siguió abierta y lo pulsado se soltó. Una copia sin entrada propia se rechazó sin enviar nada. Una tecla que cierra ambas sale igual. También por MCP.
  - **Corregido al probarlo.** Una tecla o un clic que cerraba la app nada más pulsarse daba error, porque ya no había ventana donde soltarlo, y `vink record` perdía ese paso. Ya cuenta como hecho.
  - **Sin comprobar.** Ctrl+C en una consola: lo cubren las pruebas automáticas. Un juego real. El agente elevado. La grabación hecha nada más abrir la app guarda su primer título, y entonces hace falta `--any-title`.
- [x] **7.8 · Turnos entre persona y agente (M, antes de combinar vista y automatización).** Indicar en la vista y por MCP quién controla cada instancia. La intervención humana pausa al agente, cancela las órdenes pendientes y libera teclas y botones. Devolver el control explícitamente y recuperar una conexión perdida.
  - **Prueba.** Dos clientes, cambio de dueño durante un lote y desconexión. No se ejecutan órdenes antiguas ni se interrumpe una instancia ajena.
  - **Hecho.** El primer clic, tecla o giro de rueda en `vink view --control` toma esa app. Las órdenes del agente se cancelan con `person_in_control` o `control_changed` y lo que mantenía pulsado se suelta. Se devuelve desde el menú, al cerrar la vista, con `vink control release` o solo, si la vista se cuelga (`--control-lease`). `vink_control` dice quién tiene el control y espera el turno, pero no puede quitárselo a la persona.
  - **Comprobado el 12-dic-2026** con tres `dx11-spin`, uno de ellos con la entrada de la sesión, y un agente estándar de esta versión. Un clic cortó un lote, un arrastre de 6 s y un texto largo en menos de 0,1 s. No se ejecutó nada después ni quedó nada pulsado. El lote de la otra app terminó entero y conservó su tecla y su mando. También se probaron las cuatro formas de devolver el control, una vista cerrada a la fuerza, otra colgada, dos vistas en la misma app, el mosaico, las lecturas, la espera por MCP, `ui-act`, el modo compartido y las dos combinaciones con `alpha.16`.
  - **Fallos que encontró la prueba, ya corregidos.** Una tecla mantenida en una app con la entrada de la sesión bloqueaba el agente entero. El cursor al pasar por la app esperaba a la acción en curso y retenía detrás el clic que debía cortarla.
  - **Falta.** Los clics se enviaron a la ventana de la vista con un script. El ratón y el teclado físicos y un juego real quedan para 8.10.
- [x] **7.9 · Presupuestos de rendimiento (M, tras E6.5).** Permitir límites por escenario de arranque, FPS, p99 de tiempo de frame, VRAM y crashes. Registrar fuente, calentamiento y entorno. Usar pruebas secuenciales repetidas para emitir un veredicto de rendimiento porque en paralelo se comparte la GPU.
  - **Prueba.** Detectar una ralentización conocida, aceptar el control y declarar inconclusa una métrica ausente o incompatible.
  - **Hecho.** `[limits]` en un perfil, que comprueba `vink bench`, y en un escenario, que comprueba `vink test`. Límites: `max_start_ms`, `min_fps`, `min_fps_1pct_low`, `max_frametime_p99_ms`, `max_vram_mb` y `max_crashes`. vink arranca la app y la mide cinco veces seguidas por defecto, y la cierra cada vez. Da `within`, `over` o `inconclusive`, con códigos de salida 0, 1 y 2. `vink bench --times N` también sirve sin límites. El JSON guarda cada medición con su fuente, su calentamiento, su entorno y las otras apps abiertas. `vink_bench` por MCP y `vink report` también dan el veredicto, y el JUnit de `vink test` tiene un caso por límite.
  - **Decisiones.**
    - **Sin comando nuevo.** `vink bench` y `vink test` ya miden y prueban. Los dos usan la misma función para medir. El agente y el protocolo no cambian.
    - **El veredicto se comprueba contando.** Un límite se cumple o se supera si lo dice más de la mitad de las mediciones pedidas. Una lenta no decide. La mayoría es de las pedidas, no de las conseguidas: así lo que falta no puede cambiar el resultado. Un empate es inconcluso.
    - **Los crashes van aparte.** Cuenta cada medición, porque uno ya importa. Un cuelgue o un código de error cuentan igual. Los números de esa medición no valen para el resto. `max_crashes` es 0 si no se dice otra cosa.
    - **El arranque** va desde que se lanza la app hasta que su ventana muestra una imagen que no es de un solo color. El aviso de ventana abierta es más exacto, pero un juego abre su ventana mucho antes de mostrar algo. Si pasa el límite sin imagen, cuenta como superado aunque no se sepa el tiempo.
    - **Qué no vale.** Una métrica sin medir. Tiempos de frame de dos fuentes mezcladas, o de otra que la indicada en `timing_source`. Menos de 100 frames para el 1 % lento y el p99. VRAM de 0, porque Windows responde eso cuando no conoce el proceso. Una app que dejó de dibujar, ya que la media no cuenta los frames que no llegaron. Un límite por encima del refresco con `wgc_frame_timing`, que no ve más que eso.
    - **Lo que no se pudo hacer** (sin agente, una persona con el control, alguien cerró la app) se repite, y a la tercera vez se deja. Si una persona tomó el control, se deja enseguida, porque repetir reiniciaría la app que está usando.
    - **El escenario no usa los límites de su perfil.** Si no, un test normal pasaría a repetirse cinco veces al añadirlos.
    - **`vink bench` cierra solo la copia que abrió.** Antes cerraba todas las del perfil. Es el error de la decisión 2 de la [interfaz](../proposals/interface-freeze.md).
    - Un error de `vink bench` sale ahora con 2, porque 1 significa que se superó un límite.
  - **Comprobado con pruebas automáticas** sobre mediciones conocidas y el agente simulado: una ralentización, el control, una medición lenta, empates, cada límite en su sentido, cada motivo de inconcluso, fuentes mezcladas, crash, cuelgue, código de error, salida normal, app cerrada desde fuera, persona con el control, intentos fallidos, el arranque con y sin imagen, un escenario con límites, el JUnit y el informe.
  - **Comprobado en vivo** con `dx11-spin` y un agente sin permisos de administrador: el control, una ralentización, la fuente equivocada, un límite por encima del refresco, el arranque, crashes con y sin `crash_monitor`, en el calentamiento y al final, un cuelgue, una app que deja de dibujar, `max_crashes = 1`, otra copia abierta que sigue abierta, la app cerrada desde fuera, la sesión apagada a mitad, `--run`, `--compare`, escenarios con sus cuatro resultados y su JUnit, la herramienta MCP y el informe. El arranque medido coincide con el primer frame de la app.
  - **Corregido en la prueba en vivo.**
    - Un crash en el último momento sin `crash_monitor`, o un cuelgue de menos de cinco segundos, daba 0 fallos. Ahora, si la app no dibuja al final, vink espera hasta 7 segundos para saber qué le pasó.
    - Con `wgc_frame_timing` y un límite mayor que el refresco, 13 FPS daban «no se puede saber». Ahora cuenta como superado si la app no llega a la mitad del refresco.
  - **Sin comprobar.** En vivo, una persona que toma el control durante una medición: lo cubren las pruebas automáticas. Un juego real. El agente elevado con ETW.
  - **Límites.** Una pantalla de carga cuenta como primera imagen. El arranque puede verse unas décimas tarde. Los tiempos de frame cubren como mucho los últimos 4096. `vink bench --run` mide una vez y sin límites, porque no arranca la app. No se elige instancia, estado ni generación: eso pertenece a 8.8a y a 7.2a.

### E7.1 · De demostración a prueba

- [x] **7.1a · Grabar desde `vink view` (M, tras E7.8).** Capturar solo con consentimiento visible las acciones dirigidas a la app elegida. Permitir pausar, ocultar texto sensible y marcar resultados esperados.
  - **Prueba.** Un recorrido manual produce una traza revisable sin atajos ni pulsaciones del escritorio principal.
  - **Hecho.** `vink view --control --record FICHERO` prepara la grabación. Se empieza, se pausa y se para desde el menú de la vista. Mientras graba hay una barra roja, `[RECORDING]` en el título y, en el mosaico, un borde rojo en la app grabada. El mismo menú marca resultados esperados: imagen, texto, control o app en marcha. El fichero usa el formato de `vink record` y lo reproduce `vink replay`.
  - **Decisiones.**
    - Ni un comando ni MCP pueden empezar una grabación, ni saber que existe. Solo el menú de la vista. Así un agente no graba a una persona sin que lo sepa.
    - Solo se guarda lo que la vista envió a una app y el agente aceptó. No hay hooks globales. Los atajos que se queda la vista, las otras apps y el portapapeles quedan fuera.
    - Lo que se escribe se oculta por defecto. No hay forma fiable de detectar un campo de contraseña en navegadores, juegos o controles propios, y un detector a medias daría una falsa seguridad. `--record-typing text|keys`, o el menú, lo guarda.
    - El texto oculto no llega al disco, ni cuántos caracteres tenía. El replay se para en ese paso y explica qué hacer.
    - Los gestos sin una orden equivalente se marcan y paran el replay, en vez de perderse en silencio.
    - No cambian el agente, el protocolo ni MCP. El formato sigue en la versión 2 y las grabaciones anteriores se leen igual. Una versión anterior de vink se para en los pasos marcados.
  - **Comprobado con pruebas automáticas.** La conversión de eventos en pasos, los atajos excluidos, los cambios de foco, la pausa, el texto oculto ausente de los bytes del fichero, los resultados esperados, los motivos de cierre y la ida y vuelta por el replay con un agente simulado. El menú y la barra, con una ventana que nunca se muestra.
  - **Comprobado en vivo el 12-dic-2026** con `dx11-spin`, un agente estándar y una ventana de la vista que manejó un script. Antes de empezar no hay archivo. Ni el texto oculto, ni lo hecho antes de empezar o durante la pausa, ni lo hecho en la otra app del mosaico llegaron al archivo. El replay se paró en el texto oculto y siguió con `--keep-going`. Con el texto o las teclas a la vista, y con un arrastre, terminó entero. También las comprobaciones de imagen y de app en marcha, un gesto que no se puede repetir, el segundo archivo, y los cierres por la vista, la app, la sesión y la vista cerrada a la fuerza. Con `vink shadow` en marcha, un clic en la vista lo detuvo y soltó las teclas.
  - **Corregido al probarlo.** En una ventana pequeña, la barra cortaba justo el aviso de que una comprobación no se añadió: ahora va delante. Si la vista se cierra a la fuerza se puede perder el último segundo, y el README ya lo dice.
  - **Con E6.3b y E7.7.** Los casos y `vink shadow` entienden las marcas de estas grabaciones: las notas no son pasos, y lo que la persona dejó fuera se avisa o se rechaza. Una grabación de la vista no arranca la app, así que sola no sirve para un caso.
  - **Sin comprobar.** El ratón y el teclado físicos, el ratón capturado en un juego, teclas muertas y otros métodos de escritura, y marcar un texto o un control que sí exista: `dx11-spin` no tiene ninguno.
  - **Límites.** La traza no arranca la app. Un arrastre se reproduce en línea recta. No se guarda pasar el cursor sin pulsar. No se detecta un PIN pulsado en un teclado en pantalla ni lo privado que se vea en una imagen. No funciona con `--window-frame`.
- [x] **7.1b · `vink compile-trace` (M, tras E6.3a y E7.1a).** Generar un escenario editable con anclas UIA, OCR o visuales y aserciones. Ejecutarlo con `vink test` sin modelo.
  - **Prueba.** Repetir con otra posición de ventana y fallar en el paso esperado si cambia la interfaz. Una futura reparación asistida (`--heal`) propondrá cambios para revisión sin modificar silenciosamente la expectativa.
  - **Hecho.** `vink record to-scenario GRABACION [--learn]` escribe un escenario TOML y sus imágenes al lado. Sirve para las grabaciones de `vink record` y de `vink view`. Las comprobaciones de la grabación pasan a ser pasos. `vink test` gana los pasos que faltaban: clic, arrastre, rueda y cursor sobre un control, un texto o una imagen (`on`), teclas mantenidas, mando, ratón relativo, portapapeles, esperas, `expect_ui`, `expect_health`, `stop`, `todo` y texto desde una variable de entorno (`text_env`).
  - **Decisiones.**
    - **El nombre.** `to-scenario` dentro de `vink record`: quien usa vink conoce «grabación» y «escenario», y «traza» no aparece en ningún otro sitio. No hay herramienta MCP, como tampoco la hay para grabar, reproducir o ejecutar escenarios.
    - **De dónde salen las anclas.** La grabación solo tiene el punto y la ventana. Mirar la app mientras se graba llegaría tarde en la vista, que se entera del clic cuando el agente ya lo aceptó, y retrasaría cada orden en `vink record`. Además leería la pantalla de quien solo pidió grabar sus acciones. Por eso `--learn` repite los pasos con el motor de `replay` y mira la ventana justo antes de cada clic. No cambia el formato y de paso comprueba que la grabación se puede repetir. Sin `--learn` los clics van por posición, y un comentario lo dice.
    - **Orden.** Control con nombre, texto de OCR, imagen de 48 a 192 píxeles alrededor del punto y, si nada es único en la ventana, posición. Una posición exige el mismo tamaño de ventana.
    - **Un solo motor.** `vink test` envía la entrada con el `Replayer` y busca con `replay/spot.rs`, que también usan el replay y la vista. Si el paso falla, dice qué esperaba y qué encontró, y suelta lo que tenía pulsado.
    - **Texto oculto.** Se escribe desde una variable de entorno, que `--learn` también necesita. Desde el último clic anterior no se guardan textos ni imágenes, los nombres de controles se comparan con lo escrito y los títulos de ventanas nuevas quedan por rellenar. `--include-private` lo guarda todo. Las comprobaciones que añadió la persona se conservan siempre.
    - **Lo que falta en la grabación** (gestos, pausas, pasos sin app) es un paso `todo` que falla hasta que alguien lo escribe.
    - El archivo no lleva fechas ni identificadores: la misma grabación da el mismo archivo. No se sobrescribe sin `--force`.
    - Cambia un detalle de `vink test`: los pasos de entrada esperan hasta 10 s a su ventana, y `expect_screenshot` también espera a que coincida. Los escenarios anteriores siguen sirviendo.
  - **Comprobado con pruebas automáticas** sobre el agente simulado: grabar, aprender, escribir y ejecutar con la ventana y su contenido en otro sitio, y fallar en el paso esperado si cambia un botón, un dibujo o un texto. El texto oculto no aparece en el archivo, en las imágenes ni en el resultado aunque la app lo muestre en su título, en un botón, en un texto o desde antes. También la variable que falta, los pasos por rellenar, teclas mantenidas, diálogos, dos copias, perfiles, el mismo archivo dos veces y campos desconocidos.
  - **Comprobado en vivo** con `dx11-spin --form`: `--learn` encontró el campo y el botón por su nombre, el texto por OCR y el dibujo por su imagen. El test pasó con la ventana en otro sitio, más grande y con todo desplazado. Con el botón renombrado falló en ese clic, con el mensaje esperado. Aprender dos veces dio el mismo archivo y la misma imagen. Con una grabación de `vink view`, el texto oculto no apareció en los archivos ni en el resultado.
  - **Corregido en la prueba en vivo.**
    - El OCR de Windows no leía nada en algunas ventanas pequeñas, o leía palabras sin sentido. vink le da esas imágenes al doble de tamaño.
    - Si el OCR creía que el texto estaba inclinado, las posiciones salían desplazadas unos píxeles, también en `vink ocr --find`.
    - Tras un paso `run`, vink perdía la app si esta se cerraba: `expect_health` y `wait_window` con `gone` fallaban.
    - Un comentario hablaba de datos guardados que la grabación no tenía.
    - El proceso de la sesión heredaba tuberías de otros programas. Al leer la salida de un script que llamaba a `vink up`, la lectura no terminaba hasta cerrar la sesión.
  - **Sin comprobar.** Un juego real. En vivo, dos copias a la vez, diálogos, arrastres, rueda y mando en un escenario: los cubren las pruebas automáticas. El agente elevado.
  - **Límites.** Si el OCR no reconoce el texto oculto en la ventana, una imagen de un clic anterior podría mostrarlo: el README pide revisar las imágenes. Una imagen deja de coincidir si cambian el tema, la escala o la letra. En una app que nunca deja de moverse, cada paso espera 3 s si no se quita `settle_ms`. Un control deslizante se busca por imagen o posición. Los estados y generaciones no se restauran: un comentario lo avisa.

## D. Producto y distribución

### Validación desde ahora

- [ ] **8.4 · Compatibilidad (M).** Ampliar [COMPATIBILITY.md](../../COMPATIBILITY.md) hasta 20 apps verificadas en más de un equipo. Revisar los resultados del [estudio inicial](../research/instance-spike.md) con la versión actual. Registrar Windows, GPU, controlador, versión de vink, permisos, perfil, arranque, dos copias, aislamiento de datos, input y reproducción. Diferenciar «funciona», «parcial», «incompatible» y «sin probar». Completar [2c.6](PLAN-SESSION-BACKENDS.md#para-cerrarla-en-este-orden) y validar E6.1 con una partida de prueba de un juego real.
  - *Preparado (13-dic-2026), sin probar en otro equipo:* el kit para que otras personas prueben y den resultados iguales. Ningún resultado nuevo: van 0 de 20 apps en más de un equipo.
    - `vink doctor --report` añade la versión del controlador de cada GPU (DXGI, la misma que muestra el Administrador de dispositivos) y el modo del agente: estándar o elevado, del agente en marcha o, si no hay sesión, del autoarranque instalado. Lo mismo en `vink doctor --json` (`agent_mode`). La sección App pide las cinco comprobaciones. Sin nombres ni rutas. Con pruebas unitarias.
    - La plantilla de compatibilidad pide app, perfil y un resultado por comprobación (arranque, dos copias, aislamiento de datos, input y reproducción) con los cuatro estados, y que no se use el shim con juegos online.
    - [COMPATIBILITY.md](../../COMPATIBILITY.md): equipos con letra (controlador sin anotar en el A), una columna por comprobación, los cuatro estados definidos y la guía «How to test an app», solo con la CLI. Las filas salen de este plan y del estudio, con fecha y versión: dx11-spin, Notepad, FL27, Big Ambitions, Cyberpunk, BeamNG, The Executive, KCD, Skyrim, Little Nightmares y MO2. Lo no probado dice «untested».
    - **El estudio contra el código de hoy.** Siguen valiendo:
      - Mutex con nombre (FL27, KCD, Little Nightmares): `[instances] objects`, que el shim renombra.
      - `FindWindow` por clase (Skyrim): el shim oculta las ventanas de las otras copias.
      - Steam por sesión: el puente está en el agente (`steam = true`, 5 objetos).
      - Argumento por copia (BeamNG `-userpath`): `[instances] args` con `{instance_dir}`.
      - El Job Object y MO2: un job anidado deja salir sin perder el proceso.
      - La orden pasada a otra copia (MO2 sin `--multiple`): `handover_ms` avisa.
      - VRAM antes de otra copia y el aviso del Firewall: `[instances] vram` y `covered_by`.
    - **Ya no valen:**
      - El overlay en disco y sus tiempos: lo sustituyen las carpetas del shim.
      - «El ejecutable conserva su ruta»: si la instancia tiene su propio `.exe`, Windows lo ve como otro programa y el Firewall puede preguntar otra vez. Con el agente elevado, todo corre desde la carpeta original.
      - vink no escribe `steam_appid.txt`: lo lee y avisa si falta.
      - `vink instances discover` no existe (2c.7): el descubrimiento sigue siendo el script.
    - **Hay que repetir en vivo** con la versión actual: Cyberpunk, The Executive, KCD y Skyrim con `steam = true` en vez del script (tras 8.11), MO2 con el arreglo del job, Little Nightmares (pantalla de carga y `0xC0000409`), el overlay de Steam y Steam Input, dos copias en partida, un aviso real del Firewall, la detección de Defender y, en FL27, una copia sin nombre abierta después de `b`.
    - Probado en este PC: `vink doctor --report` sin sesión muestra la GPU con su controlador y «elevated (autostart; no session running)». Sin probar: el modo con una sesión abierta (solo pruebas unitarias), la plantilla en GitHub y la guía seguida por otra persona.
  - *En vivo (13-dic-2026, `alpha.19`, agente elevado, este equipo):*
    - `vink doctor --report` con la sesión abierta da «elevated (running)» y el controlador `32.0.16.2147`, ya anotado en el equipo A.
    - **BeamNG** con `[instances] args`: funciona, con dos copias y E6.1 (arriba). Su ventana mide 740 píxeles de alto en una sesión de 720: los clics en la parte baja de sus menús caen fuera de la pantalla y vink no avisa. Se usó el teclado.
    - **VLC** con `[instances] folders = ["{appdata}/vlc"]`: dos copias, cada una con su carpeta. Un clic en el volumen de `b` solo cambió `b`, y la carpeta original no cambió. `Ctrl+Up` no cambió el volumen.
    - **KCD y Skyrim con `steam = true`: no arrancan con el agente elevado.** KCD se queda en su pantalla de inicio sin CPU, también sin shim. Skyrim deja una ventana negra que no responde. En el registro de Steam aparece el juego con la ruta vacía y Steam lo quita a los 2 segundos. El agente elevado los arranca como administrador, y un proceso sin elevar (como el Steam del escritorio) no puede abrirlos ni para consultarlos (error 5). En el estudio, con agente estándar, sí funcionaban. Es probablemente lo mismo que dejó a Little Nightmares en su pantalla de carga el 11-dic. Lo trata [8.11](#validación-desde-ahora).
    - Aparte: KCD escribe `kcd.log` en la carpeta de instalación, no junto al exe, así que `{app_dir}` no lo separa.
    - Sin probar: Little Nightmares, el overlay de Steam y Steam Input (esperan a 8.11).
- [ ] **8.5 · Dos pilotos (M).** Preparar un caso para un estudio indie/AA y otro para un equipo de aplicación nativa. Medir con y sin vink el tiempo de instalación, la reproducción, el diagnóstico y la verificación. Anotar intentos fallidos, intervenciones manuales y si pudieron repetirlo sin ayuda. Cerrar con resultados de ambos equipos y decisiones sobre sus bloqueos.
  - *Preparado (11-dic-2026):* [PILOTS.md](../PILOTS.md) tiene los dos casos, la medición con y sin vink y la desinstalación completa. Nadie de fuera lo ha seguido todavía: faltan los dos equipos y sus resultados.
- [x] **8.9 · Inicio con agente estándar (M).** Por defecto, arrancar solo el agente y los programas autorizados en la Child Session. Evitar que una segunda copia de Docker Desktop vuelva a abrir su ventana en el escritorio principal. Validar el arranque normal y `--startup-apps` con entradas en `Run` y en la carpeta Inicio, en ambos modos de agente. Comprobar que Explorer sigue disponible y que el inicio de sesión normal no cambia.
  - ✅ **Hecho con el agente elevado (11-dic-2026).** Explorer apunta por sesión que ya lanzó esos programas (`SessionInfo\<id>\RunStuffHasBeenRun` y `StartupHasBeenRun`, claves volátiles). El host crea esas marcas en cuanto la sesión tiene número, casi un segundo antes de que arranque su Explorer. No toca la configuración del usuario. Se desactiva con `vink up --startup-apps` o `[session] startup_apps = true`.
  - Probado en vivo: en cuatro sesiones nuevas (la primera, con un script de prueba) no arrancó ninguno de los programas de `Run` (Docker Desktop, Logitech G HUB, Realtek, Seguridad de Windows), y los 5 tests e2e pasan (`notepad_round_trip` usaba una opción que ya no existe; corregido).
  - Sin probar en vivo: `--startup-apps` y la carpeta Inicio, vacía en este PC. Las marcas no están documentadas por Microsoft: si una versión de Windows las cambia, los programas volverían a abrirse.
  - ✅ **Hecho con el agente estándar (11-dic-2026).** Ahora lo arranca una tarea programada del propio usuario, sin elevar y visible (`vink-child-agent-<SID>`), así que no depende de Explorer y el host omite los programas de inicio también con él. Se descartó la carpeta Inicio porque habría que dejar pasar el resto de esa carpeta.
    - `vink autostart install` migra lo que dejaron versiones anteriores. `vink update` no migra: hasta entonces todo sigue como antes y `vink doctor` dice qué ejecutar.
    - Las pruebas unitarias cubren instalar, migrar, quitar y el estado. El Programador de tareas validó la tarea sin registrarla.
    - Probado en vivo, con un agente estándar en otro puerto y dos programas de prueba (uno en `Run` y otro en la carpeta Inicio): la tarea se registró sin UAC y arrancó el agente, Explorer siguió disponible y no se abrió ningún programa de inicio. Con `--startup-apps` se abrieron los dos. Se migró la entrada de una versión anterior, y la tarea se borró sin UAC.
    - Con `--startup-apps`, Docker Desktop mostró su ventana en el escritorio principal, porque ya estaba abierto allí. Es lo que esa opción pide, y la ayuda ahora avisa. No se repite esa prueba en un PC en uso.
    - *Sin probar:* un inicio de sesión normal, una cuenta sin derechos de administrador (la del PC los tiene, aunque se usó sin elevar) y la reacción de Defender fuera de las carpetas excluidas.
- [x] **8.10 · Vista y recuperación (M).** Probar teclado y ratón físicos, captura y liberación en un juego, DPI mixto, puntero absoluto por RDP y reinicio del agente. Añadir y probar X1/X2. Verificar que un proceso compartido o una desconexión no desvían órdenes al escritorio principal. Documentar los límites de los modos de input en la matriz.
  - **Arreglado: dos pruebas de entrada que fallaban a veces (13-dic-2026).** `direct_input_reads_the_apps_own_keyboard_and_mouse` y `two_apps_get_different_input_at_the_same_time` fallaban con todas las pruebas a la vez. La entrada no se perdía en el shim, así que un juego no la pierde. La app de prueba la leía demasiado pronto o con su bucle parado. Con carga, ese bucle llegó a pararse 442 ms.
    - *DirectInput.* DirectInput recibe la entrada en una ventana de un hilo propio, que registra al llamar a `Acquire`. La prueba esperaba 200 ms fijos. A veces la app aún no había llamado a `Acquire`, y DirectInput no recibía la tecla, igual que no recibiría la de la sesión. Además, la app leía las teclas como estado: si su bucle no miraba mientras la tecla estaba pulsada, no la veía. El ratón llegaba entero porque su estado suma los movimientos. Ahora la prueba espera a que DirectInput registre el teclado y el ratón. La app lee las teclas como eventos con búfer, como hacen los juegos. La prueba espera a que la app diga que lo leyó todo antes de cerrarla.
    - *Dos apps.* La prueba pedía que cada app viera su tecla pulsada a la vez que la otra durante más de 200 ms. Las dos se mantienen 400 ms, pero una app con el bucle parado ve menos: en un fallo, 183 ms; en otro, 122 ms con pausas de 240 y 277 ms. Ahora basta con que se solapen, y eso ya prueba que estuvieron pulsadas a la vez. Además espera a que cada app lea de todas las formas, en vez de 100 ms fijos. El hilo que lee la entrada raw termina de leer antes de que la app informe.
    - *Medido.* Antes: 36 de 40 pasadas de todas las pruebas unitarias. Fallaron 2 veces la de DirectInput, 1 la de dos apps y 1 otra (`view::record`). Después: 39 de 40. Las pruebas de entrada no fallaron, y el fallo fue de otra prueba (`scenario::compile_tests`). Con más carga (todas las pruebas y a la vez las de entrada en bucle), antes fallaron 2 de 120 bucles por estas dos pruebas, y después 0 de 120.
    - Los mensajes de fallo dicen ahora los errores de DirectInput, cada movimiento leído y la pausa más larga del bucle de la app. El fallo del 12-dic-2026 con mensajes de teclado distintos no se repitió. Si vuelve, el mensaje muestra todo lo que vio la app.
    - *Sin arreglar:* `view::record::tests::only_the_chosen_app_and_only_between_start_and_stop` espera que algo dure menos de 300 ms, y falló 1 vez. `scenario::compile_tests::a_hidden_text_comes_back_through_nothing_that_was_near_it` comprueba que el informe no contiene «77», y falló 1 vez: el informe nombra una carpeta con el PID, que puede contener «77». Lo arregla el PR #80. Con dos binarios de prueba a la vez también fallaron `x_buttons_work_for_clicks_double_clicks_both_held_and_releases` y `a_person_takes_an_app_from_the_agent_in_the_middle_of_a_batch`. No se investigaron.
    - *Arreglado (14-dic-2026):* `a_person_takes_an_app_from_the_agent_in_the_middle_of_a_batch` fallaba también con un solo binario y todas las pruebas a la vez (2 de 3 veces en `main`). Con carga, el clic que debía esperar detrás del lote llegaba antes que él y se hacía. Ahora se envía cuando la vista ya ve al agente con la app. Pasó 3 de 3 veces con todas las pruebas.
  - ✅ **X1/X2 hechos (11-dic-2026).** Funcionan en clics, arrastres, planes, escenarios, input en vivo y la vista, con el input de la sesión y con el propio de cada app. Los protege la función de protocolo `mouse_x_buttons`: con un agente anterior, la orden dice que hay que actualizarlo, y la vista solo descarta esos botones. Además, un paso `drag` de un plan ahora respeta su `button`, que antes se ignoraba.
    - Probado en vivo con un agente estándar: clic, doble clic, arrastre y plan llegaron a una ventana de prueba con el botón correcto, con el input de la sesión y con el propio de la app. En el Explorador, X1 volvió atrás y X2 adelante. El agente elevado, más antiguo, rechazó la orden con el aviso de actualizar.
    - *Sin probar en vivo:* los botones físicos en `vink view --control`, DirectInput y apps de 32 bits.
  - **Prueba de la vista con una persona (13-dic-2026).** Agente elevado `0.1.0-alpha.17`, dx11-spin y `vink view --control --pointer capture`, con el ratón y el teclado físicos.
    - *Comprobado:* el primer clic dio el control a la persona, y la tecla que el agente envió entonces se rechazó con `person_in_control`. Llegaron los clics, el movimiento del ratón capturado y las flechas. El control volvió al agente con **Give control back to the agent** y al cerrar la vista. Nada llegó al escritorio principal.
    - *Encontrado:* al cerrarse el `vink host`, la sesión quedó desconectada. Las apps siguieron y la vista las mostraba, pero Windows rechazaba toda la entrada, también la del agente, y no la desvió al escritorio principal. `vink up` veía que el agente respondía y no reconectaba; la vista solo lo decía en su título. Ahora `vink up` reconecta la sesión con el tamaño que tenía y sin cerrar sus apps, `vink status` avisa, el error del agente dice que la sesión está desconectada y la vista lo muestra en una barra roja. Lo cubre la prueba e2e `up_connects_a_disconnected_session_again`.
    - *Añadido:* dx11-spin muestra en su título los botones derecho, central, X1 y X2 y las dos ruedas, porque antes no se podía ver si llegaban. Lo cubre la prueba e2e `every_button_and_wheel_arrives`, con el input de la sesión y con el propio de la app.
    - *Sin comprobar:* los botones laterales físicos. Se pulsaron, pero dx11-spin todavía no los mostraba. Ctrl+Alt+Shift+M soltó el ratón según la persona, pero la app recibió una M y una coma cerca de ese momento, y no se sabe si se pulsaron fuera del atajo.
    - *Cambiado tras verlo la persona:* el aviso de entrada no entregada iba en una franja que empujaba la imagen hacia abajo. Ahora va encima de la imagen, con fondo semitransparente y texto claro. Comprobado en vivo con la sesión desconectada a propósito.
    - *Encontrado:* tras reconectar, la captura de cada ventana se quedó en su último fotograma, aunque la app seguía dibujando. La vista y `vink screenshot` mostraban una imagen vieja sin avisar, y `vink health` lo diagnosticaba como `vink_capture_stalled`. Ahora el agente nota la reconexión por la hora de conexión de la sesión y vuelve a empezar todas sus capturas, también las fijadas a una ejecución. La prueba e2e de reconexión comprueba que las capturas vuelven a cambiar.
    - *Comprobado con esta versión como agente elevado (13-dic-2026):* las cinco pruebas e2e con dx11-spin pasaron juntas tres veces seguidas. Las que rompen la sesión o necesitan toda su entrada corren solas: antes, juntas, se pisaban. Con la vista abierta, la sesión se desconectó y se reconectó con `vink up`. La persona vio el mensaje nuevo sobre la imagen, y la app siguió moviéndose después; `vink health` volvió a `presenting`.
    - *Arreglado:* justo después de iniciar una sesión nueva, Windows muestra un momento su propio escritorio. Mientras tanto rechaza la entrada (1 de cada 4 ciclos al reproducirlo) y no deja pasar ventanas al frente. El agente lo reintenta hasta 3 s (`VINK_INPUT_WAIT_MS`) mientras la sesión esté conectada; la entrada solo si no se envió nada, para no repetirla.
    - *Pruebas e2e:* la de Notepad pasó a ser `launch_drive_capture_and_stop` con dx11-spin, porque en vivo no se usa Notepad. Las pruebas comparten sesión, entrada y nombres de copia, así que corren de una en una: en paralelo se cruzaban teclas. Dos pruebas suponían que una ventana recién abierta pasa al frente, y Windows no siempre lo hace tras iniciar sesión; ahora piden el foco con `vink focus`. Con esta versión como agente elevado, las 7 pruebas, incluida `repair_after_agent_stops` (`VINK_E2E_REPAIR=1`), pasaron 4 veces seguidas empezando cada vez desde una sesión nueva.
    - *Hecho (idea de la persona):* un panel de detalles sobre la imagen, semitransparente y con texto claro. Muestra el título de la ventana de la app, su ejecución, los fotogramas recibidos, quién tiene el control, adónde van el ratón y el teclado, y todas las teclas de la vista. Se abre con Ctrl+Alt+Shift+D (`--details-key`), desde el menú o con `--details`, y la barra de título nombra esa tecla. La vista se niega a arrancar si esa tecla coincide con la de soltar el ratón. Su título ya no lleva el de la ventana de la app, que algunas apps cambian a cada momento: dx11-spin escribe ahí sus datos. Comprobado en vivo por la persona.
    - *Arreglado (visto con `alpha.18`):* cuando no se podía traer una ventana al frente porque la sesión estaba desconectada, el error no lo decía y se reintentaba hasta agotar `VINK_INPUT_WAIT_MS`. Ahora para enseguida y da el mismo aviso que la entrada, con `vink up`. La prueba e2e de reconexión comprueba una tecla además del clic.
    - *Comprobado con esta versión como agente elevado (13-dic-2026):* las 7 pruebas e2e pasaron 3 veces seguidas, empezando cada vez desde una sesión nueva, también la de reconexión con la tecla.
    - *Reinicio del agente, comprobado en vivo (13-dic-2026).* Con dx11-spin abierto, se cerró a la fuerza el proceso del agente elevado, como en un crash. El supervisor lo arrancó de nuevo en 1 s. La ejecución siguió con su id, con el aviso de que el agente se reinició mientras corría y sin su salida anterior. Después llegaron una tecla y X1, y la captura siguió cambiando. *Sin probar:* la vista abierta durante el reinicio, y un agente que se cae varias veces seguidas (las pruebas unitarias cubren cuándo deja de reiniciarlo).
  - ✅ **Matriz de modos de input escrita (13-dic-2026).** En [COMPATIBILITY.md](../../COMPATIBILITY.md#input-modes): input de la sesión, input propio, mando virtual, vista, y planes y escenarios. Dice qué llega a la app, qué debe ser la app, si hace falta la ventana al frente, si dos copias reciben input distinto a la vez, qué pasa con la sesión desconectada y cómo se probó cada cosa. Solo documentación.
    - *Sin probar, según la matriz:* el input propio y el mando con la sesión desconectada. El movimiento relativo con el input de la sesión. DirectInput en una app real, SDL3, Unreal y GameInput. Dos mandos a la vez en dos copias. En la vista, los botones laterales físicos, `--pointer auto` y `--pointer free` con un ratón real, el puntero absoluto por RDP y el DPI mixto. Escenarios en vivo con un juego, con dos copias y con mando.
  - **Prueba en vivo con una persona y `alpha.19` como agente elevado (13-dic-2026).** `vink view --control --details`, con el ratón y el teclado físicos.
    - *Reinicio del agente con la vista abierta:* se cerró a la fuerza el agente con dx11-spin en la vista. La vista mostró el aviso rojo mientras no había agente y se recuperó sola: el cubo siguió girando y las flechas llegaron.
    - *DPI:* con la vista abierta, la persona cambió la escala de Windows de 100 % a 125 % y la volvió a dejar. La imagen se vio bien, las flechas llegaron y un clic en el centro de la imagen dio 651,341 en una ventana de 1280×720. Solo hay un monitor: dos monitores con escalas distintas siguen sin probar.
    - *Juego real que captura el ratón (Cyberpunk 2077, GOG, input de la sesión, `--pointer auto`):* el clic capturó el ratón y movió la cámara, Ctrl+Alt+Shift+M lo soltó y otro clic lo volvió a capturar.
    - *Arreglado:* con el ratón ya soltado, pasarlo por encima de la vista seguía moviendo la cámara. La vista enviaba cada movimiento como posición absoluta, y el juego, que esconde y centra su cursor, lo leía como movimiento. Ahora, mientras la app esconda y encierre su cursor, la vista no envía el movimiento sin captura hasta el siguiente clic, salvo con `--pointer free`. El panel de detalles lo dice y muestra qué hace la app con su cursor. Lo cubre una prueba unitaria con los tres modos. Comprobado en vivo por la persona en Cyberpunk.
    - *Visto, no es un fallo:* el cursor de la persona aparecía en unos menús del juego y en otros no. Con la línea nueva del panel, la persona vio que coincide con lo que hace el juego en cada menú: donde esconde y encierra su cursor, la vista captura el ratón y esconde el de la persona.
    - *Visto:* Cyberpunk se cerró una vez con `0xC0000005` y fue lento, con 46 FPS de media y tirones de hasta 364 ms. La GPU tenía 7781 de 8188 MiB ocupados entre el juego y el escritorio principal. vink no limita la VRAM: con 8 GB, un juego así y el escritorio en uso se quedan sin memoria. `vink health` mostró los tirones.
    - *Sin probar:* el puntero absoluto por Escritorio remoto, porque no había otro equipo. Dos monitores con escalas distintas.
  - ✅ **Cerrado (13-dic-2026).** Probado en vivo con una persona: teclado, ratón y botones laterales físicos, capturar y soltar el ratón en un juego real, cambio de escala, reinicio del agente con la vista abierta y una sesión desconectada que no desvía nada al escritorio principal. Los límites de cada modo están en la matriz de [COMPATIBILITY.md](../../COMPATIBILITY.md#input-modes). *Sin probar:* el puntero absoluto por Escritorio remoto, dos monitores con escalas distintas y `--pointer free` con un ratón real.

- [x] **8.11 · Apps sin permisos de administrador desde el agente elevado (S–M).** Hoy todo lo que arranca el agente elevado corre como administrador, aunque el perfil no lo pida. Por eso el Steam del escritorio, que no está elevado, no puede abrir el proceso del juego, y los juegos con `steam = true` se cuelgan (8.4, 13-dic-2026). Además, un juego no debería tener más permisos de los que necesita.
  - Propuesta: el agente elevado arranca la app con los permisos normales del usuario salvo que el perfil diga `elevated = true`, que ya existe con ese sentido. Una vía es usar como proceso padre el Explorer de la sesión, que ya corre sin elevar. El agente conserva lo que necesita del proceso: el shim, el job, la entrada y la parada.
  - *Hecho (13-dic-2026):*
    - El agente elevado arranca la app con una copia restringida de su propio token, hecha como el filtro de UAC (`CreateRestrictedToken` con `LUA_TOKEN`): los grupos de administrador solo deniegan, quedan los cinco privilegios de un usuario estándar, la integridad es media y el dueño y los permisos por defecto son del usuario. Windows no pide ningún privilegio para eso, y siguen igual las tuberías de salida, el arranque suspendido, el shim y el job. Se descartó el Explorer como padre: los handles heredados tendrían que existir en Explorer.
    - Un primer intento con `SaferComputeTokenFromLevel` dejó entrar a Steam, pero Windows marcaba el token como elevado, le quitaba privilegios que un usuario sí tiene y Skyrim caía al arrancar (`0xC0000005`).
    - `elevated = true` en el perfil, `vink launch --elevated` y `elevated` en `vink_launch` y en la petición `launch` conservan los permisos de administrador. La respuesta dice `elevated: true` cuando la app corre así.
    - Los objetos que el agente comparte con la app (la memoria del gamepad, el buffer de `OutputDebugString` y los enlaces del puente a Steam) se crean con permisos para el usuario a integridad media.
    - Si el manifiesto de la app pide administrador, el error dice que use `run_as_invoker` o `elevated = true`.
    - Pruebas unitarias: un proceso arrancado con ese token no está elevado, tiene integridad media o menor y solo privilegios de usuario estándar; en CI, que corre elevado, eso prueba el caso real, y se repitieron como administrador en este equipo. Los permisos compartidos se comprueban por texto.
    - *En vivo (13-dic-2026, build de desarrollo como agente elevado):*
      - KCD con `steam = true` llega a su menú (unos 95 fps). Steam ya registra la ruta del juego y no lo suelta.
      - Skyrim con `steam = true` y `hide_rdp`: dos copias a la vez en el menú, a 60 fps cada una, cada una con su `Plugins.txt`; las carpetas originales no cambiaron.
      - Little Nightmares llega a su pantalla de inicio, que el 11-dic no pasaba.
      - Un proceso sin elevar puede abrir el juego para consultarlo y leer su memoria. Windows lo da por no elevado y de integridad media. El tipo de elevación sigue diciendo «completo», sin efecto visible.
      - `vink launch --elevated` deja la app como administrador (`elevated: true` en la respuesta), y un proceso sin elevar no puede abrirla, como antes.
      - El gamepad llega a dx11-spin sin elevar (botón y stick en su título).
      - Sin probar en vivo: las líneas de `OutputDebugString`, porque los argumentos de dx11-spin que las escriben no están permitidos, y FL27.
      - Aparte de 8.11, con dos copias: la segunda KCD se queda en la conexión de su SDK en línea (PROS) mientras la primera está conectada, y la segunda Little Nightmares sale con código 1 y abre el reporter de errores de Steam. Siguen en 2c.6.
    - *Cambia el comportamiento:* una app que necesitaba administrador y no lo dice en su perfil deja de tenerlo, y un cliente anterior nunca lo pide. Va en las notas de la versión.
    - *Después de `alpha.20` (14-dic-2026):* el perfil `fl27` de la galería tenía `run_as_invoker = false` sin `elevated = true`, así que con el agente elevado su lanzador ya no habría arrancado. Ahora lo pide. Probado en vivo con `alpha.20` y un perfil local igual: el lanzador arranca como administrador (`elevated: true`) y el juego llega a su pantalla de carga.
- [ ] **8.12 · Overlay de Steam con el agente elevado (S–M).** Con 8.11 la app ya no está elevada, pero su token sigue diciendo elevación «completa» (tipo 2); el de una app normal del escritorio dice «limitada» (tipo 3). Con `alpha.20`, Steam registra Skyrim y carga su overlay en el juego, pero no arranca `gameoverlayui64.exe`, y Shift+Tab no hace nada; con el agente estándar (10-dic-2026) sí lo arrancaba. Probablemente Steam trata la app como elevada por ese tipo (2c.6, 14-dic-2026).
  - Primero, confirmar la causa con una app de prueba arrancada con cada tipo de token.
  - Propuesta: arrancar la app con un token limitado de verdad. Opciones: el token del Explorer de la sesión con `CreateProcessWithTokenW`, que pide `SeImpersonatePrivilege` (lo tiene un administrador); hay que comprobar que siguen funcionando las tuberías de salida, el arranque suspendido, el shim y el job. El token vinculado (`TokenLinkedToken`) sin `SeTcbPrivilege` solo sirve para identificar, no para arrancar procesos.
  - Hecho cuando KCD y Skyrim llegan a su menú con `steam = true` y el agente elevado, un proceso sin elevar puede consultar el juego, y una app con `elevated = true` sigue corriendo como administrador.
  - Probar también: el puente de Steam, el shim y las carpetas por copia, `vink stop` y `vink health`, y FL27, que hoy pide el agente elevado en algunas instalaciones.
  - Necesita reinstalar el agente elevado (UAC) para probarlo en vivo.
  - *Probado (14-dic-2026, rama `feat/limited-token`, sin publicar):*
    - El token del shell de la sesión se puede duplicar como token primario y es de tipo 3. Como administrador, `CreateProcessAsUserW` lo rechaza (`ERROR_PRIVILEGE_NOT_HELD`); `CreateProcessWithTokenW` sí arranca con él, pero solo sin tuberías de salida y sin `DEBUG_PROCESS`. Los arranques con esas opciones se quedan con el token de 8.11.
    - Skyrim con `steam = true`, el shim y el job, arrancado así: tipo 3, no elevado, llega al menú. Steam sigue sin arrancar `gameoverlayui64.exe`. **El tipo de token no era la causa**, o no la única.
    - Diferencia con el 10-dic-2026: ese día el registro de Steam muestra que se arrancó un cliente nuevo (`steam.exe -silent`) un minuto antes del juego, y ese cliente abrió el overlay. Hoy el juego usa el cliente del escritorio, que corre en otra sesión. Hipótesis: el overlay solo arranca cuando el cliente de Steam y el juego están en la misma sesión. Sin confirmar: no se anotó en qué sesión corría ese cliente.
    - Con una sola sesión de Steam por usuario, un cliente dentro de la Child Session choca con el del escritorio. Antes de seguir, confirmar la hipótesis con el escritorio sin Steam abierto (decisión del usuario, porque cierra su cliente).
    - El código del token queda en la rama, sin PR, mientras no haya una mejora que lo justifique.
- [ ] **8.13 · Fiabilidad de la sesión (L).** Un agente que usó vink durante semanas perdía la sesión entre turnos. Comprobado el 29-dic-2026: el host muere con el árbol de procesos del cliente MCP, algo ajeno a vink bloquea la cuenta de Windows, y vink no dice la causa ni se repara. Los puntos FS1–FS20, lo comprobado y el orden están en [PLAN-FIABILIDAD-SESION.md](PLAN-FIABILIDAD-SESION.md). Va antes de la candidata de [8.8b](#e88--salida-de-010).

### E8.7 · Confianza y firma

La autenticidad de la descarga (A4), el editor verificado por Windows y las detecciones de Defender se comprueban por separado. El presupuesto actual es cero. La admisión en un proveedor y la compra de un certificado quedan fuera de los requisitos de `0.1.0`.

- [ ] **8.7a · Detecciones (S).** Documentar y enviar a [Microsoft](https://learn.microsoft.com/defender-xdr/submission-guide) los dos posibles falsos positivos registrados hasta el 11-dic-2026, con versión, hash y pasos. Uno apareció al usar el shim con Steam (`Trojan:Win32/Bearfoos.A!ml`) y otro tras instalar el inicio elevado (`Behavior:Win32/Persistence.A!ml`). Registrar la respuesta y repetir en una instalación limpia sin exclusiones de carpetas. La firma por sí sola no garantiza el resultado.
  - *Preparado:* hay un borrador para cada detección, fuera del repositorio. Faltan la versión, el hash y la versión de Defender de los archivos marcados, que no se anotaron entonces.
  - *Completado (13-dic-2026):* el historial de protección confirma las dos detecciones y dónde ocurrieron (las builds de desarrollo para la primera, las carpetas de instalación para la segunda), pero no guarda los hashes. El borrador propone enviar los archivos de `alpha.19`, con sus hashes, la versión de Defender y la de Windows. Falta el correo de contacto, y lo envía el responsable del proyecto.
- [ ] **8.7b · Evaluar proveedores (S).** Actualizar la investigación del [PR #39](https://github.com/nivek-sh/vink/pull/39) y solicitar la admisión en [SignPath Foundation](https://signpath.org/terms) con el uso del shim, permisos, input, licencia y controles de publicación. Registrar la decisión y sus condiciones. Revisar [OSSign](https://ossign.org/) desde junio de 2027 si reabre solicitudes y se acredita la antigüedad requerida. [Necessary](https://sign.necessary.nu/) excluye herramientas de videojuegos.
  - *Preparado (11-dic-2026):* hay un borrador para SignPath, fuera del repositorio. Sus condiciones chocan con vink en cuatro puntos: no admite licencias comerciales aparte, y el README ofrece una; `--hide-rdp` puede leerse como saltarse una protección; pide una reputación verificable; y cada archivo firmado debe llevar los datos del producto, que hoy faltan. Conviene solicitarlo después de los pilotos.
  - Si se habilita presupuesto, confirmar primero los requisitos de admisión, la licencia y el coste vigente de [Certum Open Source](https://certum.store/open-source-code-signing-on-simplysign.html?___store=certum_en_usd) (referencia de diciembre de 2026, US$58). Revisar [Azure](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart) si cambian sus condiciones para particulares y [SSL.com](https://www.ssl.com/guide/esigner-pricing-for-code-signing/) si se justifica automatizar la firma. La firma de un MSIX en la Store dejaría pendiente la descarga directa.
- [ ] **8.7c · Authenticode (M, condicionado a 8.7b).** Firmar ambos EXE, la DLL y el instalador con sello de tiempo antes de empaquetar o calcular sumas. Verificar editor y firma de los archivos finales en CI y probar UAC, SmartScreen y Defender en un equipo limpio. Declarar expresamente qué archivos quedan sin firmar.

### Presentación y comunidad

- [ ] **8.1 · Demo de 60 segundos (S, tras B y C).** Mostrar el escritorio en uso, dos builds con las mismas acciones, divergencia, diagnóstico y verificación del arreglo. Publicar junto a la grabación el escenario reproducible y el informe, con datos de prueba.
  - *Preparado (14-dic-2026):* [examples/demo](../../examples/demo/README.md), solo con `dx11-spin`.
    - **El fallo va en un mod.** `dx11-spin --mod` carga `demo-mod`, que no se compila por defecto. Hay cinco builds del mod: la 3 y la 4 quitan la comprobación del borde del mapa, y la app muere con `0xC0000005` en `demo_mod.dll` al cruzar la línea gris en el séptimo paso. No va en el `.exe` porque el agente elevado rechaza una generación que trae el ejecutable: así basta con permitir un perfil.
    - `build.ps1` compila la app y las cinco builds y escribe el perfil. `demo.ps1` hace la demo entera: cuatro generaciones, el caso grabado en la build 4, `shadow` con las builds 2 y 4, `health`, `bisect` sobre las cuatro, la build 5 como arreglo, `repeat --expect passed`, `shadow` con las builds 2 y 5, y `report`. Al final para y borra solo lo suyo. El README da los comandos a mano, la salida esperada y el guion de 60 segundos.
    - *Comprobado sin la sesión:* una prueba unitaria lee el perfil, los dos scripts se analizan, `build.ps1` compila las cinco builds y, cargadas en un proceso de consola, la 3 y la 4 fallan al salir del mapa y las demás no.
    - *En vivo (14-dic-2026, agente elevado `alpha.20`, sin la vista):* se permitió el perfil con `vink allow add` y `demo.ps1 -NoView` hizo los seis actos dos veces, en unos 5 minutos cada vez.
      - **Primera vez, con la CLI `alpha.20`:** la build 4 falla en `demo_mod.dll+0x109b`, `shadow` con las builds 2 y 4 ve que `b` se cae, `health` da el minidump y el último frame, la build 5 pasa 3 de 3 y `shadow` con las builds 2 y 5 sale igual. **`bisect` falló:** 20 intentos con la build 4, todos «passed», y `not_between`. Las ejecuciones sí se cayeron (lo dice el historial), pero `case run` no esperó al crash.
      - *Causa:* el caso se exporta justo después del crash, cuando la app aún no ha terminado, y guarda el crash sin `result`. `case run` solo esperaba si `result` era `crashed` o `exited`, así que comparaba enseguida y paraba la app antes de que se cayera. Arreglado en la rama `fix/case-waits-for-crash`: un crash en el caso basta para esperar.
      - **Segunda vez, con la CLI arreglada:** `bisect` encuentra la build 3 como primera mala y la 2 como última buena en 14 intentos, y dice que cambió `app_dir\demo_mod.dll`. El resto, igual que la primera vez.
      - *Visto:* `shadow` dice «after step 8», no 7: el paso 1 es el arranque. La segunda grabación empezó con un `stop` que no es de las teclas; no cambió el resultado, y no se buscó de dónde vino.
    - **Falta:** publicar el arreglo de `case run` en una versión (la demo necesita esa CLI), grabar el escritorio en uso con la vista de las dos copias, y publicar el caso, la grabación de los pasos y el informe tras revisar el aviso `names_you`.
- [x] **8.2 · Comparación pública (S).** Contrastar Anode y Power Automate PiP, Nucleus Co-op y Mod Organizer 2, GameDriver, GamePilot, Obvra y modl.ai. Incluir UiPath PiP, HCU, Agent Workspace y Cua al comparar escritorios. Citar versiones y fuentes, distinguir pruebas propias de afirmaciones del proveedor y comparar el recorrido completo, permisos e integración requerida.
  - *Hecho (11-dic-2026):* [COMPARISON.md](../COMPARISON.md), con fuentes y versiones de cada herramienta. Ninguna alternativa se probó, y el documento lo dice. Añade BgDesk, que también usa una Child Session y admite varios agentes a la vez.
  - *Conclusión:* ni las sesiones en segundo plano, ni Steam, ni el gamepad, ni varias copias son exclusivos de vink. Lo que no se encontró en otra herramienta es la combinación: dos copias de una app sin modificar, con archivos e input propios, comparadas por imagen, logs, crashes, FPS y VRAM.
- [ ] **8.6 · Perfiles de la comunidad (S).** Publicar en la galería al menos un perfil de mod y uno de app nativa con pasos, limitaciones y casos revisados sin datos personales. E7.3 podrá ampliarlos.
  - *Hecho (13-dic-2026), fusionado para `alpha.20`:* dos perfiles nuevos, probados con `alpha.19` y el agente elevado:
    - `beamng`, de mods: cada copia tiene sus ajustes, mods y caché en su propia carpeta `-userpath`, sin inyectar nada, y `[state]` guarda esa carpeta. Probado con dos copias y E6.1.
    - `vlc`, de app nativa: cada copia escribe su propio `%APPDATA%\vlc` mediante el shim. Probado con dos copias y un clic en una sola.
    - Cada uno tiene su fila en la galería y en COMPATIBILITY.md, con sus límites. Las rutas son las de una instalación por defecto. Ninguno se probó en otro equipo.

### E8.8 · Salida de 0.1.0

- [x] **Contrato bajo prueba.** `cargo test` comprueba el protocolo 3, incluidas solicitudes, respuestas, errores y eventos, y los nombres y entradas de MCP. Ver [PROTOCOL.md](../PROTOCOL.md).
- [x] **8.8a · Congelar la interfaz (M).** Programar las [decisiones aprobadas](../proposals/interface-freeze.md#decisiones-tomadas), en el orden de PR que propone. Probar cliente anterior con agente nuevo y a la inversa. Publicar la referencia del protocolo 3 y los nombres MCP una vez aprobadas las interfaces estables.
  - **Decidido el 12-dic-2026.** Los argumentos MCP desconocidos se rechazan. Los nombres antiguos se quitan sin alias. `0.1.0` garantiza los perfiles, los escenarios y que no desaparezcan claves del JSON de la CLI. El tiempo agotado se queda como está y se documenta. El agente más antiguo admitido es `alpha.16`.
  - **Fallos que corregir con esto.** `vink_kill` con `process` e `instance` termina todas las copias. `vink_bench` con un perfil cierra todas las copias al terminar. `vink_act`, `vink_wait_visual` y `vink_verify_change` devuelven dos textos, y los SDK pierden los datos.
  - **Lo que se vio y la propuesta resuelve**
    - `image` significa cuatro cosas: ruta de archivo (`vink_ocr`), sí o no (`vink_clipboard`, `vink_compare`) y cuándo enviar la imagen (`vink_observe`).
    - `vink_health`, `vink_logs`, `vink_bench` y `vink_kill` no aceptan `instance`, y las demás sí.
    - Los eventos de proceso llaman `label` a lo que los de ventana llaman `run_label`. Además, la ayuda de `vink_wait_event` no nombra `process_crashed`.
    - `vink_up` usa `wait_ms` donde las demás usan `timeout_ms`.
    - MCP dice `process` y `title`; el agente dice `process_name`, `title_contains`, `focus_process` y `relative_to_process`.
    - `vink_preview` declara `action` obligatorio, pero si falta usa un valor por defecto.
    - `kill` responde `killed_pids` para un proceso y un informe distinto para un run. `runs` responde una lista dentro de `runs`, pero un run suelto sin envoltorio.
  - **Hecho.** Los diez pasos de la propuesta. La referencia está en [PROTOCOL.md](../PROTOCOL.md): nombres de cada capa, valores por defecto, qué garantiza una respuesta y qué es un error. Lo que promete `0.1` está en `tests/contract/0.1/`, que ninguna variable reescribe. `vink_shadow` queda fuera.
  - **Nombres y respuestas que cambian, sin alias.**
    - `vink_up` y `vink up`: `timeout_ms` y `--timeout-ms` en vez de `wait_ms`. `vink_ocr`: `image_path` en vez de `image`.
    - `process_exited`, `process_crashed` y `run_ended`: `run_label` en vez de `label`. Los tipos de evento son una lista cerrada.
    - `vink_stop` responde siempre `stopped`, en vez de `runs` o `results`.
    - `vink_act`, `vink_wait_visual` y `vink_verify_change` responden un solo texto, con la captura en `screenshot`.
    - Se rechazan los argumentos MCP desconocidos, los de un paso de un plan y las combinaciones que se contradicen.
    - `vink logs --profile` lee la copia sin nombre, no el run más reciente de cualquiera.
  - **Corregido por el camino.** Un plan de `vink_act` que solo nombraba la ventana por su título hacía click desde la esquina de la pantalla, y una tecla iba a la ventana que estuviera delante. Ahora se rechaza.
  - **Comprobado** con pruebas automáticas, contra un agente simulado: lo que manda y responde `alpha.16`, escrito con sus propios tipos; las funciones que anuncian alpha.11, 13, 15 y 16; qué copia elige cada comando; las mismas contradicciones por MCP y por la CLI; y los dos SDK.
  - **Agente elevado.** Comprobado con `alpha.17`: ver la publicación, más abajo.
  - **Comprobado en vivo el 12-dic-2026** con `dx11-spin` y un agente estándar, por MCP, la CLI y los dos SDK. Con tres copias abiertas, cada comando acertó la suya, y `kill` y `bench` de una no tocaron las otras. Con la copia sin nombre caída y `b` abierta, `health` habló del crash. También los eventos, los códigos `timeout` y `stale_frame`, las capturas en un solo texto y un click por OCR dando solo el título.
  - **Versiones mezcladas, en vivo.** El cliente y el servidor MCP de `alpha.16` con el agente nuevo, y los nuevos con el agente de `alpha.16`: lanzar, ver, teclado, ratón, planes, eventos, crash y parada. La versión nueva tradujo `label` y completó `killed_pids`. Lo que el agente anterior no tiene, como los turnos, falla con la orden de actualizar.
  - **Sin comprobar.** Agentes anteriores a `alpha.16`, que solo cubren las pruebas automáticas. Un juego real.
  - **Claves de perfil (decidido el 13-dic-2026).** Una clave mal escrita en un perfil se ignoraba sin avisar, mientras que los escenarios la rechazaban. Hacerlo después de `0.1.0` rompería perfiles que cargan. Ahora todas las secciones rechazan las claves que no conocen. El error da la línea y propone el nombre parecido, igual que MCP. Vale para `vink run` y los demás comandos, `vink doctor`, `vink profile new` y el perfil de un caso. `vink profiles` sigue sin listar un perfil que no se lee, y `vink doctor` dice por qué.
    - **Comprobado** con pruebas automáticas: una clave mal escrita en cada sección y una sección mal escrita. Los perfiles de ejemplo y los de este equipo se siguen leyendo.
- [x] **Publicar `0.1.0-alpha.17` (S, tras 8.8a).** Seguir A5: notas con todos los nombres que cambian, formato, Clippy y pruebas, publicar, comprobar lo descargado y la actualización desde `alpha.16`, y renovar la CLI y la copia elevada.
  - *Preparado (12-dic-2026):* versión, documentos y notas. El código es el que se probó en vivo con 8.8a.
  - *Publicado y comprobado (12-dic-2026):* lo descargado coincide con `SHA256SUMS.txt` y la procedencia de GitHub valida el ZIP, los dos instaladores y las sumas. En carpetas temporales, `vink update` llevó por la red una `alpha.16` publicada a `alpha.17`, con firma y SHA-256 correctos, y el instalador funcionó en PowerShell 5.1 y 7.
  - *Renovado y comprobado (13-dic-2026):* la CLI pasó a `alpha.17` con `vink update` y la copia elevada se reinstaló con un aviso de UAC. La lista de apps permitidas no cambió y `vink doctor` solo avisa de un reinicio de Windows pendiente.
    - **Agente elevado de `alpha.17`, con `dx11-spin`.** Dos copias abiertas, cada una con su entrada propia. Captura, tecla y clic en una, y parar o medir la otra no tocó la primera.
    - **Historial.** Se escribe en `%ProgramFiles%\vink\history\<SID>`, que la cuenta puede leer pero no cambiar. `vink runs --history` lo leyó, también un crash con su último fotograma. `vink runs rm` lo borró a través del agente.
    - **Eventos.** Un crash dio `process_crashed` y `run_ended` con `run_label` y sin `label`. Un tipo de evento inexistente se rechazó.
    - **Límites.** `vink bench` con `[limits]` dio `within`, con tiempos de `etw_dxgi`.
    - **`shadow`.** Las dos copias salieron iguales en los cuatro pasos, con `--no-image` y `--any-title`, porque esta app escribe su estado en el título. Sin `--any-title` dice que no puede comparar, y propone esa opción.
    - **Versiones mezcladas.** Un servidor MCP abierto antes de actualizar habló con el agente nuevo.
    - *Sin comprobar con el agente elevado:* los turnos, que necesitan una vista en el escritorio; las generaciones y los casos. Un juego real.
- [x] **Publicar `0.1.0-alpha.18` (S, tras 8.10).** Seguir A5 con los arreglos de la prueba de la vista: notas con lo que cambia, formato, Clippy y pruebas, publicar, comprobar lo descargado y la actualización desde `alpha.17`, y renovar la CLI y la copia elevada. La copia elevada usa hoy una build de desarrollo de 8.10; con esto vuelve a una publicada.
  - *Preparado (13-dic-2026):* versión, documentos y notas. El código es el que se probó en vivo en 8.10, con las 7 pruebas e2e como agente elevado.
  - *Cambios que rompen, sin alias:* un perfil con una clave que su sección no tiene ya no se lee. Las etiquetas de `vink view` ya no llevan el título de la ventana de la app.
  - *Publicado y comprobado (13-dic-2026):* lo descargado coincide con `SHA256SUMS.txt`, la firma de las sumas es válida y la procedencia de GitHub valida el ZIP, los dos instaladores y las sumas. En una carpeta temporal, `vink update` llevó por la red una `alpha.17` publicada a `alpha.18`, con firma y SHA-256 correctos, y sus tres binarios son los del ZIP. La CLI de este equipo pasó a `alpha.18` con `vink update`, que nombró el `vink mcp` que seguía con la versión anterior.
  - *Copia elevada renovada y comprobada (13-dic-2026):* se reinstaló con un aviso de UAC desde la CLI publicada, y sus tres binarios son los del ZIP. La lista de apps permitidas no cambió. El agente dijo `0.1.0-alpha.18`.
    - **dx11-spin.** Una tecla, un clic derecho y X2 llegaron, y la captura salió bien.
    - **Reconexión.** Con `vink shutdown --host-only`, `vink status` avisó de la sesión desconectada y un clic falló diciendo que había que ejecutar `vink up`. `vink up` respondió `reconnected: true`; después llegó una tecla y la captura volvió a cambiar.
    - *Encontrado:* con la sesión desconectada, una tecla dirigida a un proceso falla al traer la ventana al frente, con `Could not bring window … to the foreground`, y no dice que la sesión está desconectada. Ver 8.10.
    - *Sin comprobar con esta copia:* la vista en el escritorio, que ya se probó con la build de desarrollo del mismo código.
- [x] **Publicar `0.1.0-alpha.19` (S).** Seguir A5: notas, formato, Clippy y pruebas, publicar, comprobar lo descargado y la actualización desde `alpha.18`, y renovar la CLI y la copia elevada. Hace falta para que otra persona pruebe con el informe nuevo de `vink doctor` (8.4), y para que la copia elevada vuelva a una versión publicada.
  - *Preparado (13-dic-2026):* versión, documentos y notas. El código es el que pasó las 7 pruebas e2e tres veces como agente elevado. Nada cambia de nombre: `vink doctor --output json` añade `agent_mode`.
  - *Publicado y comprobado (13-dic-2026):* lo descargado coincide con `SHA256SUMS.txt`, la firma de las sumas es válida y la procedencia de GitHub valida el ZIP, los dos instaladores y las sumas. En una carpeta temporal, `vink update` llevó una `alpha.18` publicada a `alpha.19`, con firma y SHA-256 correctos, y sus tres binarios son los del ZIP. La CLI de este equipo pasó a `alpha.19` con `vink update`.
  - *Copia elevada renovada y comprobada (13-dic-2026):* se reinstaló con un aviso de UAC desde la CLI publicada, y sus tres binarios son los del ZIP. El agente dijo `0.1.0-alpha.19`. Con ella se hicieron las pruebas en vivo de 8.10.
- [x] **Publicar `0.1.0-alpha.20` (S).** Seguir A5: notas, formato, Clippy y pruebas, publicar, comprobar lo descargado y la actualización desde `alpha.19`, y renovar la CLI y la copia elevada. Lleva 8.11 a una versión publicada, para que los juegos de Steam funcionen con el agente elevado, y deja la copia elevada, que hoy es una build de desarrollo de 8.11, en una versión publicada.
  - *Preparado (14-dic-2026):* versión, documentos y notas. El código es el que se probó en vivo para 8.11 y pasó la CI. Nada cambia de nombre. *Cambia el comportamiento:* con el agente elevado, una app que necesita administrador debe pedirlo con `elevated = true` o `vink launch --elevated`; un cliente anterior nunca lo pide.
  - *Publicado y comprobado (14-dic-2026):* lo descargado coincide con `SHA256SUMS.txt`, la firma de las sumas es válida y la procedencia de GitHub valida el ZIP, los dos instaladores y las sumas. En una carpeta temporal, `vink update` llevó una `alpha.19` publicada a `alpha.20`, con firma y SHA-256 correctos, y sus tres binarios son los del ZIP. La CLI de este equipo pasó a `alpha.20` con `vink update`.
  - *Copia elevada renovada y comprobada (14-dic-2026):* se reinstaló con un aviso de UAC desde la CLI publicada, y sus tres binarios son los del ZIP. El agente dijo `0.1.0-alpha.20`. Un dx11-spin arrancado por ella se pudo consultar desde un proceso sin elevar, así que corre con los permisos del usuario.
- [x] **Publicar `0.1.0-alpha.21` (S).** Seguir A5: notas, formato, Clippy y pruebas, publicar, comprobar lo descargado y la actualización desde `alpha.20`, y renovar la CLI y la copia elevada. Lleva a una versión publicada el arreglo de `case run` que la demo de 8.1 necesita para `bisect`, y `vink instances discover` (2c.7), que necesita la petición `named_objects` en el agente.
  - *Preparado (14-dic-2026):* versión, documentos y notas. Nada cambia de nombre ni de comportamiento.
  - *Visto:* en la primera pasada de todas las pruebas falló `two_apps_get_different_input_at_the_same_time` (`src/app_input_tests.rs:665`, la tecla sondeada). Sola pasó 5 de 5, y la segunda pasada entera pasó. Parece sensible a la carga; no se buscó la causa.
  - *Publicado y comprobado (14-dic-2026).* La firma de las sumas y los tres SHA-256 pasaron. La procedencia del ZIP, los dos instaladores y las sumas corresponde al commit `78e8cd8`. Se probó la actualización desde `alpha.20` en una carpeta temporal y en la CLI instalada. Los tres binarios de ambas instalaciones y de la copia elevada coinciden con el ZIP. El agente informó `alpha.21` tras reiniciar la sesión y la lista de permitidos conservó su hash.
- [x] **Publicar `0.1.0-alpha.22` (S).** Nuevo icono en ambos ejecutables y README con una demostración de la regresión de DirectX. Verificar la publicación y la actualización desde `alpha.21`.
  - *Preparado (14-dic-2026).* Formato, Clippy y pruebas locales correctos (766 pasaron y 5 omitidas). Windows cargó el icono en los 11 tamaños de ambos ejecutables. El ZIP local incluye el PNG y el GIF. La interfaz y el protocolo se mantienen.
  - *Publicado y comprobado (14-dic-2026).* La firma de las sumas y los tres SHA-256 pasaron. La procedencia del ZIP, los dos instaladores y las sumas corresponde al commit `f368761`. El ZIP publicado trae el PNG y el GIF. `vink update` pasó la CLI instalada de `alpha.21` a `alpha.22`, y la copia elevada se renovó con `vink autostart install --elevated`. Los tres binarios de ambas copias coinciden con el ZIP. Tras `vink up`, el agente elevado informó `alpha.22` y `vink doctor` pasó. La lista de permitidos conservó su hash.
- [x] **Publicar `0.1.0-alpha.23` (S).** Todo el [plan de fiabilidad](PLAN-FIABILIDAD-SESION.md) (FS1–FS20) en una sola versión, en lugar de las tres previstas. Verificar la publicación y la actualización desde `alpha.22`, renovar la copia elevada y hacer las pruebas en vivo pendientes.
  - *Publicado y comprobado (30-dic-2026).* La firma de las sumas y los tres SHA-256 pasaron. La procedencia del ZIP, los dos instaladores y las sumas corresponde al commit `260c8f3`. `vink update` pasó la CLI de `alpha.22` a `alpha.23`, y la copia elevada se renovó con `vink autostart install --elevated`, que conservó la lista de permitidos. Los tres binarios de ambas copias coinciden con el ZIP y `vink doctor` pasó. Las pruebas en vivo encontraron FS21–FS23.
- [x] **Publicar `0.1.0-alpha.24` (S).** Los arreglos FS21–FS23. Verificar la publicación y la actualización desde `alpha.23`, renovar la copia elevada y repetir las pruebas de extremo a extremo con el `dx11-spin` nuevo.
  - *Publicado y comprobado (30-dic-2026).* La firma de las sumas y los tres SHA-256 pasaron. La procedencia del ZIP, los dos instaladores y las sumas corresponde al commit `3f168a3`. `vink update` pasó la CLI de `alpha.23` a `alpha.24`. Los tres binarios de la CLI y de la copia elevada coinciden con el ZIP, y `vink doctor` pasó. `vink allow add` conservó el programa y su perfil. La sesión siguió conectada al terminar el job entero, y las 8 pruebas de extremo a extremo pasaron, incluida la reparación.
- [ ] **8.8b · Validar la candidata (M).** Repetir las pruebas de A5 con una instalación limpia y una actualización desde la última alpha. Adjuntar evidencia de A1–A4, el caso de B, el diagnóstico y la corrección de C, la demo, la matriz, ambos pilotos y las pruebas de inicio y vista. Resolver cualquier pérdida de datos, intervención en el escritorio principal o instalación no verificable. Publicar los límites y el estado de firma. Mantener las ampliaciones experimentales fuera del contrato estable.
- [ ] **8.8c · Distribuir (S).** Publicar `0.1.0` después de validar la candidata. A partir del artefacto publicado, comprobar los manifiestos de Scoop y winget, tramitar su publicación y verificar instalación, actualización y desinstalación en ambos canales.

## E. Investigación y demanda

Los siguientes trabajos quedan para después de la estable. Elegir por problemas de los pilotos, compatibilidad o demanda de integradores. Cada propuesta empieza con una prueba acotada y deja por escrito el coste, el resultado y el motivo para seguir o parar.

| Plan | Cuándo retomarlo | Qué demostrar |
|---|---|---|
| [Control del tiempo](PLAN-TIME-CONTROL.md) | Si las esperas de B y C no bastan en tiempo real. | Pausar y avanzar una app de prueba sin perder sincronización. |
| [Backends de sesión](PLAN-SESSION-BACKENDS.md) | Si Windows Home, el aislamiento o los límites de una sesión impiden la adopción. | Validar captura e input en escritorio oculto, después las vistas por escritorio. Extraer el trait con un segundo backend real. Medir GPU-PV antes de invertir en VMs o runners. |
| [NDP](PLAN-NDP.md) | Cuando haya un consumidor externo con necesidades concretas. | Comparar protocolos existentes y justificar los huecos con un cliente real antes de crear otro estándar. |

- [ ] **7.3 · Habilidades por perfil (M).** Probar `[[tool]]` y `[[screen]]` con dos apps y comprobar que un cliente MCP descubre los cambios sin reinicio.
  - *Estado (14-dic-2026):* no hay nada construido. Ninguna de las dos tablas existe en el código, y un perfil con ellas no se lee (las claves desconocidas fallan desde `alpha.18`). Lo que sigue es un boceto, sin código.
  - **`[[screen]]`: reconocer en qué pantalla está la app.**
    ```toml
    [[screen]]
    name = "main_menu"
    title = "^My Game$"                  # opcional: expresión regular sobre el título de la ventana
    ocr = ["New Game", "Options"]        # opcional: textos que deben aparecer (todos)
    region = [0, 0, 800, 450]            # opcional: dónde buscar, en píxeles de la ventana
    image = "screens/main_menu.png"      # opcional: plantilla, relativa al perfil
    threshold = 0.9                      # opcional, con image
    ```
    - Todas las condiciones dadas deben cumplirse. Se prueban en el orden del perfil y gana la primera pantalla que encaja.
    - `vink_observe` dice `screen` (o `null`). `vink_act` y `vink wait-visual` ganan `until: "screen"` con `screen = "<nombre>"`.
    - `vink screens <perfil>` prueba cada pantalla con el frame actual y dice qué condición falla, para escribir el perfil sin adivinar.
    - Coste: el OCR solo se hace si alguna pantalla lo pide, y solo en su `region`.
  - **`[[tool]]`: acciones con nombre, hechas de pasos de `vink_act`.**
    ```toml
    [[tool]]
    name = "start_new_game"
    description = "From the main menu, start a new game on the given difficulty"
    screen = "main_menu"                 # opcional: falla sin hacer nada si la app no está ahí
    expect_screen = "in_game"            # opcional: espera esta pantalla al final y falla si no llega
    params = { difficulty = { type = "string", enum = ["easy", "hard"], required = true } }
    steps = [
      { do = "click", x = 400, y = 200 },
      { do = "type", text = "{difficulty}" },
      { do = "key", keys = "Return" },
    ]
    ```
    - Los pasos son los de `vink_act`, sin pasos nuevos: un perfil no puede hacer nada que un cliente no pueda ya. Nada de `exec`. La lista de apps permitidas del agente elevado no cambia.
    - `{param}` solo se sustituye dentro de valores (`text`, `keys`, números), nunca en `do`. Los tipos son `string`, `integer`, `number` y `boolean`, con `enum` opcional.
    - Cada herramienta lleva además `instance`, como el resto de herramientas con perfil.
    - CLI: `vink tool <perfil> <nombre> --param k=v`, con la misma salida que `vink_act`.
  - **Descubrimiento sin reinicio.**
    - Cada `[[tool]]` se publica como herramienta MCP propia, `<perfil>__<nombre>` (prefijo configurable, máximo de 64 caracteres; si no cabe, se avisa y no se publica).
    - El servidor declara `tools.listChanged`, vigila las carpetas de perfiles que ya resuelve (`.\profiles` del directorio actual y la carpeta del usuario) y manda `notifications/tools/list_changed` cuando cambia una herramienta o pantalla.
    - Hoy `tools/list` se puede guardar una hora (`CACHE_TTL_MS`, «solo cambia con una vink nueva»). Con herramientas de perfil eso deja de ser cierto: bajar el TTL de la lista, o no darlo cuando hay herramientas de perfil.
    - Para clientes que no atienden `list_changed`: una herramienta fija `vink_profile_tool` (perfil, nombre, parámetros) y un recurso `vink://profiles/<perfil>/tools` con suscripción. Así funciona en cualquier cliente, aunque se vea peor.
    - Un perfil con errores no tumba el servidor: sus herramientas no se publican y `vink_profiles` dice por qué.
  - **Hecho cuando:**
    - dx11-spin y otra app real (VLC, por ejemplo) tienen al menos dos pantallas y una herramienta cada una, en perfiles de la galería.
    - Con un cliente MCP abierto, añadir o cambiar una herramienta la hace aparecer o cambiar sin reiniciar el cliente ni `vink mcp`. Se anota con qué cliente y cuánto tarda.
    - Una herramienta con `screen` falla sin tocar la app si está en otra pantalla.
  - *Sin decidir:*
    - Si `ocr` usa el OCR que ya tiene `vink_ocr` o algo más ligero.
    - Si las herramientas de perfil cuentan para el contrato estable o se quedan como experimentales.
    - Cuántas herramientas publicar como máximo, para no llenar el contexto del cliente.
- [ ] **7.4 · Acciones locales (L).** Medir primero `vink_act` con esperas declarativas. Evaluar un lenguaje de scripting acotado solo si la latencia impide un caso concreto.
- [ ] **7.5 · Diagnóstico gráfico con RenderDoc (L).** En una build propia, relacionar un píxel incorrecto con la llamada de dibujo responsable y medir el coste de captura.
- [ ] **7.6 · Evaluación de agentes (L).** Tras validar E6 y el control del tiempo, repetir episodios y exportar acciones y resultados comparables entre agentes.
- [ ] **8.3 · Conector de Windows (M).** Si hay consumidores, comprobar el registro ODR o el empaquetado `.mcpb` con un agente del sistema que descubra y ejecute un caso.

Mantener el registro por copia y el shim de 32 bits (límites decididos en [2c.8](PLAN-SESSION-BACKENDS.md#para-cerrarla-en-este-orden)), la nube y los servicios de pago sujetos a casos reales. Para servicios de equipo, aplicar los [criterios de demanda](../ROADMAP.md#only-if-there-is-demand) y revisar la compatibilidad con la licencia y las condiciones del proveedor de firma.

## Correcciones a la revisión

- **Anode existe** (Child Session + MCP, herramientas `seat_*` incluidas `seat_observe` y `seat_element`): competidor más directo.
- **BgDesk no se pudo verificar**; tratarlo como no confirmado.
- La señal de demanda no es un issue de Codex: es una *feature request* de Claude Code (oct-2026) que pide "Isolated Windows GUI testing using RDP Child Sessions".
