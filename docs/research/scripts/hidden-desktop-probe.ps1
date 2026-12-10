<#
.SYNOPSIS
  Prueba sin admin: ¿una app Direct3D sigue renderizando en un escritorio oculto (CreateDesktop)
  y se puede capturar desde fuera?

.DESCRIPTION
  Crea un escritorio nuevo en WinSta0, lanza la app en él (STARTUPINFO.lpDesktop), lee el título de
  su ventana dos veces (dx11-spin escribe "frame N | F fps" en el título) e intenta PrintWindow con
  PW_RENDERFULLCONTENT desde un hilo asignado a ese escritorio. No inyecta input ni cambia el
  escritorio de entrada (no llama a SwitchDesktop): el usuario no ve nada.

  Al terminar mata solo el proceso que lanzó y cierra el escritorio.

.EXAMPLE
  .\hidden-desktop-probe.ps1 -Exe ..\..\..\target\release\dx11-spin.exe -OutDir $env:TEMP\vink-probe
#>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [string] $OutDir = (Join-Path $env:TEMP 'vink-hidden-desktop-probe'),
    [int] $WarmupSeconds = 4,
    [int] $SampleSeconds = 3,
    [string] $WindowClass = ''
)

$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force $OutDir | Out-Null

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class HiddenDesktopProbe {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO {
        public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
    [StructLayout(LayoutKind.Sequential)]
    struct RECT { public int Left, Top, Right, Bottom; }

    delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateDesktopW(string name, IntPtr dev, IntPtr devmode, uint flags, uint access, IntPtr sa);
    [DllImport("user32.dll", SetLastError = true)] static extern bool CloseDesktop(IntPtr h);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr h);
    [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desk, EnumWindowsProc cb, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr hwnd, StringBuilder sb, int max);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT r);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessW(string app, string cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags,
        IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll")] static extern bool TerminateProcess(IntPtr h, uint code);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);

    const uint GENERIC_ALL = 0x10000000;
    const uint PW_RENDERFULLCONTENT = 2;

    public static IntPtr Desk;
    public static string DeskName;
    static PROCESS_INFORMATION Pi;

    public static int Start(string exe) {
        DeskName = "vink-probe-" + Guid.NewGuid().ToString("N").Substring(0, 8);
        Desk = CreateDesktopW(DeskName, IntPtr.Zero, IntPtr.Zero, 0, GENERIC_ALL, IntPtr.Zero);
        if (Desk == IntPtr.Zero) throw new Exception("CreateDesktop failed: " + Marshal.GetLastWin32Error());
        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        si.lpDesktop = @"WinSta0\" + DeskName;
        if (!CreateProcessW(exe, "\"" + exe + "\"", IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero,
                System.IO.Path.GetDirectoryName(exe), ref si, out Pi))
            throw new Exception("CreateProcess failed: " + Marshal.GetLastWin32Error());
        return Pi.dwProcessId;
    }

    public static IntPtr FindWindow() {
        IntPtr found = IntPtr.Zero;
        EnumDesktopWindows(Desk, (h, l) => {
            int pid; GetWindowThreadProcessId(h, out pid);
            if (pid == Pi.dwProcessId && IsWindowVisible(h)) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr hwnd, StringBuilder sb, int max);
    [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out uint code);

    // Lists every top-level window of the launched process on the hidden desktop.
    public static string List() {
        var lines = new List<string>();
        EnumDesktopWindows(Desk, (h, l) => {
            int pid; GetWindowThreadProcessId(h, out pid);
            if (pid == Pi.dwProcessId) {
                var cls = new StringBuilder(256); GetClassNameW(h, cls, cls.Capacity);
                RECT r; GetWindowRect(h, out r);
                lines.Add(String.Format("  hwnd=0x{0:X} class={1} visible={2} rect={3}x{4} title='{5}'",
                    h.ToInt64(), cls, IsWindowVisible(h), r.Right - r.Left, r.Bottom - r.Top, Title(h)));
            }
            return true;
        }, IntPtr.Zero);
        uint code; GetExitCodeProcess(Pi.hProcess, out code);
        lines.Add("  exit_code=" + (code == 259 ? "still running" : code.ToString()));
        return String.Join("\n", lines);
    }

    public static IntPtr FindByClass(string cls) {
        IntPtr found = IntPtr.Zero;
        EnumDesktopWindows(Desk, (h, l) => {
            int pid; GetWindowThreadProcessId(h, out pid);
            var c = new StringBuilder(256); GetClassNameW(h, c, c.Capacity);
            if (pid == Pi.dwProcessId && c.ToString() == cls) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static string Title(IntPtr hwnd) {
        var sb = new StringBuilder(512);
        GetWindowTextW(hwnd, sb, sb.Capacity);
        return sb.ToString();
    }

    // Runs PrintWindow on a fresh thread attached to the hidden desktop. Returns a summary line.
    public static string Capture(IntPtr hwnd, string path, bool attach) {
        string result = "";
        var t = new Thread(() => {
            try {
                if (attach && !SetThreadDesktop(Desk)) { result = "SetThreadDesktop failed: " + Marshal.GetLastWin32Error(); return; }
                RECT r; GetWindowRect(hwnd, out r);
                int w = Math.Max(1, r.Right - r.Left), h = Math.Max(1, r.Bottom - r.Top);
                using (var bmp = new Bitmap(w, h, PixelFormat.Format32bppArgb)) {
                    bool ok;
                    using (var g = Graphics.FromImage(bmp)) {
                        IntPtr hdc = g.GetHdc();
                        ok = PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT);
                        g.ReleaseHdc(hdc);
                    }
                    // Count distinct colours on a coarse grid to tell a real frame from a black/blank one.
                    var colours = new HashSet<int>();
                    for (int y = 0; y < h; y += Math.Max(1, h / 32))
                        for (int x = 0; x < w; x += Math.Max(1, w / 32))
                            colours.Add(bmp.GetPixel(x, y).ToArgb());
                    bmp.Save(path, ImageFormat.Png);
                    result = String.Format("PrintWindow={0} size={1}x{2} distinct_colours={3} file={4}", ok, w, h, colours.Count, path);
                }
            } catch (Exception e) { result = "error: " + e.Message; }
        });
        t.Start(); t.Join();
        return result;
    }

    public static void Stop() {
        if (Pi.hProcess != IntPtr.Zero) { TerminateProcess(Pi.hProcess, 0); CloseHandle(Pi.hProcess); CloseHandle(Pi.hThread); }
        if (Desk != IntPtr.Zero) CloseDesktop(Desk);
    }
}
'@

try {
    $procId = [HiddenDesktopProbe]::Start($Exe)
    "desktop: $([HiddenDesktopProbe]::DeskName)  pid: $procId"
    Start-Sleep -Seconds $WarmupSeconds
    "windows of pid ${procId}:"; [HiddenDesktopProbe]::List()
    $hwnd = if ($WindowClass) { [HiddenDesktopProbe]::FindByClass($WindowClass) } else { [HiddenDesktopProbe]::FindWindow() }
    if ($hwnd -eq [IntPtr]::Zero) { 'no visible window found on the hidden desktop'; return }
    $t1 = [HiddenDesktopProbe]::Title($hwnd); "title t0: $t1"
    Start-Sleep -Seconds $SampleSeconds
    $t2 = [HiddenDesktopProbe]::Title($hwnd); "title t+$($SampleSeconds)s: $t2"
    'capture from a thread on the hidden desktop: ' + [HiddenDesktopProbe]::Capture($hwnd, (Join-Path $OutDir 'attached.png'), $true)
    'capture from a thread on the current desktop: ' + [HiddenDesktopProbe]::Capture($hwnd, (Join-Path $OutDir 'unattached.png'), $false)
}
finally {
    [HiddenDesktopProbe]::Stop()
}
