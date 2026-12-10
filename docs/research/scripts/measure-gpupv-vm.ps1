#Requires -RunAsAdministrator
#Requires -Modules Hyper-V
<#
.SYNOPSIS
  Mide una VM GPU-PV creada con new-gpupv-vm.ps1: arranque, GPU en el invitado, FPS de dx11-spin
  y que el agente de vink responde dentro.

.DESCRIPTION
  NO PROBADO: se escribió sin admin. Usa PowerShell Direct (VMBus), así que no necesita red ni
  puertos abiertos en el invitado. El disco base debe tener:
    - autologon de la cuenta local indicada en -Credential;
    - vink instalado en C:\Program Files\vink y el agente arrancando al iniciar sesión en la
      consola del invitado (`vinkw.exe agent --supervise --port 47291`, SIN --only-child-session);
    - dx11-spin.exe en C:\vink\dx11-spin.exe.

  Escribe un JSON con los tiempos en -OutFile.

.EXAMPLE
  $cred = Get-Credential vink
  .\measure-gpupv-vm.ps1 -Name vink-gpupv-1 -Credential $cred
#>
param(
    [Parameter(Mandatory)] [string] $Name,
    [Parameter(Mandatory)] [pscredential] $Credential,
    [string] $OutFile = (Join-Path $PWD "gpupv-$Name.json"),
    [int] $TimeoutSeconds = 300,
    [int] $FpsSeconds = 10
)

$ErrorActionPreference = 'Stop'
$result = [ordered]@{ vm = $Name; host_build = [Environment]::OSVersion.Version.ToString() }

function Wait-Until([string] $What, [scriptblock] $Test) {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        try { if (& $Test) { return } } catch { }
        Start-Sleep -Milliseconds 500
    }
    throw "Tiempo agotado esperando: $What"
}

$sw = [Diagnostics.Stopwatch]::StartNew()
Start-VM -Name $Name

Wait-Until 'latido del invitado' {
    (Get-VMIntegrationService -VMName $Name -Name Heartbeat).PrimaryStatusDescription -eq 'OK'
}
$result.heartbeat_ms = $sw.ElapsedMilliseconds

Wait-Until 'PowerShell Direct' {
    Invoke-Command -VMName $Name -Credential $Credential -ScriptBlock { $true } -ErrorAction Stop
}
$result.powershell_direct_ms = $sw.ElapsedMilliseconds

# ¿Hay sesión interactiva (autologon) y agente de vink escuchando?
Wait-Until 'agente de vink' {
    Invoke-Command -VMName $Name -Credential $Credential -ScriptBlock {
        & 'C:\Program Files\vink\vink.exe' status *> $null
        $LASTEXITCODE -eq 0
    }
}
$result.vink_agent_ms = $sw.ElapsedMilliseconds

$guest = Invoke-Command -VMName $Name -Credential $Credential -ArgumentList $FpsSeconds -ScriptBlock {
    param($fpsSeconds)
    $vink = 'C:\Program Files\vink\vink.exe'
    $gpu = Get-CimInstance Win32_VideoController | Select-Object Name, DriverVersion, Status
    Start-Process dxdiag -ArgumentList "/t `"$env:TEMP\dxdiag.txt`"" -Wait
    $dx = Select-String -Path "$env:TEMP\dxdiag.txt" -Pattern 'DDI Version|Feature Levels|Driver Model' |
        ForEach-Object { $_.Line.Trim() }
    & $vink launch 'C:\vink\dx11-spin.exe' *> $null
    Start-Sleep -Seconds $fpsSeconds
    # dx11-spin escribe "frame N | F fps" en el título.
    $windows = & $vink windows --output json 2>$null | ConvertFrom-Json
    if ($windows.windows) { $windows = $windows.windows }
    $title = ($windows | Where-Object { $_.title -like 'vink dx11-spin*' } | Select-Object -First 1).title
    & $vink screenshot --out "$env:TEMP\dx11-spin.png" *> $null
    & $vink kill --process dx11-spin.exe *> $null
    [pscustomobject]@{ gpu = $gpu; dxdiag = $dx; dx11_title = $title }
}
$result.guest_gpu = $guest.gpu
$result.guest_dxdiag = $guest.dxdiag
$result.dx11_spin_title = $guest.dx11_title
if ($guest.dx11_title -match '\|\s*([\d.]+)\s*fps') { $result.dx11_spin_fps = [double]$Matches[1] }

# Copia la captura del invitado al host (PowerShell Direct, sin carpeta compartida).
$session = New-PSSession -VMName $Name -Credential $Credential
try {
    Copy-Item -FromSession $session -Path 'C:\Users\*\AppData\Local\Temp\dx11-spin.png' `
        -Destination (Join-Path (Split-Path $OutFile) "gpupv-$Name.png") -ErrorAction SilentlyContinue
} finally { Remove-PSSession $session }

$result | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 $OutFile
$result | ConvertTo-Json -Depth 5
Write-Host "Para apagar: Stop-VM -Name $Name -TurnOff"
