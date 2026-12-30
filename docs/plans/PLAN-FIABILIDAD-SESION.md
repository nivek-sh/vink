# Plan aparte — Fiabilidad de la sesión

> **Referencia en el plan principal:** [8.13](ROADMAP-V2.md#validación-desde-ahora).
> **Origen:** el informe de un agente que usó vink durante semanas (unas 6.300 llamadas), revisado el 29-dic-2026 con `alpha.22`, el código y los registros de Windows del mismo PC.
> **Por qué:** la sesión se desconectaba sola entre turnos, y casi todos los demás problemas venían de ahí. Un agente no puede trabajar si tiene que averiguar por qué no hay sesión.

## Qué se comprobó

Los puntos del informe se contrastaron con el código y con los registros de Windows. Los números son del PC donde ocurrió, desde el 13-dic-2026.

| Afirmación del informe | Veredicto | Lo que se vio |
|---|---|---|
| `vink host` muere poco después de acabar el turno del agente | **Cierto. La causa es otra.** | 39 desconexiones con `0x8007006D`: el host murió sin cerrar la conexión. El cliente MCP termina su árbol de procesos con `taskkill /T /F`. `vink mcp` lanza el host como hijo directo, así que cae con él. Un host lanzado por un `vink up` de consola, cuyo padre ya había salido, llevaba 17 horas vivo. El job no es la causa: el de la consola del agente permite salir de él y no mata al cerrarse. |
| Hay que lanzar el host con el Programador de tareas | **Hay una forma más simple.** | Basta con que el host no tenga un padre vivo. Ver FS1. |
| La cuenta de Windows bloqueada da «did not connect within 25000ms» | **Cierto.** | 28 de 160 conexiones recibieron el código 3335 del control RDP. El host no escucha ningún evento del control. Su salida no se guarda en ningún sitio. |
| No se sabe qué bloquea la cuenta | **Averiguado: no es vink.** | 992 inicios de sesión fallidos y 88 bloqueos en tres días (el registro de seguridad no guarda más). Todos vienen de navegadores basados en Chromium. Al arrancar con un perfil nuevo, Chromium prueba si la cuenta tiene la contraseña vacía con `LogonUser`. Cada arranque cuenta como un intento fallido. Windows bloquea la cuenta 10 minutos al décimo intento en 10 minutos. Ningún intento fallido viene de vink ni de la red. |
| Con un host abierto pero muerto, `vink up` pide `shutdown --host-only` | **Cierto.** | `reconnect_session` en `src/ops.rs`. |
| `vink run` en la consola no abre la sesión y en MCP sí | **Cierto.** | `--up` vale `false` en la CLI y `true` en `vink_run`. |
| `vink doctor` no mira la cuenta ni la sesión | **Cierto.** | Sus 13 comprobaciones no incluyen el bloqueo, la sesión desconectada ni la GPU que ve la sesión. |
| Si el juego sale y queda un proceso auxiliar, la ejecución sigue viva | **Cierto.** | Una ejecución vive mientras quede un proceso en su job. La siguiente da «Multiple unnamed copies», y `kill -P` también. No existe `kill --all`. |
| `shim_attached: false` aunque el mando funciona | **Cierto.** | `src/gamepad.rs` devuelve si se inyectó en esa llamada. |
| Falta `click --image-width` | **Ya existe otra vía.** | `click --frame <id>` toma los píxeles de la captura. El agente no la encontró. Ver FS15. |
| `status` y `runs` no aceptan `-P`, y `key` no acepta `--title` | **Cierto.** | Ayuda de `alpha.22`. |
| Hay demasiadas herramientas MCP | **Cierto.** | Son más de 50. |
| El aviso de tamaño se repite | **Cierto.** | `size_mismatch_warning` avisa en cada `run`. |
| Un clic sobre un error del sistema no hace nada y devuelve éxito | **Sin comprobar.** | Encaja con que Windows descarta la entrada hacia una ventana de más privilegio. |
| Una vez la sesión volvió sin GPU | **Sin comprobar.** | `vink doctor` mira la GPU del escritorio y no la que ve la sesión. |
| Defender sigue bloqueando vink | **No desde el 11-dic-2026.** | Las carpetas de vink están excluidas y no hay detecciones posteriores. Las de diciembre son de una DLL que el agente compilaba en la carpeta de un juego, que no está excluida. |

## Causas

1. **El host depende de quien lo lanza.** Muere con el árbol de procesos del cliente MCP.
2. **Algo ajeno a vink bloquea la cuenta.** vink lo sufre porque la Child Session inicia sesión con la contraseña.
3. **vink no ve lo que pasa y no lo repara.** El host no escucha al control RDP ni escribe un registro. La consola y MCP se comportan distinto. El agente recibe un tiempo agotado donde había una causa conocida.

## Fase 1 — La sesión aguanta y se repara sola

Va primero. Cierra las tres causas dentro de vink.

- [x] **FS1 · El host sin padre vivo (S).** `vink host --detach` se relanza a sí mismo y sale. Todos los caminos lo usan: `up`, `run`, `discover`, MCP y los SDK. El relanzamiento pide `CREATE_BREAKAWAY_FROM_JOB` y, si Windows lo rechaza, repite sin la bandera y lo dice en el resultado.
  - Por qué no el Programador de tareas: añade una tarea permanente por usuario, puede estar prohibido por una política, y registrar tareas es lo que Defender marcó como `Behavior:Win32/Persistence.A!ml`. Queda como reserva si un job prohíbe salir de él.
  - Prueba sin ventana: un proceso de larga vida lanza un hijo así y recibe `taskkill /T /F`. El hijo sigue vivo. Repetir dentro de un job que mata al cerrarse y permite salir.
  - Prueba en vivo: abrir la sesión desde MCP, terminar el servidor MCP con su árbol y comprobar que la sesión sigue conectada.
  - *Hecho (30-dic-2026).* El intermediario imprime el PID y sale. `host_kept_in_job` y un aviso salen cuando el job no deja salir.
  - *Probado en vivo:* con `vink_up` por MCP y `taskkill /T /F` al servidor, la sesión siguió conectada. El padre del host ya no existía. Hay una prueba de extremo a extremo que lo mira. *Sin probar:* un job que no permite salir de él.
- [x] **FS2 · El host escucha y deja registro (M).** Conectar los eventos del control RDP: conectando, conectado, sesión iniciada, desconectado con su motivo, error de inicio de sesión, error grave y reconexión. El host publica su estado (conectando, conectado o desconectado, con el motivo y desde cuándo) donde los demás comandos lo lean. Escribe su salida en un archivo con tamaño máximo, en una carpeta configurable.
  - Hecho cuando `vink status` dice el estado del host y el último motivo de desconexión, y `vink logs --host` muestra el registro.
  - *Hecho (30-dic-2026).* El estado está en `state.json` y el registro en `host.log`, en `%LOCALAPPDATA%\vink\host` (`VINK_HOST_DIR`, `VINK_HOST_LOG_KB`). `vink status` lo da en `connection`, con `killed` si algo terminó el host sin que pudiera cerrarse.
  - *Probado en vivo:* conexión, inicio de sesión, desconexión desde fuera con `tsdiscon` y host terminado a la fuerza.
- [x] **FS3 · Fallar al momento y con la causa (S).** Con FS2, `vink up` deja de esperar 25 segundos cuando el control ya dijo por qué no conecta. Tipos de fallo nuevos, con el texto y el paso siguiente: cuenta bloqueada (con `retry_after_s`, de la duración de bloqueo que tiene Windows), contraseña rechazada, cuenta deshabilitada y contraseña caducada.
  - `vink up --wait-unlock-ms` y `[session] wait_unlock_ms` esperan a que la cuenta se desbloquee y conectan. Sin la opción, falla al momento. Nunca reintenta en bucle una conexión que Windows rechazó.
  - *Hecho (30-dic-2026).* Códigos `account_locked`, `logon_rejected` y `session_disconnected`. Antes de conectar se pregunta a Windows si la cuenta está bloqueada, lo que no cuenta como intento.
  - *Probado:* la clasificación de los códigos, con pruebas unitarias. *Sin probar en vivo:* un bloqueo y una contraseña rechazada de verdad, porque habría que provocarlos en la cuenta del equipo.
- [x] **FS4 · Cerrar solo el host que no sirve (S).** Si la sesión está desconectada y hay un host abierto, `vink up` mira su estado (FS2). Si está conectando, lo espera. Si está desconectado, lo cierra y abre otro. Desaparece el mensaje que pide `shutdown --host-only`.
  - *Hecho (30-dic-2026).* Además, un host que ya no puede conectar se cierra solo, así que no queda abierto y muerto. *Probado en vivo:* `vink up` reconecta en 1,3 s tras matar el host y tras `tsdiscon`.
- [x] **FS5 · Reintentar lo pasajero (S).** El host vuelve a conectar por sí solo tras una desconexión de red, con espera creciente y un máximo configurable. No reintenta un rechazo de credenciales ni una cuenta bloqueada.
  - *Hecho (30-dic-2026).* Pausas de 1, 2, 4… hasta 30 s, y `[session] reconnect_attempts` (5). El reintento propio del control se desactiva. *Probado:* las pausas y el límite, con pruebas unitarias. *Sin probar en vivo:* perder la conexión, que pide reiniciar el servicio de Escritorio remoto.
- [x] **FS6 · La consola y MCP hacen lo mismo (S).** `vink run` abre o reconecta la sesión por defecto, como `vink_run`. `--no-up` lo evita. Todo comando que arranca una app o envía entrada comprueba antes que la sesión está conectada: la reconecta o falla con `session_disconnected`. Ya no arranca una app en una sesión desconectada. Cambia un valor por defecto: anotarlo en las notas.
  - *Hecho (30-dic-2026).* `--up` desaparece de `vink run`, sin alias. Todo arranque pasa por la misma comprobación. La entrada la comprueba el agente, que ahora da el código `session_disconnected` (necesita el agente nuevo). `case`, `repeat`, `bisect` y `discover` conservan su `--up`: ya eran iguales en la consola y en MCP.
  - *Probado en vivo:* un arranque en la sesión desconectada falla en 26 ms con la causa.
- [x] **FS7 · `vink doctor` mira la sesión (S).** Comprobaciones nuevas:
  - `session`: conectada o no, host vivo y su estado.
  - `account_lockout`: la política de bloqueo, si la cuenta está bloqueada ahora y los intentos fallidos acumulados. Con permisos de administrador, qué programas causaron los últimos intentos fallidos.
  - `session_gpu`: la GPU que ve el agente en la sesión frente a la del escritorio.
  - `defender`: detecciones recientes en las carpetas de vink y si están excluidas.
  - *Hecho (30-dic-2026).* *Probado en vivo:* las cuatro sin administrador, y `session` con la sesión desconectada. *Sin probar:* como administrador, que añade los programas culpables y las exclusiones.

## Fase 2 — La cuenta bloqueada

No es un fallo de vink, pero deja a vink sin sesión hasta 10 minutos.

- [x] **FS8 · Diagnóstico (S).** Hecho el 29-dic-2026. Resultado en [Qué se comprobó](#qué-se-comprobó).
- [x] **FS9 · Documentarlo (S).** Una entrada en [TROUBLESHOOTING.md](../TROUBLESHOOTING.md): cómo se reconoce, cómo ver qué programa lo causa y las tres salidas. Son: dar un perfil fijo al navegador automatizado (Chromium recuerda el resultado en el perfil), subir el umbral de bloqueo de Windows, o acortar su duración. La decisión es de quien administra el PC, porque el bloqueo protege la contraseña.

## Fase 3 — Ejecuciones y avisos

- [x] **FS10 · La ejecución sigue a su proceso principal (M).** Cuando muere `target_process` y quedan otros, la ejecución pasa al estado `target_gone`. `vink run` no la cuenta como copia viva. Con `ends_with_target = true` en el perfil, vink termina lo que quede tras `linger_ms`. `vink kill` y `vink stop` aceptan `--all` para todas las copias de un perfil.
  - Probar con una app de prueba que deja un proceso auxiliar, y con un lanzador que entrega el control a otro proceso (no debe terminar antes de tiempo).
  - *Hecho (30-dic-2026).* `vink runs` da `target_process`, `target_gone` y `linger_ms`. Una ejecución así no ocupa plaza en `[instances] max` ni gana a la copia viva cuando se elige por perfil. `ends_with_target` y `linger_ms` (5000) van en `[app]`. Mientras el arranque espera a `target_process` no se mira si terminó, así que un lanzador tiene ese tiempo para entregar el control, y una app que se reinicia sola dentro de `linger_ms` sigue.
  - `vink kill -P <perfil> --all` termina todas las copias. `vink stop -P <perfil>` ya las paraba todas, así que no lleva `--all`: sería una opción sin efecto. *Probado en vivo* con dos copias.
  - *Probado:* con procesos reales en una prueba unitaria: el auxiliar solo, el principal que se une y muere, con cierre y sin él. *Probado en vivo* con `alpha.24` y un juego que deja un proceso auxiliar: al terminar solo el juego, la ejecución da `target_gone` y `vink run` abre otra copia sin intervención. `vink stop -P` cierra después las dos ejecuciones.
- [x] **FS11 · El mando dice lo que importa (S).** `shim_attached` dice si la app tiene el mando, no si se puso en esa llamada. Se añaden `injected_now` (si lo puso esta llamada) y `polled_ms_ago` (cuándo leyó el juego ese mando por última vez, o nulo si nunca).
  - *Hecho (30-dic-2026).* El plan quería cambiar el nombre `shim_attached`. El contrato de `0.1` no deja quitar un campo, así que conserva el nombre y se corrige el valor.
  - *Probado en vivo* con `alpha.23` y `dx11-spin`: `polled_ms_ago` da 0 mientras la app lee el mando. *Probado en vivo* con `alpha.24` y un juego: da nulo mientras carga y 0 cuando empieza a leer el mando, y una pulsación mueve el menú.
- [x] **FS12 · Avisar de la ventana que no acepta entrada (S).** Antes de un clic o una tecla, mirar a qué proceso pertenece la ventana de destino. Si tiene más privilegio que el agente o es del sistema, devolver un aviso en vez de un éxito sin efecto. Confirmar primero el caso con un diálogo de error del sistema.
  - *Hecho (30-dic-2026).* El aviso va en `warning`, junto al resultado, también en los pasos de `vink act`. Compara el nivel de integridad del proceso de la ventana con el del agente, que es la regla de Windows.
  - *Probado:* con el proceso del núcleo, uno propio y uno terminado. *Sin probar en vivo:* una ventana real con más privilegio. Un programa al que le falta una DLL no abre el diálogo dentro de vink: termina y su ejecución da `STATUS_DLL_NOT_FOUND`.
- [x] **FS13 · Avisar de la sesión sin GPU (S).** `vink up`, `vink status` y `vink run` avisan cuando el agente solo ve un adaptador por software y el escritorio tiene uno físico. Confirmar primero cómo se reproduce.
  - *Hecho (30-dic-2026).* Los avisos de `vink up` pasan de `warning` a la lista `warnings`, como en `status` y `run`. Cambia un nombre de la salida: anotarlo en las notas.
  - *Probado:* con pruebas unitarias. *Sin reproducir:* no se sabe cómo queda la sesión sin GPU.
- [x] **FS14 · El aviso de tamaño, una vez (S).** Avisar una vez por sesión y perfil. `vink status` lo conserva.
  - *Hecho (30-dic-2026).* Se guarda en `sizes-told.json`, junto al estado del host, y vale mientras viva el mismo agente. Un `vink up --width` explícito avisa siempre.
  - *Probado:* con pruebas unitarias.

## Fase 4 — Menos trabajo para el agente

- [x] **FS15 · Que se encuentre `--frame` (S).** La salida de `vink screenshot` y la descripción de `vink_screenshot` dicen que los clics pueden usar los píxeles de esa imagen con su `frame_id`. Un ejemplo en la ayuda de `click`. No añadir `--image-width`: sería una segunda forma de hacer lo mismo.
  - *Hecho (30-dic-2026).* `vink screenshot` añade `click_with` con el comando para esa imagen, y la ayuda de `click` trae el ejemplo.
  - *Probado:* la salida de `vink screenshot`, contra una sesión real.
- [x] **FS16 · Esperas en `vink act` (S).** Pasos nuevos: `sleep` con `ms`, y `wait_log` con `contains` o `regex` y `timeout_ms`, sobre la salida de la app y los archivos de `[logs]` del perfil. Así nadie usa `wait_window` con un título inventado para hacer una pausa.
  - *Hecho (30-dic-2026).* `wait_log` busca `contains` sin distinguir mayúsculas, como `vink events`. `regex` se deja fuera: pediría una dependencia nueva. Por defecto solo cuentan las líneas escritas desde que empezó el plan; `since: "run"` cuenta todas las del arranque. Un agente anterior no conoce estos pasos y el cliente lo dice antes de enviar el plan (`log_waits`).
  - *Probado:* con pruebas unitarias. *Probado en vivo* con `alpha.23`: `sleep`, y `wait_log` con una línea que sale y con una que no.
- [x] **FS17 · Las mismas opciones en todos los comandos (S).** Un solo bloque de opciones de destino (`-P`, `--instance`, `--run`, `--process`, `--title`, `--hwnd`) para todos los comandos de entrada. `status` y `runs` aceptan `-P`. Una prueba recorre los comandos y comprueba que lo comparten.
  - *Hecho (30-dic-2026).* `--title` y `--hwnd` valen también para teclas, texto y ratón: vink pone delante esa ventana y envía la entrada en la misma petición. `runs` y `status` aceptan `--profile`. Solo en la línea de comandos: en MCP, un plan de `vink_act` con `focus` ya lo hace.
  - *Probado:* con pruebas unitarias; una recorre los comandos y compara sus opciones. *Probado en vivo* con `alpha.23`: teclas y clics con `--title`, `--hwnd` y `--frame`.
- [x] **FS18 · Menos herramientas MCP a la vista (M).** Un conjunto principal por defecto, de unas 10 a 12 herramientas, y el resto bajo demanda (`vink mcp --tools`, y la configuración). Se apoya en `tools.listChanged` del diseño de 7.3. Medir los tokens del listado antes y después.
  - *Hecho (30-dic-2026).* `vink mcp --tools core|all|nombres` y la variable `VINK_MCP_TOOLS`. Por defecto se listan 12 herramientas; la última, `vink_more`, nombra, describe y ejecuta las demás. Se eligió en lugar de `tools.listChanged` porque sirve en cualquier cliente. `vink_more` no ejecuta `vink_exec`: hay que nombrarla en la lista. `tools/call` sigue aceptando todas, y los SDK piden la lista completa.
  - *Medido:* el listado pasa de 81 540 a 21 210 bytes, de unos 20 400 a unos 5 300 tokens (4 bytes por token).
  - *Probado:* con pruebas unitarias, y el servidor y los dos SDK con el binario nuevo. *Medido* con `alpha.24`: [las tareas de la línea base](../benchmarks/baseline.md#alpha24-2026-12-30).
  - Cambia lo que ve un cliente al actualizar: anotarlo en las notas.

## Fase 5 — Lo que salió en las pruebas en vivo de `alpha.23`

- [x] **FS21 · Salir de un job que no deja salir (S).** Algunos clientes ejecutan al agente dentro de un job de Windows que rechaza `CREATE_BREAKAWAY_FROM_JOB`. El host queda atado a ese job y muere si el cliente lo cierra. FS1 solo lo avisaba. Cuando Windows rechace la salida, pedir al escritorio (Explorer) que arranque el host, porque lo que él arranca no hereda ese job. Si no se puede, queda como hoy, con el aviso.
  - Se descartó el Programador de tareas por lo mismo que en FS1, y suplantar el proceso padre porque es una técnica que los antivirus vigilan.
  - Prueba en vivo: `vink up` dentro de un job sin salida, terminar el job entero y comprobar que la sesión sigue conectada.
  - *Hecho (30-dic-2026).* El segundo vink que arranca Explorer recibe los argumentos y las variables `VINK_*` por un archivo en la carpeta del host, y contesta por otro. Solo se pide si el escritorio es del mismo usuario.
  - *Probado en vivo:* con `alpha.23`, terminar el job mata el host y desconecta la sesión. Con el arreglo, la sesión sigue conectada y no sale el aviso.
- [x] **FS22 · `vink allow add` con un programa y su perfil (S).** Al permitir a la vez un `.exe` y un perfil que lo arranca con argumentos, el segundo sustituía al primero, aunque la respuesta nombraba los dos. Conservar todo lo que se pide en la misma orden.
  - *Hecho (30-dic-2026).* *Probado:* con pruebas unitarias, y en vivo con `alpha.24`.
- [x] **FS23 · El motivo de `wait_log` (S).** Si la app escribió mensajes de depuración, el aviso de tiempo agotado no puede decir que no se capturó nada.
  - *Hecho (30-dic-2026).* *Probado:* con pruebas unitarias.

## Fase 6 — Lo que salió con un juego real

- [x] **FS24 · Un proceso terminado, una sola vez (S).** Windows sigue dando en el job un proceso que se está cerrando. Cada consulta de la ejecución lo añadía otra vez a `processes`, sin nombre: el juego terminado salía cuatro veces.
  - *Hecho (30-dic-2026).* Mientras vink tiene abierto un proceso, Windows no da su pid a otro, así que no se vuelve a añadir. *Probado:* con procesos reales en una prueba unitaria, que falla sin el arreglo. *Sin probar en vivo:* el arreglo, que sale en la próxima versión.

## Defender

- [x] **FS19 · Script de exclusiones (S).** [`scripts/defender-exclusions.ps1`](../../scripts/defender-exclusions.ps1) excluye las carpetas donde está vink y las que se le nombren con `-Path`. `-Status` enseña lo que Defender bloqueó en ellas, `-Restore` recupera lo que puso en cuarentena y `-Remove` quita las exclusiones. Rechaza carpetas demasiado amplias, como el perfil del usuario.
  - *Probado (29-dic-2026):* `-Status` en PowerShell 5.1 y 7, con carpetas propias y sin ellas, y el rechazo de una carpeta amplia.
  - *Sin probar:* añadir, quitar y restaurar, que piden administrador.
- [x] **FS20 · Enlazarlo (S).** Incluir el script en el ZIP. Enlazarlo desde el README, TROUBLESHOOTING.md y PILOTS.md. La comprobación `defender` de FS7 da el comando. El envío a Microsoft sigue en [8.7a](ROADMAP-V2.md#e87--confianza-y-firma).

## Orden

| Versión | Puntos | Criterio de cierre |
|---|---|---|
| `alpha.23` | FS1–FS7, FS9 y FS20 | Un agente trabaja varias horas por MCP sin perder la sesión entre turnos. Con la cuenta bloqueada, `vink up` lo dice en menos de 3 segundos. |
| `alpha.24` | FS10–FS14 | Un juego con proceso auxiliar se puede volver a arrancar sin intervención. |
| `alpha.25` | FS15–FS18 | Volver a medir las tareas de [la línea base](../benchmarks/baseline.md): llamadas, tokens y errores. |

*Decidido el 30-dic-2026:* los tres grupos salen juntos en `alpha.23`. Los criterios de cierre siguen siendo los de la tabla.

Cada punto anota qué se probó con pruebas unitarias, qué en una sesión real y qué quedó sin probar.
