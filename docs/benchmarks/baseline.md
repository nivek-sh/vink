# Línea base (Roadmap v2, E0)

Punto de partida para medir cada etapa del [roadmap v2](../plans/ROADMAP-V2.md). Se repite con `node bench/baseline.ts` (E3: `node bench/e3.ts`) y se compara con los JSON de [`raw/`](raw/).

## Entorno

| | |
|---|---|
| Fecha | 2026-12-09 |
| vink | 0.1.0-alpha.9 (`fd18c1b`), protocolo de agente v2 |
| Windows | 11 Pro 10.0.26300 |
| GPU | NVIDIA GeForce RTX 4060 Ti (8 GB) |
| Sesión | 1280×720 salvo donde se indica 1080p. Agente **elevado** con lanzamiento restringido (`launch_restricted: true`, `exec` desactivado). |
| Camino medido | MCP (`vink mcp` por stdio, SDK de TypeScript), igual que un agente. 30 repeticiones por serie tras una de calentamiento (20 en `notepad`). |

Tokens de imagen estimados como `ancho × alto / 750`.

## E0.2 — Escenarios de referencia

| Escenario | Qué mide | Estado |
|---|---|---|
| `desktop` | Captura del escritorio de la Child Session sin app (control), a 720p y 1080p. | ✅ medido |
| `notepad` | Escribir → primer frame con cambio; `type` con `observe`; tasa de clics fallidos con la captura reducida. | ✅ medido |
| `dx11` | [`examples/dx11-spin`](../../examples/dx11-spin): D3D11 con animación continua; todo lo que pinta depende del número de frame o de la entrada, y el título informa del último clic, las entradas recibidas y los FPS. Mide captura bajo GPU, `diff` con movimiento, tecla → app y precisión de clic. | ✅ medido |
| `fl27` | Juego real con shim: tiempo de lanzamiento, captura del juego, `diff`. Navegar menús e iniciar partido queda para E4 (mando). | ✅ medido hasta la pantalla de carga |

## Resultados

### `desktop`

| Resolución | Serie | p50 ms | p95 ms | Imagen | Tokens | PNG | Método real | No negro |
|---|---|---:|---:|---|---:|---:|---|---:|
| 720p | `auto`, `max_width` por defecto | 223 | 255 | 1024×576 | 786 | 490 KB | `gdi_bitblt` | 80 % |
| 720p | `auto`, ancho nativo | 248 | 281 | 1280×720 | 1229 | 714 KB | `gdi_bitblt` | 80 % |
| 720p | `dxgi` forzado | 143 | 171 | 1280×720 | 1229 | 29 KB | `dxgi` | **0 %** |
| 720p | `gdi` forzado | 94 | 100 | 1280×720 | 1229 | 714 KB | `gdi_bitblt` | 80 % |
| 720p | `diff` sin cambios | 214 | 223 | — | 0 | — | — | 0/30 con imagen |
| 1080p | `auto`, `max_width` por defecto | 244 | 277 | 1024×576 | 786 | 496 KB | `gdi_bitblt` | 80 % |
| 1080p | `auto`, ancho nativo | 311 | 349 | 1920×1080 | 2765 | 1,4 MB | `gdi_bitblt` | 80 % |
| 1080p | `dxgi` forzado | 149 | 179 | 1920×1080 | 2765 | 10 KB | `dxgi` | **0 %** |
| 1080p | `gdi` forzado | 158 | 186 | 1920×1080 | 2765 | 1,4 MB | `gdi_bitblt` | 80 % |
| 1080p | `diff` sin cambios | 221 | 252 | — | 0 | — | — | 0/30 con imagen |

Por CLI (`vink screenshot --method gdi`, 720p, proceso nuevo por llamada, PNG a disco): p50 **63 ms** (10 muestras, 56–83 ms).

### `notepad` (ventana de 1268 px de área cliente)

| Medida | p50 ms | p95 ms | Notas |
|---|---:|---:|---|
| Captura de la ventana, `max_width` por defecto | 164 | 182 | 1024×480, 655 tokens, 28 KB, método `dxgi` (100 % no negro) |
| `vink_type` de un carácter → primera captura `diff` con cambio | 263 | 288 | 20/20 detectados, sondeando `diff` en bucle |
| `vink_type` con `observe: true` (una llamada) | 833 | 869 | incluye la espera fija de 400 ms de `observe_ms` |
| **Clics fallidos por coordenadas** | — | — | **24 de 32 controles con nombre (75 %)** quedan fuera si el agente usa las coordenadas de la captura reducida (escala 1,238) |

