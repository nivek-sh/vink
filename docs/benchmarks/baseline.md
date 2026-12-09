# Línea base (Roadmap v2, E0)

Punto de partida para medir cada etapa del [roadmap v2](../plans/ROADMAP-V2.md). Se repite con `node bench/baseline.ts` y se compara con los JSON de [`raw/`](raw/).

## Entorno

| | |
|---|---|
| Fecha | 2026-12-09 |
| vink | 0.1.0-alpha.9 (`fd18c1b`), protocolo de agente v2 |
| Windows | 11 Pro 10.0.26300 |
| GPU | NVIDIA GeForce RTX 4060 Ti (8 GB) |
| Sesión | 1280×720, agente **elevado** con lanzamiento restringido (`launch_restricted: true`, `exec` desactivado) |
| Camino medido | MCP (`vink mcp` por stdio, SDK de TypeScript), igual que un agente. 30 repeticiones por serie tras una de calentamiento. |

Tokens de imagen estimados como `ancho × alto / 750`.

## E0.2 — Escenarios de referencia

| Escenario | Qué mide | Estado |
|---|---|---|
| `desktop` | Captura del escritorio de la Child Session sin app (control). | ✅ medido |
| `notepad` | Escribir → primer frame con cambio; `type` con `observe`; error de coordenadas con la captura reducida. | ⏳ bloqueado: el agente elevado no permite `notepad.exe` |
| `dx11` | App DX11 propia con animación continua (FPS fijo, sin red ni anti-cheat): captura bajo GPU, `diff` con movimiento. | ⏳ falta el sample (propuesta: `examples/dx11-spin`, ~200 líneas con el crate `windows`) |
| `fl27` | Juego real con shim: tiempo de lanzamiento, captura del juego, `diff`. Navegar menús e iniciar partido queda para E4 (mando). | ✅ medido hasta la pantalla de carga |

1080p queda pendiente: requiere abrir la sesión a 1920×1080 (`vink up` con perfil de esa resolución).

## Resultados

### `desktop` (1280×720)

| Serie | p50 ms | p95 ms | Imagen | Tokens | PNG | Método real | Píxeles no negros |
|---|---:|---:|---|---:|---:|---|---:|
| `auto`, `max_width` por defecto | 223 | 255 | 1024×576 | 786 | 490 KB | `gdi_bitblt` | 80 % |
| `auto`, ancho nativo | 248 | 281 | 1280×720 | 1229 | 714 KB | `gdi_bitblt` | 80 % |
| `dxgi` forzado | 143 | 171 | 1280×720 | 1229 | 29 KB | `dxgi` | **0 %** |
| `gdi` forzado | 94 | 100 | 1280×720 | 1229 | 714 KB | `gdi_bitblt` | 80 % |
| `diff` sin cambios | 214 | 223 | — | 0 | — | — | 0/30 con imagen |

Por CLI (`vink screenshot --method gdi`, proceso nuevo por llamada, PNG a disco): p50 **63 ms** (10 muestras, 56–83 ms).

### `fl27` (ventana 1204×678 de área cliente, pantalla de carga)

| Serie | p50 ms | p95 ms | Imagen | Tokens | PNG | Método real |
|---|---:|---:|---|---:|---:|---|
| `auto`, ancho nativo | 283 | 514 | 1194×645 | 1027 | 262 KB | alterna `dxgi` / `print_window_client` |
| `auto`, `max_width` por defecto | 364 | 380 | 1024×576 | 786 | 171 KB | `print_window_client` |
| `dxgi` forzado | 186 | 218 | 1194×645 | 1027 | 4,5 KB | `dxgi` (**0 %** no negro) |
| `diff` (juego animando) | 321 | 346 | — | — | — | 28/30 con imagen |

- `vink_launch` hasta que existe `FL_2027.exe`: **27,5 s**. La ventana ya estaba lista al llamar a `wait_window` (7 ms).

## Hallazgos

1. **DXGI devuelve frames negros en la Child Session**, tanto con el escritorio quieto como con el juego animando, así que `auto` paga casi siempre DXGI y luego la captura de respaldo: 223–364 ms frente a 94 ms de GDI. La duplicación se crea en cada llamada y no recibe frame nuevo. → **E2.4** (captura persistente) es la mejora de latencia más grande; objetivo < 50 ms p50.
2. **El recorte DXGI no coincide con el área cliente**: 1194×645 (y 1204×645 en otra ejecución) frente a 1204×678 con PrintWindow. → revisar el cálculo del rect en E2.4 / E1.11.
3. **`diff` no ahorra tiempo**, solo tokens: sin cambios cuesta 214 ms, casi lo mismo que una captura completa. Con el juego animando, 28 de 30 llamadas devuelven imagen. → E2.4 (DirtyRects) y E3.1 (`wait_visual`).
4. **MCP añade ~30 ms por captura** frente al CLI (93 vs 63 ms con GDI), por el PNG en base64 dentro del JSON. → E2.3 (binario en banda).
5. **Coste por imagen:** 786 tokens a 1024 px y 1229 a 1280 px. Una sesión de 50 capturas a 1024 px ≈ 39 000 tokens solo de imagen.
6. **Coordenadas (E1.11):** con la ventana de 1280 px y la captura a 1024, la escala es 1,25. Un clic en x = 768 de la imagen cae 192 px a la derecha. Con FL27 sin perfil (1204 → 1024), escala 1,18 y 135 px de error en x = 768. La tasa de clics fallidos se medirá con `notepad`.
7. **Confirmado E1.5:** el agente elevado escribió las capturas en una ruta elegida por el cliente (la carpeta temporal del cliente), fuera de la carpeta de vink.
8. `profiles/fl27.toml` apunta a `C:\Games\SP Football Life 2027` y la instalación local está en otra ruta; para el benchmark se usó `--fl27-exe`. El perfil ya avisa de ajustar las rutas.

## Pendiente para cerrar E0

- [ ] Permitir `notepad.exe` en el agente elevado (desde PowerShell de administrador, junto con la app ya permitida) o usar el autostart estándar, y medir `notepad`: escribir → frame, `observe`, tasa de clics fallidos.
- [ ] Crear el sample `dx11` y medirlo.
- [ ] Repetir `desktop` a 1920×1080.
