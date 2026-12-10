# Investigación — Backends de sesión y paralelismo

> **Plan:** [PLAN-SESSION-BACKENDS.md](../plans/PLAN-SESSION-BACKENDS.md), fase 0.
> **Fecha:** 10 de diciembre de 2026. Las fuentes son de 2025–2026; cada una lleva su fecha cuando la página la da.
> **Sustituye a:** las opciones B y E de [multi-session.md](multi-session.md) (ver pregunta 3 y 4.6).
> **Leyenda:** ✅ sí · ⚠️ con condiciones · ❌ no · ❓ sin documentar (medir).

## Respuesta corta

- **No hay una segunda Child Session.** Microsoft lo dice explícitamente: *"A system can only have one active and connected child session at any given time"*. Es por equipo, no por usuario, así que las cuentas extra con su propia Child Session (opción B del documento anterior) no dan paralelismo.
- **Microsoft no ofrece hoy un backend con GPU que vink pueda usar.** Agent Workspace no tiene API pública. MXC no captura, no inyecta input y no da GPU; su backend de Windows Sandbox incluso apaga la vGPU. Windows 365 for Agents tiene API, pero exige un tenant con registro de partner y no documenta GPU.
- **El paralelismo con GPU real sale por dos vías que vink controla:**
  1. **Input por proceso desde el shim**, con varias apps (o varios escritorios) en la misma sesión. Una prueba sin admin hecha en esta investigación muestra que una app D3D11 en un escritorio oculto (`CreateDesktop`) sigue renderizando a 60 FPS y que `PrintWindow` captura sus frames en vivo.
  2. **VMs con GPU-PV** para aislar de verdad. App Sandbox (MIT, diciembre de 2026) ya lo hace con HCS, sin Hyper-V y en Windows 11 Home, y expone MCP.
- **Recomendación:** construir primero la vía 1 (input por proceso + foco falso + carril de input por PID). Comparte el trabajo con E4.0/E4.2, no necesita admin ni licencias y abre Windows Home. Después, el backend de VM con GPU-PV, una vez medido en este equipo con los scripts de `scripts/`.

## Tabla de backends

| Backend | GPU real | Input aislado | Paralelismo | Edición de Windows | Contraseña | Estado |
|---|---|---|---|---|---|---|
| **Child Session** (actual) | ✅ | ✅ frente al usuario; ❌ entre agentes | 1 por equipo | Pro, Enterprise, Education, Server | Sí (Hello/PIN no basta) | En producción |
| **Varias apps en la Child Session, input por SendInput** (carril de input actual) | ✅ | ❌ por turnos | N apps, input en serie | Igual que la Child Session | La de la Child Session | Ya funciona (carril `input`) |
| **Varias apps en la Child Session, input por shim** (hooks por PID) | ✅ | ✅ si la app usa APIs enganchadas | N apps en paralelo | Igual que la Child Session | La de la Child Session | Propuesto: fase 2 |
| **Escritorio oculto por agente** (`CreateDesktop`) + input por shim | ✅ (prueba: 60 FPS) | ✅ con shim; ❌ con SendInput | N escritorios | Cualquiera, Home incluido | No | Prueba de concepto parcial |
| **Cuentas extra, cada una con Child Session** | ✅ | ✅ | ❌ 1 Child Session conectada por equipo | Pro+ | Sí | Descartado |
| **RDP loopback con otra cuenta en un cliente** | ✅ | ✅ | ❌ 1 sesión interactiva en ediciones cliente | Pro+ | Sí | Descartado |
| **RDPWrap / parchear termsrv** | ✅ | ✅ | N | Pro | Sí | **Excluido: viola la licencia** |
| **Windows Server + RDS** (cuenta por worker) | ✅ con la directiva de GPU en sesiones RDS | ✅ | N (CAL por usuario o dispositivo) | Server | Sí, o autologon de cuentas de servicio | Viable para CI, no para el portátil |
| **Windows 11 Enterprise multi-session** | ✅ en VMs con GPU de Azure | ✅ | N | Solo en Azure Virtual Desktop | Entra | No aplica en local |
| **VM Hyper-V con GPU-PV** | ⚠️ DX11/12 sí; Vulkan/OpenGL dudosos | ✅ | Limitado por VRAM (2–3 VMs en 8 GB) | Pro+ en el host; licencia por invitado | No (autologon en el invitado) | Medir: scripts listos |
| **App Sandbox** (HCS + GPU-PV, de terceros) | ✅ afirma DX9–12, Vulkan, GL, CUDA | ✅ | N VMs | Home+ en el host | No | Evaluar como backend o referencia |
| **Windows Sandbox** (vGPU) | ✅ vGPU por defecto | ✅ | ❌ una instancia a la vez | Pro+ | No | Descartado para paralelismo |
| **Agent Workspace** (Windows 11) | ❓ | ✅ (cuenta de agente) | ✅ una por agente | Insider, vista previa privada | No | Sin API pública: vigilar |
| **MXC** (Execution Containers) | ❌ (vGPU apagada en `windows_sandbox`) | — no inyecta | N | Windows 11 24H2+ | No | GA (v1.0, 7-oct-2026), pero sin GUI útil para vink |
| **Windows 365 for Agents** | ❓ sin SKU con GPU documentado | ✅ | Pool de Cloud PCs | Nube (Entra + tenant) | Entra | Vista previa parcial; backend de nube para apps sin GPU |

## Este equipo (comprobaciones sin admin)

Hechas el 10 de diciembre de 2026 con consultas que no piden elevación:

