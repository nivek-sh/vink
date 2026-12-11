# vink — Roadmap v2: de herramienta útil a categoría propia

> **Requisito:** empezar cuando el plan de remediación v1 (rama `feat/roadmap-remediation`) esté terminado y fusionado. ✅ Fusionado en `main` (v0.1.0-alpha.9, `fd18c1b`).
> **Origen:** revisión de cuatro modelos pesados (Claude Fable 5.2, GPT-6.2 Sol, Gemini 4 Neon, DeepSeek V4 Pro), diciembre 2026.
> **Notas de innovación:** hoy 5,5–7/10; con v1 terminado, 7–8/10. **Objetivo de este plan: 9/10.**

## Tesis

La "sesión aislada para agentes" ya no es diferencial: UiPath PiP y Power Automate PiP ya usan Child Sessions, Microsoft tiene Agent Workspace/MXC y existe Anode (Child Session + MCP). El plan v1 deja a vink en **paridad** (OCR, UIA, replay, regresión visual).

El 9/10 sale de lo que **solo vink puede hacer** porque controla el proceso desde `CreateProcessW` suspendido, inyecta el shim y corre sobre la GPU real:

1. **Tiempo**: congelar y avanzar el reloj de la app mientras el modelo piensa.
2. **Entrada de juego**: gamepad, ratón relativo, teclas sostenidas.
3. **Oráculos**: saber *por qué* falló (crash, FPS, VRAM, salida), no solo verlo.
4. **Reproducibilidad**: misma build, mismo estado, misma evidencia.

**Posicionamiento (3 de 4 modelos llegaron a lo mismo):** *"Playwright + DevTools para apps y juegos de Windows con GPU: un segundo escritorio donde tu agente ejecuta, depura y verifica lo que acaba de compilar, sin quitarte el ratón."*

## Estado y orden de trabajo (11-dic-2026)

Esta sección manda: dice qué está hecho, qué toca ahora y en qué orden. Se actualiza en el mismo PR que cierra o añade un punto.

### Dónde estamos