La tasa de clics se calcula con el árbol UIA real de Notepad: para cada control con nombre, el agente lee su centro en la imagen (centro / escala) y lo envía como coordenada de ventana, que es lo que hace `input.rs` hoy. Fallan todos los de la mitad derecha e inferior (Settings, Close, Maximise, la barra de estado, el formato…); aciertan solo los que están cerca del origen.

### `dx11` (dx11-spin, ventana de 1280×701 de área cliente)

| Medida | p50 ms | p95 ms | Notas |
|---|---:|---:|---|
| Captura, ancho nativo | 219 | 252 | 1280×701, 1196 tokens, `print_window_client` |
| Captura, `max_width` por defecto | 219 | 222 | 1024×560, 765 tokens |
| `dxgi` forzado | 148 | 178 | **0 % no negro**, recorte 1272×689 (no coincide con el área cliente) |
| `diff` (animando) | 219 | 250 | 30/30 con imagen |
| `vink_key` → la app lo recibe | 156 | 187 | 20/20; la llamada `vink_key` sola tarda 83 ms; sondear `vink_windows` cuesta < 1 ms |
| `vink_click` → la app lo recibe | 193 | 223 | 8/8 |
| **Precisión de clic en coordenadas de ventana** | — | — | **8 de 8 exactos** (error 0 px) |
| **FPS de la app** | — | — | **32** con vsync: límite de RDP (`DWMFRAMEINTERVAL` sin configurar) |
| Lanzamiento | 303 | — | `vink_launch` hasta que existe el proceso |

### `fl27` (ventana de 1204×678 de área cliente, pantalla de carga)

| Serie | p50 ms | p95 ms | Imagen | Tokens | PNG | Método real |
|---|---:|---:|---|---:|---:|---|
| `auto`, ancho nativo | 283 | 514 | 1194×645 | 1027 | 262 KB | alterna `dxgi` / `print_window_client` |
| `auto`, `max_width` por defecto | 364 | 380 | 1024×576 | 786 | 171 KB | `print_window_client` |
| `dxgi` forzado | 186 | 218 | 1194×645 | 1027 | 4,5 KB | `dxgi` (**0 %** no negro) |
| `diff` (juego animando) | 321 | 346 | — | — | — | 28/30 con imagen |

- `vink_launch` hasta que existe `FL_2027.exe`: **27,5 s**. La ventana ya estaba lista al llamar a `wait_window` (7 ms).

## Hallazgos

1. **DXGI devuelve frames negros en la Child Session** al capturar el escritorio entero (720p y 1080p), la ventana de FL27 y la de dx11-spin (animando a 32 FPS); solo con Notepad funcionó. Cuando falla, `auto` paga DXGI y luego la captura de respaldo: 223–364 ms frente a 94 ms de GDI a 720p. La duplicación se crea en cada llamada y solo recibe frame si algo cambia justo entonces. → **E2.4** (captura persistente) es la mejora de latencia más grande; objetivo < 50 ms p50.
2. **El recorte DXGI no coincide con el área cliente**: 1194×645 (y 1204×645 en otra ejecución) frente a 1204×678 con PrintWindow. → revisar el cálculo del rect en E2.4 / E1.11.
3. **`diff` no ahorra tiempo**, solo tokens: sin cambios cuesta 214–221 ms, casi lo mismo que una captura completa. Con el juego animando, 28 de 30 llamadas devuelven imagen. → E2.4 (DirtyRects) y E3.1 (`wait_visual`).
4. **Ver el efecto de una acción cuesta 263 ms sondeando y 833 ms con `observe`**, que espera un tiempo fijo en lugar de esperar al cambio. → E2.5 (`frame_id`) y E3.1 (`wait_visual`).
5. **MCP añade ~30 ms por captura** frente al CLI (93 vs 63 ms con GDI), por el PNG en base64 dentro del JSON. → E2.3 (binario en banda).
6. **Coste por imagen:** 786 tokens a 1024 px, 1229 a 1280 px y 2765 a 1920 px. Una sesión de 50 capturas a 1024 px ≈ 39 000 tokens solo de imagen.
7. **Coordenadas (E1.11): 75 % de clics fallidos** en Notepad con la captura por defecto. Con FL27 sin perfil (1204 → 1024), escala 1,18 y 135 px de error en x = 768.
8. **Confirmado E1.5:** el agente elevado escribió las capturas en una ruta elegida por el cliente (la carpeta temporal del cliente), fuera de la carpeta de vink.
9. **`vink up --width/--height` ignora la resolución sin avisar** si queda una Child Session desconectada: se reconecta a la resolución anterior. Hay que hacer `vink shutdown` antes. → añadido a E1.
10. `profiles/fl27.toml` apunta a `C:\Games\SP Football Life 2027` y la instalación local está en otra ruta; para el benchmark se usó `--fl27-exe`. El perfil ya avisa de ajustar las rutas.
11. **Las apps van a ~30 FPS**: dx11-spin con vsync da 32 FPS porque RDP limita la sesión cuando `DWMFRAMEINTERVAL` no está configurado (`vink status` muestra `dwm_frame_interval_ms: null`). `vink setup --frame-interval-ms 15` lo sube a ~60, pero `init` no lo pone y `doctor` no lo avisa. Para juegos es el cuello de botella más visible. → añadido a E1.
12. **La entrada es precisa cuando las coordenadas están en el espacio de la ventana** (8/8 clics exactos en dx11-spin), así que el 75 % de fallos de Notepad es solo el problema de escala de E1.11, no del envío.