| Dato | Valor | Cómo |
|---|---|---|
| Windows | 11 Pro 26H2, build 26300.10248 (`EditionID = Professional`) | `Win32_OperatingSystem`, registro `CurrentVersion` |
| CPU | Intel Core i5-12600K, 10 núcleos / 16 hilos | `Win32_Processor` |
| Virtualización | Hipervisor activo (`HypervisorPresent = True`). `VirtualizationFirmwareEnabled` sale `False` porque Windows ya corre sobre el hipervisor: es lo esperado. | `Win32_ComputerSystem` |
| Hyper-V | Activado: servicios `vmms` (automático, en marcha), `vmcompute` y `HvHost` en marcha; módulo `Hyper-V` 2.0 presente | `Get-Service`, `Get-Module` |
| Acceso a Hyper-V sin admin | No: `Get-VM` y `Get-VMHostPartitionableGpu` piden permisos. La cuenta no está en "Hyper-V Administrators". | — |
| Windows Sandbox | No instalado: el paquete `Containers-DisposableClientVM` está en estado 64 (*staged*), no existe `WindowsSandbox.exe` ni `wsb.exe` | Registro de CBS |
| GPU | NVIDIA GeForce RTX 4060 Ti, 8 188 MiB, controlador 621.47 (`32.0.16.2147`, 27-nov-2026) | `nvidia-smi`, `Win32_VideoController` |
| RAM | 32 GB | `Win32_ComputerSystem` |
| Sesiones | Consola activa (1) y una sesión desconectada del mismo usuario (6), probablemente la Child Session de vink. `fSingleSessionPerUser = 1`. | `qwinsta`, registro de Terminal Server |

## 1. Mercado

**Respuesta:** **no** hay hoy ninguna plataforma de agentes que dé a cada agente un escritorio Windows con GPU real y una API que vink pueda usar como backend. Las de terceros son Linux o navegador. Las de Microsoft o no tienen API (Agent Workspace), o no tienen GUI ni GPU (MXC), o son nube sin GPU documentada (Windows 365 for Agents). La única pieza con GPU, Windows, paralelismo y API es **App Sandbox**, un proyecto MIT de un solo autor.

| Oferta | Aislamiento | GPU | Paralelismo | Windows | API pública | Precio | ¿Backend para vink? |
|---|---|---|---|---|---|---|---|
| OpenAI computer use (CUA, Operator) | El desarrollador pone el entorno; partners: Browserbase, E2B Desktop, Daytona | No aplica | El del entorno | No lo ofrece | Herramienta del modelo | Por tokens; el entorno se cobra aparte | ❌ vink es un *entorno* para él, no al revés |
| Anthropic computer use | Igual: *"Your application runs every call in an environment you control"*. Referencia: contenedor Docker Linux (Xvfb) | No aplica | El del entorno | Sin guía para Windows | Herramienta del modelo (`computer_toolset_20260801`) | Por tokens | ❌ Igual que OpenAI |
| E2B Desktop | VM Linux bajo demanda; escritorio Ubuntu 22.04 + Xfce | ❓ no documentada | Una sandbox por agente; vida de 1 h (Hobby) o 24 h (Pro) | ❌ | SDK Python/JS (`e2b-desktop`) | 100 $ de crédito inicial; resto por uso | ❌ Solo Linux |
| Scrapybara | "Remote desktops for agents" en 2024–2025; la empresa pivotó a Capy | — | — | — | Retirada | — | ❌ Ya no existe el producto |
| Cua (trycua) | Contenedores (gVisor) o VMs QEMU; macOS con Lume; Windows Server 2022 en QEMU **sin licencia incluida** | ❓ no documentada | Spaces: 2 (Free), 5 (Pro), 5 por asiento (Teams) | ⚠️ VM QEMU sin GPU; app Windows en preview | SDK Python/TS/Rust, MIT | 0 $, 15–18 $/mes, 25–30 $/asiento/mes | ❌ Sin GPU; útil como referencia de API |
| Browserbase | Navegadores Chromium en la nube | ❌ | 3 / 25 / 100 / 250+ navegadores concurrentes | ❌ | REST, Stagehand, Playwright | 20 $ o 99 $/mes + 0,10–0,12 $/h | ❌ Solo navegador |
| **Windows 365 for Agents** | Cloud PC de un pool; *check-out* por tarea y *reset* al devolverlo | ❓ no documentada | Tamaño del pool (lo fija el admin) | ✅ Windows 11 completo | Graph beta (pools), REST de sesión (`POST /api/pools/{id}/sessions`), MCP dentro del Cloud PC (ratón, teclado, capturas, comandos) | 0,40 $/h (EE. UU., redondeo a la hora) + 5 $/mes por Cloud PC siempre disponible; 50 h gratis | ⚠️ Solo para apps sin GPU y con tenant registrado como *trusted partner caller* |
| **Agent Workspace** (Windows 11) | *"runs in a separate Windows session"* con una cuenta de agente estándar; *"lighter than a full virtual machine"* | ❓ | Un workspace por agente | Insider (builds 26100.7344+, 26220.7262+), vista previa privada; lo activa un admin | ❌ Solo conectores MCP empaquetados (MSIX) registrados en ODR | Incluido en Windows | ❌ Hoy; vigilar |
| Copilot Studio computer use | Navegador alojado, pool de Cloud PCs (W365 for Agents, preview) o máquina propia registrada en Power Automate | Solo la de tu máquina | Pool o máquinas | ✅ | Dentro de Copilot Studio | Licencia de Copilot Studio + W365 for Agents | ❌ Es un cliente, no un backend. Para apps propias Microsoft recomienda *"bring-your-own-machine"* |
| **MXC** (Execution Containers) | `ProcessContainer` (Win32k desactivado por defecto), `IsolationSession`, `WSLc`; experimentales: `windows_sandbox`, `microvm` (Linux), `w365agents` | ❌ `windows_sandbox` genera el `.wsb` con la vGPU apagada | N contenedores | Windows 11 24H2+ | SDK .NET, TS y Rust (`mxc-sdk`): crear, aprovisionar, ejecutar, parar | Gratis | ❌ Para GUI: no captura ni inyecta; su política de UI solo *restringe*. ⚠️ Para `exec` aislado sí |
| **Anode** | Child Session (*"desktop isolation, not a security sandbox"*) | Sin afirmaciones | *"one seat per PC at a time, and agents take turns"* con *leases* | Pro+; Home no | MCP (41 herramientas `seat_*`), MIT, v0.11.x | Gratis; licencia Business opcional (50 £/dev/año) | ❌ Mismo límite que vink. Su gamepad usa ViGEmBus + HidHide |
| **App Sandbox** | VMs completas por HCS (`computecore.dll`), GPU-PV *"the same WSL2 path"* | ✅ afirma *"DirectX 12, 11, 10, 9, OpenGL, Vulkan, CUDA, and OpenCL"* | *"Several agents can run at once, each in its own VM"* | ✅ host Windows 11 Home sin Hyper-V; invitado Windows 11 o Ubuntu | HTTP local + MCP (`vm_create`, `screenshot`, `input`, `ssh_*`, `snapshot_take`) + SDK Python | Gratis, MIT; v0.1.15 (5-dic-2026) | ✅ Candidato: como dependencia o como referencia para un backend HCS propio |

