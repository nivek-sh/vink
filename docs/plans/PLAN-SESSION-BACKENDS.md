# Plan aparte — Backends de sesión

> **Depende de:** ROADMAP-V2 E2.3 (protocolo v3 con artefactos en banda).
> **Propuesto por:** Codex, Gemini y Fable.
> **Por qué:** hoy vink depende de un único mecanismo (Child Session de Windows Pro con contraseña). Esto limita el mercado (Windows Home, cuentas sin contraseña), impide el paralelismo (una Child Session conectada por equipo) y deja a vink expuesto si Microsoft convierte Agent Workspace en el estándar. La defensa es que vink sea la capa de encima: **usar** la sesión de Microsoft como un backend más.

## Estado (11-dic-2026)

| Fase | Estado |
|---|---|
| 0 — Investigación | Hecha. |
| 1 — Abstracción `SessionBackend` | La vía de entrada ya se elige por proceso. El trait espera a un segundo backend. |
| 2 — Input por proceso y escritorio por agente | Primera mitad hecha y probada con dx11-spin, FL27 y Big Ambitions. Pendientes las pruebas de SDL3 y Unreal y los escritorios ocultos. |
| 2b — Vistas por app y por escritorio | Menú, espejo, mosaico y `view --control` integrados en `main`. Faltan las pruebas físicas de E8.10 y las vistas de escritorios ocultos. |
| 2c — Varias copias de la misma app | 2c.1–2c.5 y 2c.7 hechos, y los límites decididos en 2c.8. Completar 2c.6 en E8.4. |
| 3 — VM con GPU-PV | Sin empezar. Falta medir. |
| 4 — Runners de CI | Sin empezar. |