## Estado

E0 cerrado el 2026-12-09. Los objetivos de cada etapa se comparan contra estas cifras.

## E1 (2026-12-09)

Medido con el cliente y el agente elevado de `feat/roadmap-v2` (reinstalado en Program Files). Datos en [`raw/2026-12-09-e1-agent.json`](raw/2026-12-09-e1-agent.json).

| Escenario | Coordenadas de ventana (antes) | `coord_space: "image"` (E1.11) |
|---|---|---|
| `notepad`, 36 controles con nombre | 28 de 36 fuera (78 %) | **0 de 36 (0 %)** |
| `dx11`, 5 clics desde la captura reducida | 5 de 5 fuera (231 px de error máximo) | **0 de 5 (0 px)** |

El objetivo de E1 (0 % de clics fallidos en `notepad`) se cumple usando `coord_space: "image"`. El valor por defecto sigue siendo `window` para no romper a los clientes que ya convierten coordenadas.

Las capturas ahora viajan en línea (base64) y el cliente escribe el archivo; las latencias no cambian (escritorio `gdi` 94 ms, `auto` 250 ms, Notepad 165 ms, dx11 219 ms, tecla → app 156 ms, FPS 32). La latencia de captura es trabajo de E2.4.

Con `DWMFRAMEINTERVAL` a 15 ms (`vink setup --frame-interval-ms 15`, lo que ahora hace `vink init`) y la sesión reiniciada, **dx11-spin pasa de 32 a 66 FPS** y `vink doctor` da `frame_rate: pass`. Tecla → app 166 ms, clic → app 192 ms y 8 de 8 clics exactos: la entrada no cambia. Datos en [`raw/2026-12-09-e1-dx11-15ms.json`](raw/2026-12-09-e1-dx11-15ms.json).

Comprobado en vivo contra el agente elevado nuevo:
- Rechaza una captura que pide escribir un archivo (no se crea) y devuelve la captura en línea.
- Rechaza lanzar `notepad.exe` con argumentos, con otra carpeta de trabajo o un exe fuera de la lista.
- Un Bloc de notas abierto en el escritorio principal no aparece en `process_status`, `kill` lo rechaza y `vink stop --profile notepad` solo cierra el de la Child Session.
- `vink key` a un proceso sin ventana devuelve error y no envía teclas.
- `--run-as-invoker` lanza con el bloque de entorno propio.

## E2.4, primer paso: Windows.Graphics.Capture (2026-12-09)

El motor WGC persistente (`src/wgc.rs`) mantiene una sesión de captura viva por ventana o monitor. Copia en la GPU cada frame nuevo y entrega el último cuando se le pide; `auto` lo usa primero.

Dos cambios más en la misma ronda:
- **PNG:** compresión `Fast` en RGB. Codificar el escritorio pasa de 29 a 4,6 ms.
- **Reescalado:** bilinear en punto fijo. Reducir de 1280 a 1024 px pasa de 12 a 2,4 ms.

Medido con el agente **estándar** de desarrollo. Datos en [`raw/2026-12-09-e2-wgc.json`](raw/2026-12-09-e2-wgc.json).

