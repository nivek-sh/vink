<#
.SYNOPSIS
    Spike tooling for parallel instances (PLAN-SESSION-BACKENDS, phase 2c):
    what an app writes and which named objects it creates, without hooks.

.DESCRIPTION
    Three probes, each usable on its own:
      Snapshot-Files   files created or modified under some roots since a time
      Export-Registry  HKCU\Software as text, to diff before/after a run
      Get-NamedObjects named kernel objects (mutexes, events, sections,
                       semaphores) in a session's BaseNamedObjects and in the
                       global namespace

    Dot-source it:  . .\instance-discovery.ps1
#>

$ErrorActionPreference = 'Stop'

function Get-DefaultRoots {
    $home_ = $env:USERPROFILE
    @(
        (Join-Path $home_ 'Documents'),
        (Join-Path $home_ 'Saved Games'),
        $env:APPDATA,
        $env:LOCALAPPDATA,
        (Join-Path $home_ 'AppData\LocalLow'),
        $env:ProgramData,
        $env:PUBLIC
    ) | Where-Object { $_ -and (Test-Path $_) }
}

# Files created or modified at or after $Since under $Roots. Skips vink's
# own folders and noisy system caches.
function Snapshot-Files {
    param([string[]]$Roots, [datetime]$Since)
    $skip = '\\(vink|vink-dev|Temp|Microsoft\\Windows\\(INetCache|WebCache|Explorer)|Packages|CrashDumps|D3DSCache|NVIDIA Corporation\\NV_Cache|NVIDIA\\(DXCache|GLCache))(\\|$)'
    foreach ($root in $Roots) {
        Get-ChildItem -LiteralPath $root -Recurse -File -Force -ErrorAction SilentlyContinue |
            Where-Object { ($_.LastWriteTime -ge $Since -or $_.CreationTime -ge $Since) -and $_.FullName -notmatch $skip } |
            ForEach-Object {
                [pscustomobject]@{
                    path    = $_.FullName
                    bytes   = $_.Length
                    created = $_.CreationTime -ge $Since
                }
            }
    }
}

function Export-Registry {
    param([string]$Path)
    & reg.exe export 'HKCU\Software' $Path /y | Out-Null
}

# Keys whose content differs between two exports (added, removed or changed values).
function Compare-Registry {
    param([string]$Before, [string]$After)
    function Read-Keys([string]$file) {
        $keys = @{}
        $current = $null
        foreach ($line in [IO.File]::ReadLines($file, [Text.Encoding]::Unicode)) {
            if ($line.StartsWith('[')) { $current = $line.Trim('[', ']'); $keys[$current] = [Text.StringBuilder]::new() }
            elseif ($current) { [void]$keys[$current].AppendLine($line) }
        }
        $keys
    }
    $a = Read-Keys $Before
    $b = Read-Keys $After
    foreach ($k in $b.Keys) {
        if (-not $a.ContainsKey($k)) { [pscustomobject]@{ key = $k; change = 'added' } }
        elseif ($a[$k].ToString() -ne $b[$k].ToString()) { [pscustomobject]@{ key = $k; change = 'changed' } }
    }
    foreach ($k in $a.Keys) { if (-not $b.ContainsKey($k)) { [pscustomobject]@{ key = $k; change = 'removed' } } }
}

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public static class NtObjects {
    [StructLayout(LayoutKind.Sequential)]
    struct UNICODE_STRING { public ushort Length; public ushort MaximumLength; public IntPtr Buffer; }

    [StructLayout(LayoutKind.Sequential)]
    struct OBJECT_ATTRIBUTES {
        public int Length; public IntPtr RootDirectory; public IntPtr ObjectName;
        public uint Attributes; public IntPtr SecurityDescriptor; public IntPtr SecurityQualityOfService;
    }

    [DllImport("ntdll.dll")] static extern int NtOpenDirectoryObject(out IntPtr handle, uint access, ref OBJECT_ATTRIBUTES attrs);
    [DllImport("ntdll.dll")] static extern int NtQueryDirectoryObject(IntPtr handle, IntPtr buffer, int length, bool single, bool restart, ref uint context, out uint returned);
    [DllImport("ntdll.dll")] static extern int NtClose(IntPtr handle);
    [DllImport("ntdll.dll", CharSet = CharSet.Unicode)] static extern void RtlInitUnicodeString(ref UNICODE_STRING dest, string src);

    // Name and type of every object in an object-manager directory.
    public static List<string[]> List(string path) {
        var result = new List<string[]>();
        var name = new UNICODE_STRING();
        RtlInitUnicodeString(ref name, path);
        IntPtr pName = Marshal.AllocHGlobal(Marshal.SizeOf(name));
        Marshal.StructureToPtr(name, pName, false);
        var attrs = new OBJECT_ATTRIBUTES { Length = Marshal.SizeOf(typeof(OBJECT_ATTRIBUTES)), ObjectName = pName, Attributes = 0x40 };
        IntPtr dir;
        int st = NtOpenDirectoryObject(out dir, 0x0001 /* DIRECTORY_QUERY */, ref attrs);
        Marshal.FreeHGlobal(pName);
        if (st != 0) throw new Exception(String.Format("NtOpenDirectoryObject({0}) failed: 0x{1:X8}", path, st));
        try {
            int size = 1 << 20;
            IntPtr buf = Marshal.AllocHGlobal(size);
            try {
                uint ctx = 0, ret;
                bool restart = true;
                while (true) {
                    st = NtQueryDirectoryObject(dir, buf, size, false, restart, ref ctx, out ret);
                    restart = false;
                    if (st != 0 && st != 0x105 /* STATUS_MORE_ENTRIES */) break;
                    int entry = Marshal.SizeOf(typeof(UNICODE_STRING)) * 2;
                    for (int i = 0; ; i++) {
                        IntPtr p = buf + i * entry;
                        var n = (UNICODE_STRING)Marshal.PtrToStructure(p, typeof(UNICODE_STRING));
                        var t = (UNICODE_STRING)Marshal.PtrToStructure(p + Marshal.SizeOf(typeof(UNICODE_STRING)), typeof(UNICODE_STRING));
                        if (n.Length == 0) break;
                        result.Add(new[] { Marshal.PtrToStringUni(n.Buffer, n.Length / 2), Marshal.PtrToStringUni(t.Buffer, t.Length / 2) });
                    }
                    if (st == 0) break;
                }
            } finally { Marshal.FreeHGlobal(buf); }
        } finally { NtClose(dir); }
        return result;
    }
}
'@

