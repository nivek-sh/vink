# Propuesta: congelar la interfaz (8.8a)

> **Estado.** Aprobada el 12-dic-2026 con un cambio: los nombres antiguos se quitan sin alias. Ver [Decisiones tomadas](#decisiones-tomadas). Programada, con lo comprobado en el [plan](../plans/ROADMAP-V2.md#e88--salida-de-010). La referencia vigente es [PROTOCOL.md](../PROTOCOL.md); aquí quedan los motivos.
> **Punto del plan.** [E8.8, 8.8a](../plans/ROADMAP-V2.md#e88--salida-de-010).
> **Base.** Código de `0.1.0-alpha.16` (`d38935f`). Las líneas citadas son de esa versión.
> **Cómo se comprobó.** Leyendo el código, comparando las etiquetas alpha.11 a alpha.16 y con pruebas locales del parseo. No se probó contra un agente en marcha. Ver [Sin verificar](#sin-verificar).

## En breve

- Casi todo se resuelve con campos nuevos y cambios de nombre. Nada exige el protocolo 4.
- Lo más importante no está en la lista del plan: **las herramientas MCP ignoran en silencio los argumentos que no conocen**. `vink_kill` con `process` e `instance` termina todas las copias. Corregirlo después de 0.1.0 rompería llamadas que hoy pasan.
- Hay dos errores que corregir antes de congelar:
  - `vink_bench` con un perfil cierra al terminar todas las copias de la app, no solo la suya. *Corregido con E7.9.*
  - `vink_verify_change`, `vink_act` y `vink_wait_visual` devuelven dos textos cuando adjuntan la captura, y los dos SDK pierden entonces los datos.

## Decisiones tomadas

**Mientras vink esté en alpha, se pueden romper los nombres antiguos.** Al cambiar un comando, una opción, una herramienta MCP o un campo, se elige el mejor nombre y se quita el anterior. No se añaden alias ni código de compatibilidad, y no hay periodo de aviso. El cambio se anota en las notas de la versión. La compatibilidad se promete a partir de `0.1.0`, no antes.

1. **Los argumentos MCP desconocidos se rechazan**, y el error propone el nombre correcto. Así, quien use un nombre antiguo recibe un error claro y no un resultado equivocado.
2. **No hay alias para los nombres antiguos.** La propuesta recomendaba mantenerlos durante toda la serie 0.x.
3. **La garantía de `0.1.0`** cubre los perfiles y los escenarios. En el JSON de la CLI, las claves no desaparecen. Las grabaciones siguen al protocolo.
4. **El tiempo agotado** sigue siendo un error en unas herramientas y un resultado en otras, y se documenta.
5. **El agente más antiguo admitido es `alpha.16`.** Por eso los nombres de los campos del protocolo no cambian: un agente anterior ignoraría el campo nuevo y actuaría en otro sitio (decisión 5).

## Reglas propuestas

### Qué se congela

| Capa | Desde 0.1.0 | Cambio permitido después |
|---|---|---|
| Protocolo 3 | Ops, campos, tipos, códigos de error, eventos y features | Campos opcionales, ops y features nuevos |
| Entradas MCP | Nombres, tipos, enums, obligatorios y valores por defecto | Argumentos opcionales, herramientas y valores nuevos |
| Respuestas MCP | Las garantías de la [decisión 8](#8-qué-no-cubren-las-pruebas-del-contrato) | Claves nuevas en el JSON |
| CLI | Comandos y opciones | Opciones nuevas |
| Perfiles y escenarios | Claves y significado | Claves opcionales |
| JSON de la CLI | Las claves no desaparecen | Claves nuevas |
| Grabaciones | Siguen al protocolo | Claves opcionales |
| Textos de error, ayudas y descripciones | No se congelan | Libre |

### Quién puede encontrarse con quién

- **CLI y servidor MCP son el mismo binario.** No pueden ser de versiones distintas entre sí.
- **El agente sí puede ser otro.** El agente elevado se actualiza aparte, y una sesión abierta conserva el suyo.
- **El «cliente anterior» de MCP** es un script, un SDK o una lista de herramientas guardada. No negocia features: solo puede mirar `tools/list` y la versión del servidor.

En cada decisión, **cliente** es la CLI o el servidor MCP, y **agente** es `vink-agent`.

### Cambios de nombre

1. En alpha, el nombre nuevo sustituye al antiguo en el esquema, la ayuda, los SDK y la documentación. El antiguo deja de aceptarse y falla como cualquier argumento desconocido.
2. Los campos de las **solicitudes** del protocolo no cambian de nombre, porque un agente `alpha.16` ignoraría el nuevo.
3. Un campo de una **respuesta** puede cambiar. Si el agente es anterior, el cliente lo traduce.
4. Desde `0.1.0`, un cambio de nombre es una ruptura y habrá que decidir entonces cómo avisarla.

### Negociación

- Las 12 features de alpha.16 son la base de 0.1.0: `receipts`, `lanes`, `attachments`, `events`, `game_input`, `oracles`, `run_target`, `launch_env`, `gpu_memory`, `app_input`, `live_input` y `mouse_x_buttons`.
- Todo campo de solicitud posterior que cambie el resultado lleva una feature nueva. El cliente la comprueba antes de enviar.
- Un campo nuevo en una respuesta no necesita feature, porque el cliente anterior lo ignora.

## Las ocho decisiones

### 1. `image`

**Hoy.**

| Dónde | Significado | Código |
|---|---|---|
| `vink_ocr` | Ruta del PNG que se lee | `src/mcp/tools.rs:468` |
| `vink_clipboard` | Sí o no: adjuntar la imagen. Solo cuenta en `get`; la ruta es `image_path` | `src/mcp/tools.rs:271-272`, `937-952` |
| `vink_compare` | Sí o no, pero `false` también omite la captura y la comparación de píxeles | `src/mcp/tools.rs:626`, `1545-1560` |
| `vink_observe` | Cuándo: `auto`, `always` o `never` | `src/mcp/tools.rs:226` |

El plan habla de cuatro significados y nombra tres clases. El cuarto es real: en `vink_compare` no decide solo si se envía la imagen. Además, la respuesta del portapapeles usa `image` para el tamaño (`src/clipboard.rs:28`), y otras herramientas llaman `screenshot` o `frame` a «adjunta la imagen».

**Opciones.**

- **A. Documentar y no tocar.** Sin coste. La ruta sigue llamándose igual que una opción.
- **B. Cambiar solo `vink_ocr`.** Un alias. Queda una regla clara.
- **C. Unificar también `screenshot` y `frame`.** Más alias y más ayuda que leer, sin corregir ningún error.

**Recomendación: B.** En MCP, `image` dice si la respuesta trae la imagen. Un archivo se llama `*_path`, como ya hacen `image_path`, `out_path` y `compare_path`. La ayuda de `vink_compare` debe decir que `false` omite la comparación visual. En la CLI no cambia nada: allí `--image PATH` siempre es una ruta.

- **Migración.** `vink_ocr` pasa a `image_path`. `image` falla como argumento desconocido.
- **Cliente anterior, agente nuevo.** Sin efecto: `vink_ocr` no cambia en el agente. Un script que envía `image` recibe un error con el nombre nuevo.
- **Cliente nuevo, agente anterior.** Sin efecto. Un script nuevo con un servidor anterior a 0.1.0 sí falla en silencio: `image_path` se ignora y el OCR lee la pantalla.
- **Negociación.** Ninguna en el protocolo. El script mira `tools/list`.
- **Prueba.** `image_path` funciona, `image` falla y el error nombra `image_path`.

### 2. `instance` en `health`, `logs`, `bench` y `kill`

**Hoy.** El plan acierta en que faltan. No es exacto que «las demás sí» lo acepten: 29 de las 43 herramientas lo tienen, y la mayoría del resto no lo necesita. `vink_kill` tampoco acepta `profile` (`src/mcp/tools.rs:426-430`). La CLI tiene los mismos huecos (`src/cli/args.rs:336`, `419`, `1225`, `1245`).

El problema mayor es que **`profile` sin `instance` no significa siempre lo mismo**:

| Comando | Qué elige con solo `profile` | Código |
|---|---|---|
| Los de ventana e input | La única copia en marcha o la que no tiene nombre. Si no hay una clara, falla | `src/ops.rs:119-186` |
| `stop` | Todas las copias | `src/ops.rs:885-907` |
| `health` | El run más reciente de la copia sin nombre. Si solo existe `b`, falla | `src/health.rs:293-304`, `src/runs.rs:851-858` |
| `logs` | El run más reciente de cualquier copia, sin avisar | `src/ops.rs:1580-1602` |
| `run --restart` y `bench` | Reinician solo la copia sin nombre | `src/ops.rs:440-452`, `src/bench.rs:145-161` |

Además, al terminar, `bench` llama a `stop_profile` sin instancia (`src/bench.rs:295-300`) y **cierra todas las copias del perfil**, también las que no abrió.

**Opciones.**

- **A. Documentar las diferencias.** Deja el error de `bench` y las lecturas de otra copia.
- **B. Resolver la instancia en el cliente.** Usa ops que ya existen. Funciona con agentes anteriores.
- **C. Añadir `instance` a las ops del agente.** Necesita una feature y no aporta nada frente a B.

**Recomendación: B.** Con `instance`:

- `health` envía `label = "<perfil>@<instancia>"`.
- `logs` busca esa etiqueta exacta y pide `run_output` con su `run_id`.
- `bench` pasa `instance` al lanzamiento. Al terminar cierra **solo su `run_id`** y espera a que acabe.
- `kill` acepta también `profile`, busca el run y envía `Kill { run_id }`. Ese campo existe desde alpha.11.

Sin `instance`:

- **Actuar sobre una copia** (`kill` y los comandos de ventana): la regla actual de los comandos de ventana.
- **Consultar** (`health` y `logs`), que también sirve para runs terminados: primero el run más reciente de la copia sin nombre. Si no tiene ninguno y solo hay una copia con nombre, esa. Si hay varias, falla y las lista. La respuesta debe decir siempre qué run se leyó (`run_id` y `label`; hoy `logs` no da la etiqueta).
- **`stop`**: sigue cerrando todas, como documenta el README.

Aplicar a las consultas la regla de las ventanas sería peor: si la copia sin nombre se cae y `b` sigue abierta, `health` hablaría de `b` y ocultaría el crash.

- **Migración.** Son argumentos nuevos, sin alias. `health` solo cambia donde hoy falla. `logs` cambia cuando el run más reciente es de una copia con nombre: hay que anotarlo en la versión.
- **Cliente anterior, agente nuevo.** Todo igual.
- **Cliente nuevo, agente anterior.** Funciona, porque el protocolo no cambia. `health` y `bench` siguen pidiendo `oracles`.
- **Negociación.** Ninguna nueva. Un script nuevo con un servidor anterior debe mirar `tools/list`: hoy `instance` se ignora.
- **Prueba.** Con un agente falso y los runs `x`, `x@a` y `x@b`: cada comando elige el run esperado con y sin `instance`. `bench` envía un solo `stop`, con su `run_id`. El caso «`x` terminó con un crash y `x@b` sigue abierta» devuelve `x`.

### 3. `label`, `run_label` y `process_crashed`

**Hoy.** Los eventos de ventana usan `run_label` y lo omiten si no hay (`src/events.rs:100-114`). `process_exited`, `process_crashed` y `run_ended` usan `label`, siempre presente y `null` si no hay (`src/events.rs:64-88`). `RunInfo` usa `label`, y ahí es correcto, porque el objeto es el propio run.

La ayuda de `types` no nombra `process_crashed` (`src/mcp/tools.rs:1948`); el README sí (línea 296). Además, `types` es texto libre en MCP y en la CLI: un tipo mal escrito espera hasta el límite de tiempo.

**Opciones.**

- **A. Cambiar `label` por `run_label`.** Rompe a quien lee `label`.
- **B. Añadir `run_label` y mantener `label`.** Un campo repetido.
- **C. No tocar.** Los nombres distintos quedan fijos.

**Decidido: A**, porque en alpha se puede romper. Regla: un run tiene `label`; lo que pertenece a un run lleva `run_label`. Además, la lista de tipos sale de una sola fuente, se publica como `enum` y un tipo desconocido se rechaza con la lista. Esto último **hay que hacerlo antes de congelar**, porque añadir un `enum` a un texto libre es un cambio incompatible.

- **Migración.** Los tres eventos llevan `run_label` en vez de `label`.
- **Cliente anterior, agente nuevo.** Deja de ver la etiqueta en esos tres eventos. Se corrige al actualizar.
- **Cliente nuevo, agente anterior.** Lee `run_label` y, si falta, `label`. El servidor MCP completa el campo antes de responder.
- **Negociación.** Ninguna para el campo. `process_crashed` existe desde alpha.13: con un agente anterior simplemente no llega.
- **Prueba.** Los tres eventos llevan `run_label` y no `label`. Un evento grabado de alpha.16 sale de MCP con `run_label`. Otra prueba compara el `enum` publicado con las variantes de `EventBody`.

### 4. `wait_ms` en `vink_up`

**Hoy.** MCP usa `wait_ms` (`src/mcp/tools.rs:119`, `675`) y la CLI `--wait-ms` (`src/cli/args.rs:155`), ambos con 25 000 ms. El agente no interviene. El plan es correcto.

**Opciones.**

- **A. Dejarlo.** Es una excepción más que recordar.
- **B. Anunciar `timeout_ms` y aceptar `wait_ms`.** Un alias en MCP y otro en la CLI.
- **C. Cambiarlo sin alias.** Con argumentos ignorados en silencio, los scripts perderían su límite sin saberlo.

**Decidido: C.** El riesgo que tenía desaparece al rechazar los argumentos desconocidos, que se hace antes.

- **Migración.** `timeout_ms` en MCP y `--timeout-ms` en la CLI. Los nombres anteriores fallan. Actualizar `tests/e2e.rs`.
- **Cliente anterior, agente nuevo** y **cliente nuevo, agente anterior.** Sin efecto: no viaja por el protocolo.
- **Negociación.** Ninguna.
- **Prueba.** `timeout_ms` da el valor esperado en MCP y en la CLI, y `wait_ms` falla en ambos.

### 5. `process` y `title` frente a los nombres del agente

**Hoy.** MCP y los escenarios usan `process` y `title` (`WindowTarget`, `src/ops.rs:79-87`). El agente usa cuatro nombres, y no son sinónimos:

| Protocolo | Qué decide | MCP |
|---|---|---|
| `process_name`, `title_contains` | Qué ventana o proceso se busca | `process`, `title` |
| `focus_process` | Qué app recibe el foco antes del teclado | `process` |
| `relative_to_process`, `relative_to_hwnd` | Desde qué ventana se miden las coordenadas | `process`, `hwnd` |

El plan no nombra `relative_to_hwnd`. También difieren `cwd` y `working_dir`, `tail` y `tail_lines`, o `frame` e `include_frame`.

**Opciones.**

- **A. Cambiar los nombres del protocolo.** Es peligroso. Un agente anterior ignora el campo nuevo: `{"op":"screenshot","process":"x"}` se lee hoy sin error y sin destino, y captura toda la pantalla. Un click iría a coordenadas de pantalla. También cambiaría el formato de las grabaciones, que guardan `AgentRequest` (`src/recorder.rs:29-36`).
- **B. Aceptar los dos en el protocolo.** Pide una feature y un cliente que elija. No mejora nada para quien usa MCP o la CLI.
- **C. No cambiar nada y publicar la tabla.**

**Recomendación: C.** Las ops nuevas usarán `process_name`, `title_contains`, `hwnd` y `run_id`. Las herramientas nuevas usarán `process`, `title`, `hwnd` y `run_id`. La tabla incluirá también los nombres de la CLI que difieren, como `--run` y `run_id`, o `--after` y `after_seq`.

- **Migración, compatibilidad y negociación.** Nada cambia en ninguna dirección.
- **Prueba.** Una solicitud por herramienta con `process`, `title` y `hwnd`, y la op que debe salir. Así la tabla publicada queda bajo prueba.

### 6. `action` en `vink_preview`

**Hoy.** El esquema lo exige (`src/mcp/tools.rs:2142`), pero si falta se usa `status` (`src/mcp/tools.rs:432-446`). Una prueba tiene una excepción para permitirlo (`src/mcp/tools.rs:2520-2524`). La CLI sí lo exige. El plan es correcto.

**Opciones.**

- **A. Hacerlo opcional en el esquema.** El esquema dice lo que pasa.
- **B. Exigirlo de verdad.** Rompe las llamadas que hoy lo omiten.

**Recomendación: A**, con `status` documentado como valor por defecto. Solo consulta, así que es seguro. Se borra la excepción de la prueba.

- **Migración.** Ninguna. Pasar de obligatorio a opcional es compatible.
- **Cliente anterior y agente de otra versión.** Sin efecto: no viaja por el protocolo.
- **Negociación.** Ninguna.
- **Prueba.** `{}` equivale a `{"action":"status"}`, y ninguna herramienta queda exenta de la prueba de obligatorios.

### 7. Las respuestas de `kill` y `runs`

**Hoy.**

- `kill` por PID o nombre responde `{killed_pids}`. Por run responde `{run_id, closed, terminated, warnings}` (`src/agent.rs:1407-1421`, `src/runs.rs:185-194`).
- `runs` responde `{runs: […]}`. Con un `run_id` responde el run suelto (`src/agent.rs:1440-1448`).
- El plan omite el peor caso, **`vink_stop`**. Con `run_id` responde `{stopped}`. Con un perfil responde `{runs, profile}`, `{results, note, profile}` o `{runs: [], note, profile}` (`src/ops.rs:1039-1094`). La forma depende de lo que esté en marcha, así que quien llama no puede saberla.

**Opciones.**

- **A. Unificar con un envoltorio nuevo.** Rompe a quien lee los campos actuales.
- **B. Añadir un campo común y conservar los actuales.**
- **C. Documentar las formas.** Vale cuando la forma la decide la solicitud, no cuando la decide el estado.

**Recomendación: B para `kill` y `stop`, C para `runs`.**

- `kill` siempre incluye `killed_pids`. Por run son los PID de `closed` y `terminated`.
- `vink_stop` siempre responde con `stopped`, vacío si no había runs.
- `runs` mantiene sus dos formas. Repetir el run dentro de `runs` duplicaría una respuesta que puede ser larga.

- **Migración.** `killed_pids` se añade. En `stop`, `stopped` sustituye a `runs` y `results`, que se quitan.
- **Cliente anterior, agente nuevo.** Ignora el campo nuevo.
- **Cliente nuevo, agente anterior.** El cliente calcula `killed_pids` con `closed` y `terminated`.
- **Negociación.** Ninguna.
- **Prueba.** Respuestas de alpha.16 leídas por el cliente nuevo: `killed_pids` está siempre. `vink_stop` lleva `stopped` en los cuatro casos.

### 8. Qué no cubren las pruebas del contrato

**Hoy.** `src/contract.rs` comprueba bien las formas del protocolo, los eventos, los errores y las entradas de MCP. No cubre:

- Valores por defecto, validación ni comportamiento. El plan ya lo dice.
- Respuestas de MCP: claves, número de textos e `isError`.
- Argumentos desconocidos.
- Los recursos MCP (`src/mcp/resources.rs`) y la revisión admitida, que hoy es solo `2026-07-28` (`src/mcp/mod.rs:15`).
- Opciones y JSON de la CLI, y los formatos de perfil, escenario y grabación.
- Campos que cambian el resultado sin una feature que los proteja.
- Una mezcla real de versiones.

El propio comparador tiene dos huecos. `VINK_UPDATE_CONTRACT=1` escribe el archivo sin comparar (`src/contract.rs:495-500`), así que una ruptura se puede grabar por error. Y si sube la versión del protocolo, no lista qué se rompió (`src/contract.rs:457-464`).

**Opciones.**

- **A. Seguir solo con las formas.** Sin coste. No cumple lo que pide 8.8a sobre versiones mezcladas.
- **B. Base fija, transcripciones y formas de respuesta.** Pruebas rápidas, sin sesión.
- **C. Ejecutar binarios de versiones distintas en CI.** Más fiel, pero necesita una Child Session. Encaja mejor en 8.8b.

**Recomendación: B en 8.8a, y una pasada manual de C en 8.8b.**

1. **Base fija.** Copias `0.1` de los dos archivos. La variable no las reescribe, y siempre se compara contra ellas.
2. **Valores por defecto** en el archivo de MCP.
3. **Transcripciones de alpha.16.** El agente nuevo lee sus solicitudes y el cliente nuevo lee su hello, sus respuestas y sus eventos. Se puede usar el agente falso de `src/client.rs:503`.
4. **Respuestas MCP**, con estas garantías:
   - Un solo elemento `text`, que es un JSON completo. Las imágenes van en elementos `image`. El orden no se garantiza.
   - Las claves documentadas no desaparecen ni cambian de tipo. Puede haber claves nuevas.
   - En un error, el texto es para leer. El código va en `_meta["vink/error"]`.

Hoy la primera garantía **no se cumple**. `vink_wait_visual`, `vink_act` y `vink_verify_change` añaden los datos de la captura como segundo texto (`src/mcp/tools.rs:876-885`, `917-929`, `991-1000`). Los SDK fallan al leer los dos juntos y dejan `data` vacío. En `vink_verify_change` pasa por defecto, porque la captura está activada. Propuesta: meter esos datos en el JSON principal, en `screenshot`, y también su error si la captura falla.

- **Migración.** Quien lea el segundo texto tendrá que leer `screenshot`. Es una ruptura pequeña y hay que hacerla antes de congelar.
- **Compatibilidad y negociación.** No afecta al protocolo en ninguna dirección.
- **Prueba.** Una respuesta por herramienta que adjunta imágenes: un solo texto, y se lee como JSON. La misma prueba en ambos SDK. Otra prueba confirma que la variable de actualización no oculta una ruptura frente a la base.

## Lo que no está en el plan

### 9. MCP ignora los argumentos desconocidos

**Hoy.** `parse` no rechaza claves desconocidas (`src/mcp/tools.rs:73-76`). Comprobado con los tipos reales; todas estas llamadas se aceptan:

| Llamada | Qué pasa |
|---|---|
| `vink_kill {process, instance: "b"}` | Termina todas las copias |
| `vink_health {profile, instance: "b"}` | Informa de otra copia |
| `vink_click {x, y, proces: "game.exe"}` | Hace click en la pantalla, sin ventana |
| `vink_screenshot {process_name: "game.exe"}` | Captura toda la pantalla |

Además, muchas herramientas leen campos que no anuncian y luego los descartan. `vink_click` lee `title` y no lo usa; `vink_key` hace lo mismo con `hwnd`. Los SDK caen en esto: `click_text` y `clickText` pasan el mismo destino al OCR y al click, y con solo `title` el click va sin ventana. La CLI ya rechaza opciones desconocidas.

**Opciones.**

- **A. Rechazar.** Un script con un argumento de más falla hasta que lo quite.
- **B. Avisar en `_meta`.** No rompe nada, pero la acción equivocada ya ocurrió y el aviso quizá no se vea.
- **C. Documentar.** Deja el riesgo fijo en la versión estable.

**Recomendación: A, antes de congelar.** Una comprobación central en `tools::call` compara las claves, también las de `steps[]`, con el esquema. El error propone el nombre correcto, también cuando la clave es un nombre antiguo. Sin alias, el esquema puede anunciar `additionalProperties: false`.

- **Migración.** Sin periodo de aviso: 0.1.0 es el momento. Corregir antes los dos SDK. Añadir `title` o `hwnd` a las herramientas de input puede venir después.
- **Cliente anterior, agente nuevo** y **cliente nuevo, agente anterior.** Sin efecto en el protocolo.
- **Negociación.** Ninguna. Desde 0.1.0, un script nuevo con un servidor anterior recibirá un error claro en vez de un resultado equivocado.
- **Prueba.** Una clave inventada falla en las 43 herramientas. Todo campo que un tipo lee está en su esquema.

### 10. Campos de `launch` sin comprobar en el agente

**Hoy.** Solo `env` e `input` exigen una feature. `gamepad` y `crash_monitor` llegaron en alpha.13; `steam` e `instance`, en alpha.15. Un agente anterior los ignora y lanza la app sin ellos. `Connection::check_request` solo mira los botones laterales del ratón (`src/client.rs:133-138`).

**Opciones.** A: documentarlo. B: comprobar con las features que ya existen. C: crear una feature por campo, que los agentes alpha.13 a alpha.16 no anuncian aunque admitan el campo.

**Recomendación: B.** `gamepad` y `crash_monitor` exigen `oracles`. `steam` e `instance` exigen `launch_env`.

- **Migración.** Ninguna. Los campos no cambian.
- **Cliente anterior, agente nuevo.** Igual que hoy.
- **Cliente nuevo, agente anterior.** Error con la orden de actualizar, en vez de una app mal lanzada. Un agente alpha.15 admite `instance` y `steam`, pero también recibirá el error. Es un falso negativo aceptable.
- **Prueba.** Un agente falso con las features de cada alpha: el cliente falla antes de enviar.

### 11. Combinaciones que se contradicen

**Hoy.** Cada herramienta MCP decide por su cuenta:

- `vink_bench` con `profile` y `run_id` ignora el run y **reinicia la app** (`src/bench.rs:141-161`). La CLI lo prohíbe.
- `vink_kill` con `run_id` y `pid` ignora el PID. La CLI lo prohíbe.
- `vink_stop` y `vink_process_status` con `run_id` ignoran el puerto propio del perfil (`src/mcp/tools.rs:710-718`, `1055-1063`).

**Opciones.** A: documentar qué argumento gana. B: rechazar toda combinación con `run_id`, lo que rompe usos válidos de `profile` para elegir el puerto. C: rechazar solo las contradictorias.

**Recomendación: C.** `run_id` decide el destino, y `profile` solo aporta el puerto y los valores del perfil. Se rechazan `run_id` con `instance`, `pid` o `process` en `kill`, y `run_id` con `profile` en `bench`, donde `profile` significa «lánzalo».

- **Migración.** Sin alias ni aviso: hoy el resultado es equivocado.
- **Compatibilidad y negociación.** Todo ocurre en el cliente. No afecta al agente en ninguna dirección.
- **Prueba.** Una tabla de combinaciones, igual para MCP y la CLI. Con un perfil de puerto propio, `stop` y `process_status` usan ese puerto.

### 12. Tiempo agotado y errores

**Hoy.** Si se agota el tiempo, `vink_wait_visual` responde `met: false` sin error. `vink_wait_window` y `vink_wait_event` responden con un error, y el `after_seq` para continuar solo aparece en la frase (`src/mcp/tools.rs:1027-1032`). `vink_act` marca error y conserva los datos. Además, MCP descarta el código de error del agente (`src/mcp/tools.rs:92-97`): solo `stale_frame` se reconoce, porque está en el texto.

**Opciones.**

- **A. Que todo tiempo agotado sea un error.** Quien lee `met: false` recibiría una excepción del SDK.
- **B. Que ninguno lo sea.** Un script que espera una ventana seguiría sin ella.
- **C. Mantener cada `isError`, documentarlo y añadir datos.**

**Recomendación: C.** `_meta["vink/error"]` lleva `code` (el del agente, o `timeout`) y, en `vink_wait_event`, `after_seq`. Se documenta la regla: las consultas (`wait_visual`, `diff`, `verify_change`) responden con un resultado negativo; las esperas de algo necesario y los planes fallan.

- **Migración.** Ninguna. Solo se añaden datos.
- **Cliente anterior, agente nuevo** y **cliente nuevo, agente anterior.** Sin efecto. Si el agente no envía código, `code` falta.
- **Negociación.** Ninguna.
- **Prueba.** Una tabla con el `isError` de cada herramienta al agotar el tiempo, y un error del agente con código que llega a `_meta`.

### Menores

| Qué | Recomendación | ¿Antes? |
|---|---|---|
| Valores por defecto distintos por capa. `key.delay_ms` es 80 en MCP y 60 en el agente; `click.hold_ms`, 60 y 80 | No cambiarlos: vink siempre los envía. Documentarlos y probarlos | Documentar |
| `vink logs` responde `{run_id, logs}` o `{profile, files}` según si el agente conoce el run (`src/ops.rs:1527-1578`) | Documentar las dos formas | Documentar |
| La ayuda de `launch --label` dice que sirve para parar el run, pero `stop` no tiene `--label` | Corregir la ayuda. La opción puede venir después | La ayuda |
| `steps` es una lista en `vink_act` y un número en `vink_drag`. `seconds` y `warmup` no llevan `_s` | Dejarlo y documentar las unidades | No |
| El agente y los pasos de escenario ignoran claves desconocidas | Mantener la tolerancia en el agente. En escenarios, rechazarlas si el formato entra en la garantía | Según la decisión 3 |
| No hay `structuredContent` ni `outputSchema` | Añadirlos después. Es compatible | No |
| `resources.rs:126` no trata `process_crashed` | Añadirlo. Después llega `process_exited`, así que el efecto es pequeño | No |

## Dónde el plan no coincide con el código

- `image`: el cuarto significado es el de `vink_compare`, que también omite la comparación.
- «Las demás sí» aceptan `instance`: son 29 de 43. `vink_kill` tampoco acepta `profile`.
- Las respuestas distintas afectan también a `vink_stop`, y allí la forma depende del estado.
- Falta `relative_to_hwnd` en la lista de nombres del agente.
- El README dice que vink nunca elige una copia en silencio (línea 417). `vink logs --profile` sí lo hace.
- [PROTOCOL.md](../PROTOCOL.md) pide proteger con una feature los campos que cambian el resultado. Cuatro campos de `launch` no lo cumplen.

## Resumen

| # | Tema | Recomendación | ¿Compatible? | ¿Antes de congelar? |
|---|---|---|---|---|
| 1 | `image` | `image_path` en `vink_ocr`, sin alias | No | **Sí** |
| 2 | `instance` | Añadirlo a las cuatro; reglas únicas para `profile`; `bench` cierra solo su run | Sí, salvo qué copia elige `logs` | **Sí** |
| 3 | `label` | `run_label` en los eventos de proceso, en vez de `label`; `enum` de tipos | No | **Sí** |
| 4 | `wait_ms` | `timeout_ms`, sin alias | No | **Sí** |
| 5 | Nombres MCP y agente | No cambiar; publicar la tabla | Sí | Documentar |
| 6 | `vink_preview` | `action` opcional, `status` por defecto | Sí | Conviene |
| 7 | `kill`, `stop`, `runs` | Añadir `killed_pids`; `stopped` en vez de `runs` y `results`; documentar `runs` | No, en `stop` | **Sí** |
| 8 | Pruebas | Base fija, transcripciones, valores por defecto y garantías de respuesta | Sí, salvo el segundo texto | **Sí** |
| 9 | Argumentos desconocidos | Rechazarlos | No | **Sí** |
| 10 | Campos de `launch` | Comprobarlos con las features actuales | Sí | **Sí** |
| 11 | Combinaciones | Rechazar las contradictorias | No | **Sí** |
| 12 | Tiempo agotado y errores | Mantener `isError`; añadir código en `_meta` | Sí | **Sí**, la regla |

## Orden de los PR

1. **Base de pruebas.** Transcripciones de alpha.16, valores por defecto en el contrato y arreglo del comparador. Sin cambios de comportamiento.
2. **Un solo texto por respuesta**, con pruebas en los dos SDK (8).
3. **`bench` cierra solo su run** (2). Es un error y puede salir antes que el resto. *Hecho con E7.9, al medir varias veces seguidas.*
4. **Argumentos estrictos** (9 y 11). Corrige antes `click_text` y `clickText`.
5. **Nombres**: `timeout_ms`, `image_path` y `action` opcional (1, 4 y 6).
6. **`instance` y la regla de `profile`** (2).
7. **Eventos** (3).
8. **Respuestas y errores**: `killed_pids`, `stopped` y `_meta` (7 y 12).
9. **Comprobaciones de `launch`** y prueba con las features de cada alpha (10).
10. **Referencia y cierre.** Tabla de nombres, valores por defecto y garantías. Se graba la base `0.1` y se marca 8.8a.

Los PR 1, 2 y 3 son independientes. La base fija se graba al final, cuando las interfaces estén aprobadas.

## Antes de congelar y después

**Obligatorio antes.** Después sería una ruptura o dejaría un riesgo fijo:

- Rechazar argumentos desconocidos y combinaciones contradictorias.
- Cerrar qué significa `profile` sin `instance`.
- Corregir el cierre de `bench` y el segundo texto.
- Publicar los tipos de evento como `enum`.
- Los cambios de nombre de 1, 3, 4 y 7: después ya serían una ruptura.
- Comprobar los campos de `launch`.
- Fijar la regla de `isError` y las garantías de respuesta.
- Grabar la base fija.

**Conviene antes, pero es compatible.** `action` opcional y `killed_pids`. Si entran ahora, la referencia nace con los nombres buenos.

**Puede esperar.** `structuredContent`, `title` y `hwnd` en más herramientas de input, `stop --label`, más opciones en los SDK, y que el agente informe de los campos que ignora.

## Sin verificar

- No se ejecutó nada contra un agente o una Child Session. El cierre de otras copias por `bench` y los efectos de la tabla de la decisión 9 salen de seguir el código. Lo comprobado es que esas llamadas se aceptan y qué campos quedan.
- No se mezclaron binarios de versiones distintas. Las diferencias entre alphas salen de sus etiquetas.
- No se ejecutaron los SDK. Se leyó cómo unen los textos, y se comprobó que dos JSON seguidos no se pueden leer como uno.
- *Confirmado después.* La revisión `2026-07-28` de MCP admite `vink/error` en `_meta`. Recomienda un prefijo con un dominio propio al revés, y vink no tiene dominio.
- No se sabe cuántos scripts de terceros envían argumentos de más.