| Medida (p50 / p95 ms) | E0 | E2.4 |
|---|---|---|
| Escritorio, `auto`, 1024 px | 250 / 282 | **51 / 60** (`wgc`) |
| Escritorio, `diff` sin cambios | 217 / 222 | **24 / 28** |
| Notepad, ventana, 1024 px | 165 / 188 | **20 / 25** (`wgc`) |
| Notepad, tecla → frame cambiado | 268 / 284 | **106 / 124** |
| dx11, ventana nativa | 219 / 252 | **18 / 25** (`wgc`) |
| dx11, ventana, 1024 px | 218 / 252 | **21 / 27** |
| dx11, `diff` animando | 218 / 246 | **17 / 20** |

En p95, la captura de ventanas es 8–10× más rápida. El escritorio se queda en 51 ms porque ahí lo que pesa es el PNG de una foto: ~490 KB a 1024 px, que viajan en base64. Los clics no cambian: 0 % de fallos con `coord_space: "image"` y 8 de 8 exactos.

Hallazgos:
- **DXGI sale negro solo con el agente elevado.** Con el agente estándar da imagen: 0,8 de píxeles no negros en el escritorio y 1,0 en dx11. Con el elevado daba 0, tanto a 30 como a 60 FPS. Falta comprobar que WGC funciona con el agente elevado.
- WGC no dibuja el borde amarillo de captura (`IsBorderRequired = false`), y su recorte del área cliente coincide con el de PrintWindow.
- La primera captura de cada ventana cuesta ~200–290 ms: dispositivo, sesión y primer frame. Las siguientes, 10–20 ms. Las sesiones sin uso se cierran a los 60 s.
- `vink_type` con `observe` sigue en ~540 ms por la espera fija. Eso es trabajo de E3.1 (`wait_visual`).

## E2.4 completo y E2.5 (2026-12-09)

Medido directamente contra el pipe del agente estándar de desarrollo (sin arrancar el CLI en cada petición), 20–30 peticiones por fila. Por eso el PNG del escritorio da aquí 17 ms y no los 51 ms de la tabla anterior, que se midió con el arnés de `bench/`, que sí arranca el CLI en cada petición.

| Medida (p50 / p95 ms) | Resultado |
|---|---|
| Escritorio con fondo de pantalla, PNG, 1024 px | 18 / 28 (452 KB) |
| Escritorio con fondo de pantalla, JPEG 85, 1024 px | **12 / 21 (74 KB)** |
| Escritorio con fondo de pantalla, JPEG 70, 1024 px | 11 / 15 (52 KB) |
| Escritorio, `since_frame` sin cambios | **0,2 / 0,3** (sin imagen) |
| Notepad, `since_frame` sin cambios | **2,2 / 4,6** (sin imagen) |
| MCP `vink_screenshot` con `diff`, sin cambios | 3 (antes 24) |

- **`since_frame`:** cada captura lleva un `frame_id` y el contador de frames de WGC. Si el objetivo no presentó ningún frame nuevo, el agente responde `unchanged` sin copiar, reescalar ni codificar. `diff` y `observe` del servidor MCP lo usan: un `diff` sin cambios ya no captura nada.
- **JPEG vía WIC:** la imagen del escritorio pesa 6 veces menos. En las ventanas de interfaz plana el PNG ya es pequeño (Notepad: 15 KB) y JPEG no aporta. Windows no trae codificador WebP, solo decodificador, así que WebP queda fuera.
- **Regiones redibujadas (`DirtyRegions`, Windows 11 24H2+):** con `since_frame`, la respuesta trae `changed_region` según el compositor. En Notepad es grueso: una letra marca toda el área de texto, porque la app redibuja su swap chain entera. Por eso el diff de píxeles sigue decidiendo qué región se devuelve.
- **`blank`** sustituye a `non_black_ratio` como señal: cierto solo si todos los píxeles son del mismo color casi negro, que es lo que devuelve una captura fallida. Una escena oscura con algo de detalle ya no cuenta como fallo. `non_black_ratio` se mantiene en la respuesta para los scripts que lo leen.
- **E2.5, comprobado en vivo:**
  - Con `frame_id`, un clic sobre la imagen a 640 px cae en el píxel de pantalla esperado. Las esquinas (0,0) y (639,383) llegan a las esquinas del área cliente.
  - Mover la ventana devuelve `stale_frame` con la geometría vieja y la nueva.
  - Otra ventana encima del punto devuelve `stale_frame` con su título y proceso.
  - Un id desconocido también devuelve `stale_frame`.
  - Un punto fuera de la imagen da error.
  - `vink key --frame` enfoca la ventana del frame antes de enviar.