El [orden de trabajo](ROADMAP-V2.md#orden-de-trabajo) prioriza la fiabilidad de las copias actuales. El bloque B usa sus carpetas para ejecutar generaciones inmutables con cambios propios por instancia. El bloque C usa la entrada por proceso para sincronizar dos copias y coordinar a la persona con el agente. El bloque D recoge las pruebas pendientes. Las nuevas vías de sesión corresponden al bloque E.

## Fase 0 — Investigación ✅ (10-dic-2026)

Resultado en [`docs/research/session-backends.md`](../research/session-backends.md). Cada pregunta termina en "sí / no / con condiciones" y una fuente.

- [x] **Agent Workspace / MCP containment (ODR)**: **no** hay API pública para crear la sesión, lanzar procesos o capturar; solo conectores MCP empaquetados (MSIX) registrados en ODR. Vista previa privada en Insider. GPU sin documentar.
- [x] **Microsoft Execution Containers (MXC)**: v1.0 GA (7-oct-2026) con `ProcessContainer`, `IsolationSession` y `WSLc`; `windows_sandbox`, `microvm` y `w365agents` son experimentales. **No** cubre captura ni input, solo los *restringe*; `windows_sandbox` apaga la vGPU. Útil, como mucho, para `exec` aislado.
- [x] **Anode**: Child Session, *"one seat per PC at a time"* con *leases*; gamepad con ViGEmBus + HidHide. Tiene el mismo límite que vink y no resuelve el paralelismo.
- [x] **Cuentas dedicadas + RDP loopback**: **no**. *"A system can only have one active and connected child session at any given time"* (por equipo, no por usuario), y Windows 11 Pro admite una sesión interactiva. Multi-sesión legal: Windows Server + RDS + CAL; Enterprise multi-session solo en Azure Virtual Desktop. RDPWrap queda excluido.
- [x] **Windows 11 Home**: **con condiciones**. Prueba sin admin: una app D3D11 en un escritorio oculto (`CreateDesktop`) renderiza a 60 FPS y `PrintWindow` captura sus frames sin `SwitchDesktop` ni pantalla virtual. El input tiene que ir por el shim (hooks por PID), no por `SendInput`. Otra vía: VM por HCS (App Sandbox) sin Hyper-V.
- [x] **Sin contraseña**: la Child Session la sigue necesitando (Hello/PIN no basta). Los backends recomendados lo evitan: el shim reutiliza la sesión, el escritorio oculto vive en la sesión del usuario y la VM usa autologon de una cuenta local.
- [x] **Hyper-V GPU-PV / VM desechable**: **con condiciones**. Funciona en cliente, pero Microsoft solo lo documenta en Server 2025 con GPUs de centro de datos. Hay que recopiar controladores en cada actualización del host; Vulkan/OpenGL son dudosos; caben 2–3 VMs en 8 GB; licencia por invitado; sin anti-cheat. App Sandbox (MIT, dic-2026) lo hace por HCS en Home, con MCP. Windows Sandbox: una sola instancia. **Falta medir** arranque y FPS (scripts en `docs/research/scripts/`, requieren admin).

**Decisión.** Mantener la Child Session para la primera estable. Después, validar primero el escritorio oculto si los pilotos lo justifican. La VM depende de las mediciones de la fase 3.

## Fase 1 — Abstracción `SessionBackend` (M, 2–3 semanas)

**Alcance.** Extraer el trait completo cuando exista un segundo backend. Cada vista por app ya vive en su propio proceso. Mantener la selección de entrada por proceso al cambiar de backend.

- [ ] Extraer de `ops.rs` y `host/` un trait con: arrancar, comprobar identidad, importar artefactos, lanzar, controlar, capturar, cerrar.
- [x] Separar la vía de entrada (`SendInput` o shim por PID) de la sesión que contiene las ventanas.
  - El segundo eje ya está separado (11-dic-2026): el agente mira si el proceso tiene su propio input (`src/app_input.rs`) y si no, usa el de la sesión (`src/input.rs`).
- [ ] Cada backend **declara capacidades verificadas** (GPU, input aislado, audio, portapapeles, paralelismo). Un perfil puede exigir capacidades (`requires = ["gpu", "isolated_input"]`).
- [ ] Quitar supuestos del backend actual: disco compartido (`out_path`), mismo SID en el nombre del pipe (`src/transport.rs:122`), clase de ventana singleton del host (permitir varios hosts por puerto).
- [ ] `ChildSessionBackend` = comportamiento actual, sin regresiones.

## Fase 2 — Input por proceso y escritorio por agente

La vía propia de vink: varias apps con GPU real en paralelo, sin admin ni licencias. Comparte los hooks con E4.2.

En el modo de entrada compartida, el teclado y el ratón van a la ventana en primer plano. Con `input = "shim"`, las copias compatibles ya reciben órdenes distintas a la vez. El mando virtual también funciona por proceso (E4.2).

La primera mitad ya está en `main`.

- **Primera mitad completada.** Los cinco puntos siguientes permiten elegir el destino por `--instance` o `--run` y enviar teclas y ratón a dos copias sin cambiar el foco.
- **Segunda mitad (M, bloque E).** Medir la captura y el input en escritorio oculto por ejecución antes de ofrecer el modo sin Child Session en Windows Home.

- [x] *Spike (1 semana)*: hooks de `GetAsyncKeyState`/`GetKeyState`/`GetKeyboardState`, `GetCursorPos`, `GetForegroundWindow`/`GetActiveWindow`/`GetFocus`, más `PostMessage` de `WM_KEY*`/`WM_MOUSE*`. **Hecho cuando** dos dx11-spin en la misma Child Session reciben input distinto a la vez. Después, probar SDL3, Unity y Unreal.
  - ✅ **El spike salió bien (11-dic-2026).** Con el agente elevado, dos dx11-spin recibieron a la vez teclas mantenidas, ratón relativo y clics distintos (`two_copies_get_their_own_input_at_once` en `tests/e2e.rs`, 3 de 3). También probado en vivo: una tercera copia con el input de la sesión no les llega a las otras, clic desde una captura sobre una copia tapada, soltar una tecla en una copia sin soltarla en la otra, arrastre y mando sin foco. Un test sin Child Session hace lo mismo con dos procesos de ventana oculta y los hooks reales (`src/app_input_tests.rs`), y además comprueba texto, doble clic, rueda, Mayús y `ClipCursor`.
  - No hizo falta enviar `WM_CHAR` aparte para las teclas: `TranslateMessage` sí traduce un `WM_KEYDOWN` enviado con `PostMessage`. El hook le pasa el estado de Mayús y AltGr de la app.
  - ✅ **Juegos reales (11-dic-2026), con el agente elevado.** Con esto se cumple el «hecho cuando» de esta primera mitad:
    - **Dos FL27** con `input = "shim"`: Enter solo avanzó la copia tapada; después, flechas en una y mando en la otra a la vez, y un clic en la tapada. Cada orden llegó solo a su copia. Solo en los menús, no en un partido.
    - **Dos Big Ambitions (Unity 2022.3, Input System nuevo)**: clics distintos a la vez, Escape en la copia tapada y rueda en la otra.
  - **Unreal, sin probar.** Little Nightmares (UE4) se quedó en su pantalla de carga, también con el input de la sesión y sin `--instance`, así que no es por esto. El 10-dic llegaba a su pantalla de inicio. Causa sin encontrar (ver 2c.6).
  - **Falta:** SDL3 y Unreal.
- [x] Estado de input por PID en memoria compartida (`Local\vink-input-<pid>`, junto a `vink-xinput-<pid>` de E4.2). Lo crea el shim y el agente lo abre, así que existe solo mientras la app puede leerlo.
- [x] Raw input: `GetRawInputData`, `GetRawInputBuffer`, `GetRawInputDeviceList/Info` y `RegisterRawInputDevices`. DirectInput 8 por vtable.
  - ✅ 11-dic-2026. `GetRawInputData`, `GetRawInputBuffer` y `RegisterRawInputDevices`. DirectInput 8 no necesitó hooks propios: lee por raw input y le llegan los nuestros. Los tests sin Child Session (`src/app_input_tests.rs`) comprueban teclado y ratón por mensaje, en un hilo aparte con `GetRawInputBuffer` (como hace SDL3) y por DirectInput 8.
  - La lista de dispositivos (`GetRawInputDeviceList/Info`) se deja como está: la app ve los de la sesión. Nada de lo probado pidió cambiarla.
- [x] Foco falso: activar al lanzar, filtrar `WM_ACTIVATEAPP(FALSE)`/`WM_KILLFOCUS`, virtualizar `ClipCursor`/`SetCursorPos`.
  - ✅ 11-dic-2026. La app cree tener el foco desde que abre su ventana y no se entera cuando lo pierde.
  - **Decidido: se filtran.** Si la app tiene además el foco real, el teclado y el ratón de la sesión no le llegan. Lo que se envía a vink sin decir a qué ventana va a la app de delante, por su propio input si lo tiene.
  - Probado en vivo con dos dx11-spin (`the_session_mouse_stays_away_from_an_app_with_its_own`, 3 de 3). El filtro del **teclado** de la sesión está escrito pero sin probar: vink no puede enviar una tecla de la sesión a una app con input propio.
- [x] Perfil `input = "shim"`; carril de input **por PID objetivo**, con `SendInput` como respaldo en el carril compartido. `vink doctor` dice si la app lee input por una API cubierta.
  - Hecho: `input = "shim"` (y `--input shim`) y un carril por proceso, que se elige solo según la ventana de destino. Un lote que mezcla varias apps sigue en el carril compartido.
  - ✅ **`vink doctor` (11-dic-2026).** El shim apunta por qué vías ha leído la app el input de vink (mensajes, estado de teclas, cursor, raw input). Sale en `own_input` de `vink runs`, `vink health`, `vink verify` (como nota si hay aviso) y `vink doctor`. Avisa si la app no ha leído nada de lo enviado, o si carga GameInput y solo ha leído mensajes. Solo juzga apps abiertas a las que ya se envió algo: mirando el `.exe` no se sabe, porque casi todas cargan varias API.
  - Probado con tests y en vivo con el agente elevado: FL27 lee por mensajes y raw input; Big Ambitions, además por el cursor; dx11-spin, por las cuatro vías. Falta un juego que use GameInput de verdad.
- [ ] Escritorio oculto por run (`CreateDesktop`), con un hilo del agente por escritorio para UIA y captura. Verificar WGC sobre esas ventanas, que hoy solo está probado con `PrintWindow`.
- [ ] Modo **sin Child Session** para Windows Home: escritorio oculto en la sesión del usuario.
Fuera del alcance actual quedan los procesos protegidos, los juegos con anti-cheat de kernel, GameInput y Windows.Gaming.Input.

## Fase 2b — Ver una app o un escritorio desde el tray

El menú actual permite abrir el escritorio RDP, una app o varias en mosaico. Cuando haya escritorios por agente, el menú podrá agrupar las ventanas de este modo.

```
Desktop 1        ← abre una vista con FL27 y Notepad
   FL27          ← abre una ventana que muestra solo FL27
   Notepad
Desktop 2
   OtroJuego
   Notepad
──────────
Escritorio completo (vista RDP actual)
Apagar
```

El menú identifica cada copia por su nombre (`fl27`, `fl27@b`). E8.10 cubre las pruebas pendientes con dispositivos reales. E7.8 añadirá el control por turnos y E7.1a la grabación voluntaria de una demostración. Las vistas de escritorios ocultos esperan a la segunda mitad de la fase 2.

- [ ] **Menú por escritorio**: el host pide las ventanas al agente (`windows`) y se actualiza con los eventos de ventana de E2. Hasta que existan los escritorios por agente, una sola lista con las apps de la sesión. Unos 2–3 días.
  - **Primera forma hecha (11-dic-2026, lista única de la sesión).** El menú excluye el escritorio, Inicio y la barra de tareas. Muestra `run_label` para los runs y el proceso y título para las demás ventanas visibles con tamaño real. **Show side by side** aparece con dos o más runs distintos. Cada opción abre `vink view` en un proceso aparte sin consola. Un hilo actualiza la lista con eventos, un sondeo cada 15 segundos y reconexión tras reiniciar el agente. Si una consulta lleva dos segundos sin respuesta, el menú muestra **Agent not responding**.
  - **Pruebas.** Pasaron `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` y `cargo test --workspace --locked`. Los 15 tests del menú cubren selección de ventanas, etiquetas, duplicados, acortado, escape de `&`, argumentos y ejecutable de `view`, consultas sin respuesta, eventos, sondeo y reconexión simulada.
  - **Probado en vivo (11-dic-2026).** Con dos copias de una app, el menú las lista y abre la vista de una y la de las dos juntas. Queda probarlo sin apps abiertas y con el agente parado o reiniciado. La agrupación por escritorio queda para la fase 2.
- [x] **Vista de una app (espejo de ventana).** El agente captura la ventana con WGC o `PrintWindow` y el host muestra los frames en una ventana propia.
  - Se eligieron 30 FPS por defecto con posibilidad de llegar a 60. El diseño inicial proponía transmitir solo las regiones cambiadas.
  - [x] **Solo lectura (11-dic-2026).** `vink view` acepta `--profile` con `--instance`, `--run` y `--hwnd`. Cada hilo pide capturas de la ventana elegida con `since_frame`. WGC usa el contador de frames y PrintWindow compara una huella de los píxeles. Si la ventana no cambió, no viaja imagen. Las capturas `transient` ocupan un registro aparte del que usan las acciones de la IA. La vista pausa las capturas al minimizarse. Opciones disponibles: `--fps` (1–60, 30 por defecto), `--max-width`, `--window-frame`, `--format`, `--quality` y `--method` (`auto`, `wgc` o `print-window`).
  - **Cambio frente al plan:** se envía la ventana entera cuando cambia, no solo la región. En JPEG a 720p son 266 KB por frame (unos 8 MB/s a 30 FPS), y codificar más decodificar tarda 7 ms; en PNG, 1,8 MB y 14 ms. Medido con una imagen sintética. Las regiones quedan para cuando una medición real lo pida.
  - **Probado en tests unitarios.** Resolución de objetivos, cuadrícula, ritmo, argumentos, codificación y decodificación de JPEG y PNG, y omisión del adjunto para píxeles idénticos en capturas `transient`.
  - **Probado en una Child Session con `1aee1d1`.** Espejo de una app, mosaico de dos copias, PNG con `--max-width` y `--client-area`, minimizar y restaurar, cierre de las apps de una en una y objetivos inválidos. Esa versión daba unas 25 imágenes nuevas por segundo con `--fps 30` y 32 con `--fps 60`, aunque la app iba a 66.
  - **Medido de nuevo con el agente elevado (11-dic-2026), una app a 1282x733.** Con `--fps 30` llegan las 30 y con `--fps 60`, unas 57. Con dos copias a 60, unas 51 por copia. La vista usa el 32 % de un núcleo a 30 FPS y el 60 % a 60. Frente a una captura directa, la imagen va unos 40 ms por detrás a 30 FPS y unos 28 ms a 60 (margen de ±20 ms). Había dos causas: las esperas de la vista seguían los ticks de 15,6 ms de Windows, y WGC descartaba uno de cada dos frames por su intervalo mínimo (`MIN_UPDATE_INTERVAL`). Una captura hecha antes de más de 2000 imágenes de la vista sigue sirviendo para un clic. La vista oculta la barra de título y los bordes de la app, porque ya tiene los suyos; `--window-frame` los muestra. Queda moverla entre monitores con distinto DPI.
  - El host traduce los eventos del ratón y el teclado y el agente los envía por la vía que corresponda al proceso.
  - [x] **Input desde la vista (11-dic-2026).** `vink view --control`, o «Control with mouse and keyboard» en el menú de la barra de título, manda el ratón y el teclado a la app mientras la vista está delante. En el mosaico van a la celda del último clic, marcada con un borde azul. El agente los recibe con la petición nueva `live_input` (feature `live_input`): posiciones en píxeles de la ventana, movimiento relativo, rueda en unidades de 120 y teclas y botones que bajan y suben por separado. Lo que está pulsado pertenece a la conexión, con un plazo de 3 s que renueva cada petición; se suelta al cerrarse o colgarse la vista. Estas peticiones no llevan recibo ni se graban con `vink record`. Un hilo por objetivo las envía en orden, y lo que pasa mientras espera la respuesta va junto en la siguiente.
    - *Captura del puntero.* Con `--pointer auto` (por defecto), la vista se queda con el ratón tras un clic cuando la app oculta el cursor y lo confina, y envía su movimiento crudo. `capture` lo hace en cada clic y `free` solo con la tecla. `--release-key` (por defecto Ctrl+Alt+Shift+M) lo devuelve o lo captura, y el título lo dice. Para las apps con input propio, el shim anota `SetCursor` y `ShowCursor`.
    - *Lo que queda en el escritorio:* Alt+Tab, Alt+F4, la tecla Windows y las teclas multimedia. Las letras dependen de la distribución de teclado de la sesión. La vista desactiva el IME local, y el texto sin tecla (panel de emojis) va como texto.
    - *Arreglado de paso:* «Pause» enviaba Bloq Num y «NumLock» no enviaba nada.
    - **Probado en tests.** Cola y fusión de eventos, reparto de teclas entre celdas, píxeles de la vista a píxeles de la app, ratones absolutos, tecla de liberación, plazos y su renovación, y la ventana con mensajes simulados sin mostrarse. También dos apps de prueba con los hooks reales: una tecla y un botón mantenidos más que el plazo, doble clic, rueda, y el cursor oculto y confinado de una cámara.
    - **Probado en una Child Session con el agente elevado (11-dic-2026).** Un script hizo lo mismo que la vista con dos dx11-spin, una con input propio y otra con el de la sesión. Las dos recibieron la tecla mantenida 1,5 s con renovaciones, clic, doble clic, rueda y movimiento relativo, y soltaron la tecla y el botón al colgarse el cliente o cerrarse su conexión. Cada petición tardó 2–6 ms con input propio y hasta 40 ms con el de la sesión (enfoca la ventana). Los 5 e2e pasaron.
    - **Sin probar:** la vista en el escritorio con un ratón y un teclado reales, la captura del puntero con un juego real (FL27, Unity o Unreal), un ratón visto por Escritorio remoto (absoluto) y monitores con distinto DPI. Faltan también los botones laterales del ratón (X1 y X2).
  - La vista no transmite audio.
- [ ] **Vista de un escritorio**: al pulsar «Desktop 2», una ventana muestra todas las apps de ese escritorio. Dos modos:
  - *Composición*: vink pinta cada ventana capturada en su posición y orden Z, como se vería ese escritorio. Un escritorio oculto no lo compone DWM, así que lo compone vink.
  - [x] *Mosaico para las apps elegidas (11-dic-2026).* `vink view` con varios objetivos, o «Show side by side» en el tray, abre una cuadrícula con un espejo y una etiqueta por app. Probado desde la CLI con dos copias en `1aee1d1` y en tests unitarios. Queda pendiente alimentarla con la lista de apps de un escritorio concreto.

  El clic en una celda o ventana va a esa app (mismo input que la vista de una app). Para el escritorio de la Child Session, la vista RDP actual sigue siendo la opción de mayor calidad.
- [ ] *Spike RemoteApp (RAIL), 1–2 días*: MsTscAx puede mostrar cada ventana remota como una ventana nativa del escritorio del usuario (modo RemoteProgram), con calidad RDP. Hay que comprobar si la Child Session lo soporta (en Windows cliente RemoteApp no es oficial). Aun así, solo cubre el escritorio activo de la sesión, no los ocultos: sería una mejora para «Desktop 1», no un sustituto del espejo.
- [x] Ventanas del host por app: la clase de ventana del host es singleton (ver la fase 1). Resuelto sin tocarla: cada vista es un proceso `vink view` aparte, así que puede haber varias a la vez y un fallo en una no cierra la sesión.

## Fase 2c — Varias copias de la misma app

Caso de uso: abrir la misma app o juego dos o más veces a la vez, cada copia (instancia) con su build (de un mod, de un plugin, de la propia app), su configuración y sus datos, sin que se pisen. Por ejemplo, comparar la build A y la build B de un mod lado a lado, o lanzar N pruebas de la misma app en paralelo. Debe servir para cualquier app; FL27 es solo el primer caso real.

Se hizo antes que las fases 1 y 2, porque el [spike](../research/instance-spike.md) dio que no dependía de ellas.

Qué choca al abrir la misma app dos veces, y cómo quedó cada cosa:

| Choque | Ejemplos | Cómo quedó |
|---|---|---|
| Instancia única | mutex con nombre, `FindWindow` de su propia clase | **Hecho.** El shim renombra los objetos de `[instances] objects` y oculta a cada copia las ventanas de las otras. |
| Carpeta de instalación compartida | archivos del mod, plugins, `.ini` y logs junto al exe | **Hecho**, sin overlay en disco. `[instances] folders`: la copia lee los originales y guarda aparte lo que crea, cambia o borra. |
| Datos del usuario | partidas y configuración en Documentos o AppData | **Hecho.** `{documents}`, `{appdata}`, `{localappdata}`, `{locallow}`, `{saved_games}` y `{user}` en `folders`. |
| Build por copia | dos builds de un mod | **Hecho.** `{instance}` y `{app_dir}` en `[[deploy]]`. |
| Registro | ajustes en `HKCU\Software\<app>` | Compartido. Límite documentado; diseño listo en 2c.8 para cuando un caso lo pida. |
| Argumentos y entorno propios | `-userpath`, `--user-data-dir` | **Hecho** con las condiciones de permisos de 2c.5. |
| Ventanas | dos ventanas iguales | **Hecho.** Selección por run o instancia, comparación y vista en mosaico. |
| Input | teclado y ratón por copia | **Hecho** para aplicaciones compatibles con la entrada por proceso. |
| GPU y VRAM | dos juegos en 8 GB | **Hecho.** Aviso o rechazo antes de lanzar otra copia según perfil (2c.4). |

**Todo se configura en el perfil o con flags.** Nada se escribe para una app concreta. El perfil de hoy:

```toml
[instances]
objects = ["MyGame Boot"]                        # mutex u otros objetos con nombre
folders = ["{app_dir}", "{documents}/My Game"]   # cada copia tiene su versión

[[deploy]]
from = "C:/mods/my_mod/build-{instance}"         # build-b para --instance b
to = "{app_dir}/mods"
```

`vink run -P mygame` abre la build instalada y `vink run -P mygame --instance b --deploy` abre la build b a su lado. `--fresh` devuelve una copia a los originales. Sin perfil: `vink launch --instance b --instance-object X --instance-folder "{app_dir}"`.

También se admiten estos campos en la sección `[instances]`. El registro por copia sigue como propuesta.

```toml
[instances]
max = 2                                          # 2c.4
vram_mb = 1500                                   # estimación por copia, 2c.4
args = ["-userpath", "{instance_dir}/user"]      # 2c.5
env = { MYGAME_PROFILE = "{instance}" }          # 2c.5
# registry = ["HKCU/Software/MyGame"]             # diseño en 2c.8, sin construir
```

### Hecho

- [x] **Spike de descubrimiento (3–4 días): ¿aporta valor real?** ✅ 10-dic-2026, [resultados](../research/instance-spike.md). **Se sigue.** 6 de 10 apps corren dos instancias solo con configuración. FL27, KCD y Little Nightmares se bloquean por un mutex con nombre ya identificado, y Skyrim por `FindWindow`. Cambios al diseño: overlay híbrido (junctions más enlaces duros; FL27 pasa de 215 s a ~0,3 s), copy-on-write obligatorio desde el primer día, argumentos y entorno por instancia con plantillas, puente al Steam del escritorio y control de VRAM. Plan original del spike:
  - **FL27** (juego con launcher y Sider): ¿abre una segunda instancia? ¿Qué mutex o comprobación usa? ¿Aguanta Sider dos instancias?
  - **Un juego Unity y uno de Unreal** (gratuitos o de muestra): instancia única, dónde escriben (`AppData/LocalLow`, `Saved/`), VRAM.
  - **Una app de escritorio** (por ejemplo, un editor con su propia carpeta de configuración) y **dx11-spin**.
  - Modo *descubrimiento*: lanzar con el shim registrando qué mutex, rutas y claves de registro toca la app (sin redirigir nada). El informe es la base del modo `auto` y del perfil de cada app. Es útil aunque el resto no se construya.

  **Criterio para seguir:** al menos 3 de 4 apps funcionan en dos instancias con solo configuración (sin código específico de la app), el overlay se crea en menos de 10 s, y dos instancias caben en la VRAM. Si no se cumple, se documenta por qué y el caso pasa a la VM (fase 3).
- [x] **Carpetas por instancia** (`[instances] folders`, `--instance-folder`, `vink run --instance b --deploy`, `--fresh`). Sustituye al overlay en disco: el shim guarda aparte lo que la instancia crea, cambia o borra, y lee el resto del original. Se carga antes que las DLL que importa la app, para que los mods tipo `dinput8.dll` también sean de la instancia. `{instance}` en `[[deploy]]` elige la build por nombre. Probado con una app que carga un mod como FL27 y con secuencias aleatorias de operaciones de archivos comparadas con Windows. Probado en FL27: dos builds a la vez desde una instalación, sin cambiar la original. Falta probarlo en otros juegos y en partido.
- [x] ~~Overlay por instancia híbrido~~ (sustituido por lo anterior): junction para cada carpeta que la app no escribe, enlaces duros solo en el camino de lo que escribe, copias reales de `writable` y del `deploy` de la build. Limpieza al terminar el run (o conservarlo con `--keep`, para inspeccionar). Objetivo: < 1 s para FL27.
- [x] **Hook 1: varias copias a la vez** (`vink launch --instance b --instance-object X`, `[instances] objects` y `vink run --instance b`). Renombra los objetos con nombre de la lista y oculta en `FindWindow` las ventanas de las otras copias. Probado: dos KCD y dos Skyrim en su menú a la vez. Little Nightmares pasa su mutex, pero la segunda copia falla después (`0xC0000409`, causa sin encontrar; no es `LibpadOutput` ni la carpeta). Dos FL27 en su menú a la vez, a 66 fps cada uno.
- [x] Copy-on-write y carpetas conocidas (`{documents}`, `{appdata}`…): incluidos en las carpetas por instancia.
- [x] **Puente a Steam** (hecho como `steam = true` y `vink launch --steam`): los juegos de la Child Session usan el Steam que el usuario tiene abierto en su escritorio, sin cerrarlo. El agente enlaza 5 objetos con nombre entre sesiones, sin admin ni inyección. Probado con The Executive, Skyrim, KCD y Little Nightmares ([detalle](../research/instance-spike.md#puente-a-steam-usar-el-steam-del-escritorio-desde-la-child-session)). Sirve también sin instancias. Falta probar el overlay de Steam y Steam Input.
- [x] **Arreglado**: el Job Object de los runs rechaza `CREATE_BREAKAWAY_FROM_JOB` y Mod Organizer 2 no puede lanzar nada. Permitirlo sin que el run pierda el proceso.
- [x] Elegir la build por instancia: `{instance}` en `[[deploy]]`, en lugar de `[builds.*]` y `--build`. Cada instancia es un run con su `run_id`, sus logs (E3.5) y su salud (E5).

### Para cerrarla (en este orden)

2c.1–2c.5 están en `main`. Las pruebas de 2c.6 alimentan la matriz del [bloque D](ROADMAP-V2.md#d-producto-y-distribución). 2c.7 está hecho. 2c.8 deja sus límites documentados hasta que un caso real pida reabrirlos.

- [x] **2c.1 Elegir la copia en cada orden** (S, 2–3 días). Antes, las órdenes elegían la ventana más grande del proceso y solo `--hwnd` distinguía dos copias.
  - Objetivo nuevo `--run <id>` y `--instance <nombre>` (este junto a `--profile`) en todas las órdenes que apuntan a una ventana: capturas, teclado, ratón, foco, esperas, OCR, UI Automation, planes (`act`), mando, eventos y `verify`. En MCP, `run_id` e `instance` en las mismas herramientas.
  - El agente busca la ventana entre los procesos del run, no por nombre. Sirve para cualquier app.
  - `vink windows` dice de qué run y de qué copia es cada ventana.
  - Con `--profile` y varias copias abiertas, sin `--instance` se toma la copia sin nombre. Si no la hay, error con la lista de copias. Nunca se elige una al azar.
  - **Hecho cuando:** con dos FL27 abiertos, `vink key -P fl27 --instance b Enter` y `vink screenshot -P fl27 --instance b` actúan sobre la copia pedida sin usar HWND, y un test lo repite con dos dx11-spin.
  - ✅ 11-dic-2026 (PR #34). Probado a mano con el agente elevado: dos dx11-spin (teclado, ratón y mando, cada uno a su copia) y dos FL27 (teclado a `b`). `vink stop --profile X --instance b` para solo esa copia. El test automático queda en 2c.6.
- [x] **2c.2 Ver y limpiar las copias** (S, 1–2 días). `vink instances` lista app, copia, tamaño de sus archivos, último uso y si está abierta. `vink instances rm` borra las que no corren. **Hecho cuando** no hace falta abrir esa carpeta a mano.
  - ✅ 11-dic-2026 (PR #34). También avisa cuando las copias ocupan más de `VINK_INSTANCES_WARN_MB`. Probado con FL27: no borra la copia abierta y, ya parada, borró sus 26 archivos (8,7 MB).
- [x] **2c.3 Comparar dos copias en una llamada** (S–M, 3–5 días). `vink compare -P mygame --instance a --instance b` y `vink_compare`: captura de las dos en una imagen lado a lado, cuánto difieren, y las diferencias de FPS, VRAM y errores del log. Reutiliza `diff`, `health` y `bench --compare`. También `vink verify --instance`, para el ciclo «cambio → comprobación» por copia. Es la entrega del caso de uso para el agente (el plan original decía «comparan las dos lado a lado»); la vista para la persona es la fase 2b.
  - ✅ 11-dic-2026 (PR #34 y #35). Probado con dos dx11-spin (CLI, MCP y `verify --instance`) y dos FL27 (CLI).
- [x] **2c.4 Avisar antes de que falle** (S, 3–4 días).
  - VRAM libre antes de lanzar otra copia (E5): aviso o rechazo según un umbral del perfil o un flag. Dos juegos AAA en partida no caben en 8 GB.
  - Máximo de copias por perfil.
  - La app pasó la orden a otra copia y salió (MO2 sin `--multiple`): avisar que no corre la copia pedida.
  - Aviso del Firewall de Windows (sale con cada ruta de exe nueva): detectarlo y explicarlo en `vink run` y `vink verify`, sin aceptarlo.
  - ✅ 11-dic-2026 (PR #34). El del Firewall se hizo general: `covered_by` en `vink health` y `vink runs`, y un aviso en `run` y `verify`, para cualquier ventana de un proceso ajeno que tape la app. Se comprobó con el cuadro Ejecutar de Windows, **no con un aviso real del Firewall**. La orden pasada a otra copia se comprobó con Notepad (la copia `b` abre su ventana en la primera); el caso de la app que sale (MO2) solo tiene tests.
- [x] **2c.5 Argumentos y entorno por copia** (S, 2 días). Plantillas en el perfil (`args = ["-userpath", "{instance_dir}/user"]`, `env`). Es la vía preferida cuando la app tiene la opción (BeamNG `-userpath`, apps Chromium `--user-data-dir`), porque no necesita el shim.
  - ✅ 11-dic-2026 (PR #34). Con el agente elevado, los argumentos de cada copia se permiten con `vink allow add X --instance b`; probado con dx11-spin. `env` no se acepta en el agente elevado desde clientes estándar (hace falta `--admin-clients-only`) y solo tiene tests. Falta probarlo con una app que use `{instance_dir}`.
- [ ] **2c.6 Pruebas que faltan** (S).
  - **Hecho el 11-dic-2026:** dos FL27 a la vez con Sider. La copia `b` llegó hasta las alineaciones de un partido rápido, con 2375 MB de VRAM de pico; la otra siguió a 66 fps. Los guardados de `Documents/SPGAME` no cambiaron. No se llegó a jugar.
  - Un partido en FL27 con dos copias, y el deploy real del mod (con compilación) en una copia.
  - Carpetas separadas en KCD, Skyrim y un juego Unreal.
    - 13-dic-2026 (`alpha.19`, agente elevado): KCD y Skyrim con `steam = true` no pasan de su pantalla de inicio, KCD también sin shim. El agente elevado los arranca como administrador y el Steam del escritorio no puede abrir su proceso. Espera a [8.11](ROADMAP-V2.md#validación-desde-ahora). KCD escribe su log en la carpeta de instalación, fuera de `{app_dir}`.
    - Con 8.11 (build de desarrollo): dos Skyrim en el menú a la vez, cada una con su `Plugins.txt`, y las carpetas originales sin cambios. Una KCD llega al menú; la segunda se queda en la conexión de su SDK en línea (PROS), también separando la carpeta de instalación entera. Falta encontrar qué comparte.
    - ✅ 14-dic-2026 (`alpha.20`, agente elevado): **causa de la segunda KCD encontrada.** Su log dice `PROS: authorization service state error = 427, Sign in to this account is performed from another PC.` y vuelve a conectar sin fin. El servicio en línea del juego admite una sesión por cuenta, así que dos copias con la misma cuenta no son compatibles. No depende de vink. Para KCD, `{app_dir}` es `Bin\Win64`, así que los logs de la raíz (`log.txt`, `kcd.log`) se comparten entre copias en este perfil.
  - ✅ 13-dic-2026: argumentos por copia con un juego real. Dos BeamNG con `-userpath {instance_dir}/user`, cada uno con su carpeta, y un estado guardado y restaurado en las dos (E6.1). La carpeta original no cambió.
  - ✅ 13-dic-2026: carpetas separadas en una app nativa. Dos VLC con su propio `%APPDATA%\vlc`: un clic en una no llegó a la otra, y la carpeta original no cambió.
  - ✅ 11-dic-2026: test e2e con dos dx11-spin, que se turnan con el input de la sesión (`two_copies_take_turns_with_the_session_input`, en vivo con el agente elevado). Se salta si no está compilado dx11-spin.
  - Overlay de Steam y Steam Input con el puente (tras 8.11).
    - 14-dic-2026 (`alpha.20`, agente elevado, Skyrim): Steam registra el juego y carga `gameoverlayrenderer64.dll` en él, pero no arranca `gameoverlayui64.exe`, y Shift+Tab no abre nada (el teclado sí llega: mueve el menú). Con el agente estándar, el 10-dic-2026, Steam sí arrancó esa ventana para Skyrim. Lo trata [8.12](ROADMAP-V2.md#validación-desde-ahora). Con un token limitado de verdad (tipo 3) sigue igual; la causa probable es que el cliente de Steam y el juego están en sesiones distintas.
    - El mando virtual de vink funciona en un juego de Steam con el puente: el D-pad mueve el menú de Skyrim. Steam Input con un mando físico sigue sin probar: hace falta un mando conectado.
  - Little Nightmares (`0xC0000409` en la segunda copia): encontrar la causa o anotarlo como no compatible. Además, el 11-dic-2026 ni una sola copia pasó de la pantalla de carga con el agente elevado y `--steam --hide-rdp`; por lo visto el 13-dic con KCD y Skyrim, es probablemente lo que trata 8.11. Con 8.11, una copia llega a su pantalla de inicio; la segunda sale con código 1 y abre `steamerrorreporter64.exe`.
    - 14-dic-2026 (`alpha.20`): la segunda copia sola llega a su pantalla de carga; solo falla con la primera abierta. En su volcado, el juego escribe `FILE SIGNATURE VERIFICATION FAILED` (la comprobación de firma de los `.pak` de Unreal) y `Fatal error!`, y acaba con `0xC0000409` (fail-fast 7) a través del manejador de errores de Steam. Separar también `{app_dir}/Atlas/Saved` no lo arregla, y el juego no crea más objetos con nombre que su mutex. Causa sin encontrar; `vink instances discover` (2c.7) puede ayudar a ver qué abre cada copia.
  - ✅ 11-dic-2026: carpetas separadas en un juego Unity. Dos copias de Big Ambitions desde la misma carpeta necesitan su propia versión de `{app_dir}` y `{locallow}/Hovgaard Games/Big Ambitions`: sin ellas, la segunda se cuelga al cargar (con y sin Steam, con y sin input propio). Las partidas originales no cambiaron. No se separó cuál de las dos carpetas hace falta.
  - Los resultados van a `COMPATIBILITY.md` (E8.4).
- [x] **2c.7 `vink instances discover <perfil>`** (M, ~1 semana). El modo descubrimiento como comando; hoy es `docs/research/scripts/instance-discovery.ps1`. Lanza la app registrando los mutex, las rutas que escribe y las claves de registro que toca, y propone el bloque `[instances]`.
  - *Hecho (14-dic-2026):* `vink instances discover <perfil>` y `vink_instances` con `action: "discover"`. Exige que no corra ninguna copia del perfil, lanza la app por el camino de `vink run`, la deja `--seconds` (30 por defecto, desde que vuelve el lanzamiento) y la para con `Stop` (`--grace-ms`), salvo `--keep-running`. Imprime el bloque `[instances]` (`--output text`) o el informe entero (`--output json`).
    - **Objetos** (agente, petición nueva `named_objects` con la feature del mismo nombre; aditiva, contrato actualizado): lista `\Sessions\<id>\BaseNamedObjects` y `\BaseNamedObjects` antes del lanzamiento y al final, y cada segundo los mutex, eventos, semáforos y secciones con nombre que tienen abiertos los procesos del run (`NtQuerySystemInformation` + `DuplicateHandle` + `NtQueryObject`, solo para esos cuatro tipos, que no se bloquean). Propone un mutex creado por la app. Eventos, semáforos y secciones creados por ella van comentados. Deja fuera los que ya existían, los que llevan el PID de un proceso del run, los de vink (`vink-*`), los de `--ignore-object` y los que un componente crea en toda app que lo usa: DirectInput (`DirectInput.*`), DirectDraw (`__DDraw*`), las secciones de ventana del shell (`*HWNDInterface:*`) y los del overlay de Steam (`*-IPCWrapper`), que además deben conservar su nombre.
    - **Archivos** (CLI, mismo usuario y mismo disco): creados o cambiados desde el lanzamiento en `{app_dir}`, `{documents}`, `{saved_games}`, `{appdata}`, `{localappdata}`, `{locallow}`, las carpetas con punto de `{user}`, ProgramData y Public, más `--root`. Se miran después de parar la app, para ver lo que escribe al cerrar. Se saltan las carpetas de vink, `Temp`, `Packages`, `CrashDumps` y las cachés de Windows y de shaders de la GPU (`--skip` añade más). `{app_dir}` y cada `--root` se proponen enteros. En las demás raíces se agrupa por la carpeta común de lo escrito, a uno o dos niveles (`{locallow}/Hovgaard Games/Big Ambitions`), y se propone si su nombre coincide con el del perfil, el exe, su carpeta o el `ProductName` del exe, o si la carpeta se creó durante el run. El resto va comentado.
    - **Registro** (CLI): claves de `HKCU\Software` cuya hora de escritura cambió, agrupadas por `<fabricante>\<app>`. Solo se informa: las copias lo comparten (límite decidido en 2c.8).
    - *En vivo (14-dic-2026, build de la rama como agente elevado):*
      - VLC: propone `{appdata}/vlc`, que es lo que usa el perfil de la galería, y ningún objeto. Tarda unos 33 s con `--seconds 20`.
      - FL27 (elevada, `elevated = true`): propone `Football Life 2027 Boot` y `{app_dir}`, lo mismo que el perfil probado. El agente elevado lee los handles de la app elevada. Tarda unos 90 s con `--seconds 40`. La primera vez propuso también dos mutex `DirectInput.{…}` de Windows; ahora se dejan fuera.
      - Little Nightmares: con `--root` en su carpeta `Atlas` propone su mutex y esa carpeta. Sin `--root` no propone carpeta: escribe en `Atlas\Saved`, por encima de `{app_dir}`. Primero propuso mutex del overlay de Steam (`*-IPCWrapper`) y de DirectDraw; ahora se dejan fuera. Con el semáforo `LibpadOutput` y la carpeta `Atlas` por copia, la segunda copia sigue fallando (2c.6).
      - Lo que otros programas escriben a la vez (navegador, WSL, Docker, el propio cliente del agente) aparece comentado como «quizá de otro programa», nunca propuesto.
      - Sin probar: dx11-spin y Big Ambitions (no hay perfil en este equipo).
- [x] **2c.8 Límites: decidir o documentar.** Los cuatro se quedan como límites documentados en el README, `COMPATIBILITY.md` y `docs/COMPARISON.md`. Ninguna app probada falla por ellos. Cada uno dice cuándo se reabre.
  - Procesos de 32 bits: usan los originales. Decidir un `vink_shim32.dll` según cuántas apps reales lo pidan (decisión WoW64 de E4.0).
    - *Decidido (14-dic-2026):* se queda como límite, y sigue la decisión de E4.0 (solo x64). Ninguna de las 12 apps de `COMPATIBILITY.md` dio el aviso de 32 bits de `shim_note`. Todas las que necesitaron el shim lo recibieron: dx11-spin, VLC, FL27 con su launcher y Sider, Big Ambitions, KCD, Skyrim y Little Nightmares.
    - Sin shim, un proceso de 32 bits no tiene carpetas propias, objetos renombrados, input propio ni mando. Si un launcher de 32 bits abre un juego de 64 bits, el perfil apunta al exe del juego, como ya dice `shim_note`.
    - Coste si hiciera falta: M–L, 2–3 semanas. Compilar el shim para i686, cambiar los hooks (el relay de ±2 GiB es de x64), inyectar desde el agente de 64 bits con el `LoadLibraryW` del kernel32 de 32 bits, adaptar `run_as` al PEB de 32 bits, y volver a probar carpetas, objetos, input y mando.
    - *Se reabre* cuando una app de `COMPATIBILITY.md` falle porque el proceso que necesita el shim es de 32 bits y no hay un exe de 64 bits al que apuntar.
  - Registro por copia (opcional): redirigir las claves configuradas.
    - *Decidido (14-dic-2026):* no se construye ahora. Se documenta que las copias comparten el registro. Ninguna app probada falla por eso:
      - VLC solo cambió claves de `HKCU\Software\Microsoft\Windows`. Son del shell y no deben separarse.
      - Little Nightmares escribe `Epic Games\Unreal Engine\Identifiers`, un identificador del equipo que se puede compartir.
      - FL27 no escribe nada relevante (spike).
      - Big Ambitions y The Executive (Unity) guardan sus ajustes (PlayerPrefs) en `HKCU\Software\<estudio>\<juego>`. Las dos copias corren, pero comparten esos ajustes, y gana la última que escribe (así funciona Unity; no se comprobó en vivo). Sus partidas van en `{locallow}`, que sí se separa.
    - *Diseño, si un caso lo pide* (M, 1–2 semanas; entraría como ítem nuevo de 2c). `[instances] registry = ["HKCU/Software/MyGame"]` y `--instance-registry`, solo bajo `HKCU`. El shim engancha `NtOpenKey`, `NtOpenKeyEx` y `NtCreateKey` en `ntdll`, como hace con los archivos. Así cubre `RegOpenKeyEx` y `RegCreateKeyEx` (A y W), .NET y a quien llama a `ntdll` directamente. Saca la ruta completa con `NtQueryKey` de la clave raíz más el nombre relativo. Si cae dentro de una clave de la lista, abre en su lugar `HKCU\Software\vink\instances\<app>\<copia>\<ruta>`. La primera vez copia ahí el original con `RegCopyTree`; después la copia solo ve la suya. `vink instances rm` y `--fresh` borran esa clave, y `[state]` podría incluirla más adelante. `discover` ya marca las claves con el nombre de la app (`likely_the_apps`) y pasaría a proponerlas.
    - *Riesgos del diseño:*
      - Los procesos de 32 bits no tienen shim y verían el original.
      - `RegLoadAppKey` y `RegLoadKey` abren el archivo de la colmena en el kernel, sin pasar por los hooks de archivos: una colmena dentro de una carpeta separada se cargaría del original.
      - Las llamadas al kernel sin pasar por `ntdll` (habituales en protecciones anti-manipulación) no se ven.
      - Los procesos fuera del run (Steam, servicios, un launcher abierto antes) siguen viendo el original.
      - Cada apertura cuesta una consulta de nombre más.
    - *Se reabre* cuando una app falle, o mezcle datos que importen en una prueba, por compartir el registro, y no tenga una opción propia (`args`, `env`). Lo más probable: comparar dos copias de un juego Unity con ajustes distintos.
  - Los `.exe` se comparten, y un archivo enorme se copia entero la primera vez que se escribe.
    - *Decidido (14-dic-2026), los `.exe`:* se quedan como límite, con el texto corregido. Ya no se comparten todos. Con el agente estándar, un programa de 64 bits que la copia tiene en su carpeta (por `[[deploy]]` o una generación) corre desde ahí, e `instance_program` lo dice. Corren desde el original los de 32 bits, y todos con el agente elevado. Este solo arranca los archivos exactos que permitió un administrador, y eso no cambia por seguridad.
    - *Decidido (14-dic-2026), la copia entera:* se queda como límite documentado. El shim copia el archivo a la carpeta de la copia en cuanto se abre con permiso de escritura, aunque no escriba nada (`copy_up` en `files.rs`). La copia va a `%LOCALAPPDATA%\vink\instances`, a menudo en otro disco que la app, y la apertura espera a que termine. En las apps probadas no molestó: las copias de FL27 ocupan de 4 a 9 MB sobre una instalación de 151 GB.
    - Copiar por bloques (guardar solo lo escrito y mezclarlo al leer) sería L y tocaría cada lectura, sin un caso que lo pida.
    - *Se reabre* si una app abre para escribir un archivo de varios GB. Primero, medir y anotar en el log del shim el tamaño y el tiempo de la copia. Después, mirar la clonación de bloques de ReFS (Dev Drive) con la carpeta de copias en el mismo disco que la app.
  - Lo que va a la VM (fase 3): anti-cheat de kernel, DRM que comprueba la instalación, apps que validan sus archivos con hash, servicios o drivers propios.
    - *Decidido (14-dic-2026):* se documentan como lo que una Child Session no separa. Pasan a la fase 3, que no promete resolverlos todos.
      - Anti-cheat de kernel: no se prueba, ni con una copia. Muchos rechazan las sesiones remotas y ven el shim como una trampa. Muchos tampoco aceptan VMs, así que la fase 3 no lo garantiza.
      - DRM y validación con hash: el DRM de Steam de Skyrim funciona con dos copias, porque cada una lee los archivos originales. Una copia con archivos cambiados (un mod) falla igual que fuera de vink, así que no es un límite de vink. Sí lo es una comprobación ligada a la ruta, al disco o al equipo. Esa va a la VM, que tiene su propio disco.
      - Servicios y drivers propios: corren fuera del run, sin shim, y los comparten todas las copias. Una VM tiene su propio Windows.
    - Little Nightmares no entra en esta lista. Falla con `FILE SIGNATURE VERIFICATION FAILED` solo con la primera copia abierta, y la segunda sola pasa la comprobación, así que los archivos que ve están bien. Sigue en 2c.6.
    - Límite nuevo, documentado: servicios en línea con una sesión por cuenta (KCD, error 427). Ni vink ni una VM lo arreglan con la misma cuenta. Hacen falta dos cuentas.


## Fase 3 — Backend de VM con GPU-PV (L, 4–6 semanas; tras medir)

- [ ] **Medir antes de escribir código** (admin): `docs/research/scripts/new-gpupv-vm.ps1` y `measure-gpupv-vm.ps1`. Arranque, FPS de dx11-spin, APIs en el invitado y dos VMs a la vez. Probar también App Sandbox.
- [ ] Decidir: App Sandbox como backend externo (HTTP/MCP) o backend HCS propio inspirado en él (provisional: propio, porque vink necesita su agente y su shim dentro).
- [ ] Transporte **hvsocket** (`AF_HYPERV`) o TCP, con token de autenticación en lugar de la identidad del pipe. Mismo protocolo 3.
- [ ] Imagen base con autologon y agente sin `--only-child-session`; discos diferenciales; recopiar controladores cuando cambie el del host.
- [ ] Pool caliente de VMs arrancadas: el arranque en frío no se recorta con checkpoints.

## Fase 4 — Runners de CI

- [ ] Mismo perfil TOML en el portátil, en una workstation de la red local (`--remote`) y en runners Windows con GPU.
- [ ] Windows Server + RDS (cuenta por worker, GPU en sesiones RDS) para runners propios; Windows 365 for Agents solo para apps sin GPU.
- [ ] Conecta con la idea de "nube de runners" del plan v1 (monetización): validar demanda antes de invertir.

## Vigilar (sin fase)

- **Agent Workspace / MXC**: si publican API de GUI con GPU, pasa a ser un backend (era la opción 1 del orden tentativo anterior).
- **Windows 365 for Agents**: si aparece un SKU con GPU, o un registro de partner sencillo.

## Riesgos

- Microsoft puede cambiar o no publicar las APIs de Agent Workspace/MXC: mantener Child Session como backend de referencia.
- Licencias de Windows para multi-sesión: resuelto en la fase 0. Hace falta una licencia por VM invitada; Server + RDS necesita CAL; RDPWrap queda excluido.
- El input por shim depende de inyectar y enganchar: falla con anti-cheat y procesos protegidos, y hay que mantener la cobertura por motor.
- Defender detectó `Trojan:Win32/Bearfoos.A!ml` durante una prueba con Steam. [E8.7](ROADMAP-V2.md#d-producto-y-distribución) separa la revisión de detecciones de la evaluación de proveedores de firma.
- GPU-PV en cliente no es una configuración documentada por Microsoft y puede romperse con una actualización del controlador.
