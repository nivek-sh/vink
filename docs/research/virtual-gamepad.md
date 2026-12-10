# Spike E4.2 — Gamepad virtual en Windows Child Session

> **Fecha:** 2026-12-10  
> **Entorno probado:** Windows 11 Pro x64, proceso Win32 no empaquetado sin privilegios de administrador.  
> **Restricción:** sin instalación de drivers kernel ni UAC, y sin fugar entrada al escritorio principal del usuario.

## Alternativas evaluadas

| Enfoque | Requiere admin / driver | Empaquetado MSIX | Aislamiento por sesión / proceso | Compatibilidad con juegos XInput | Resultado |
|---|---|---|---|---|---|
| **Hook XInput en `vink_shim.dll` + memoria compartida `Local\vink-xinput-<pid>`** | No | No | **Por PID** (máximo aislamiento; el escritorio principal nunca ve el mando) | Alta (`xinput1_4`, `xinput1_3`, `xinput9_1_0`, incluido `XInputGetStateEx` ordinal 100 y carga dinámica vía `LoadLibraryExW`) | **Ganador** |
| **`Windows.UI.Input.Preview.Injection.InputInjector.InjectGamepadInput`** | No, pero requiere capacidad restringida `inputInjectionBrokered` | Sí (MSIX/UWP) | Global del sistema (no aislado por PID) | Limitado a clientes `Windows.Gaming.Input` / broker | **Descartado** |
| **VIIPER (`usbip-win2`)** | Sí (driver USB/IP kernel) | No | Global del host (dispositivo USB visible en todas las sesiones) | Total (HID/XInput) | **Descartado** |
| **ViGEmBus** | Sí (driver kernel; proyecto archivado desde nov-2023) | No | Global del host | Total | **Descartado** |

## Prueba empírica de `InputInjector.InjectGamepadInput`

En esta máquina (Windows 11 Pro x64), al invocar la API WinRT desde un proceso Win32 estándar sin paquete MSIX:

```powershell
$t = [Windows.UI.Input.Preview.Injection.InputInjector, Windows.UI.Input.Preview.Injection, ContentType=WindowsRuntime]
$inj = $t::TryCreate()
$inj.InitializeGamepadInjection()
```

Resultado observado:
- `TryCreate()` devolvió un objeto válido (`True`).
- `InitializeGamepadInjection()` se bloqueó durante **121 s** (timeout de activación COM) y falló con `HRESULT 0x80080005` (`CO_E_SERVER_EXEC_FAILURE` / `"Server execution failed"`).

Esto confirma que `InjectGamepadInput` no es viable para un binario Win32 estándar como `vink.exe` sin empaquetado MSIX ni la capacidad restringida `inputInjectionBrokered`, y además no ofrece aislamiento por PID ni por Child Session.

## Decisión: hook XInput en `vink_shim.dll` + `Local\vink-xinput-<pid>`

Se implementa el mando virtual mediante:

1. **Memoria compartida por proceso:** `Local\vink-xinput-<pid>` (región de 4 ranuras `0..=3`, cabecera con `magic`/`version` y *seqlock* atómico por ranura para lecturas sin bloqueos desde el hilo de render/input del juego).
2. **Hooks en `vink_shim.dll` (activados con `SHIM_FLAG_XINPUT` en `VinkShimInit`):**
   - Engancha `XInputGetState`, `XInputGetStateEx` (ordinal 100, usado por motores y juegos como PES/FL27), `XInputGetCapabilities`, `XInputSetState`, `XInputGetBatteryInformation` y `XInputGetKeystroke` en `xinput1_4.dll`, `xinput1_3.dll` y `xinput9_1_0.dll`.
   - Engancha `kernelbase!LoadLibraryExW` para interceptar DLLs XInput cargadas dinámicamente después del arranque del proceso.
   - Propaga `SHIM_FLAG_XINPUT` a procesos hijos vía el hook existente de `CreateProcessInternalW` (esencial para launchers que lanzan el ejecutable del juego).
   - Si la ranura no está marcada como conectada en la memoria compartida, delega en el trampolín original sin interferir con mandos reales.
3. **Control desde el agente (`src/gamepad.rs`):**
   - Crea y actualiza `Local\vink-xinput-<pid>`, inyecta el shim con `FLAG_XINPUT` al vuelo si el proceso objetivo aún no lo tiene (y siempre dentro de la misma Child Session), y mantiene un *watchdog* de *lease* para soltar el estado mantenido si el cliente no envía `reset`.

## Limitaciones conocidas

- Cubre juegos que leen **XInput** (`xinput1_4`, `xinput1_3`, `xinput9_1_0`), que representan la gran mayoría de juegos de PC en Windows (incluido FL 2027, Unity, Unreal y SDL2/3).
- No cubre juegos que lean exclusivamente **DirectInput** o **Raw HID** sin capa XInput, ni juegos con anti-cheat que bloqueen la inyección de DLLs.
- Al igual que el resto del shim (E4.0), es solo x64 (sin WoW64).