### Con el agente elevado

Reinstalado en Program Files (`vink autostart install --elevated`), sesión nueva, medido contra el pipe, p50 / p95 ms:

| Captura | WGC (`auto`) | DXGI |
|---|---|---|
| Escritorio, 1024 px | 8 / 14 | 45 / 47 |
| dx11, área cliente | 7 / 22 | 44 / 50 |
| Notepad, área cliente | 7 / 28 | — |
| Notepad, `since_frame` sin cambios | 2,7 / 5,4 | — |

- Las imágenes son correctas, sin borde amarillo.
- El clic y la escritura con `frame_id` funcionan como con el agente estándar.
- **Corrección de un hallazgo anterior:** esta vez DXGI tampoco salió negro con el agente elevado (0,996 de píxeles no negros en el escritorio). El negro de las mediciones anteriores no se debe a estar elevado. Puede depender de cómo arranca la sesión, pero no se ha podido reproducir. WGC es la vía principal en ambos casos.

## E3: bucle de agente (2026-12-10)

`node bench/e3.ts` hace cada tarea por MCP de dos maneras:
- **Antes:** herramientas de E0, una acción por llamada y una captura para comprobar cada paso.
- **Después:** herramientas de E3: `vink_act`, `vink_wait_visual`, `vink_observe`, `vink_clipboard` y `vink_verify_change`.

Se midió con el agente **estándar** de desarrollo (alpha.11 + rama E3), con 6 repeticiones por flujo, y la tabla da la mediana. Datos en [`raw/2026-12-10-e3-agent-loop.json`](raw/2026-12-10-e3-agent-loop.json). Los tokens de imagen se calculan como ancho × alto / 750.

| Tarea | Llamadas MCP | Tokens de imagen | Texto devuelto | Tiempo |
|---|---|---|---|---|
| `notepad`: abrir, sustituir el texto por 4 líneas con acentos y comprobarlo | 6 → **3** (−50 %) | 1384 → **0** (−100 %) | 2,8 K → 2,5 K car. | 6,5 s → **1,3 s** |
| `dx11`: lanzar, esperar el primer frame, tecla, clic y comprobar cada reacción | 7 → **2** (−71 %) | 2397 → **799** (−67 %) | 3,9 K → 2,7 K car. | 0,76 s → 0,86 s |
| `verify`: deploy, reinicio, ventana, captura, logs y estado tras un cambio | 6 → **1** (−83 %) | 692 → 692 (0 %) | 3,7 K → 2,6 K car. | 0,95 s → 2,2 s |
| `fl27`: reiniciar el juego tras cambiar un mod y comprobar pantalla, logs y procesos (agente elevado) | 5 → **1** (−80 %) | 786 → 786 (0 %) | 6,9 K → 5,9 K car. | 27,6 s → **16,9 s** |
| **Total** | **24 → 7 (−71 %)** | **5259 → 2277 (−57 %)** | | |

El flujo «antes» es optimista: hace una sola captura por comprobación y nunca vuelve a sondear, aunque un agente no sabe cuándo está listo un frame y a menudo tiene que mirar otra vez. Por eso la reducción medida es un mínimo.

- **Notepad:**
  - Pegar en vez de teclear quita 5 s.
  - `vink_observe` confirma el texto por UIA/OCR sin imagen. El benchmark falla si no aparece «pingüino».
- **dx11:** sin estructura UIA, así que la imagen sigue haciendo falta, pero una sola al final del plan basta. El plan tarda 0,1 s más porque espera de verdad al primer frame y a cada cambio en vez de capturar a ciegas.
- **verify:**
  - La captura se mantiene porque es la prueba de que la app arrancó bien.
  - Tarda más porque espera a que la ventana esté estable (`quiet_ms` 1000), mientras que el flujo antiguo capturaba en cuanto aparecía la ventana, aunque estuviera a medio pintar.
  - El informe trae solo las líneas de log de este run y marca la línea `ERROR`; el benchmark lo comprueba.
- **`fl27`:**
  - Se midió con el agente **elevado** y lista de permitidos, 3 repeticiones; datos en [`raw/2026-12-10-e3-elevated.json`](raw/2026-12-10-e3-elevated.json).
  - El flujo antiguo duerme 15 s a ciegas tras aparecer la ventana, como en E0. `vink_verify_change` espera lo justo y ahorra ~11 s.
  - Las dos capturas son de la pantalla de carga (negra con «Powered by FL ModStudio»), que se queda quieta ~8 s antes de la intro y del título. Llegar al título es trabajo de E4 (mando).
  - En la misma tanda, `notepad` y `dx11` con el agente elevado dan las mismas cifras que con el estándar.

