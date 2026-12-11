# Plan aparte — Control del tiempo ("bullet time")

> **Prioridad.** [Bloque E del roadmap](ROADMAP-V2.md#e-investigación-y-demanda), tras la estable. Empezar por un caso que las esperas por condiciones de E6.3a no resuelvan. La reproducción básica y la comparación de builds deben funcionar sin controlar el reloj.
> **Depende de:** ROADMAP-V2 E2 (run_id + Job Object, captura persistente) y E4.0 (shim endurecido).
> **Propuesto por:** Gemini 4 Neon, DeepSeek V4 Pro y Claude Fable 5.2, de forma independiente.
> **Alcance:** builds propios, mods y software offline/single-player. Opt-in por perfil. No para juegos online ni con anti-cheat.

## Problema

Un modelo tarda 2–40 s en mirar un frame y decidir. La app sigue a 60 fps: el tooltip desaparece, la animación termina, el diálogo expira, el rival marca. Los agentes fallan en software en tiempo real por este desfase, no por falta de inteligencia.

## Idea

Mientras el agente piensa, en la app pasan **0 ms**. El agente avanza el tiempo de forma explícita: `vink_step { ms: 500, inputs: [...] }` o `vink_step { frames: 30 }`, recibe el frame final y la app vuelve a quedar congelada. En CI, `time_scale = 5.0` acelera pantallas de carga y cuentas atrás.

vink puede hacerlo porque ya lanza el proceso suspendido e inyecta el shim antes de la primera instrucción.

---

## Fase 0 — Investigación de lo existente (1 semana)

Objetivo: no reinventar. Preguntas y fuentes:

- [ ] **Hourglass / Hourglass-Resurrection** (herramienta TAS para Windows): engancha funciones de sleep, tiempo, input y display de Windows/DirectX para "fingir determinismo". Leer qué funciones cubre, cómo trata hilos y qué falló en Windows 7+ (los save-states funcionaban mal). ¿Licencia reutilizable?
- [ ] **libTAS**: solo Linux (WSL2 como vía en Windows). Estudiar su diseño a nivel de llamadas de librería como referencia, no como dependencia.
- [ ] **Mecanismos de motor cooperativos**: `Time.timeScale` de Unity, *fixed timestep* de Unreal, modos de benchmark/replay de motores. Si el build es propio, ¿basta con un plugin del motor?
- [ ] **Inventario de fuentes de tiempo en Windows** que una app puede usar:
  - `QueryPerformanceCounter`, `GetTickCount(64)`, `timeGetTime`, `GetSystemTimeAsFileTime`/`Precise`;
  - lectura directa de `KUSER_SHARED_DATA` (esquiva los hooks);
  - instrucción `RDTSC`/`RDTSCP` (no se puede enganchar);
  - timeouts de `Sleep`, `WaitForSingleObject`, timers esperables y multimedia;
  - reloj de audio (posición WASAPI) y estadísticas de frame DXGI/vsync;
  - red y sockets (timeouts del servidor).
- [ ] **Decisión**: qué fuentes cubre cada nivel y qué apps quedan fuera.

**Entregable:** `docs/research/time-control.md` con tabla fuente → técnica → riesgo, y go/no-go por nivel.

## Fase 1 — Nivel 1: congelar el árbol de procesos (M, 1–2 semanas)

Sin hooks: suspender y reanudar el Job del run.

- [ ] `vink_pause` / `vink_resume` sobre el `run_id` (`NtSuspendProcess` o `SuspendThread` por hilo del Job).
- [ ] `vink_step { ms }`: reanudar N ms de reloj real y volver a suspender; capturar el frame al final.
- [ ] Pausa automática opcional tras cada captura (`time_mode = "pause_on_observe"`).
- [ ] Validar con los escenarios de referencia (app DX11 animada, FL27).

**Limitaciones conocidas:** el reloj del sistema sigue corriendo, así que tras reanudar la app ve un salto de tiempo (algunas apps lo compensan, otras se "aceleran"). El audio y la red pueden desincronizarse.

**Hecho cuando:** un agente lento completa una tarea con tiempo límite en FL27 que sin pausa falla.

## Fase 2 — Nivel 2: reloj virtual (L, 3–5 semanas)

El shim sustituye las fuentes de tiempo enganchables por un reloj virtual por proceso.

- [ ] Hooks en `QueryPerformanceCounter`, `GetTickCount64`, `timeGetTime`, `GetSystemTimeAsFileTime`; escalado de `Sleep` y timeouts de espera.
- [ ] Avance por frames: congelar en el borde de `IDXGISwapChain::Present`; `vink_step { frames: N }`.
- [ ] `time_scale` para CI.
- [ ] Inyección de inputs en ticks exactos del reloj virtual.
- [ ] Detección y aviso de fuentes no cubiertas (`RDTSC`, `KUSER_SHARED_DATA`) en el informe del run.

**Hecho cuando:** la app DX11 de referencia avanza exactamente N frames por `vink_step` y el mismo guion produce el mismo frame final en 10 de 10 ejecuciones.

## Fase 3 — Nivel 3: determinismo y fuzzing (L, investigación + 4+ semanas)

Solo si la Fase 2 alcanza el criterio.

- [ ] Grabar la línea de tiempo exacta input → frame y reproducirla sobre el reloj virtual (replay determinista, no por tiempos reales).
- [ ] Control de semillas cuando el build lo permita (variable de entorno o hook de la fuente de aleatoriedad del motor).
- [ ] **Fuzzer de mods** (DeepSeek): mutar el input o el mod y acotar el crash por bisección (se combina con ROADMAP-V2 E7.2).
- [ ] Base para el harness de evaluación de agentes que juegan (E7.6).

## Riesgos

| Riesgo | Mitigación |
|---|---|
| Apps multihilo con timers de kernel, audio o red se quejan | Opt-in por perfil; matriz de compatibilidad por nivel |
| Parece manipulación de tiempo para anti-cheat | Solo builds propios, mods y offline; documentarlo en SECURITY.md; desactivado por defecto |
| Fuentes de tiempo no enganchables | Aviso explícito en el informe; Nivel 1 como respaldo |
| Prólogos de funciones del sistema cambian | Depende de E4.0 (librería de hooks probada) |