| Bloque | Estado |
|---|---|
| E0–E5 | Hechas y publicadas. |
| Backends de sesión, fase 0 (investigación) | Hecha. |
| Backends, fase 2c (varias copias de la misma app) | **Casi cerrada.** Lo principal salió en `v0.1.0-alpha.15`. 2c.1–2c.5 están en `main` (PR #34), sin publicar. Quedan las pruebas de 2c.6, y 2c.7 y 2c.8 cuando hagan falta. |
| Backends, fase 2b | Menú por app, espejo y mosaico, y desde el 11-dic-2026 el input desde la vista (`vink view --control`), probado con un script y sin probar aún con un juego real en el escritorio. Quedan las vistas por escritorio, que esperan a la segunda mitad de la fase 2. |
| Backends, fase 2 | En curso. Teclado y ratón por proceso, hechos: dos FL27 y dos juegos Unity se manejan a la vez. `vink doctor` dice cómo lee cada app el input. El input desde el espejo (2b) también está hecho. |
| Backends, fases 1, 3 y 4 | Sin empezar. |
| E6 | En curso. 6.1 hecho el 11-dic-2026 (estados guardados, `--state`, `--clean-state`, snapshot tras un crash), salvo las claves `HKCU`, que esperan a 2c.8. Faltan 6.2 y 6.3. |
| E7 y E8 | Sin empezar. |
| Control del tiempo y NDP | Sin empezar, tampoco su investigación. |

### Qué se hizo fuera de orden

Después de E5 tocaba E6, o las fases 1 y 2 de los backends. Se hizo antes la fase 2c (dos builds de un mod a la vez), porque el spike dio que no dependía de la fase 2. De paso salieron dos arreglos que no estaban en el plan: el puente a Steam y los procesos que salen del Job.

Esto dejó tres huecos. Queda uno:

- ~~No se puede elegir la copia.~~ Resuelto: `--instance` y `--run` (2c.1).
- ~~No se ven lado a lado.~~ Resuelto: `vink compare` para el agente (2c.3) y `vink view` para la persona (fase 2b).
- **Las copias se turnan el teclado y el ratón.** Van a la ventana en primer plano. Para manejar dos a la vez hace falta la entrada por proceso (fase 2).

Y cambia dos etapas que venían después:

- **E6 se abarata.** Las carpetas por instancia ya dan un estado limpio por ejecución y un deploy que no toca el original. E6.1 y E6.2 se replantean encima de eso.
- **La fase 1 de los backends se recorta.** El trait completo solo hace falta cuando exista un segundo backend.

### Orden de trabajo

| # | Qué | Punto del plan | Tamaño |
|---|---|---|---|
| 1 | ✅ Publicar lo que ya está en `main` (alpha.15) | PR #25–#28 | S |
| 2 | ✅ (quedan pruebas de 2c.6) Cerrar las instancias: elegir la copia, verlas y limpiarlas, compararlas, avisos, argumentos y entorno, pruebas que faltan | [Backends 2c.1–2c.6](PLAN-SESSION-BACKENDS.md#para-cerrarla-en-este-orden) | M, ~2 semanas |
| 3 | ✅ Vistas de solo lectura: menú por app, espejo de una ventana y mosaico lado a lado | [Backends fase 2b](PLAN-SESSION-BACKENDS.md#fase-2b--ver-una-app-o-un-escritorio-desde-el-tray-m-23-semanas-tras-la-fase-2), los puntos que no piden la fase 2 | M, ~2 semanas |
| 4 | ✅ Entrada por proceso: dos copias reciben teclado y ratón a la vez. Después, input desde el espejo | [Backends fase 2](PLAN-SESSION-BACKENDS.md#fase-2--input-por-proceso-y-escritorio-por-agente-ml-57-semanas-tras-e40), primera mitad, y el resto de la 2b | M–L, 4–5 semanas |
| 5 | Reproducibilidad sobre las instancias | E6 | M, 2–3 semanas |
| 6 | Antes de la versión estable: demo, matriz de compatibilidad, congelar protocolo. La firma (E8.7) queda aplazada | E8.1, E8.4, E8.8 | M |
| 7 | Después, a elegir entonces: control del tiempo, escritorio oculto y Windows Home (fase 2, segunda mitad), E7, VM con GPU-PV, NDP | planes aparte | L |

Los pasos 2, 3 y 4 juntos entregan el objetivo que motivó la fase 2c: abrir dos builds, verlas lado a lado y manejarlas a la vez. Van de menor a mayor riesgo, y cada uno entrega algo que se puede usar:

- Tras el paso 2, un agente compara dos builds por turnos, eligiendo la copia por su nombre.
- Tras el paso 3, la persona las ve lado a lado.
- Tras el paso 4, las dos reciben teclado y ratón a la vez. Es el paso con más incertidumbre (empieza con un spike), por eso va el último de los tres.

El paso 6 puede avanzar en paralelo desde ya, porque no toca el mismo código.

### Regla de trabajo

- Cada PR nombra el punto del plan que cierra (`2c.1`, `E6.1`…).
- Una idea nueva se apunta primero en el plan, con tamaño y criterio de «hecho», en su fase o en «Sin planificar». No se programa antes.
- Nada se escribe para una app concreta. Lo que dependa de la app va en el perfil o en un flag.
- Al cerrar un punto se marca la casilla y se escribe qué se probó y qué no.

### Sin planificar

Ideas apuntadas que todavía no tienen fase.

- [ ] **Los programas de inicio del usuario arrancan también en la Child Session** (S–M, empieza con un spike de 1 día). Para Windows es otro inicio de sesión, así que Explorer lanza lo que haya en `Run` y en la carpeta Inicio. Gasta recursos y puede llegar al escritorio del usuario: el 11-dic-2026, la copia de Docker Desktop de la sesión encontró la que ya estaba abierta, le pidió mostrar su ventana y esta apareció en el escritorio del usuario. Rompe la promesa de no molestar.
  - Opciones a mirar: arrancar la sesión sin Explorer o con otro shell, evitar que Explorer procese esas entradas solo en la Child Session, o cerrarlas al detectarlas (llega tarde para casos como Docker). Sin cambiar los programas de inicio del usuario.
  - **Hecho cuando:** `vink up` no lanza ningún programa de inicio salvo el agente y los que permita una opción, y las apps que necesitan Explorer siguen funcionando.
  - ✅ **Hecho con el agente elevado (11-dic-2026).** Explorer apunta por sesión que ya lanzó esos programas (`SessionInfo\<id>\RunStuffHasBeenRun` y `StartupHasBeenRun`, claves volátiles). El host crea esas marcas en cuanto la sesión tiene número, casi un segundo antes de que arranque su Explorer. No toca la configuración del usuario. Se desactiva con `vink up --startup-apps` o `[session] startup_apps = true`.
  - Probado en vivo: en cuatro sesiones nuevas (la primera, con un script de prueba) no arrancó ninguno de los programas de `Run` (Docker Desktop, Logitech G HUB, Realtek, Seguridad de Windows), y los 5 tests e2e pasan (`notepad_round_trip` usaba una opción que ya no existe; corregido).
  - Sin probar en vivo: `--startup-apps` y la carpeta Inicio, vacía en este PC. Las marcas no están documentadas por Microsoft: si una versión de Windows las cambia, los programas volverían a abrirse.
  - **Falta el agente estándar.** Él mismo es un programa de inicio (clave `Run`), así que con él no se puede omitir el resto. Opciones: ponerlo en la carpeta Inicio y marcar solo `RunStuffHasBeenRun`, o una tarea programada sin elevar.

## Mapa de etapas

```
E0 Reconciliación ─► E1 Confianza ─► E2 Cimientos ─┬─► E3 Bucle de agente ─┐
                                                   ├─► E4 Entrada de juego ─┼─► E6 Reproducibilidad ─► E7 Innovación ─► E8 Producto
                                                   └─► E5 Oráculos ─────────┘
Planes aparte:  PLAN-TIME-CONTROL (tras E2 + E4.0)   PLAN-SESSION-BACKENDS (tras E2.3)   PLAN-NDP (investigación desde ya; diseño tras E5)
```

Cada etapa termina en una versión publicable. E3, E4 y E5 pueden avanzar en paralelo. E0–E5 están hechas; el orden de lo que queda está en [Estado y orden de trabajo](#estado-y-orden-de-trabajo-11-dic-2026).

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

## E6 — Reproducibilidad (M, 2–3 semanas)

**Replanteada el 11-dic-2026.** Las carpetas por instancia (backends, fase 2c) ya hacen parte de esto: una instancia lee los originales, guarda aparte lo que crea, cambia o borra, y `--fresh` la devuelve al original. El diseño de cada punto se confirma al empezar la etapa.

- [x] **6.1 Estado hermético** (salvo `HKCU`): sección `[state]` en el perfil (saves, `.ini`, cachés, claves `HKCU`) con `vink state save/restore` y `vink run --clean-state`. Snapshot forense automático si el run falla.
  - *Ya hecho:* el estado limpio por ejecución (`--instance x --fresh` con `[instances] folders`).
  - *Falta:* guardar y restaurar el estado con nombre (una copia de los archivos de la instancia, que solo tiene lo cambiado), el snapshot automático cuando el run falla, y las claves `HKCU` (depende del registro por instancia, 2c.8).
  - *Sobra:* redirigir `APPDATA/LOCALAPPDATA` por entorno y el clonado de bloques en Dev Drive. Las carpetas por instancia lo cubren sin copiar nada.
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
  - *Sin probar:* el snapshot tras un crash real. Las copias de dx11-spin permitidas al agente elevado no llevan los argumentos que lo hacen crashear, y añadir otra pide UAC. La parte que habla con el agente (leer los runs y elegir el último de la instancia) se probó contra el agente real con runs sin crash, y con crash solo en la prueba unitaria. Tampoco se probó con un juego real ni con `{instance_dir}`.
- [ ] **6.2 Deploy por generaciones**: manifiesto SHA-256 de binarios, assets y config; `vink rollback <gen>`. Cada run registra qué generación probó.
  - *Propuesta:* cada generación es una instancia. El deploy va a sus archivos y el original no cambia, así que volver atrás es lanzar la generación anterior.
  - `ReplaceFileW` y el diario recuperable quedan solo para las apps que no admiten el shim (anti-cheat, 32 bits).
- [ ] **6.3 Paquete de caso**: exportar un run (generación + estado inicial + timeline de acciones + frames + oráculos) que otro desarrollador puede abrir y repetir. Con 6.1 y 6.2 así, el estado y la generación son dos carpetas pequeñas, sin la instalación del juego.

**Hecho cuando:** un segundo desarrollador reproduce un fallo con el paquete de caso, sin reconstruir el entorno a mano.

---

## E7 — Innovaciones (L, cada una con spike previo)

Cada punto empieza con un **spike de investigación** (¿existe ya? ¿se puede reutilizar?) y una decisión go/no-go.

- [ ] **7.1 Compilador de determinismo** (Gemini). Un LLM explora una vez; `vink compile-trace` convierte el journal (record del v1) en un test sin LLM con anclas híbridas (UIA, OCR, template matching NCC en Rust, hashes perceptuales) y aserciones de oráculo. `--heal` invoca al LLM solo en el paso roto. *Spike:* AltTester AI, codegen de Playwright, enfoques *self-healing*.
- [ ] **7.2 Aislar el cambio que rompe** (Codex). Con dos generaciones (E6.2), aplicar *delta debugging* (ddmin) sobre grupos de archivos declarados en el perfil hasta encontrar la combinación mínima que falla. Oráculo: crash, sin presents, condición visual. Con instancias, cada candidato es una copia con sus archivos, y varias corren a la vez. *Spike:* implementaciones ddmin existentes.
- [ ] **7.3 Perfiles como paquetes de habilidades** (Fable). `[[tool]]` y `[[screen]]` en el TOML: verbos de alto nivel ("iniciar partido de exhibición") y un grafo de pantallas, expuestos como herramientas MCP dinámicas (`tools/list_changed`). El agente puede proponerlos tras explorar.
- [ ] **7.4 Reflejos en el agente (`vink_script`)** (Fable). Guion pequeño (Rhai o Lua) que corre dentro del agente a ritmo de frame: esperar región, buscar plantilla, pulsar, con timeouts. Devuelve traza y frames clave.
- [ ] **7.5 Procedencia de píxel** (Fable). Integrar la API in-app de **RenderDoc** (MIT): `TriggerCapture` al fallar un test, `vink_pixel_why(x, y)` vía `PixelHistory`, `vink_drawcalls`. Solo builds propios/mods.
- [ ] **7.6 Harness de evaluación para agentes que juegan** (Fable). Episodios reproducibles (E6), acciones de gamepad (E4) y trayectorias exportables como dataset. Público: laboratorios de agentes (NitroGen, SIMA 2). Depende del plan de tiempo.

---

## E8 — Producto y comunidad (continuo desde E5)

- [ ] **8.1** Grabar la demo de 60 s (E5) y publicar con el nuevo posicionamiento.
- [ ] **8.2** Página de comparación honesta: Anode, UiPath PiP, Power Automate PiP, Microsoft HCU, Agent Workspace, Cua.
- [ ] **8.3** Empaquetar como conector del registro de agentes de Windows (ODR / `.mcpb`) para que los agentes del sistema puedan usar vink.
- [ ] **8.4** Matriz de compatibilidad con 20 apps verificadas (ampliar `COMPATIBILITY.md` del v1). Punto de partida: las 10 apps del [spike de instancias](../research/instance-spike.md), que hoy no están en `COMPATIBILITY.md`, con una columna para «dos copias a la vez».
- [ ] **8.5** Dos pilotos: un estudio indie/AA y un equipo de app nativa (CAD, audio o vídeo). Medir tiempo de diagnóstico antes/después.
- [ ] **8.6** Comunidad de mods como canal de distribución (galería de perfiles y paquetes de habilidades de E7.3).
- [ ] **8.7** Firmar los binarios con Authenticode y enviar a Microsoft los falsos positivos de Defender. Defender marcó el `vink.exe` sin firmar al inyectar en un juego con DRM de Steam. Venía del roadmap v1 («signed releases») y no tenía casilla aquí. Era requisito de la versión estable.
  - **Segundo caso (11-dic-2026).** Defender puso en cuarentena `vink.exe` como `Behavior:Win32/Persistence.A!ml` segundos después de `vink autostart install --elevated`, sin ningún juego de por medio. Dejó sin funcionar la CLI y el agente. El README avisa y explica qué hacer; la solución es la firma.
  - **Aplazado (11-dic-2026).** No se firma por ahora: no hay presupuesto y vink lo usa una sola persona. Deja de ser requisito de la versión estable hasta que se decida otra cosa; mientras, valen el aviso del README y las exclusiones de Defender. La comparación de opciones está en el PR #39, abierto y sin fusionar.
- [ ] **8.8** Versión estable 0.1.0: congelar el protocolo 3 y los nombres de las herramientas MCP, y publicar en Scoop y winget (solo a partir de la estable). También venía del roadmap v1.
  - **Hecho (11-dic-2026).** `cargo test` comprueba el protocolo 3, incluidas las solicitudes, respuestas, códigos de error y eventos, y los nombres y esquemas de entrada de MCP. Las reglas y el comando de actualización están en [PROTOCOL.md](../PROTOCOL.md).
  - **Pendiente.** Resolver las inconsistencias de la API, aprobar el contrato definitivo y publicar la versión estable en Scoop y winget.
  - **Nombres a decidir antes de congelar**, porque después ya no se podrán cambiar:
    - `image` significa cuatro cosas: ruta de archivo (`vink_ocr`), sí o no (`vink_clipboard`, `vink_compare`) y cuándo enviar la imagen (`vink_observe`).
    - `vink_health`, `vink_logs`, `vink_bench` y `vink_kill` no aceptan `instance`, y las demás sí.
    - Los eventos de proceso llaman `label` a lo que los de ventana llaman `run_label`. Además, la ayuda de `vink_wait_event` no nombra `process_crashed`.
    - `vink_up` usa `wait_ms` donde las demás usan `timeout_ms`.
    - MCP dice `process` y `title`; el agente dice `process_name`, `title_contains`, `focus_process` y `relative_to_process`.
    - `vink_preview` declara `action` obligatorio, pero si falta usa un valor por defecto.
    - `kill` responde `killed_pids` para un proceso y un informe distinto para un run. `runs` responde una lista dentro de `runs`, pero un run suelto sin envoltorio.
  - **Fuera del test:** valores por defecto, comportamiento y lo que devuelven las herramientas MCP. Decidir si esto último se congela también.

---

## Planes separados

| Plan | Por qué va aparte | Cuándo | Estado (11-dic-2026) |
|---|---|---|---|
| [PLAN-TIME-CONTROL.md](PLAN-TIME-CONTROL.md) | Congelar/avanzar el reloj de la app. La idea con más potencial y más riesgo técnico; hay prior art (Hourglass) que estudiar. | Tras E2 y E4.0 | Desbloqueado y sin empezar. Paso 7 del orden de trabajo. |
| [PLAN-SESSION-BACKENDS.md](PLAN-SESSION-BACKENDS.md) | Agent Workspace/MXC, cuentas dedicadas, Windows Home, passwordless, multi-sesión. Mucha incertidumbre de plataforma y licencias. | Tras E2.3 | Fase 0 hecha y fase 2c adelantada. Es el plan activo (pasos 2–4). |
| [PLAN-NDP.md](PLAN-NDP.md) | "Native DevTools Protocol". Antes de inventar, comprobar si WebDriver BiDi, MCP, HCU u otro ya lo cubren. | Investigación ya; diseño tras E5 | Sin empezar. Paso 7. |

## Correcciones a la revisión

- **Anode existe** (Child Session + MCP, herramientas `seat_*` incluidas `seat_observe` y `seat_element`): competidor más directo.
- **BgDesk no se pudo verificar**; tratarlo como no confirmado.
- La señal de demanda no es un issue de Codex: es una *feature request* de Claude Code (oct-2026) que pide "Isolated Windows GUI testing using RDP Child Sessions".