### Hallazgo: el agente caía dentro de GraphicsCapture.dll

En la primera pasada del benchmark, el agente murió durante un `vink_act`. El registro de Windows mostraba una violación de acceso en `GraphicsCapture.dll_unloaded`.

Causa: los hilos de cada petición entran en el MTA de COM (WIC, UIA, OCR) y terminan. Cuando terminaba el último, COM desmontaba el apartamento y descargaba `GraphicsCapture.dll` mientras las capturas WGC cacheadas seguían vivas.

Arreglo: el agente mantiene una referencia al MTA mientras vive (`CoIncrementMTAUsage`). Después, 21 pasadas del benchmark sin caídas, con el mismo PID de agente.

### Hallazgo: una ventana en blanco contaba como primer frame

Al medir FL27, `vink verify` dio por buena la ventana del juego en cuanto apareció, y la captura salió en blanco: `non_black` se cumplía con el blanco que pinta una ventana antes de su primer frame. Ahora `non_black` exige píxeles distintos del color principal del frame, así que un color plano no cuenta, sea cual sea; la respuesta lo da como `content`.

Además, `stable` nunca se cumplía en la pantalla de título: el «ENTER» parpadeante cambia el 0,14 % de los píxeles. El umbral por defecto de `stable` pasa del 0,1 % al 0,5 %.

`vink verify` espera como mucho 10 s (o 4 × `quiet_ms`) a que se asiente una ventana que ya muestra algo. Si sigue animada, la devuelve tal cual con una nota en vez de un problema.

**Resultado:** el objetivo de E3 (−50 % de llamadas MCP y de tokens de imagen) se cumple en el total y en llamadas en cada escenario. En tokens de imagen, `verify` y `fl27` quedan igual porque su única captura es la prueba de que la app arrancó bien.

## alpha.24 (2026-12-30)

Las mismas mediciones con la versión publicada `0.1.0-alpha.24`, agente elevado y sesión a 1280×720. La GPU es ahora una RTX 5070 Ti; la línea base tenía una RTX 4060 Ti, así que los tiempos no se comparan directamente. Las llamadas y los tokens sí.

### Tareas de E3

| Tarea | Llamadas MCP | Tokens de imagen | Texto devuelto | Tiempo | Repeticiones |
|---|---|---|---|---|---|
| `dx11` | 7 → **2** (−71 %) | 2397 → **799** (−67 %) | 3,9 K → 2,8 K car. | 0,76 s → 0,85 s | 6 |
| `fl27` | 5 → **1** (−80 %) | 786 → 786 (0 %) | 6,3 K → 6,0 K car. | 45,0 s → **37,1 s** | 2 |

Son las mismas reducciones que en E3. `notepad` y `verify` no se repitieron.

### Listado de herramientas MCP

| | Herramientas | Tamaño |
|---|---:|---:|
| Todas (`--tools all`) | 51 | 81 540 bytes |
| Por defecto (`core`) | 12 | **21 210 bytes** (−74 %) |

Describir una herramienta que no está en la lista con `vink_more` devuelve unos 2 500 caracteres. Pedirle los nombres de todas, 8 270.

### Capturas y entrada

30 repeticiones por serie.

| Medida | p50 ms | p95 ms |
|---|---:|---:|
| `desktop`, 1024 px | 18,6 | 23,1 |
| `desktop`, ancho nativo | 20,8 | 23,0 |
| `desktop`, `diff` sin cambios | 0,8 | 1,1 |
| `dx11`, ancho nativo | 10,9 | 15,4 |
| `dx11`, `diff` animando | 14,4 | 20,7 |
| `vink_key` → la app lo recibe | 163 | 175 |
| `vink_click` → la app lo recibe | 179 | 193 |

- Clics en coordenadas de ventana: 8 de 8 exactos. Clics leídos de la captura reducida con `coord_space: "image"`: 5 de 5; sin él, 0 de 5.
- No se perdió ninguna de las 20 teclas. La app da 64 FPS.

Datos: [`baseline`](raw/2026-12-30-alpha24-baseline.json), [`e3-dx11`](raw/2026-12-30-alpha24-e3-dx11.json) y [`e3-fl27`](raw/2026-12-30-alpha24-e3-fl27.json).