# Named objects that single-instance checks use, in a session's namespace
# (Local\...) and the global one (Global\...).
function Get-NamedObjects {
    param([int]$SessionId)
    $types = 'Mutant', 'Event', 'Section', 'Semaphore'
    $dirs = @{ "Local" = "\Sessions\$SessionId\BaseNamedObjects"; "Global" = "\BaseNamedObjects" }
    foreach ($scope in $dirs.Keys) {
        try {
            foreach ($o in [NtObjects]::List($dirs[$scope])) {
                if ($types -contains $o[1]) { [pscustomobject]@{ scope = $scope; type = $o[1]; name = $o[0] } }
            }
        } catch { Write-Warning $_ }
    }
}

# Objects in $After that were not in $Before.
function Compare-NamedObjects {
    param($Before, $After)
    $seen = @{}
    foreach ($o in $Before) { $seen["$($o.scope)|$($o.type)|$($o.name)"] = $true }
    $After | Where-Object { -not $seen["$($_.scope)|$($_.type)|$($_.name)"] }
}

Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class Overlay {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateHardLinkW(string newName, string existing, IntPtr sa);

    // Mirrors `source` into `dest`: directories are created, files become hard
    // links (no data copied). Files that cannot be linked are copied when
    // `copyOnFailure`, otherwise they are left out (files - linked - copied).
    // Returns { files, linked, copied, lastLinkError }.
    public static long[] Build(string source, string dest, bool copyOnFailure) {
        long files = 0, linked = 0, copied = 0, lastError = 0;
        source = Path.GetFullPath(source).TrimEnd('\\');
        dest = Path.GetFullPath(dest).TrimEnd('\\');
        foreach (var dir in Directory.EnumerateDirectories(source, "*", SearchOption.AllDirectories))
            Directory.CreateDirectory(dest + dir.Substring(source.Length));
        Directory.CreateDirectory(dest);
        foreach (var file in Directory.EnumerateFiles(source, "*", SearchOption.AllDirectories)) {
            files++;
            var target = dest + file.Substring(source.Length);
            // \\?\ lifts the 260-character limit of the Win32 path functions.
            if (CreateHardLinkW(@"\\?\" + target, @"\\?\" + file, IntPtr.Zero)) { linked++; continue; }
            lastError = Marshal.GetLastWin32Error();
            if (!copyOnFailure) continue;
            File.Copy(file, target, true);
            copied++;
        }
        return new[] { files, linked, copied, lastError };
    }
}
'@

# Builds a hard-link overlay of an install and reports how long it took.
function New-Overlay {
    param([string]$Source, [string]$Dest, [switch]$CopyOnFailure)
    if (Test-Path $Dest) { Remove-Item -Recurse -Force $Dest }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $r = [Overlay]::Build($Source, $Dest, [bool]$CopyOnFailure)
    [pscustomobject]@{ source = $Source; files = $r[0]; linked = $r[1]; copied = $r[2]; last_link_error = $r[3]; seconds = [math]::Round($sw.Elapsed.TotalSeconds, 1) }
}