Notas:

- **Anode** confirma el límite desde la práctica: *"Multiple independent desktops are not implemented"* y remite a *"separate Windows VMs/machines or Remote Desktop Services"*. Resolvió los turnos con *leases* (TTL 10–600 s, renovación con cada acción, *"observe first"*), que vink ya cubre con el carril `input`, recibos y plazos. Su gamepad (ViGEmBus + HidHide) es global salvo que HidHide lo esconda; la vía de E4.2 (hook de XInput por PID) no necesita drivers y además es por proceso.
- **Windows 365 for Agents** es lo más parecido a "un escritorio por agente" de Microsoft: *check-out* en ≤ 30 s, MCP dentro de la máquina y *reset* al devolverla. Le falta GPU y exige Entra, Intune (según el uso) y el registro de partner. Si vink quiere correr en la nube para apps sin GPU, la imagen del pool podría llevar el agente de vink; el transporte sería el mismo que el de VM (pregunta 2). MXC ya tiene un backend experimental `w365agents` que hace `provision/start/exec/stop` sobre esos pools.
- **MXC `IsolationSession`** solo se crea desde la sesión interactiva del usuario (falla en la sesión 0 y en tareas sin sesión), Windows tiene que habilitarla aparte, y la documentación no dice qué mecanismo es. Lo más probable es que sea la sesión de Agent Workspace, pero no está confirmado.

## 2. Hyper-V con GPU-PV y Windows Sandbox

**Respuesta: con condiciones.** GPU-PV funciona en Windows 11 Pro con GeForce, pero Microsoft solo lo documenta para Windows Server 2025 con GPUs de centro de datos. En cliente es el mismo camino que WSL2 y Windows Sandbox, montado a mano. Da aislamiento real y varias sesiones a la vez, a cambio de arranque, licencias y mantenimiento de controladores. Sin anti-cheat.

### Requisitos y límites

- **Soporte oficial:** la página de GPU partitioning (actualizada el 5-may-2026) pide *"Windows Server 2025 installed on the host"* y lista GPUs NVIDIA A2/A10/A16/A40/L2/L4/L40/L40S/RTX Pro 6000 Blackwell Server y AMD Radeon PRO V710. No hay GeForce ni Windows 11. En cliente, `Add-VMGpuPartitionAdapter` existe y funciona, pero sin documentación de soporte.
- **Camino comunitario:** Easy-GPU-PV (archivado el 17-nov-2026, sustituido por App Sandbox). Pide host Windows 10 20H1+/11 Pro, Enterprise o Education, **la misma versión de Windows en host e invitado**, VM de generación 2, GPU con codificador por hardware, controladores de nvidia.com y no de Windows Update. **NVIDIA en portátiles no funciona.**
- **Controladores:** se copian del `DriverStore` del host a `C:\Windows\System32\HostDriverStore` del invitado. Es una foto: *"update the VM GPU Drivers after you have updated the Host GPUs drivers"*. vink tendría que repetir la copia cuando cambie la versión del controlador del host. `new-gpupv-vm.ps1 -RefreshDrivers` lo hace.
- **APIs gráficas:** hay contradicción entre fuentes. Easy-GPU-PV: *"Vulkan renderer is unavailable and GL games may or may not work"*. App Sandbox afirma DX9–12, OpenGL, Vulkan, CUDA y OpenCL en invitados Windows (aporta sus propios componentes `asb-mesa`/`asb-dxgkrnl`). D3D11/D3D12 funcionan en ambos. **Medir** con dx11-spin y un juego Vulkan.
- **Pantalla:** el adaptador de vídeo de Hyper-V va a 30 FPS como máximo, y RDP/sesión mejorada *"will result in broken behaviour and black screens"*. Hace falta una pantalla virtual IddCx en el invitado (App Sandbox trae la suya). Para vink, la captura se haría dentro del invitado con WGC, como hoy; queda por medir si el límite de 30 FPS afecta al `Present` de la app o solo a lo que se ve en el visor.
- **Número de VMs y VRAM:** en servidor el número de particiones lo fija el controlador (`ValidPartitionCounts`); por ejemplo, 16 GB en 16 particiones da 1 GB por VM. En GeForce no está documentado: Easy-GPU-PV reparte por porcentaje (50 % por defecto). Con los 8 GB de la 4060 Ti, lo realista son **2–3 VMs** con 2–3 GB cada una. **Medir** con `Get-VMHostPartitionableGpu` (admin).

### Arranque, checkpoints y discos diferenciales

