#Requires -RunAsAdministrator
#Requires -Modules Hyper-V
<#
.SYNOPSIS
  Crea una VM Hyper-V de prueba con partición de GPU (GPU-PV) a partir de un disco base, con un
  disco diferencial para que cada VM nueva cueste segundos y no una instalación.

.DESCRIPTION
  Experimento de docs/research/session-backends.md (pregunta 2). NO PROBADO: se escribió sin admin.
  Revisar antes de ejecutar.

  Requisitos:
    - Windows 11 Pro/Enterprise/Education con Hyper-V activado (en este equipo ya lo está).
    - Un disco base Windows 11 Pro de generación 2 (VHDX) preparado una vez a mano; ver
      "Preparar el disco base" en session-backends.md. Debe tener la MISMA versión de Windows que el
      host (requisito de GPU-PV) y no debe tener la VM base encendida mientras haya hijos.
    - Licencia de Windows para el invitado (una por instancia en uso).

  Qué hace:
    1. Comprueba que la GPU es particionable (Get-VMHostPartitionableGpu).
    2. Crea un disco diferencial hijo del disco base.
    3. Crea la VM (Gen 2, memoria estática, sin checkpoints, Secure Boot activado).
    4. Añade el adaptador de partición de GPU y le da una fracción de la GPU.
    5. Monta el disco hijo y copia los controladores de la GPU del host a
       \Windows\System32\HostDriverStore (lo que hace Easy-GPU-PV); vuelve a hacerlo con -RefreshDrivers
       después de cada actualización del controlador del host.

.EXAMPLE
  .\new-gpupv-vm.ps1 -Name vink-gpupv-1 -BaseVhd D:\vms\win11-vink-base.vhdx -VmDir D:\vms
  .\new-gpupv-vm.ps1 -Name vink-gpupv-1 -BaseVhd D:\vms\win11-vink-base.vhdx -VmDir D:\vms -RefreshDrivers
#>
param(
    [Parameter(Mandatory)] [ValidatePattern('^[A-Za-z0-9-]{1,15}$')] [string] $Name,
    [Parameter(Mandatory)] [string] $BaseVhd,
    [Parameter(Mandatory)] [string] $VmDir,
    [int] $CpuCount = 4,
    [long] $MemoryBytes = 8GB,
    # Parte de la GPU para esta VM (1-100). Con varias VMs, la suma debería no pasar de 100.
    [ValidateRange(1, 100)] [int] $GpuPercent = 50,
    [string] $SwitchName = 'Default Switch',
    # Solo vuelve a copiar los controladores al disco de una VM existente (apagada).
    [switch] $RefreshDrivers
)

$ErrorActionPreference = 'Stop'

function Get-GpuPvGpu {
    $gpus = @(Get-VMHostPartitionableGpu)
    if ($gpus.Count -eq 0) {
        throw 'Get-VMHostPartitionableGpu no devuelve ninguna GPU: el controlador no expone GPU-PV.'
    }
    $gpus | Format-List Name, ValidPartitionCounts, PartitionCount | Out-Host
    $gpus[0]
}

