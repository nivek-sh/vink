# Spike — Instancias paralelas de la misma app (10-dic-2026)

Spike de descubrimiento de la [fase 2c](../plans/PLAN-SESSION-BACKENDS.md#fase-2c--instancias-paralelas-de-la-misma-app-m-34-semanas-tras-la-fase-2-decide-un-spike). Pregunta: ¿se puede abrir la misma app o juego dos veces en la Child Session, cada una con sus archivos, solo con configuración y sin código específico de la app?

**Respuesta: sí, en la mayoría de los casos.** De 10 apps (7 motores distintos), 6 corren dos instancias solo con configuración. Otras 3 se bloquean con un mutex con nombre que ya está identificado, que es lo que el hook genérico del shim renombraría por instancia. La creación del overlay, la VRAM y Steam marcan el diseño (ver [Decisiones](#decisiones-para-la-fase-2c)).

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
| The Executive (Unity) | ✅ con Steam en la sesión | Steamworks: sin Steam en la Child Session sale al iniciar | `LocalLow\AnikiGames\The Executive`, `HKCU\Software\AnikiGames\The Executive` |
| BeamNG.drive (Torque + CEF, D3D12) | ✅ con `-userpath <carpeta>` | sin ella, la segunda instancia muere con `0xC0000409`: *"CefInitialize failed … already running … with the same user folder"* | `AppData\Local\BeamNG\BeamNG.drive\current\` (settings, mods db, caché CEF) |
| **FL27** (PES + Sider) | ❌ | mutex `Local\Football Life 2027 Boot` (**comprobado**: crearlo a mano hace que FL27 diga *"already running"*) | logs, `handball.cfg`, `SiderAddons\` (cachés, `content\PESCustomCelebrationsReload\state.txt`, `modules\fl26match.stats`); nada relevante en el registro |
| Kingdom Come: Deliverance (CryEngine) | ❌ | *"There is already an application instance running"*: mutex `Local\CrytekApplicationKingdomCome(0)` y `Local\WhKcdGameMutex` | `Bin\Win64\kcd_launcher.log` |
| Little Nightmares (UE4) | ❌ la segunda sale sin mensaje | probable mutex `Local\TarsierStudios_Atlas_LittleNightmares_<hash>` (sin confirmar); necesita Steam y `--hide-rdp` | `HKCU\Software\Epic Games\Unreal Engine\Identifiers`, `AppData\Local\UnrealEngine\4.13\Saved\Config` |
| Skyrim SE | sin resultado | rechaza el escritorio remoto (necesita `--hide-rdp`); la prueba se cortó por la detección de Defender (ver abajo) | `Documents\My Games\Skyrim Special Edition\` (ini); mutex `Local\SkyrimSELauncherMutex` |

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

- **Steam funciona por sesión.** La IPC de Steamworks (`Local\Steam3Master_SharedMemFile`, `STEAM_DRM_IPC`) vive en `\Sessions\<id>\BaseNamedObjects`. Un juego de Steam en la Child Session no ve el Steam del escritorio del usuario. *"The Steam client isn't running"*, la licencia sin verificar en KCD o la salida silenciosa en The Executive y Little Nightmares son síntomas de lo mismo. Steam puede correr dentro de la Child Session, pero **solo hay un Steam por usuario**: o está en el escritorio o en la sesión. Un juego que llama a `SteamAPI_RestartAppIfNecessary` sin Steam en la sesión lanza el Steam del usuario **dentro de la Child Session** (pasó con Skyrim). Esto afecta a vink en general, no solo a las instancias paralelas.
- **`steam_appid.txt`** junto al exe del overlay evita el reinicio por Steam (necesario porque el exe del overlay está fuera de `steamapps`).
- **`--hide-rdp`** hace falta para los juegos que rechazan el escritorio remoto (Skyrim: *"This application cannot be run from remote desktop"*; Little Nightmares).
- **Argumentos por instancia.** BeamNG se resolvió con un argumento (`-userpath`), sin hooks. Muchas apps tienen algo así (`-userpath`, `--user-data-dir`, `-profile`, variables de entorno). El perfil debe poder pasar argumentos y variables con plantillas por instancia (`{instance_dir}`, `{instance}`), que es más barato y robusto que redirigir carpetas con el shim.
- **Windows Defender** marcó como `Trojan:Win32/Bearfoos.A!ml` (heurística por comportamiento) el `vink.exe` sin firmar justo cuando inyectaba el shim en Skyrim (DRM de Steam), lo puso en cuarentena y mató el agente. Es un falso positivo. Para desarrollo se resolvió con exclusiones de Defender limitadas a `%LOCALAPPDATA%\vink-dev` y `target\`. Para usuarios hay que **firmar con Authenticode** antes de la versión estable y enviar el falso positivo a Microsoft. Las instancias paralelas usan el shim más que nunca, así que esto es un requisito.

## Criterio del plan

| Criterio | Resultado |
|---|---|
| ≥ 3 de 4 apps en dos instancias solo con configuración | ✅ 6 de 10 (Notepad, dx11-spin, Cyberpunk, Big Ambitions, The Executive, BeamNG). Otras 3 dependen del hook genérico de mutex, que no es código específico de la app. FL27 entra en este grupo |
| Overlay en menos de 10 s | ✅ con el overlay híbrido (FL27 ~0,3 s estimado). ❌ con el árbol completo de enlaces duros en apps con muchos archivos (FL27 215 s, Cyberpunk 27 s) |
| Dos instancias caben en la VRAM | ⚠️ en menús y apps ligeras sí; dos juegos AAA en partida no caben en 8 GB |

**Decisión: seguir con la fase 2c**, con los cambios de abajo. El caso de FL27 (dos builds de un mod lado a lado) queda a un hook de mutex de distancia.

## Decisiones para la fase 2c

1. **Overlay híbrido** (junctions más enlaces duros más copias) en lugar del árbol completo de enlaces duros. Las carpetas reales salen del descubrimiento y de `writable`.
2. **Copy-on-write en el shim, desde el primer día**, que cubra también las rutas bajo junctions. Sin él, una instancia puede corromper la instalación o los mods del usuario.
3. **Renombrar objetos con nombre por instancia** es el primer hook. Desbloquea FL27, KCD y probablemente Little Nightmares. El descubrimiento ya da la lista de nombres.
4. **Argumentos y entorno por instancia** con plantillas (`{instance_dir}`) antes que redirigir carpetas con hooks. Redirigir carpetas conocidas y el registro quedan para las apps sin opción propia (Unity: LocalLow y HKCU).
5. **Steam en la sesión**: opción de perfil `steam = "session"` que arranca Steam dentro de la Child Session (avisando de que sale del escritorio) y escribe `steam_appid.txt` en el overlay. Afecta también a vink sin instancias.
6. **Control de VRAM**: antes de lanzar otra instancia, `vink run` mira la VRAM libre (E5) y avisa o se niega por encima de un umbral configurable.
7. **`vink instances discover`** reutiliza el método de este spike (objetos, archivos, registro) y propone el bloque `[instances]`.

## Pendiente (no bloquea la decisión)

- Skyrim SE con `--hide-rdp` y Steam en la sesión, y Mod Organizer 2 (VFS por hooks: ¿convive con el shim?).
- Confirmar el mutex de Little Nightmares.
- FPS de dos instancias en partida (no solo en menús).
- Medir de verdad el overlay híbrido de FL27 (el 0,3 s es una estimación).