- No hay cifras publicadas. Estimación a confirmar: 15–40 s de arranque en frío de un Windows 11 en NVMe hasta el escritorio con autologon.
- **Los discos diferenciales** abaratan *crear* una VM (segundos, sin instalar Windows), no arrancarla. `new-gpupv-vm.ps1` crea cada VM como hija de un disco base de solo lectura.
- **Checkpoints:** Easy-GPU-PV y el script los desactivan. Microsoft solo documenta migración en vivo en Server 2025 con IOMMU, y nada sobre guardar o restaurar el estado de una VM con partición de GPU en cliente. No hay que contar con restaurar una VM caliente.
- **Lo que de verdad reduce la espera** es un pool de VMs ya arrancadas, que se devuelven y se reinician en segundo plano. Es el modelo de Windows 365 for Agents (*"always available"* frente a *"on-demand"*).

### Licencias del invitado

- Cada VM con Windows necesita su propia licencia. Los términos OEM de Windows 11, §2(d)(iv), según la cita de Computle (no es texto de Microsoft): una licencia cubre una instancia en un dispositivo físico o virtual, y cada dispositivo virtual adicional necesita otra. Microsoft Q&A dice lo mismo de los términos OEM de Windows 10.
- Para experimentar basta la evaluación de Windows 11 Enterprise (90 días). En producción, o una licencia por VM, o derechos de virtualización (VDA o E3/E5 por usuario, que permiten hasta 4 VMs en algunos escenarios hospedados).
- App Sandbox no resuelve esto: el usuario aporta su ISO.

### Anti-cheat

- Vanguard, Easy Anti-Cheat y BattlEye detectan VMs y suelen negarse a arrancar dentro (foros de Unraid y Proxmox, soporte de Shadow). No hay datos específicos de GPU-PV.
- **Conclusión:** los juegos con anti-cheat de kernel quedan fuera del backend de VM. El hook de input del shim también los deja fuera (pregunta 4). Para esos juegos solo vale la Child Session con SendInput.

### Cómo correría vink dentro

1. **Agente en el invitado**, en la sesión de consola con autologon de una cuenta local. No hace falta Child Session dentro: el invitado *es* el escritorio aislado. `vink agent --port 47291` ya funciona sin `--only-child-session`.
2. **Transporte:** el pipe con nombre no cruza la VM, y el nombre incluye el SID del usuario (`src/transport.rs:122`). Hay dos opciones:
   - **hvsocket (`AF_HYPERV`)**: va por VMBus, sin red ni cortafuegos, y vale igual para Hyper-V y para HCS. Es la recomendada.
   - **TCP** sobre el *Default Switch*: más simple de depurar, pero expone un puerto.
   En los dos casos hace falta autenticación propia, porque desaparece la comprobación de identidad del pipe. Un token que el host escribe en el invitado al aprovisionarlo basta.
   El protocolo 3 ya va en *frames* sobre un flujo, así que el cambio es de transporte, no de protocolo.
3. **Artefactos:** el protocolo 3 ya lleva binarios en banda (`attachments`), y E2.3 quitó el disco compartido. `deploy` puede copiar por el propio protocolo. Para preparar la imagen sirve PowerShell Direct (`Copy-Item -ToSession`), que es lo que usa `measure-gpupv-vm.ps1`.
4. **Ciclo de vida:** con Hyper-V, el módulo de PowerShell (pide admin o pertenecer a "Hyper-V Administrators"). Con HCS directo, como App Sandbox, no hace falta el rol de Hyper-V, solo *Virtual Machine Platform*, y funcionaría en Home.

### Windows Sandbox con vGPU

- **Instancias:** *"Windows Sandbox currently doesn't allow multiple instances to run simultaneously"* (página de resumen, 8-oct-2026). **No sirve para paralelismo.**
- **vGPU:** `<vGPU>Default</vGPU>` = activada (*"Currently, this default value denotes that vGPU is enabled"*); con `Disable` usa render por software. Microsoft avisa de que aumenta la superficie de ataque. No documenta qué APIs gráficas funcionan.
- **`.wsb`:** carpetas mapeadas (las de escritura persisten), `LogonCommand` (se ejecuta como `WDAGUtilityAccount`, administrador), red, memoria (mínimo 2 048 MB).
- **CLI `wsb`:** existe desde Windows 11 24H2: `start [--config]`, `list`, `exec --run-as ExistingLogin|System` (*"there is no support for process I/O"*), `share`, `connect`, `stop`, `ip`. La página del CLI es de enero de 2025.
- **Ediciones:** Pro, Enterprise, Education; no Home. En este equipo está *staged*, sin activar (activarlo pide admin y reinicio).
- **Uso posible para vink:** una sesión desechable con estado limpio para E6. No sirve para el paralelismo.

## 3. Varias Child Sessions o sesiones interactivas en un equipo cliente

