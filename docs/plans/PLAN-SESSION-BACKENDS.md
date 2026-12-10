# Plan aparte — Backends de sesión

> **Depende de:** ROADMAP-V2 E2.3 (protocolo v3 con artefactos en banda).
> **Propuesto por:** Codex, Gemini y Fable.
> **Por qué:** hoy vink depende de un único mecanismo (Child Session de Windows Pro con contraseña). Esto limita el mercado (Windows Home, cuentas sin contraseña), impide el paralelismo (una Child Session conectada por equipo) y deja a vink expuesto si Microsoft convierte Agent Workspace en el estándar. La defensa es que vink sea la capa de encima: **usar** la sesión de Microsoft como un backend más.

## Fase 0 — Investigación ✅ (10-dic-2026)

Resultado en [`docs/research/session-backends.md`](../research/session-backends.md). Cada pregunta termina en "sí / no / con condiciones" y una fuente.

- [x] **Agent Workspace / MCP containment (ODR)**: **no** hay API pública para crear la sesión, lanzar procesos o capturar; solo conectores MCP empaquetados (MSIX) registrados en ODR. Vista previa privada en Insider. GPU sin documentar.
- [x] **Microsoft Execution Containers (MXC)**: v1.0 GA (7-oct-2026) con `ProcessContainer`, `IsolationSession` y `WSLc`; `windows_sandbox`, `microvm` y `w365agents` son experimentales. **No** cubre captura ni input, solo los *restringe*; `windows_sandbox` apaga la vGPU. Útil, como mucho, para `exec` aislado.
- [x] **Anode**: Child Session, *"one seat per PC at a time"* con *leases*; gamepad con ViGEmBus + HidHide. Tiene el mismo límite que vink y no resuelve el paralelismo.
- [x] **Cuentas dedicadas + RDP loopback**: **no**. *"A system can only have one active and connected child session at any given time"* (por equipo, no por usuario), y Windows 11 Pro admite una sesión interactiva. Multi-sesión legal: Windows Server + RDS + CAL; Enterprise multi-session solo en Azure Virtual Desktop. RDPWrap queda excluido.
- [x] **Windows 11 Home**: **con condiciones**. Prueba sin admin: una app D3D11 en un escritorio oculto (`CreateDesktop`) renderiza a 60 FPS y `PrintWindow` captura sus frames sin `SwitchDesktop` ni pantalla virtual. El input tiene que ir por el shim (hooks por PID), no por `SendInput`. Otra vía: VM por HCS (App Sandbox) sin Hyper-V.
- [x] **Sin contraseña**: la Child Session la sigue necesitando (Hello/PIN no basta). Los backends recomendados lo evitan: el shim reutiliza la sesión, el escritorio oculto vive en la sesión del usuario y la VM usa autologon de una cuenta local.
- [x] **Hyper-V GPU-PV / VM desechable**: **con condiciones**. Funciona en cliente, pero Microsoft solo lo documenta en Server 2025 con GPUs de centro de datos. Hay que recopiar controladores en cada actualización del host; Vulkan/OpenGL son dudosos; caben 2–3 VMs en 8 GB; licencia por invitado; sin anti-cheat. App Sandbox (MIT, dic-2026) lo hace por HCS en Home, con MCP. Windows Sandbox: una sola instancia. **Falta medir** arranque y FPS (scripts en `docs/research/scripts/`, requieren admin).

**Decisión:** primero, input por proceso en el shim y un escritorio por agente (paralelismo con GPU real, sin admin ni licencias). Después, el backend de VM con GPU-PV.

## Fase 1 — Abstracción `SessionBackend` (M, 2–3 semanas)

- [ ] Extraer de `ops.rs` y `host/` un trait con: arrancar, comprobar identidad, importar artefactos, lanzar, controlar, capturar, cerrar.
- [ ] Separar dos ejes que hoy van juntos: **dónde viven las ventanas** (Child Session, escritorio oculto, VM) y **por dónde entra el input** (`SendInput` o shim por PID).
- [ ] Cada backend **declara capacidades verificadas** (GPU, input aislado, audio, portapapeles, paralelismo). Un perfil puede exigir capacidades (`requires = ["gpu", "isolated_input"]`).
- [ ] Quitar supuestos del backend actual: disco compartido (`out_path`), mismo SID en el nombre del pipe (`src/transport.rs:122`), clase de ventana singleton del host (permitir varios hosts por puerto).
- [ ] `ChildSessionBackend` = comportamiento actual, sin regresiones.

## Fase 2 — Input por proceso y escritorio por agente (M–L, 5–7 semanas; tras E4.0)

La vía propia de vink: varias apps con GPU real en paralelo, sin admin ni licencias. Comparte los hooks con E4.2.

