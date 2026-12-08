# vink

<img src="assets/vink.png" alt="Logo de vink" width="96">

**vink** ejecuta y automatiza aplicaciones gráficas de Windows en segundo plano. Abre una *Child Session* con su propio escritorio, foco y dispositivos de entrada, de modo que un agente pueda lanzar una aplicación, ver sus capturas y usar el teclado o el mouse mientras sigues usando tu PC.

Está pensado para pruebas de software, juegos y mods. Usa la GPU del equipo a través de Windows Remote Desktop Services y comparte los recursos y el sistema de archivos del host. Puedes manejar una sesión desde PowerShell, desde el área de notificación o con un cliente MCP.

## Compatibilidad

- **Windows 11 Pro x64** es la plataforma de esta alfa. Requiere una cuenta con permisos de administrador para la configuración inicial y un controlador gráfico compatible con WDDM para la aceleración por hardware.
- Windows 10 y otras ediciones de Windows están pendientes de validación. Esta versión solo distribuye binarios x64 para Windows. Linux, macOS y Windows ARM64 quedan fuera de esta alfa.
- Incluye perfiles para el Bloc de notas y **SP Football Life 2027**. La compatibilidad gráfica y de entrada depende de cada aplicación. Si dos juegos usan la GPU al mismo tiempo, compiten por GPU y VRAM.

Más información sobre el mecanismo de sesión. [Windows Child Sessions](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsenablechildsessions) · [Aceleración gráfica en RDS](https://learn.microsoft.com/en-us/windows-server/remote/remote-desktop-services/rds-supported-config#support-for-graphics-processing-unit-gpu-acceleration)

## Instalación

1. Descarga el archivo `vink-v<versión>-windows-x64.zip` de la [página de releases](https://github.com/nivek-sh/vink/releases). Extráelo en una ubicación permanente, por ejemplo `C:\Tools\vink`. Conserva `vink_shim.dll` junto a `vink.exe` y la carpeta `profiles` en la misma ubicación.
2. Desde esa carpeta, abre **PowerShell como administrador** y habilita la sesión secundaria.

   ```powershell
   .\vink.exe setup
   ```

3. Desde **PowerShell normal**, registra el inicio automático del agente. Guarda las credenciales en el Administrador de credenciales de Windows mediante el diálogo de la CLI.

   ```powershell
   .\vink.exe autostart install
   .\vink.exe auth save
   ```

4. Reinicia Windows si `setup` acaba de habilitar la política gráfica. Para aplicaciones que necesitan permisos de administrador, como algunas instalaciones de FL27, vuelve a registrar el agente con `.\vink.exe autostart install --elevated` desde PowerShell como administrador.

El agente escucha en `127.0.0.1` y acepta solicitudes de procesos locales. `exec` hereda los privilegios del agente. Usa la instalación elevada únicamente en un equipo de confianza y con aplicaciones que la necesiten.

## Primer uso

```powershell
.\vink.exe profiles
.\vink.exe up --profile notepad
.\vink.exe run --profile notepad
.\vink.exe type "Probando vink" --profile notepad
.\vink.exe screenshot --profile notepad --out frame.png
.\vink.exe preview show
.\vink.exe preview hide
.\vink.exe shutdown
```

`up` abre la sesión con la vista previa oculta. Puedes mostrarla desde el icono de vink en el área de notificación. La **X** de la ventana oculta la vista previa y la sesión sigue activa. `stop --profile notepad` termina la aplicación del perfil. `shutdown` también cierra la sesión secundaria.

## Probar Football Life 2027 u otra aplicación

Copia `profiles\fl27.toml` como `profiles\fl27.local.toml`. Actualiza `launch_exe`, `working_dir` y las rutas de los registros según tu instalación. El perfil ejecuta el lanzador y espera la ventana de `FL_2027.exe`.

```powershell
.\vink.exe run --profile fl27.local --up
.\vink.exe key Down Return --profile fl27.local
.\vink.exe screenshot --profile fl27.local --out fl27.png
.\vink.exe logs --profile fl27.local --tail 40
.\vink.exe stop --profile fl27.local
```

Para otra aplicación, toma `profiles\notepad.toml` como punto de partida. vink busca perfiles en el directorio de trabajo, junto al ejecutable y en `%APPDATA%\vink\profiles\`. También puedes pasar una ruta TOML a `--profile`. La sección `[[deploy]]` permite copiar archivos de prueba y `[logs]` indica qué registros consultar.

`vink exec` ejecuta comandos dentro de la sesión y devuelve la salida, los errores y el código de salida. Usa PowerShell 7 si está disponible y Windows PowerShell 5.1 como alternativa. Puedes seleccionar `--shell cmd`.

## Usar con un cliente MCP

Registra `vink.exe mcp` como servidor local con transporte `stdio`. Adapta la siguiente configuración a tu cliente y a tu ruta de instalación.

```json
{
  "mcpServers": {
    "vink": {
      "command": "C:\\Tools\\vink\\vink.exe",
      "args": ["mcp"]
    }
  }
}
```

El cliente puede iniciar aplicaciones, capturar imágenes, enviar teclado y mouse, ejecutar comandos y consultar registros. `vink_screenshot` entrega el PNG directamente al cliente MCP.

## Compilar desde el código fuente

Instala Rust estable para Windows MSVC y Visual Studio Build Tools con **Desktop development with C++** y el **SDK de Windows**. Desde una terminal de desarrollo x64, ejecuta lo siguiente.

```powershell
cargo test --workspace --locked
cargo build --workspace --release --locked
.\target\release\vink.exe --version
```

Cargo genera `target\release\vink.exe` y `target\release\vink_shim.dll`. GitHub Actions compila y publica el ZIP de Windows x64 al subir un tag que coincida con la versión de Cargo, como `v0.1.0-alpha.1`.
