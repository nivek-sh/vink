# Plan aparte — Backends de sesión

> **Depende de:** ROADMAP-V2 E2.3 (protocolo v3 con artefactos en banda).
> **Propuesto por:** Codex, Gemini y Fable.
> **Por qué:** hoy vink depende de un único mecanismo (Child Session de Windows Pro con contraseña). Esto limita el mercado (Windows Home, cuentas sin contraseña), impide el paralelismo (una Child Session por usuario) y deja a vink expuesto si Microsoft convierte Agent Workspace en el estándar. La defensa es que vink sea la capa de encima: **usar** la sesión de Microsoft como un backend más.

## Fase 0 — Investigación (1–2 semanas)

Cada pregunta termina en "sí / no / con condiciones" y una fuente.

- [ ] **Agent Workspace / MCP containment (ODR)**: ¿hay API pública para crear la sesión, lanzar procesos y capturar? ¿Ofrece GPU real? Los servidores MCP contenidos corren en otra sesión con una cuenta de agente separada.
- [ ] **Microsoft Execution Containers (MXC)**: matriz de soporte por host, backend y operación del SDK v1. ¿Qué operaciones necesita vink (lanzar, input, captura) están cubiertas?
- [ ] **Anode**: también usa Child Session. Revisar su modelo (`seat_*`) para ver qué resolvieron y qué no.
- [ ] **Cuentas dedicadas + RDP loopback**: ¿cuántas sesiones interactivas simultáneas permite Windows 11 Pro? (Las ediciones cliente suelen permitir una; el multi-sesión real puede requerir Windows Server/RDS o SKU multi-sesión.) Implicaciones de licencia.
- [ ] **Windows 11 Home**: ¿sirve un escritorio adicional (`CreateDesktop`) + pantalla virtual IddCx (Parsec VDD, SudoVDA)? Problema conocido: `SendInput` solo llega al escritorio de entrada activo. ¿Hay alternativa (mensajes, `InputInjector`, UIA)?
- [ ] **Sin contraseña**: CredSSP/SSO con la sesión actual, Remote Credential Guard, Windows Hello. Power Automate PiP documenta límites con PIN/Entra: partir de ahí.
- [ ] **Hyper-V GPU-PV / VM desechable**: coste de arranque, licencias, proyectos existentes (p. ej. App Sandbox con GPU-PV y MCP).

**Entregable:** `docs/research/session-backends.md` con tabla backend → GPU real / input aislado / paralelismo / edición de Windows / contraseña / estado.

## Fase 1 — Abstracción `SessionBackend` (M, 2–3 semanas)

- [ ] Extraer de `ops.rs` y `host/` un trait con: arrancar, comprobar identidad, importar artefactos, lanzar, controlar, capturar, cerrar.
- [ ] Cada backend **declara capacidades verificadas** (GPU, input aislado, audio, portapapeles, paralelismo). Un perfil puede exigir capacidades (`requires = ["gpu", "isolated_input"]`).
- [ ] Quitar supuestos del backend actual: disco compartido (`out_path`), mismo SID en el nombre del pipe (`src/transport.rs:122`), clase de ventana singleton del host (permitir varios hosts por puerto).
- [ ] `ChildSessionBackend` = comportamiento actual, sin regresiones.

## Fase 2 — Primer backend nuevo (según Fase 0)

Elegir **uno** por impacto/viabilidad. Orden tentativo:

1. **MXC / Agent Workspace**, si exponen API con GPU: convierte la amenaza en integración.
2. **Cuentas dedicadas** (`vink_worker_N`) en Windows Server o multi-sesión: paralelismo real y aislamiento de datos (la sesión deja de compartir tus archivos y credenciales).
3. **Pantalla virtual para Windows Home**, solo si se resuelve el input.

## Fase 3 — Runners de CI

- [ ] Mismo perfil TOML en el portátil, en una workstation de la red local (`--remote`) y en runners Windows con GPU.
- [ ] Conecta con la idea de "nube de runners" del plan v1 (monetización): validar demanda antes de invertir.

## Riesgos

- Microsoft puede cambiar o no publicar las APIs de Agent Workspace/MXC: mantener Child Session como backend de referencia.
- Licencias de Windows para multi-sesión: resolver en Fase 0 antes de escribir código.