- [ ] *Spike (1 semana)*: hooks de `GetAsyncKeyState`/`GetKeyState`/`GetKeyboardState`, `GetCursorPos`, `GetForegroundWindow`/`GetActiveWindow`/`GetFocus`, más `PostMessage` de `WM_KEY*`/`WM_MOUSE*`. **Hecho cuando** dos dx11-spin en la misma Child Session reciben input distinto a la vez. Después, probar SDL3, Unity y Unreal.
- [ ] Estado de input por PID en memoria compartida (`Local\vink-input-<pid>`, junto a `vink-xinput-<pid>` de E4.2).
- [ ] Raw input: `GetRawInputData`, `GetRawInputBuffer`, `GetRawInputDeviceList/Info` y `RegisterRawInputDevices`. DirectInput 8 por vtable.
- [ ] Foco falso: activar al lanzar, filtrar `WM_ACTIVATEAPP(FALSE)`/`WM_KILLFOCUS`, virtualizar `ClipCursor`/`SetCursorPos`.
- [ ] Perfil `input = "shim"`; carril de input **por PID objetivo**, con `SendInput` como respaldo en el carril compartido. `vink doctor` dice si la app lee input por una API cubierta.
- [ ] Escritorio oculto por run (`CreateDesktop`), con un hilo del agente por escritorio para UIA y captura. Verificar WGC sobre esas ventanas, que hoy solo está probado con `PrintWindow`.
- [ ] Modo **sin Child Session** para Windows Home: escritorio oculto en la sesión del usuario.
- [ ] Fuera de alcance: anti-cheat de kernel, procesos protegidos, GameInput y Windows.Gaming.Input (posponer).

## Fase 2b — Ver una app o un escritorio desde el tray (M, 2–3 semanas; tras la fase 2)

Hoy el tray solo tiene «Mostrar»/«Ocultar»: la ventana del host es un cliente RDP (MsTscAx) y enseña el escritorio entero de la Child Session. La idea es que el tray liste lo que corre en cada escritorio y deje abrir solo una app o solo un escritorio:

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

- [ ] **Menú por escritorio**: el host pide las ventanas al agente (`windows`) y se actualiza con los eventos de ventana de E2. Hasta que existan los escritorios por agente, una sola lista con las apps de la sesión. Unos 2–3 días.
- [ ] **Vista de una app (espejo de ventana)**: el agente captura la ventana con WGC/`PrintWindow` y envía los frames al host, que los pinta en una ventana propia con el título y el tamaño de la app. Es la vía principal porque funciona con cualquier app y es la única que llega a escritorios ocultos, que RDP no puede mostrar.
  - Primero solo lectura (~1 semana): solo regiones cambiadas (`changed_region`); 30 FPS por defecto y 60 si da el ancho de banda (720p sin comprimir ≈ 220 MB/s por el pipe local).
  - Después con input (~1 semana): el host traduce el ratón y el teclado a coordenadas de la ventana y los envía al agente, por el shim de la fase 2 si el perfil lo usa o por `SendInput`. Hay que capturar el puntero (pointer lock) para juegos con ratón relativo.
  - Sin audio. Latencia esperada: 1–2 frames.
- [ ] **Vista de un escritorio**: al pulsar «Desktop 2», una ventana muestra todas las apps de ese escritorio. Dos modos:
  - *Composición*: vink pinta cada ventana capturada en su posición y orden Z, como se vería ese escritorio. Un escritorio oculto no lo compone DWM, así que lo compone vink.
  - *Mosaico*: una cuadrícula con una celda por app, cada una con su espejo. Más claro cuando las ventanas se solapan o están maximizadas.

  El clic en una celda o ventana va a esa app (mismo input que la vista de una app). Para el escritorio de la Child Session, la vista RDP actual sigue siendo la opción de mayor calidad.
- [ ] *Spike RemoteApp (RAIL), 1–2 días*: MsTscAx puede mostrar cada ventana remota como una ventana nativa del escritorio del usuario (modo RemoteProgram), con calidad RDP. Hay que comprobar si la Child Session lo soporta (en Windows cliente RemoteApp no es oficial). Aun así, solo cubre el escritorio activo de la sesión, no los ocultos: sería una mejora para «Desktop 1», no un sustituto del espejo.
- [ ] Ventanas del host por app: hoy la clase de ventana del host es singleton (ver la fase 1), así que hace falta permitir varias ventanas de vista a la vez.

## Fase 2c — Instancias paralelas de la misma app (M, 3–4 semanas; tras la fase 2; decide un spike)

Caso de uso: abrir la misma app o juego dos o más veces a la vez, cada instancia con su build (de un mod, de un plugin, de la propia app), su configuración y sus datos, sin que se pisen. Por ejemplo, comparar la build A y la build B de un mod lado a lado, o lanzar N pruebas de la misma app en paralelo. Debe servir para cualquier app; FL27 es solo el primer caso real.

Al abrir la misma app dos veces choca esto (los Job Objects de E2 aíslan la vida de los procesos, no sus datos):