| Opción | Respuesta | Por qué |
|---|---|---|
| Child Session de otra cuenta local al mismo tiempo | ❌ | *"A system can only have one active and connected child session at any given time"* ([Child Sessions](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions), 13-mar-2025). El límite es por equipo. Anode llega a lo mismo. Una Child Session desconectada no recibe input ni compone frames útiles, así que no compensa probarla. |
| RDP loopback con otra cuenta (`mstsc` a `127.0.0.2`) | ❌ | Las ediciones cliente admiten una sesión interactiva: entrar con la cuenta B desconecta a la A. Microsoft Q&A lo describe como límite de licencia. |
| Windows Server + RDS | ✅ con condiciones | Licencia de Server más RDS CAL por usuario o dispositivo, y el rol RD Session Host. La GPU en sesiones RDS está documentada para configuraciones soportadas (directiva "Use hardware graphics adapters for all Remote Desktop Services sessions"). Cada worker es una cuenta con su sesión RDP y su agente de vink, sin Child Session. Es la ruta para runners de CI, no para el portátil. |
| Windows 11 Enterprise multi-session | ❌ en local | Microsoft no permite su uso en producción fuera de Azure Virtual Desktop y no activa contra KMS local ([FAQ](https://learn.microsoft.com/azure/virtual-desktop/windows-multisession-faq)). AVD Hybrid (preview) tampoco lo soporta (junio de 2026). |
| RDPWrap o parchear `termsrv.dll` | **Excluido** | Rompe los términos de licencia de Windows cliente. vink no lo documentará ni lo usará. |

## 4. Varias apps en UNA sesión, cada una con su input

**Respuesta: con condiciones.** Es la vía propia de vink y la más barata. Cubre las apps y motores que leen input con APIs de user32, raw input, XInput o DirectInput, siempre que el shim pueda inyectarse. No cubre anti-cheat, procesos protegidos ni, al principio, GameInput y Windows.Gaming.Input.

### 4.1 Lo que ya funciona

- **Captura por ventana:** `src/wgc.rs` usa Windows.Graphics.Capture, que compone vía DWM y ve ventanas tapadas. Con `PrintWindow(PW_RENDERFULLCONTENT)` de respaldo (`src/capture.rs`). Varias apps visibles a la vez se capturan por separado.
- **Carriles:** el agente ya serializa el input en el carril `input` (`src/dispatch.rs`) y deja las capturas en `free`. Hoy dos agentes con dos apps se turnan para el input, pero capturan, esperan y leen UIA en paralelo.
- **El problema:** `SendInput` va a la cola de input de la sesión y llega a la ventana en primer plano. Dos apps no pueden recibir input distinto a la vez, y cada `focus` le quita el primer plano a la otra.

### 4.2 Input por proceso en el shim

La idea: el agente no llama a `SendInput` para esas apps. Escribe el estado de input en memoria compartida por PID (`Local\vink-input-<pid>`, la misma idea que `Local\vink-xinput-<pid>` de E4.2) o envía mensajes a la ventana. El shim, inyectado al lanzar, responde a las APIs de lectura con ese estado.

| Cómo lee la app | Hook o técnica | Dificultad | Notas |
|---|---|---|---|
| Mensajes `WM_KEYDOWN/UP`, `WM_CHAR`, `WM_MOUSEMOVE`, `WM_*BUTTON*`, `WM_MOUSEWHEEL` | `PostMessage` a la ventana desde el agente. No necesita hook. | S | Funciona sin ser la ventana activa. Hay que acompañarlo de `GetKeyState`/`GetKeyboardState` enganchados, porque muchos manejadores consultan modificadores. `WM_CHAR` hay que enviarlo aparte (no hay `TranslateMessage` sobre mensajes enviados con `PostMessage`). |
| `GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState` | Hook en user32 | S | Devolver el estado virtual del PID, no el real. En un escritorio que no es el de entrada, el original devuelve 0, lo que además aísla del teclado del usuario. |
| Posición del cursor: `GetCursorPos`, `GetPhysicalCursorPos`, `GetCursorInfo` | Hook en user32 | S | El cursor del sistema es uno por sesión. Cada app tiene que ver "su" cursor. |
| `ClipCursor`, `SetCursorPos` (cámaras FPS que recentran) | Hook que virtualiza | S | Sin hook, una app que confina el cursor afecta a todas las demás de la sesión. |
| Raw input: `WM_INPUT` + `GetRawInputData`, `GetRawInputBuffer` | Hook: el agente envía `WM_INPUT` con un `HRAWINPUT` marcado y el hook rellena `RAWINPUT`. `GetRawInputBuffer` añade registros sintéticos. Enganchar también `GetRawInputDeviceList/Info` y `RegisterRawInputDevices` (para saber si pidió `RIDEV_INPUTSINK`). | M | Un `WM_INPUT` falso no basta: `lParam` es un handle que solo entiende `GetRawInputData` ([WM_INPUT](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-input)). SDL3 lee el ratón relativo con `GetRawInputBuffer` (`WIN_PollRawInput`), así que hay que cubrir los dos. |
| XInput (`XInputGetState/Ex`, `XInputGetCapabilities`) | Hook en `xinput1_4`, `xinput1_3`, `xinput9_1_0` | S–M | Ya planificado en E4.2. Es la pieza común. |
| DirectInput 8 | Hook de `DirectInput8Create` y de la vtable de `IDirectInputDevice8::GetDeviceState/GetDeviceData` | M | Juegos antiguos y algunos mandos. SDL3 puede usarlo (`SDL_HINT_JOYSTICK_DIRECTINPUT`). |
| Windows.Gaming.Input, GameInput | Hooks COM/WinRT | L | Posponer. SDL3 tiene `SDL_HINT_JOYSTICK_GAMEINPUT`; con hints o con la configuración del juego se puede forzar XInput en muchos casos. |
| Hooks globales `WH_KEYBOARD_LL`/`WH_MOUSE_LL` de la app | No reciben mensajes enviados con `PostMessage` | — | SDL3 usa `WH_KEYBOARD_LL` cuando no usa raw keyboard. Hay que verificar que el teclado de SDL sigue llegando por `WM_KEYDOWN`. |

### 4.3 Foco falso

Muchos motores dejan de leer input, o se pausan, si la ventana no es la activa:

- **Unity Input System:** *"Devices do not receive input while the application is not in the foreground"*, salvo con `backgroundBehavior = IgnoreFocus` y `Run In Background` en el Player.
- **SDL3:** `WIN_UpdateFocus` quita el foco de teclado (`SDL_SetKeyboardFocus(NULL)`) y resincroniza los botones con `GetAsyncKeyState`.

Hace falta, por PID:

- hooks de `GetForegroundWindow`, `GetActiveWindow` y `GetFocus` que devuelvan la ventana principal de la app;
- al lanzar, enviar `WM_ACTIVATEAPP(TRUE)`, `WM_ACTIVATE(WA_ACTIVE)` y `WM_SETFOCUS`;
- filtrar `WM_ACTIVATEAPP(FALSE)` y `WM_KILLFOCUS` reales. Para eso hay que subclasificar la `WNDPROC` desde el shim, que es lo más delicado.

En builds propios de Unity basta con configurar `Run In Background` e `IgnoreFocus`. En juegos ajenos, el foco falso es imprescindible.

### 4.4 Cobertura por motor

| Motor / tipo | Teclado | Ratón | Mando | Foco | Cobertura esperada |
|---|---|---|---|---|---|
| D3D/Win32 a mano (dx11-spin, herramientas) | Mensajes + `GetAsyncKeyState` | Mensajes | XInput | Suele ignorarlo | Alta |
| SDL2/SDL3 | Mensajes; raw opcional | Raw input (`GetRawInputBuffer`) en modo relativo | XInput, DirectInput, RawInput HID, WGI, GameInput (según hints) | Pierde foco de teclado | Alta si se fuerzan XInput/DirectInput con hints |
| Unity (Input Manager clásico / Input System) | ❓ mensajes o raw input: no documentado | ❓ | ❓ XInput/HID | Ignora input sin foco por defecto | Media; **medir** con un build de prueba |
| Unreal | Mensajes `WM_KEYDOWN`/`WM_CHAR` (según su código fuente; no hay fuente pública citable) | Raw input con ratón de alta precisión | XInput; GameInput en versiones recientes | Reduce CPU sin foco | Media–alta; **medir** |
| Anti-cheat de kernel, procesos protegidos | — | — | — | — | Nula: el shim no se inyecta o el juego lo detecta |

### 4.5 Qué se rompe

- **Anti-cheat:** inyectar y enganchar es lo que detectan.
- **Texto e IME:** TSF y los IME leen del sistema. Para texto, mejor `WM_CHAR` o UIA `SetValue`.
- **El cursor dibujado por el sistema:** aparece donde está el cursor real. Es solo estético en capturas, pero conviene ocultarlo o dibujar el virtual.
- **Launchers multiproceso:** el shim ya sigue `CreateProcessInternalW`. Los procesos de 32 bits dependen de la decisión de WoW64 en E4.0.
- **Lo compartido:** VRAM, CPU, portapapeles, archivos y registro. Esto da *input aislado*, no aislamiento de datos (para eso, la VM).
- **Las ventanas se solapan en la pantalla de la sesión.** WGC las captura igual, pero el agente debe usar coordenadas de cliente, nunca de pantalla.

### 4.6 `CreateDesktop` + pantalla virtual (Windows Home)

- **SendInput solo llega al escritorio de entrada:** cambiarlo con `SwitchDesktop` le quitaría la pantalla al usuario. Con input por shim, ese problema desaparece: no se usa `SendInput`.
- **Prueba de concepto sin admin** ([scripts/hidden-desktop-probe.ps1](scripts/hidden-desktop-probe.ps1)), 10-dic-2026, en la sesión de consola de este equipo:
  - Se creó el escritorio `WinSta0\vink-probe-…`, se lanzó `dx11-spin.exe` en él (`STARTUPINFO.lpDesktop`) y no se llamó a `SwitchDesktop`.
  - **Sigue renderizando:** el título pasó de `frame 210 | 60 fps` a `frame 390 | 60 fps` en 3 s. Swap chain `FLIP_DISCARD`, `Present(1)`.
  - **Se captura:** `PrintWindow(PW_RENDERFULLCONTENT)` devolvió un frame vivo de 1296×759 (el contador binario marcaba ~412), tanto desde un hilo asignado a ese escritorio como desde uno que no lo estaba.
  - No hizo falta pantalla virtual: la ventana usa la GPU física y la resolución del monitor real.
  - No probado: WGC sobre esa ventana, UIA entre escritorios, juegos en pantalla completa exclusiva, y lo mismo dentro de la Child Session.
- **Pantalla virtual IddCx** (Parsec VDD, SudoVDA): solo haría falta para resoluciones o monitores distintos de los reales, o para juegos que exigen pantalla completa. Instalar un controlador pide admin una vez. No es la primera necesidad.
- **Conclusión:** "un escritorio oculto por agente + input por shim + foco falso" da varias sesiones *visuales* independientes (z-order y primer plano propios) dentro de la misma sesión de Windows. Sirve en la Child Session y también sin ella, lo que **abre Windows Home**.

## 5. Sin contraseña y Windows Home

- **Child Session:** necesita la contraseña de Windows. Con PIN o Hello, Windows la pide en un diálogo que el agente no puede rellenar (Anode documenta lo mismo). CredSSP/SSO y Remote Credential Guard dependen de Kerberos o Entra y no evitan el primer diálogo en cuentas locales. Power Automate PiP documenta límites parecidos; no se ha vuelto a verificar aquí.
- **Los dos backends recomendados esquivan el problema:**
  - el input por shim reutiliza la sesión que ya existe;
  - un escritorio oculto vive dentro de la sesión del usuario, sin iniciar sesión otra vez;
  - la VM usa su propia cuenta local con autologon.
- **Windows Home:** no tiene servidor RDP, así que no hay Child Session ni Windows Sandbox. Hay dos rutas:
  - **escritorio oculto + shim** en la sesión del usuario (sección 4.6);
  - **VM por HCS** como App Sandbox (*"Runs on Windows 11 Home, without Hyper-V"*), que solo necesita *Virtual Machine Platform*.

## Recomendación

### Primero: input por proceso y escritorio por agente (fase 2 del plan)

**Por qué:** es lo único que da paralelismo con la GPU real *ahora*, en el equipo del desarrollador, sin admin, sin licencias nuevas y sin depender de Microsoft. Reutiliza el shim y el trabajo de E4.0/E4.2, y es diferencial: ni Anode ni Agent Workspace lo hacen.

**Pasos y esfuerzo aproximado:**

1. **Spike (1 semana, tras E4.0).** Hooks de `GetAsyncKeyState`/`GetKeyState`/`GetKeyboardState`, `GetCursorPos`, `GetForegroundWindow`/`GetActiveWindow`/`GetFocus`, más `PostMessage` de `WM_KEY*`/`WM_MOUSE*`. Dos instancias de dx11-spin en la misma Child Session con input distinto y simultáneo. Después, un juego SDL3, un build de Unity y uno de Unreal.
2. **Implementación (M, 3–4 semanas):**
   - perfil `input = "shim"`;
   - carril de input por PID objetivo, en vez de uno por agente;
   - raw input (`GetRawInputData`/`GetRawInputBuffer`) y XInput (E4.2);
   - foco falso;
   - `vink doctor` comprueba que el shim se inyectó y que la app lee input por una API cubierta.
   - Con SendInput como respaldo para el resto, en el carril compartido.
3. **Escritorio por agente (M, 2–3 semanas):** `CreateDesktop` por run, agente con un hilo por escritorio para UIA y captura, y WGC o `PrintWindow` sobre esas ventanas. Después, el modo sin Child Session para Windows Home.

### Segundo: backend de VM con GPU-PV (fase 3 del plan)

**Por qué:** aísla archivos, credenciales y estado, permite N sesiones completas y sirve para CI. Es la respuesta para apps que el shim no cubre.

**Pasos:**

1. Medir primero en este equipo (admin, ver abajo).
2. Después, elegir entre:
   - **(a) usar App Sandbox** como backend externo, por su API HTTP/MCP;
   - **(b) un backend HCS propio** inspirado en él.
   Recomendación provisional: (b), porque vink necesita su agente dentro (shim, carriles, oráculos), no solo capturas y clics. Aun así, conviene leer el código de App Sandbox antes de escribir nada.
3. **Esfuerzo (L, 4–6 semanas):**
   - transporte hvsocket con token (S–M);
   - imagen base y copia de controladores (M);
   - ciclo de vida y pool caliente (M).

### No ahora

| Backend | Motivo |
|---|---|
| Windows 365 for Agents | Sin GPU, y exige tenant de partner. Volver a mirarlo para CI de apps sin GPU. |
| Agent Workspace / MXC | Sin API de GUI ni GPU. Vigilar, y mantener E8.3 (conector ODR). |
| Windows Sandbox | Una sola instancia a la vez. |
| Cuentas extra y RDP loopback | Una sola Child Session conectada por equipo. |
| Windows Server + RDS | Para runners de CI cuando haya demanda (fase 4). |

### Lo que tiene que hacer el usuario como admin

1. **¿La GPU es particionable?** En PowerShell elevado: `Get-VMHostPartitionableGpu | fl Name, ValidPartitionCounts, PartitionCount`. Si no devuelve nada, GPU-PV no está disponible con este controlador y el backend de VM se queda en App Sandbox o se descarta.
2. **Preparar el disco base** (una vez, unos 30 min):
   1. Crear una VM de generación 2 con la ISO de Windows 11 Pro, de la misma build que el host (26300).
   2. Crear una cuenta local `vink` con contraseña y autologon (Sysinternals Autologon o `netplwiz`).
   3. Instalar vink en `C:\Program Files\vink` y registrar el agente al iniciar sesión **sin** `--only-child-session`.
   4. Copiar `dx11-spin.exe` a `C:\vink\`.
   5. Apagar la VM y usar su VHDX como base de solo lectura.
3. **Crear y medir una VM:**
   ```powershell
   .\docs\research\scripts\new-gpupv-vm.ps1 -Name vink-gpupv-1 -BaseVhd D:\vms\win11-vink-base.vhdx -VmDir D:\vms -GpuPercent 40
   .\docs\research\scripts\measure-gpupv-vm.ps1 -Name vink-gpupv-1 -Credential (Get-Credential vink)
   ```
   Apuntar del JSON resultante:
   - `heartbeat_ms`, `powershell_direct_ms` y `vink_agent_ms` (arranque);
   - `dx11_spin_fps` (¿60, o 30 por el adaptador de Hyper-V?);
   - controlador y nivel de DirectX en el invitado.
4. **Paralelismo:** crear `vink-gpupv-2` con `-GpuPercent 40`, arrancar las dos a la vez, medir otra vez y anotar la VRAM de cada una (`nvidia-smi` en el host).
5. **App Sandbox** (opcional, mismo día): instalar la release v0.1.15, crear una VM Windows 11, correr dx11-spin y un juego Vulkan, y comparar arranque y FPS. El modo *headless* pide admin.
6. **Sin admin, cuando la sesión de vink esté libre:** repetir `hidden-desktop-probe.ps1` dentro de la Child Session, con `vink exec` o desde la propia sesión, para confirmar que el escritorio oculto también renderiza ahí.

## Fuentes

Microsoft:

- [Child Sessions](https://learn.microsoft.com/en-us/windows/win32/termserv/child-sessions) (13-mar-2025)
- [Experimental agentic features / Agent Workspace](https://support.microsoft.com/en-us/windows/ai/ai-features/experimental-agentic-features) (oct–dic 2025)
- [MCP containment](https://learn.microsoft.com/en-us/windows/ai/mcp/servers/mcp-containment) (4-dic-2025)
- [Agent identity](https://learn.microsoft.com/en-us/windows/security/application-security/agent-identity) (17-nov-2026)
- [MXC overview](https://learn.microsoft.com/en-us/windows/apps/develop/mxc/) (3-dic-2026)
- [MXC platform support](https://learn.microsoft.com/en-us/windows/apps/develop/mxc/platform-support) (27-oct-2026)
- [MXC releases](https://learn.microsoft.com/en-us/windows/apps/develop/mxc/releases) (v1.0.0, 7-oct-2026)
- [microsoft/mxc](https://github.com/microsoft/mxc):
  - [`isolation-session/availability.md`](https://github.com/microsoft/mxc/blob/main/docs/backends/isolation-session/availability.md)
  - [`UIPolicy_Schema.md`](https://github.com/microsoft/mxc/blob/main/docs/backends/process-container/UIPolicy_Schema.md)
  - [`w365agents-backend.md`](https://github.com/microsoft/mxc/blob/main/docs/backends/w365agents/w365agents-backend.md)
  - [`windows-sandbox-reference.md`](https://github.com/microsoft/mxc/blob/main/docs/backends/windows-sandbox/windows-sandbox-reference.md)
  - [`nvx.md`](https://github.com/microsoft/mxc/blob/main/docs/backends/nvx/nvx.md)
- Windows 365 for Agents:
  - [introducción](https://learn.microsoft.com/en-us/windows-365/agents/introduction-windows-365-for-agents) (18-ago-2026)
  - [pools](https://learn.microsoft.com/en-us/windows-365/agents/cloud-pc-agent-pools) (3-jun-2026)
  - [ciclo de sesión](https://learn.microsoft.com/en-us/windows-365/agents/agent-session-lifecycle) (17-jun-2026)
  - [APIs y MCP](https://learn.microsoft.com/en-us/windows-365/agents/mcp-tool-overview) (8-jul-2026)
  - [precios](https://learn.microsoft.com/en-us/windows-365/agents/pricing-paygo-always-available) (3-jun-2026)
  - [MXC en Cloud PCs](https://learn.microsoft.com/en-us/windows-365/process-isolation-on-cloud-pcs) (28-oct-2026)
- [Copilot Studio: dónde corre computer use](https://learn.microsoft.com/en-us/microsoft-copilot-studio/configure-where-computer-use-runs)
- [GPU partitioning](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/gpu-partitioning) (5-may-2026)
- [Partition and assign GPUs](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/partition-assign-vm-gpu) (15-sep-2025)
- [Add-VMGpuPartitionAdapter](https://learn.microsoft.com/en-us/powershell/module/hyper-v/add-vmgpupartitionadapter) (14-may-2025)
- Windows Sandbox:
  - [resumen](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/) (8-oct-2026)
  - [`.wsb`](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/windows-sandbox-configure-using-wsb-file) (31-mar-2026)
  - [CLI `wsb`](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/windows-sandbox-cli) (24-ene-2025)
- [Windows multi-session FAQ](https://learn.microsoft.com/azure/virtual-desktop/windows-multisession-faq)
- [Windows 11 Licensing for Virtual Desktops](https://www.microsoft.com/licensing/guidance/Windows-11-Licensing-for-Virtual-Desktops)
- [RDS supported configurations (GPU)](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-supported-config)
- [RDS CAL](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-client-access-license)
- [Q&A: varias sesiones RDP en Windows 11](https://learn.microsoft.com/en-us/answers/questions/1318910/which-windows-11-version-allows-multiple-remote-de)
- [WM_INPUT](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-input), [GetRawInputData](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getrawinputdata)
- [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)

Terceros:

- [Anode](https://github.com/skulitom/Anode), [MULTI-AGENT.md](https://github.com/skulitom/Anode/blob/main/docs/MULTI-AGENT.md), [v0.10.0](https://github.com/skulitom/Anode/releases/tag/v0.10.0) (25-sep-2026)
- [App Sandbox](https://github.com/jamesstringer90/appsandbox), [API headless/MCP](https://github.com/jamesstringer90/appsandbox/blob/main/tools/headless-api/README.md), [releases](https://github.com/jamesstringer90/appsandbox/releases) (v0.1.15, 5-dic)
- [Easy-GPU-PV](https://github.com/jamesstringer90/Easy-GPU-PV) (archivado el 17-nov-2026)
- [OpenAI computer use](https://developers.openai.com/api/docs/guides/tools-computer-use)
- [Anthropic computer use](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool)
- [E2B](https://docs.e2b.dev/), [e2b-dev/desktop](https://github.com/e2b-dev/desktop)
- [Scrapybara](https://scrapybara.com)
- [Cua](https://github.com/trycua/cua), [cua.ai](https://cua.ai)
- [Browserbase](https://docs.browserbase.com/), [precios](https://www.browserbase.com/pricing)
- [Unity Input System: Devices](https://docs.unity3d.com/Packages/com.unity.inputsystem@1.11/manual/Devices.html), [Settings](https://docs.unity3d.com/Packages/com.unity.inputsystem@1.11/manual/Settings.html)
- [SDL3 `SDL_windowsevents.c`](https://github.com/libsdl-org/SDL/blob/main/src/video/windows/SDL_windowsevents.c), [`SDL_hints.h`](https://github.com/libsdl-org/SDL/blob/main/include/SDL3/SDL_hints.h)
- Licencias de VM: [Computle (términos OEM de Windows 11 §2(d)(iv), interpretación)](https://docs.computle.com/onboarding/administrator-guide/virtual-machine-licensing-and-user-identification-requirements-windows-11-professional), [Microsoft Q&A](https://learn.microsoft.com/en-us/answers/questions/1346084/licencing-windows-11-vms-correctly-running-on-hype)
- Anti-cheat en VMs: [Unraid](https://forums.unraid.net/topic/133384-blocked-by-battleye-for-virtual-machine), [Shadow](https://support.shadow.tech/hc/en-us/articles/32731823908625), [Proxmox](https://forum.proxmox.com/threads/anti-cheat-kvm-settings.121249/latest)
