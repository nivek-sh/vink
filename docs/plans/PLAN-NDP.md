# Plan aparte — "Native DevTools Protocol" (NDP)

> **Propuesto por:** Gemini 4 Neon, como apuesta para crear categoría propia.
> **Idea:** un protocolo abierto, equivalente al Chrome DevTools Protocol (CDP), para apps nativas y DirectX de Windows: sesión aislada con GPU + accesibilidad + input + captura + telemetría (frames, VRAM, crashes) + control del tiempo.
> **Regla:** **no inventar lo que ya existe.** Si un estándar cubre la mayor parte, vink lo implementa o lo extiende. Solo si no existe nada, se diseña uno propio, y entonces mejor aún.
> **Cuándo.** [Bloque E del roadmap](ROADMAP-V2.md#e-investigación-y-demanda), tras la estable y con un consumidor externo identificado. Primero reproducir su caso con las interfaces actuales y documentar lo que falta. El contrato de protocolo 3 y MCP se cierra en E8.8 sin depender de NDP.

## Hallazgos preliminares (búsqueda rápida, dic-2026)

- **No se encontró un estándar tipo CDP/BiDi para apps nativas de Windows.** El ecosistema se apoya en UI Automation (UIA) y capas encima.
- **WinAppDriver** usa el antiguo Mobile JSON Wire Protocol, no WebDriver BiDi. Comprobar su estado de mantenimiento.
- **Microsoft `winapp` CLI** ofrece inspección e interacción vía UIA para WPF, WinForms, Win32, Electron y WinUI 3; el input sintetizado requiere escritorio interactivo desbloqueado.
- **Microsoft Hybrid Computer Use (HCU)**: servidor MCP abierto con dos herramientas (AX y GUI) junto a las herramientas de código del agente; comprueba el estado vivo antes de cada input. Lidera OSWorld 2.0 frente a CUA Driver. Es lo más parecido a un "protocolo unificado", pero sin GPU, tiempo ni oráculos.
- **Servidores MCP sobre UIA**: FlaUI-MCP, Drive.NET.
- **Squish** (comercial): MSAA y UIA.

Conclusión provisional: el hueco existe en **telemetría, tiempo y GPU**, no en accesibilidad. Probablemente lo correcto es **reutilizar UIA/HCU para la parte semántica** e innovar en el resto.

## Fase 0 — Investigación (1–2 semanas)

Evaluar cada candidato con la misma plantilla: dominios que cubre, eventos bidireccionales, cargas binarias, extensibilidad, adopción, licencia, ¿vink puede implementarlo o extenderlo?

| Candidato | Qué mirar |
|---|---|
| **W3C WebDriver BiDi** | Admite módulos de extensión con prefijo de proveedor. ¿Un módulo `vink:` para input de juego, frames, perf y tiempo? ¿Hay drivers BiDi para escritorio? |
| **Appium Windows driver / WinAppDriver** | Estado actual, comunidad, si BiDi está en su hoja de ruta. |
| **Chrome DevTools Protocol** | Referencia de diseño: dominios (`Page`, `Input`, `Runtime`, `Tracing`, `Emulation`), eventos, versionado. |
| **MCP** (spec 2026-07-28) | Resources, suscripciones, tareas largas. ¿NDP puede ser un *perfil* de MCP en vez de un protocolo nuevo? |
| **Microsoft HCU** | ¿Integrarlo (AX) en vez de duplicar UIA? ¿Interoperar con su canal GUI? |
| **Microsoft `winapp` CLI / MXC SDK** | ¿Qué operaciones exponen? ¿Hacia dónde va Microsoft? |
| **Debug Adapter Protocol (DAP)** | Para crash, excepciones y depuración: reutilizar en vez de inventar. |
| **OpenTelemetry** | Exportar métricas y trazas de runs (FPS, VRAM, acciones) en un formato estándar. |
| **AltTester / GameDriver** | Protocolos de objetos del motor; ¿puente para builds instrumentados? |
| **RenderDoc / PIX / PresentMon** | APIs de captura de frame y telemetría: integrar, no reimplementar. |
| **Anode** | API `seat_*` (incluye `seat_observe`, `seat_element`): competidor directo; aprender de su modelo. |

**Entregable:** `docs/research/ndp-landscape.md` con la matriz completa.

## Fase 1 — Mapa de dominios (3–5 días)

- [ ] Listar dominios de vink: `Session`, `Run`, `Input` (teclado/ratón/gamepad), `Capture`, `Accessibility`, `Text` (OCR), `Perf`, `Crash`, `Time`, `State`, `Artifacts`, `Logs`, `Events`.
- [ ] Para cada dominio: qué candidato lo cubre, con qué calidad, y qué falta.

## Fase 2 — Decisión (go/no-go)

| Opción | Cuándo elegirla |
|---|---|
| **A. Perfil/extensión de MCP** con vink como implementación de referencia | MCP cubre transporte, eventos y binarios con suficiente calidad. La más barata y alineada con los agentes. |
| **B. Módulo de extensión WebDriver BiDi** (`vink:*`) + UIA/HCU para lo semántico | Queremos encajar con el ecosistema de testing (Appium, Selenium Grid). |
| **C. Protocolo nuevo (JSON-RPC + esquema)** | Ningún candidato cubre los dominios de GPU, tiempo y oráculos sin forzarlo. |

**Regla de decisión:** si un candidato cubre ≥ 80 % de los dominios con extensiones razonables, se elige A o B. C solo si nada encaja.

## Fase 3 — Especificación (2–4 semanas)

- [ ] Esquema formal (JSON Schema o CDDL) de los dominios nuevos.
- [ ] Versionado y negociación de capacidades (reutilizar lo de ROADMAP-V2 E2.3).
- [ ] El protocolo v3 de vink pasa a ser la implementación de referencia.

## Fase 4 — Demostrar que es un protocolo, no una API

- [ ] SDKs Python y TypeScript **generados desde el esquema**.
- [ ] Suite de conformidad.
- [ ] **Segunda implementación** independiente: un adaptador sobre otro backend (MXC/Agent Workspace o HCU). Sin segunda implementación no es un estándar.

## Fase 5 — Publicación

- [ ] Sitio de la especificación, proceso de RFC, licencia abierta.
- [ ] Invitar a proyectos afines (HCU, AltTester, GameDriver, Anode) a revisar.

## Fuentes

- WinAppDriver: https://microsoft.github.io/WinAppDriver
- Microsoft `winapp` CLI, UI Automation: https://learn.microsoft.com/en-us/WINDOWS/APPS/dev-tools/winapp-cli/ui-automation
- Microsoft Hybrid Computer Use: https://microsoft.github.io/Hybrid-Computer-Use/
- FlaUI-MCP: https://lobehub.com/ja/mcp/shanselman-flaui-mcp
- Squish para Windows: https://www.qt.io/quality-assurance/squish/platform-automated-windows-gui-testing
- Anode (listado de la skill): https://www.skillsdirectory.com/skills/skulitom-anode-desktop
