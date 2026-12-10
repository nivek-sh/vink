<#
.SYNOPSIS
    Spike: lets Steam games in the Child Session use the Steam client of the
    user's desktop, without admin rights, injection or changes to the game.

.DESCRIPTION
    Run it INSIDE the Child Session. For each name it creates an object-manager
    symbolic link in this session's BaseNamedObjects that points to the same
    name in -HostSession. The links disappear when this process exits.
#>
param(
    [string]$Names = 'STEAM_DIPC_CONSUME,STEAM_DRM_IPC,Steam3Master_SharedMemConnect,Steam3Master_SharedMemFile,Steam3Master_SharedMemLock',
    [int]$HostSession = 1,
    [string]$Out, [int]$Seconds = 1800)
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class B {
 [StructLayout(LayoutKind.Sequential)] struct US { public ushort L, M; public IntPtr B; }
 [StructLayout(LayoutKind.Sequential)] struct OA { public int L; public IntPtr R, N; public uint A; public IntPtr S, Q; }
 [DllImport("ntdll.dll")] static extern int NtCreateSymbolicLinkObject(out IntPtr h, uint a, ref OA o, ref US t);
 static US Str(string s) { return new US { L = (ushort)(s.Length*2), M = (ushort)(s.Length*2+2), B = Marshal.StringToHGlobalUni(s) }; }
 public static string Link(string name, string target) { var n = Str(name); var pn = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(US))); Marshal.StructureToPtr(n, pn, false); var o = new OA { L = Marshal.SizeOf(typeof(OA)), N = pn, A = 0x40 }; var t = Str(target); IntPtr h; int r = NtCreateSymbolicLinkObject(out h, 0xF0001, ref o, ref t); return "0x" + r.ToString("X8"); }
}
"@
$sid = (Get-Process -Id $PID).SessionId
$Names -split ',' | ForEach-Object { "$_ $([B]::Link("\Sessions\$sid\BaseNamedObjects\$_", "\Sessions\$HostSession\BaseNamedObjects\$_"))" } | Set-Content $Out
Start-Sleep $Seconds