| Choque | Ejemplos | Solución propuesta |
|---|---|---|
| Instancia única | mutex con nombre, `FindWindow` de su propia clase, launchers que detectan otra copia | el shim añade un sufijo por instancia a los nombres de mutex, eventos y mapeos (`CreateMutex`/`OpenMutex`/`CreateEvent`/`CreateFileMapping`), y filtra `FindWindow`/`EnumWindows` |
| Carpeta de instalación compartida | archivos del mod, plugins, `.ini` junto al exe | **overlay por instancia**: árbol de enlaces duros (segundos aunque ocupe decenas de GB; sin copiar datos) más copias reales de lo que cambia (el `deploy` de la build) y de lo que la app escribe |
| Escrituras en archivos enlazados | logs, configs y cachés dentro de la instalación | *copy-on-write* en el shim: si `CreateFile` abre un archivo enlazado para escribir, se rompe el enlace y se copia antes |
| Datos del usuario | partidas, configuración en Documentos/AppData | el shim redirige `SHGetKnownFolderPath`/`SHGetFolderPath` y las variables `APPDATA`, `LOCALAPPDATA` y `USERPROFILE` a carpetas de la instancia |
| Registro | ajustes en `HKCU\Software\<app>` | opcional: redirigir `RegOpenKeyEx`/`RegCreateKeyEx` de las claves configuradas a una rama por instancia |
| Input y ventanas | dos ventanas iguales | entrada por proceso y escritorio por agente (fase 2); vistas por app (fase 2b) |
| GPU y VRAM | dos juegos en 8 GB | medir; `vink health` (E5) informa de la VRAM por instancia |

**Ultra configurable desde el perfil.** Ningún comportamiento se escribe para una app concreta: cada choque es una opción, con valores por defecto prudentes y un modo `auto` que propone una configuración. Esbozo:

```toml
[instances]
max = 2                                # cuántas a la vez
install = "overlay"                    # overlay | copy | shared
writable = ["*.ini", "logs/**", "SiderAddons/*.log"]   # se copian, no se enlazan
single_instance = "rename"             # rename | ignore
user_data = ["Documents/KONAMI", "AppData/Local/FL27"] # redirigidos por instancia
registry = ["HKCU/Software/MyGame"]    # opcional

[builds.a]                             # cada build es un deploy propio
deploy = [{ from = "C:/mods/my_mod/build-a", to = "SiderAddons/modules" }]

[builds.b]
deploy = [{ from = "C:/mods/my_mod/build-b", to = "SiderAddons/modules" }]
```

`vink run fl27 --build a` y `vink run fl27 --build b` (y `vink_run` con `build`) lanzan cada instancia en su overlay y su run. `vink diff`/`vink_verify_change` comparan las dos lado a lado.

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
- [ ] Registro por instancia (opcional): redirigir las claves configuradas.
- [ ] Argumentos y entorno por instancia con plantillas (`args = ["-userpath", "{instance_dir}/user"]`, `env`). Es la vía preferida cuando la app tiene la opción (BeamNG `-userpath`, apps Chromium `--user-data-dir`).
- [x] **Puente a Steam** (hecho como `steam = true` y `vink launch --steam`): los juegos de la Child Session usan el Steam que el usuario tiene abierto en su escritorio, sin cerrarlo. El agente enlaza 5 objetos con nombre entre sesiones, sin admin ni inyección. Probado con The Executive, Skyrim, KCD y Little Nightmares ([detalle](../research/instance-spike.md#puente-a-steam-usar-el-steam-del-escritorio-desde-la-child-session)). Sirve también sin instancias. Falta probar el overlay de Steam y Steam Input.
- [ ] Detectar el aviso del Firewall de Windows (sale con cada ruta de exe nueva) y explicarlo en `vink run`/`vink verify`, sin aceptarlo.
- [x] **Arreglado**: el Job Object de los runs rechaza `CREATE_BREAKAWAY_FROM_JOB` y Mod Organizer 2 no puede lanzar nada. Permitirlo sin que el run pierda el proceso.
- [ ] Comprobar que corre la instancia pedida: avisar si la app pasa la orden a otra instancia y sale (MO2 sin `--multiple`).
- [ ] Control de VRAM antes de lanzar otra instancia (E5): aviso o rechazo por encima de un umbral configurable. Dos juegos AAA en partida no caben en 8 GB.
- [x] Elegir la build por instancia: `{instance}` en `[[deploy]]`, en lugar de `[builds.*]` y `--build`. Cada instancia es un run con su `run_id`, sus logs (E3.5) y su salud (E5).
- [ ] `vink instances discover <perfil>`: el modo descubrimiento como comando, que propone el bloque `[instances]`.
- [ ] Limitaciones documentadas: anti-cheat de kernel, DRM que comprueba la instalación, apps que validan sus archivos con hash, servicios o drivers propios. Esos casos van a la VM.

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
- Los antivirus marcan la inyección: Defender detectó `Trojan:Win32/Bearfoos.A!ml` en el `vink.exe` sin firmar al inyectar en un juego con DRM de Steam (spike de la fase 2c). Hace falta firmar con Authenticode antes de la versión estable y enviar los falsos positivos a Microsoft.
- GPU-PV en cliente no es una configuración documentada por Microsoft y puede romperse con una actualización del controlador.