function Copy-HostGpuDrivers([string] $GuestRoot) {
    # Ficheros del controlador de la GPU física (NVIDIA/AMD/Intel), según WMI.
    $gpuNames = (Get-CimInstance Win32_VideoController |
        Where-Object { $_.PNPDeviceID -like 'PCI\*' }).Name
    $drivers = Get-CimInstance Win32_PnPSignedDriver | Where-Object { $gpuNames -contains $_.DeviceName }
    if (-not $drivers) { throw "No se encontró el controlador de: $($gpuNames -join ', ')" }

    $links = Get-CimInstance Win32_PNPSignedDriverCIMDataFile
    foreach ($d in $drivers) {
        Write-Host "Controlador: $($d.DeviceName) $($d.DriverVersion)"
        $mine = $links | Where-Object { $_.Antecedent.DeviceID -eq $d.DeviceID }
        foreach ($link in $mine) {
            $path = $link.Dependent.Name
            if (-not $path -or -not (Test-Path -LiteralPath $path)) { continue }
            if ($path -like "$env:windir\System32\DriverStore\FileRepository\*") {
                # Carpeta completa del paquete: ...\FileRepository\<paquete>\
                $parts = $path.Split('\')
                $pkg = ($parts[0..5]) -join '\'
                $dest = Join-Path $GuestRoot ('Windows\System32\HostDriverStore\FileRepository\' + $parts[5])
                if (-not (Test-Path -LiteralPath $dest)) {
                    Copy-Item -LiteralPath $pkg -Destination $dest -Recurse -Force
                    Write-Host "  paquete -> $dest"
                }
            } else {
                $dest = Join-Path $GuestRoot ($path.Substring(3))   # quita "C:\"
                New-Item -ItemType Directory -Force (Split-Path $dest) | Out-Null
                Copy-Item -LiteralPath $path -Destination $dest -Force
            }
        }
        if ($d.DeviceName -like 'NVIDIA*') {
            New-Item -ItemType Directory -Force (Join-Path $GuestRoot 'Windows\System32\drivers\Nvidia Corporation') | Out-Null
        }
    }
}

function Invoke-OnMountedVhd([string] $Vhd, [scriptblock] $Action) {
    $disk = Mount-VHD -Path $Vhd -PassThru | Get-Disk
    try {
        $part = $disk | Get-Partition | Where-Object { $_.Type -eq 'Basic' } |
            Sort-Object Size -Descending | Select-Object -First 1
        if (-not $part.DriveLetter) { $part | Add-PartitionAccessPath -AssignDriveLetter; $part = $part | Get-Partition }
        & $Action ("$($part.DriveLetter):\")
    } finally {
        Dismount-VHD -Path $Vhd
    }
}

$childVhd = Join-Path $VmDir "$Name.vhdx"

if ($RefreshDrivers) {
    if ((Get-VM -Name $Name).State -ne 'Off') { throw "Apaga $Name antes de copiar controladores." }
    Invoke-OnMountedVhd $childVhd { param($root) Copy-HostGpuDrivers $root }
    return
}

$gpu = Get-GpuPvGpu
New-Item -ItemType Directory -Force $VmDir | Out-Null

# Disco diferencial: el base queda de solo lectura y cada VM guarda solo sus cambios.
New-VHD -Path $childVhd -ParentPath $BaseVhd -Differencing | Out-Null

New-VM -Name $Name -Generation 2 -MemoryStartupBytes $MemoryBytes -VHDPath $childVhd `
    -SwitchName $SwitchName -Path $VmDir | Out-Null
Set-VM -Name $Name -ProcessorCount $CpuCount -StaticMemory `
    -CheckpointType Disabled -AutomaticStopAction TurnOff -AutomaticStartAction Nothing
# GPU-PV necesita espacio MMIO y caché controlada por el invitado.
Set-VM -Name $Name -GuestControlledCacheTypes $true `
    -LowMemoryMappedIoSpace 1GB -HighMemoryMappedIoSpace 32GB
Set-VMFirmware -VMName $Name -EnableSecureBoot On -SecureBootTemplate MicrosoftWindows

Add-VMGpuPartitionAdapter -VMName $Name -InstancePath $gpu.Name
# Escala 0..1e9 que usa Hyper-V para cada recurso; se reparte por porcentaje como Easy-GPU-PV.
$max = [uint64](1000000000 * $GpuPercent / 100)
$opt = [uint64]($max * 0.9)
$min = [uint64]($max * 0.8)
Set-VMGpuPartitionAdapter -VMName $Name `
    -MinPartitionVRAM $min -MaxPartitionVRAM $max -OptimalPartitionVRAM $opt `
    -MinPartitionEncode $min -MaxPartitionEncode $max -OptimalPartitionEncode $opt `
    -MinPartitionDecode $min -MaxPartitionDecode $max -OptimalPartitionDecode $opt `
    -MinPartitionCompute $min -MaxPartitionCompute $max -OptimalPartitionCompute $opt

Invoke-OnMountedVhd $childVhd { param($root) Copy-HostGpuDrivers $root }

Get-VMGpuPartitionAdapter -VMName $Name | Format-List InstancePath, *PartitionVRAM | Out-Host
Write-Host "VM $Name creada. Siguiente paso: .\measure-gpupv-vm.ps1 -Name $Name"
