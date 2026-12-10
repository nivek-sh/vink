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
- GPU-PV en cliente no es una configuración documentada por Microsoft y puede romperse con una actualización del controlador.
