# Spike — Instancias paralelas de la misma app (10-dic-2026)

Spike de descubrimiento de la [fase 2c](../plans/PLAN-SESSION-BACKENDS.md#fase-2c--instancias-paralelas-de-la-misma-app-m-34-semanas-tras-la-fase-2-decide-un-spike). Pregunta: ¿se puede abrir la misma app o juego dos veces en la Child Session, cada una con sus archivos, solo con configuración y sin código específico de la app?

**Respuesta: sí, en la mayoría de los casos.** De 10 apps, 6 corren dos instancias solo con configuración. Las otras 4 comprueban si ya están abiertas, y la comprobación está identificada: 3 con un mutex con nombre y 1 (Skyrim) con `FindWindow`. Los hooks genéricos del shim que las resolverían aún no existen, así que esas 4 no se han visto funcionar con dos instancias. La creación del overlay, la VRAM y Steam marcan el diseño (ver [Decisiones](#decisiones-para-la-fase-2c)).

## Método

Herramientas en [`scripts/instance-discovery.ps1`](scripts/instance-discovery.ps1) y [`scripts/instance-spike.ps1`](scripts/instance-spike.ps1), sin hooks:

- **Objetos con nombre**: `NtQueryDirectoryObject` sobre `\Sessions\<id>\BaseNamedObjects` (`Local\`) y `\BaseNamedObjects` (`Global\`), antes y después de lanzar. Funciona desde la sesión principal y sin elevación. Lista mutex, eventos, secciones y semáforos nuevos.
- **Archivos**: archivos modificados desde el lanzamiento en Documents, Saved Games, AppData (Roaming, Local, LocalLow), ProgramData, Public y la carpeta de instalación. Es ruidoso, porque otras apps también escriben, así que se filtra a mano.
- **Registro**: diff de `reg export HKCU\Software`.
- **Overlay**: árbol de enlaces duros (`CreateHardLinkW` con prefijo `\\?\`), sin admin, también dentro de `Program Files`.
- **Prueba de doble instancia**: lanzar A, esperar, lanzar B desde otro overlay y comprobar si sigue viva, con ventanas, OCR, `vink health` (FPS, VRAM) y `vink runs` (código de salida).

Equipo: RTX 4060 Ti 8 GB, 424 GB libres, Windows 11 26300, agente vink 0.1.0-alpha.14 (elevado para FL27, estándar para el resto).

## Resultados por app

| App (motor) | ¿2 instancias? | Qué bloquea / qué hizo falta | Dónde escribe |
|---|---|---|---|
| Notepad | ✅ | nada | — |
| dx11-spin (D3D11) | ✅ 66 fps cada una | nada | — |
| Cyberpunk 2077 (REDengine, GOG) | ✅ ambas renderizan | nada; con mods (CET) ver la nota sobre copy-on-write | mods CET (configs, logs, `db.sqlite3` de AMM) **dentro de la instalación** |
| Big Ambitions (Unity) | ✅ | nada | `AppData\LocalLow\Hovgaard Games\Big Ambitions` (Player.log, SaveGames), `HKCU\Software\Hovgaard Games\Big Ambitions` |
| The Executive (Unity) | ✅ con Steam en la sesión o con el puente | Steamworks: sin Steam en la Child Session sale al iniciar | `LocalLow\AnikiGames\The Executive`, `HKCU\Software\AnikiGames\The Executive` |
| BeamNG.drive (Torque + CEF, D3D12) | ✅ con `-userpath <carpeta>` | sin ella, la segunda instancia muere con `0xC0000409`: *"CefInitialize failed … already running … with the same user folder"* | `AppData\Local\BeamNG\BeamNG.drive\current\` (settings, mods db, caché CEF) |
| **FL27** (PES + Sider) | ❌ | mutex `Local\Football Life 2027 Boot` (**comprobado**: crearlo a mano hace que FL27 diga *"already running"*) | logs, `handball.cfg`, `SiderAddons\` (cachés, `content\PESCustomCelebrationsReload\state.txt`, `modules\fl26match.stats`); nada relevante en el registro |
| Kingdom Come: Deliverance (CryEngine) | ❌ | *"There is already an application instance running"*: mutex `Local\CrytekApplicationKingdomCome(0)` y `Local\WhKcdGameMutex` | `Bin\Win64\kcd_launcher.log` |
| Little Nightmares (UE4) | ❌ la segunda sale con código 42 | mutex `Local\TarsierStudios_Atlas_LittleNightmares_cb33f528f0fef0293ab5cfafef86d307` (**comprobado** con un mutex señuelo y otro de control). El hash no depende de la ruta: desde otra carpeta también se bloquea. Necesita Steam y `--hide-rdp` | `HKCU\Software\Epic Games\Unreal Engine\Identifiers`, `AppData\Local\UnrealEngine\4.13\Saved\Config` |
| Skyrim SE | ❌ la segunda sale con código 0, sin mensaje | `FindWindow` por **clase** de ventana `Skyrim Special Edition` (**comprobado** con ventanas señuelo: la clase lo bloquea, el título no). No usa mutex propio. Necesita Steam y `--hide-rdp` | `Documents\My Games\Skyrim Special Edition\` (ini, partidas) |
| Mod Organizer 2.5.2 (herramienta) | ✅ con `--multiple` | sin esa opción, la segunda copia pasa la orden a la primera y sale: **se ejecuta la instancia equivocada sin aviso**. Hace falta el arreglo del job (ver abajo) | su propia carpeta; `Skyrim.ini` en Documentos si el perfil no usa ini locales |

**Rendimiento con dos instancias:**

- **Cyberpunk** (pantalla de inicio, ventanas de 1280×720): 33 fps cada una, igual que con una sola (32,7). GPU al 37 %. VRAM dedicada: 3,9 GB + 2,0 GB por proceso; 7,1 de 8 GB ocupados en el adaptador. **En partida no cabrían dos en 8 GB.**
- **BeamNG** (menú, ventanas en segundo plano limitadas por el juego a 30 fps): 30 fps cada una, 1,1 GB + 0,9 GB de VRAM, GPU al 48 %.
- **Unity y apps ligeras**: sin impacto apreciable.

## Overlay por instancia

Árbol completo de enlaces duros: no ocupa espacio, pero el tiempo crece con el **número de archivos**, no con el tamaño.

| App | Tamaño | Archivos | Tiempo |
|---|---|---|---|
| FL27 | 151,5 GB | 396.856 | 214,9 s |
| Cyberpunk | 119 GB | 48.471 | 27,4 s (25,8 s la segunda vez) |
| BeamNG | 52 GB | 14.540 | 8,1 s |
| Big Ambitions | 6,3 GB | 1.327 | 0,6 s |
| The Executive | 1,2 GB | 700 | 0,6 s |
| KCD | 88 GB | 617 | 0,3 s |
| Skyrim SE | 15 GB | 46 | < 0,1 s |
| Little Nightmares | 9 GB | 19 | < 0,1 s |

**Overlay híbrido.** Las carpetas que la app no toca se enlazan con una *junction* (30 ms cada una), y solo se recorren con enlaces duros las carpetas en el camino de algo que escribe. Para FL27, el descubrimiento dice que escribe en la raíz, en `SiderAddons\` (14 archivos), en `SiderAddons\content\PESCustomCelebrationsReload\` (300) y en `SiderAddons\modules\` (97 entradas). El resto (13 carpetas de la raíz, `livecpk` con 60.092 archivos, las otras 19 carpetas de `content` con 173.000 archivos) serían junctions. Son unos **450 enlaces duros y 35 junctions: ~0,3 s en lugar de 215 s** (estimado con el coste medido por enlace, ~0,5 ms).

**Copy-on-write es imprescindible, no opcional.** Un enlace duro es el mismo archivo. Al lanzar Cyberpunk desde el overlay, CET y AppearanceMenuMod escribieron su config y su `db.sqlite3` **en los archivos originales del usuario**. Se resolvió copiando de verdad la carpeta de CET en cada overlay (126 MB, 10 s para dos) y se verificó que el original no cambiaba. En el producto: lo que el descubrimiento marca como escrito se copia al crear el overlay, y el shim rompe el enlace (copia) si la app abre para escritura un archivo enlazado que no estaba en la lista. Con junctions el riesgo es mayor: una escritura no descubierta dentro de una junction llega al original. Por eso el hook de `CreateFile` tiene que cubrir también las rutas bajo una junction.

## Otros hallazgos

- **Steam funciona por sesión** (resuelto con el [puente](#puente-a-steam-usar-el-steam-del-escritorio-desde-la-child-session)). La IPC de Steamworks (`Local\Steam3Master_SharedMemFile`, `STEAM_DRM_IPC`) vive en `\Sessions\<id>\BaseNamedObjects`. Un juego de Steam en la Child Session no ve el Steam del escritorio del usuario. *"The Steam client isn't running"*, la licencia sin verificar en KCD o la salida silenciosa en The Executive y Little Nightmares son síntomas de lo mismo. Steam puede correr dentro de la Child Session, pero **solo hay un Steam por usuario**: o está en el escritorio o en la sesión. Un juego que llama a `SteamAPI_RestartAppIfNecessary` sin Steam en la sesión lanza el Steam del usuario **dentro de la Child Session** (pasó con Skyrim). Esto afecta a vink en general, no solo a las instancias paralelas.
- **`steam_appid.txt`** junto al exe del overlay evita el reinicio por Steam (necesario porque el exe del overlay está fuera de `steamapps`).
- **`--hide-rdp`** hace falta para los juegos que rechazan el escritorio remoto (Skyrim: *"This application cannot be run from remote desktop"*; Little Nightmares).
- **Argumentos por instancia.** BeamNG se resolvió con un argumento (`-userpath`), sin hooks. Muchas apps tienen algo así (`-userpath`, `--user-data-dir`, `-profile`, variables de entorno). El perfil debe poder pasar argumentos y variables con plantillas por instancia (`{instance_dir}`, `{instance}`), que es más barato y robusto que redirigir carpetas con el shim.
- **Windows Defender** marcó como `Trojan:Win32/Bearfoos.A!ml` (heurística por comportamiento) el `vink.exe` sin firmar justo cuando inyectaba el shim en Skyrim (DRM de Steam), lo puso en cuarentena y mató el agente. Es un falso positivo. Para desarrollo se resolvió con exclusiones de Defender limitadas a `%LOCALAPPDATA%\vink-dev` y `target\`. Para usuarios hay que **firmar con Authenticode** antes de la versión estable y enviar el falso positivo a Microsoft. Las instancias paralelas usan el shim más que nunca, así que esto es un requisito.

## Puente a Steam: usar el Steam del escritorio desde la Child Session

Arrancar Steam dentro de la sesión obliga al usuario a cerrar el suyo. No hace falta: se pueden enlazar los objetos de Steam entre sesiones.

**Cómo funciona.** Un proceso de la Child Session crea con `NtCreateSymbolicLinkObject` enlaces en `\Sessions\<hija>\BaseNamedObjects\` hacia `\Sessions\<escritorio>\BaseNamedObjects\`, solo para 5 nombres: `STEAM_DIPC_CONSUME`, `STEAM_DRM_IPC` y `Steam3Master_SharedMemConnect`, `..File` y `..Lock`. No necesita admin, inyección ni cambios en el juego. Los enlaces duran lo que el proceso que los crea. Script: [`steam-bridge.ps1`](scripts/steam-bridge.ps1).

| Juego (Steam abierto en el escritorio, sesión 1) | Sin puente | Con puente |
|---|---|---|
| The Executive | sale: *"The Steam client isn't running"* | ✅ menú; App ID, cuenta y mods del Workshop reconocidos; dos instancias a la vez |
| Skyrim SE (DRM de Steam) | no probado con Steam en el escritorio | ✅ menú (con `--hide-rdp`) |
| KCD | *"License not verified"* (sin ningún Steam) | ✅ menú principal |
| Little Nightmares | sale sin mensaje (sin ningún Steam) | ✅ pantalla de inicio (con `--hide-rdp`) |

Al quitar el puente, The Executive vuelve a fallar. Steam no se movió de la sesión 1 en ninguna prueba. El juego usa el cliente y las licencias del usuario: su perfil aparece como jugando.

**Sin probar:** el overlay de Steam (sus objetos se crean en la Child Session y no están enlazados), la entrada por Steam Input, reiniciar Steam con el puente abierto, partidas largas, juego online y anti-cheat. Steam puede cambiar esos nombres en una actualización, así que el puente debe detectar el fallo y explicarlo.

## Firewall de Windows

KCD y Little Nightmares abrieron el aviso *"Do you want to allow public and private networks to access this app?"* dentro de la Child Session. Las reglas del Firewall van por ruta del exe, y cada overlay es una ruta nueva, así que **saldría en cada instancia nueva**. Los dos juegos siguieron funcionando sin responder. El aviso es una ventana de otro proceso: no aparece en las ventanas del run ni en la captura de la ventana del juego, pero puede tapar el juego y recibir los clics. vink debe detectarlo y avisar. Aceptarlo crea una regla y necesita admin: lo decide el usuario.

## Mod Organizer 2 y un fallo de vink

Probado con copias portables de MO2 apuntando al overlay de Skyrim y un mod de prueba, sin tocar la instalación del usuario.

- **vink impedía que MO2 lanzara nada.** MO2 falla con `ERROR_ACCESS_DENIED` y culpa al antivirus, con y sin shim. La causa es el Job Object de cada run (E2): no tiene `JOB_OBJECT_LIMIT_BREAKAWAY_OK`, y Windows rechaza a los procesos que piden `CREATE_BREAKAWAY_FROM_JOB`. Reproducido sin MO2: dentro de un run, un hijo normal arranca y uno con ese flag da error 5. Afecta a cualquier app que lo use.
- **Con un agente experimental que permite salir del job, funciona**: la carpeta virtual (usvfs) muestra el mod, y Skyrim arranca desde MO2 con `vink_shim` y `usvfs_x64` cargados a la vez.
- **Permitirlo sin más no basta como arreglo**: Skyrim sale del job y el run deja de seguirlo, así que `vink stop` y `vink health` no lo ven. El arreglo tiene que conservar el seguimiento, por ejemplo quitando el flag en el hook de `CreateProcessInternalW` cuando hay shim y vinculando el proceso al run cuando no lo hay.
- **Dos MO2 a la vez, cada uno con su mod**: funciona con `--multiple`. Mientras el primero tenía Skyrim abierto, el segundo leyó su propia versión del archivo.

## Criterio del plan

| Criterio | Resultado |
|---|---|
| ≥ 3 de 4 apps en dos instancias solo con configuración | ✅ 6 de 10 (Notepad, dx11-spin, Cyberpunk, Big Ambitions, The Executive, BeamNG). Las otras 4 dependen de hooks genéricos sin construir: 3 de mutex (FL27 entre ellas) y 1 de `FindWindow` |
| Overlay en menos de 10 s | ✅ con el overlay híbrido (FL27 ~0,3 s estimado). ❌ con el árbol completo de enlaces duros en apps con muchos archivos (FL27 215 s, Cyberpunk 27 s) |
| Dos instancias caben en la VRAM | ⚠️ en menús y apps ligeras sí; dos juegos AAA en partida no caben en 8 GB |

**Decisión: seguir con la fase 2c**, con los cambios de abajo. En el caso de FL27 (dos builds de un mod lado a lado), el único bloqueo encontrado es el mutex. Falta comprobar que no haya otro detrás.

## Decisiones para la fase 2c

1. **Overlay híbrido** (junctions más enlaces duros más copias) en lugar del árbol completo de enlaces duros. Las carpetas reales salen del descubrimiento y de `writable`.
2. **Copy-on-write en el shim, desde el primer día**, que cubra también las rutas bajo junctions. Sin él, una instancia puede corromper la instalación o los mods del usuario.
3. **Ocultar las otras instancias** son los primeros hooks: renombrar objetos con nombre (FL27, KCD, Little Nightmares) y filtrar `FindWindow`/`EnumWindows` (Skyrim). El descubrimiento da la lista de mutex, pero no ve `FindWindow`: si una segunda instancia sale sola sin mutex propio, hay que sospechar de la ventana.
4. **Argumentos y entorno por instancia** con plantillas (`{instance_dir}`) antes que redirigir carpetas con hooks. Redirigir carpetas conocidas y el registro quedan para las apps sin opción propia (Unity: LocalLow y HKCU).
5. **Puente al Steam del escritorio** (`steam = "host"`): el agente crea los enlaces antes de lanzar y escribe `steam_appid.txt` en el overlay. El usuario no cierra nada. Sustituye a arrancar Steam dentro de la sesión, que queda como alternativa (`steam = "session"`). Sirve también sin instancias.
6. **Control de VRAM**: antes de lanzar otra instancia, `vink run` mira la VRAM libre (E5) y avisa o se niega por encima de un umbral configurable.
7. **Comprobar que corre la instancia pedida.** Una app puede pasar la orden a otra instancia y salir con código 0 (MO2). `vink run` debe avisar si el proceso lanzado sale y la ventana es de otro run.
8. **`vink instances discover`** reutiliza el método de este spike (objetos, archivos, registro) y propone el bloque `[instances]`.

## Después del spike: dos FL27 a la vez (10-dic-2026)

Con el agente elevado y `--instance b --instance-object "Football Life 2027 Boot"`, dos copias de FL27 llegan a su menú principal a la vez: 66 fps cada una y 2,3 GB de VRAM en total. Sin `--instance`, la segunda muestra *"already running"*. Detrás del mutex no hay otro bloqueo. Esta prueba usó una segunda carpeta completa del juego (`fl27-b`).

- **Sider aguanta dos copias.** Inyecta con un gancho global de Windows, así que cada juego recibe las dos `sider.dll`. Gana la suya, y la otra se retira (*"another sider.dll already loaded"*). Comprobado con un módulo Lua marcador en una sola copia.
- **Las partidas se comparten**: `Documentos\SPGAME`.
- **Un árbol de enlaces duros no sirve sin más**: los logs, los cachés y `handball.cfg` de la segunda copia eran los mismos archivos que los del original. Hubo que separarlos antes de la prueba.
- **El mod se carga antes que el shim.** `FL_2027.exe` importa `dinput8.dll`, que carga `fl27_hook.dll` al arrancar, y `sider.exe` importa `sider.dll`.

**Cambio de diseño:** en lugar del overlay híbrido en disco (decisión 1), el shim separa las carpetas al vuelo y se carga antes que las DLL de la app. No prepara nada antes de lanzar, no puede escribir en el original, y el ejecutable conserva su ruta: no pide otra vez permiso del Firewall ni del agente elevado.

**Resultado con el shim** (`folders = ["{app_dir}", "{documents}/SPGAME"]`, una sola instalación de 396.876 archivos):

- Dos copias en el menú principal a la vez, a 66 fps cada una y 2,2 GB de VRAM en total. La instancia arranca en 14 s, deploy incluido, y sus archivos ocupan unos 4 MB.
- Con `b` abierta, sola o junto a `a`, la instalación y las partidas originales no cambian.
- Cada copia carga su build (módulo Lua marcador distinto y `sider.ini` propio) y tiene su Sider.
- Al cambiar un ajuste en `b`, `SYSTEM00000000` se guarda en la instancia. El original no cambia.
- **Hueco encontrado:** una copia sin `--instance` abierta después de `b` encontraba la ventana de su Sider y no abría el suyo. Ahora las ventanas de las instancias también se ocultan a las copias sin nombre (prueba automática; falta repetirlo en FL27).

## Pendiente (no bloquea la decisión)

- Probar lo que falta del puente a Steam (overlay, Steam Input, reinicio de Steam).
- FPS de dos instancias en partida (no solo en menús).
- Carpetas separadas en otros juegos, y en FL27 durante un partido.
