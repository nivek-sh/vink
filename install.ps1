<#
.SYNOPSIS
    Installs, updates, or uninstalls vink for the current user.

.DESCRIPTION
    Downloads a vink release from GitHub (or reads one from -SourceDir),
    verifies the minisign signature of SHA256SUMS.txt against the release
    public key, verifies the archive's SHA-256 checksum before replacing any
    files, installs it to %LOCALAPPDATA%\Programs\vink, adds that folder to the
    user PATH, and copies the example profiles to %APPDATA%\vink\profiles
    without overwriting existing ones. No administrator rights are required.

    Quick install:
        irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1 | iex

    The quick install runs this script without checking it first. Releases
    also publish it as vink-<tag>-install.ps1, which you can verify before you
    run it: see "Verify the installer before running it" in the README.

    With parameters:
        & ([scriptblock]::Create((irm https://raw.githubusercontent.com/nivek-sh/vink/main/install.ps1))) -Version v0.1.0-alpha.15

.PARAMETER Version
    Release tag to install, such as v0.1.0-alpha.15. Defaults to the newest
    stable release, or the newest prerelease if no stable release exists.
    Releases before v0.1.0-alpha.4 are not signed and are refused.

.PARAMETER Prerelease
    Install the newest release even if it is a prerelease.

.PARAMETER InstallDir
    Installation folder. Defaults to %LOCALAPPDATA%\Programs\vink.

.PARAMETER NoPath
    Do not add the installation folder to the user PATH.

.PARAMETER Uninstall
    Remove vink, its autostart entries, and its PATH entry. User profiles in
    %APPDATA%\vink are kept.

.PARAMETER SourceDir
    Install from a local folder containing vink-<tag>-windows-x64.zip,
    SHA256SUMS.txt, and SHA256SUMS.txt.minisig instead of downloading from
    GitHub. The same signature and checksum checks still run.

.PARAMETER PublicKey
    Minisign public key (base64) to trust instead of the official vink release
    key, for forks that sign their own releases.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$Prerelease,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\vink'),
    [switch]$NoPath,
    [switch]$Uninstall,
    [string]$SourceDir,
    [string]$PublicKey
)

# Run in a child scope so `irm | iex` does not change the caller's session settings.
& {
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest

$Repo = 'nivek-sh/vink'
$OldSuffix = '.vink-old'
$ChecksumsAsset = 'SHA256SUMS.txt'
$ChecksumsSignatureAsset = 'SHA256SUMS.txt.minisig'
# The key in keys/minisign.pub, which vink.exe embeds too. A test compares them.
$ReleasePublicKey = 'RWRTnT8YzLHrlBDklZZvz2kjChIZdGUStrzfJUeBfvLbSItduRManaw4'
$UnsignedRelease = "has no $ChecksumsSignatureAsset; refusing to install an unsigned release. Releases before v0.1.0-alpha.4 are not signed."

function Write-Step([string]$Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

# Checks minisign signatures in the "ED" variant: Ed25519 over a BLAKE2b-512
# hash. Neither .NET Framework (Windows PowerShell 5.1) nor the .NET of
# PowerShell 7 offers Ed25519 or BLAKE2b, and downloading a tool to do the check
# would mean trusting that tool unchecked. So this compiles a small verifier
# with the BigInteger and SHA512 of .NET. It handles public data only, so it
# does not need to run in constant time.
function Initialize-MinisignVerifier {
    if ('Vink.ReleaseVerifier.Minisign' -as [type]) {
        return
    }
    $refs = @(
        [System.Numerics.BigInteger].Assembly.Location,
        [System.Security.Cryptography.SHA512].Assembly.Location
    ) | Where-Object { $_ } | Select-Object -Unique

    Add-Type -ReferencedAssemblies $refs -TypeDefinition @'
using System;
using System.IO;
using System.Numerics;
using System.Security.Cryptography;
using System.Text;

namespace Vink.ReleaseVerifier {
    public static class Minisign {
        private static readonly ulong[] Blake2bIv = new ulong[] {
            0x6a09e667f3bcc908UL, 0xbb67ae8584caa73bUL,
            0x3c6ef372fe94f82bUL, 0xa54ff53a5f1d36f1UL,
            0x510e527fade682d1UL, 0x9b05688c2b3e6c1fUL,
            0x1f83d9abfb41bd6bUL, 0x5be0cd19137e2179UL
        };

        private static readonly byte[,] Blake2bSigma = new byte[,] {
            {  0,  1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 12, 13, 14, 15 },
            { 14, 10,  4,  8,  9, 15, 13,  6,  1, 12,  0,  2, 11,  7,  5,  3 },
            { 11,  8, 12,  0,  5,  2, 15, 13, 10, 14,  3,  6,  7,  1,  9,  4 },
            {  7,  9,  3,  1, 13, 12, 11, 14,  2,  6,  5, 10,  4,  0, 15,  8 },
            {  9,  0,  5,  7,  2,  4, 10, 15, 14,  1, 11, 12,  6,  8,  3, 13 },
            {  2, 12,  6, 10,  0, 11,  8,  3,  4, 13,  7,  5, 15, 14,  1,  9 },
            { 12,  5,  1, 15, 14, 13,  4, 10,  0,  7,  6,  3,  9,  2,  8, 11 },
            { 13, 11,  7, 14, 12,  1,  3,  9,  5,  0, 15,  4,  8,  6,  2, 10 },
            {  6, 15, 14,  9, 11,  3,  0,  8, 12,  2, 13,  7,  1,  4, 10,  5 },
            { 10,  2,  8,  4,  7,  6,  1,  5, 15, 11,  9, 14,  3, 12, 13,  0 },
            {  0,  1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 12, 13, 14, 15 },
            { 14, 10,  4,  8,  9, 15, 13,  6,  1, 12,  0,  2, 11,  7,  5,  3 }
        };

        private static readonly BigInteger P = (BigInteger.One << 255) - new BigInteger(19);
        private static readonly BigInteger L = (BigInteger.One << 252) + BigInteger.Parse("27742317777372353535851937790883648493");
        private static readonly BigInteger D = ModP(new BigInteger(-121665) * BigInteger.ModPow(new BigInteger(121666), P - 2, P));
        private static readonly BigInteger D2 = ModP(D * 2);
        private static readonly BigInteger SqrtM1 = BigInteger.ModPow(new BigInteger(2), (P - 1) / 4, P);
        private static readonly Point BasePoint = MakeBasePoint();
        private static readonly Point Neutral = new Point(BigInteger.Zero, BigInteger.One, BigInteger.One, BigInteger.Zero);

        private struct Point {
            public BigInteger X;
            public BigInteger Y;
            public BigInteger Z;
            public BigInteger T;

            public Point(BigInteger x, BigInteger y, BigInteger z, BigInteger t) {
                X = x;
                Y = y;
                Z = z;
                T = t;
            }
        }

        private static Point MakeBasePoint() {
            BigInteger by = ModP(new BigInteger(4) * BigInteger.ModPow(new BigInteger(5), P - 2, P));
            BigInteger bx = BigInteger.Parse("15112221349535400772501151409588531511454012693041857206046113283949847762202");
            return new Point(bx, by, BigInteger.One, ModP(bx * by));
        }

        private static BigInteger ModP(BigInteger x) {
            BigInteger r = x % P;
            return r.Sign < 0 ? r + P : r;
        }

        private static BigInteger FromLittleEndianUnsigned(byte[] src, int offset, int length) {
            byte[] buf = new byte[length + 1];
            Buffer.BlockCopy(src, offset, buf, 0, length);
            return new BigInteger(buf);
        }

        private static ulong Rotr64(ulong x, int n) {
            return (x >> n) | (x << (64 - n));
        }

        private static void Blake2bG(ulong[] v, int a, int b, int c, int d, ulong x, ulong y) {
            unchecked {
                v[a] = v[a] + v[b] + x;
                v[d] = Rotr64(v[d] ^ v[a], 32);
                v[c] = v[c] + v[d];
                v[b] = Rotr64(v[b] ^ v[c], 24);
                v[a] = v[a] + v[b] + y;
                v[d] = Rotr64(v[d] ^ v[a], 16);
                v[c] = v[c] + v[d];
                v[b] = Rotr64(v[b] ^ v[c], 63);
            }
        }

        private static void Blake2bCompress(ulong[] h, byte[] block, ulong t0, ulong t1, bool last) {
            ulong[] m = new ulong[16];
            for (int i = 0; i < 16; i++) {
                int o = i * 8;
                m[i] = ((ulong)block[o])
                    | ((ulong)block[o + 1] << 8)
                    | ((ulong)block[o + 2] << 16)
                    | ((ulong)block[o + 3] << 24)
                    | ((ulong)block[o + 4] << 32)
                    | ((ulong)block[o + 5] << 40)
                    | ((ulong)block[o + 6] << 48)
                    | ((ulong)block[o + 7] << 56);
            }

            ulong[] v = new ulong[16];
            for (int i = 0; i < 8; i++) {
                v[i] = h[i];
                v[i + 8] = Blake2bIv[i];
            }
            v[12] ^= t0;
            v[13] ^= t1;
            if (last) {
                v[14] = ~v[14];
            }

            for (int r = 0; r < 12; r++) {
                Blake2bG(v, 0, 4,  8, 12, m[Blake2bSigma[r,  0]], m[Blake2bSigma[r,  1]]);
                Blake2bG(v, 1, 5,  9, 13, m[Blake2bSigma[r,  2]], m[Blake2bSigma[r,  3]]);
                Blake2bG(v, 2, 6, 10, 14, m[Blake2bSigma[r,  4]], m[Blake2bSigma[r,  5]]);
                Blake2bG(v, 3, 7, 11, 15, m[Blake2bSigma[r,  6]], m[Blake2bSigma[r,  7]]);
                Blake2bG(v, 0, 5, 10, 15, m[Blake2bSigma[r,  8]], m[Blake2bSigma[r,  9]]);
                Blake2bG(v, 1, 6, 11, 12, m[Blake2bSigma[r, 10]], m[Blake2bSigma[r, 11]]);
                Blake2bG(v, 2, 7,  8, 13, m[Blake2bSigma[r, 12]], m[Blake2bSigma[r, 13]]);
                Blake2bG(v, 3, 4,  9, 14, m[Blake2bSigma[r, 14]], m[Blake2bSigma[r, 15]]);
            }

            for (int i = 0; i < 8; i++) {
                h[i] ^= v[i] ^ v[i + 8];
            }
        }

        public static byte[] Blake2b512(byte[] data) {
            ulong[] h = new ulong[8];
            Array.Copy(Blake2bIv, h, 8);
            h[0] ^= 0x01010040UL; // fanout=1, depth=1, key_len=0, digest_len=64

            byte[] block = new byte[128];
            ulong t0 = 0;
            ulong t1 = 0;

            if (data.Length == 0) {
                Blake2bCompress(h, block, 0, 0, true);
            } else {
                int offset = 0;
                while (data.Length - offset > 128) {
                    Buffer.BlockCopy(data, offset, block, 0, 128);
                    unchecked {
                        t0 += 128;
                        if (t0 < 128) {
                            t1 += 1;
                        }
                    }
                    Blake2bCompress(h, block, t0, t1, false);
                    offset += 128;
                }
                int rem = data.Length - offset;
                Array.Clear(block, 0, 128);
                Buffer.BlockCopy(data, offset, block, 0, rem);
                unchecked {
                    t0 += (ulong)rem;
                    if (t0 < (ulong)rem) {
                        t1 += 1;
                    }
                }
                Blake2bCompress(h, block, t0, t1, true);
            }

            byte[] digest = new byte[64];
            for (int i = 0; i < 8; i++) {
                ulong w = h[i];
                int o = i * 8;
                digest[o]     = (byte)(w);
                digest[o + 1] = (byte)(w >> 8);
                digest[o + 2] = (byte)(w >> 16);
                digest[o + 3] = (byte)(w >> 24);
                digest[o + 4] = (byte)(w >> 32);
                digest[o + 5] = (byte)(w >> 40);
                digest[o + 6] = (byte)(w >> 48);
                digest[o + 7] = (byte)(w >> 56);
            }
            return digest;
        }

        private static bool DecodePoint(byte[] src, int offset, out Point pt) {
            pt = Neutral;
            byte[] buf = new byte[33];
            Buffer.BlockCopy(src, offset, buf, 0, 32);
            int sign = (buf[31] >> 7) & 1;
            buf[31] &= 0x7F;
            BigInteger y = new BigInteger(buf);
            if (y >= P) {
                return false;
            }

            BigInteger y2 = ModP(y * y);
            BigInteger u = ModP(y2 - BigInteger.One);
            BigInteger v = ModP(D * y2 + BigInteger.One);
            BigInteger x2 = ModP(u * BigInteger.ModPow(v, P - 2, P));

            BigInteger x;
            if (x2.IsZero) {
                if (sign == 1) {
                    return false;
                }
                x = BigInteger.Zero;
            } else {
                x = BigInteger.ModPow(x2, (P + 3) / 8, P);
                if (ModP(x * x) != x2) {
                    x = ModP(x * SqrtM1);
                    if (ModP(x * x) != x2) {
                        return false;
                    }
                }
                if ((x.IsEven ? 0 : 1) != sign) {
                    x = P - x;
                }
            }

            pt = new Point(x, y, BigInteger.One, ModP(x * y));
            return true;
        }

        private static Point Add(Point p1, Point p2) {
            BigInteger a = ModP((p1.Y - p1.X) * (p2.Y - p2.X));
            BigInteger b = ModP((p1.Y + p1.X) * (p2.Y + p2.X));
            BigInteger c = ModP(p1.T * D2 * p2.T);
            BigInteger d = ModP(p1.Z * 2 * p2.Z);
            BigInteger e = ModP(b - a);
            BigInteger f = ModP(d - c);
            BigInteger g = ModP(d + c);
            BigInteger h = ModP(b + a);
            return new Point(ModP(e * f), ModP(g * h), ModP(f * g), ModP(e * h));
        }

        private static Point ScalarMul(Point p, BigInteger s) {
            Point r = Neutral;
            Point q = p;
            while (s > BigInteger.Zero) {
                if (!s.IsEven) {
                    r = Add(r, q);
                }
                q = Add(q, q);
                s >>= 1;
            }
            return r;
        }

        private static bool VerifyEd25519(byte[] pubKey, byte[] sig, byte[] msg) {
            if (pubKey.Length != 32 || sig.Length != 64) {
                return false;
            }
            Point a;
            Point r;
            if (!DecodePoint(pubKey, 0, out a)) {
                return false;
            }
            if (!DecodePoint(sig, 0, out r)) {
                return false;
            }
            BigInteger s = FromLittleEndianUnsigned(sig, 32, 32);
            if (s >= L) {
                return false;
            }

            byte[] hInput = new byte[64 + msg.Length];
            Buffer.BlockCopy(sig, 0, hInput, 0, 32);
            Buffer.BlockCopy(pubKey, 0, hInput, 32, 32);
            Buffer.BlockCopy(msg, 0, hInput, 64, msg.Length);

            byte[] hBytes;
            using (SHA512 sha = SHA512.Create()) {
                hBytes = sha.ComputeHash(hInput);
            }
            BigInteger k = FromLittleEndianUnsigned(hBytes, 0, 64) % L;

            Point lhs = ScalarMul(BasePoint, s);
            Point rhs = Add(r, ScalarMul(a, k));
            return ModP(lhs.X * rhs.Z - rhs.X * lhs.Z).IsZero
                && ModP(lhs.Y * rhs.Z - rhs.Y * lhs.Z).IsZero;
        }

        public static void Verify(byte[] message, string signatureText, string publicKeyText) {
            if (string.IsNullOrWhiteSpace(publicKeyText)) {
                throw new InvalidDataException("No release public key configured; refusing to install without signature verification.");
            }
            string pkLine = null;
            string[] pkLines = publicKeyText.Replace("\r\n", "\n").Split('\n');
            for (int i = 0; i < pkLines.Length; i++) {
                string line = pkLines[i].Trim();
                if (line.Length == 0 || line.StartsWith("untrusted comment:", StringComparison.Ordinal)) {
                    continue;
                }
                pkLine = line;
                break;
            }
            if (pkLine == null) {
                throw new InvalidDataException("Invalid release public key.");
            }

            byte[] pkBox;
            try {
                pkBox = Convert.FromBase64String(pkLine);
            } catch (FormatException) {
                throw new InvalidDataException("Invalid base64 in release public key.");
            }
            if (pkBox.Length != 42 || pkBox[0] != 0x45 || pkBox[1] != 0x64) {
                throw new InvalidDataException("Invalid minisign public key format.");
            }
            byte[] pubKey = new byte[32];
            Buffer.BlockCopy(pkBox, 10, pubKey, 0, 32);

            if (string.IsNullOrWhiteSpace(signatureText)) {
                throw new InvalidDataException("Invalid SHA256SUMS.txt.minisig: empty signature.");
            }
            string[] rawLines = signatureText.Replace("\r\n", "\n").Split('\n');
            int lineCount = rawLines.Length;
            while (lineCount > 0 && rawLines[lineCount - 1].Length == 0) {
                lineCount--;
            }
            if (lineCount != 4) {
                throw new InvalidDataException("Invalid SHA256SUMS.txt.minisig: expected 4 lines.");
            }
            string untrustedLine = rawLines[0].TrimEnd('\r');
            string sigLine = rawLines[1].Trim();
            string trustedLine = rawLines[2].TrimEnd('\r');
            string globalSigLine = rawLines[3].Trim();

            if (!untrustedLine.StartsWith("untrusted comment:", StringComparison.Ordinal)) {
                throw new InvalidDataException("Invalid SHA256SUMS.txt.minisig: missing untrusted comment.");
            }
            if (!(trustedLine.StartsWith("trusted comment: ", StringComparison.Ordinal)
                || trustedLine.StartsWith("trusted comment:\t", StringComparison.Ordinal))) {
                throw new InvalidDataException("Invalid SHA256SUMS.txt.minisig: missing trusted comment.");
            }

            byte[] sigBox;
            byte[] globalSig;
            try {
                sigBox = Convert.FromBase64String(sigLine);
                globalSig = Convert.FromBase64String(globalSigLine);
            } catch (FormatException) {
                throw new InvalidDataException("Invalid base64 in SHA256SUMS.txt.minisig.");
            }
            if (sigBox.Length != 74 || globalSig.Length != 64) {
                throw new InvalidDataException("Invalid signature length in SHA256SUMS.txt.minisig.");
            }
            if (sigBox[0] == 0x45 && sigBox[1] == 0x64) {
                throw new InvalidDataException("SHA256SUMS.txt.minisig uses a legacy non-prehashed signature; refusing to install.");
            }
            if (sigBox[0] != 0x45 || sigBox[1] != 0x44) {
                throw new InvalidDataException("Unsupported signature algorithm in SHA256SUMS.txt.minisig.");
            }
            for (int i = 0; i < 8; i++) {
                if (sigBox[2 + i] != pkBox[2 + i]) {
                    throw new InvalidDataException("SHA256SUMS.txt.minisig key ID does not match the release public key; refusing to install.");
                }
            }

            byte[] sigBytes = new byte[64];
            Buffer.BlockCopy(sigBox, 10, sigBytes, 0, 64);

            byte[] digest = Blake2b512(message);
            if (!VerifyEd25519(pubKey, sigBytes, digest)) {
                throw new InvalidDataException("SHA256SUMS.txt.minisig does not match SHA256SUMS.txt; refusing to install.");
            }

            byte[] commentBytes = Encoding.UTF8.GetBytes(trustedLine.Substring(17));
            byte[] globalMsg = new byte[64 + commentBytes.Length];
            Buffer.BlockCopy(sigBytes, 0, globalMsg, 0, 64);
            Buffer.BlockCopy(commentBytes, 0, globalMsg, 64, commentBytes.Length);
            if (!VerifyEd25519(pubKey, globalSig, globalMsg)) {
                throw new InvalidDataException("SHA256SUMS.txt.minisig trusted comment signature is invalid; refusing to install.");
            }
        }
    }
}
'@
}

function Get-UserPath {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    try {
        # Read the raw value so %VARIABLES% are preserved when writing it back.
        return [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally {
        $key.Close()
    }
}

function Set-UserPath([string]$Value) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $key.SetValue('Path', $Value, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally {
        $key.Close()
    }
    # Setting any user variable through .NET broadcasts WM_SETTINGCHANGE, so
    # Explorer and new terminals pick up the new PATH without signing out.
    [Environment]::SetEnvironmentVariable('VINK_INSTALLER_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('VINK_INSTALLER_REFRESH', $null, 'User')
}

function Test-SamePath([string]$A, [string]$B) {
    $expanded = [Environment]::ExpandEnvironmentVariables($A).TrimEnd('\')
    return $expanded -ieq $B.TrimEnd('\')
}

function Add-ToUserPath([string]$Dir) {
    $entries = @((Get-UserPath) -split ';' | Where-Object { $_ })
    if ($entries | Where-Object { Test-SamePath $_ $Dir }) {
        return $false
    }
    Set-UserPath (($entries + $Dir) -join ';')
    return $true
}

function Remove-FromUserPath([string]$Dir) {
    $entries = @((Get-UserPath) -split ';' | Where-Object { $_ })
    $kept = @($entries | Where-Object { -not (Test-SamePath $_ $Dir) })
    if ($kept.Count -eq $entries.Count) {
        return $false
    }
    Set-UserPath ($kept -join ';')
    return $true
}

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    return ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-AutostartTargets {
    # Standard autostart: a Scheduled Task of this account that starts the
    # vinkw.exe next to the vink.exe that registered it.
    $taskName = "vink-child-agent-$([Security.Principal.WindowsIdentity]::GetCurrent().User.Value)"
    $task = Get-ScheduledTask -TaskPath '\' -TaskName $taskName -ErrorAction SilentlyContinue
    if ($task) {
        [pscustomobject]@{ Launcher = $taskName; Exe = (Join-Path (Split-Path -Parent $task.Actions[0].Execute.Trim('"')) 'vink.exe') }
    }
    # From 0.1.0-alpha.10 to alpha.15 it was a Run entry.
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    # Read the property only when the entry exists: strict mode makes it an error otherwise.
    $run = Get-ItemProperty -LiteralPath $runKey -Name 'vink-child-agent' -ErrorAction SilentlyContinue
    if ($run -and $run.'vink-child-agent' -match '^"([^"]+)"') {
        [pscustomobject]@{ Launcher = "$runKey\vink-child-agent"; Exe = (Join-Path (Split-Path -Parent $Matches[1]) 'vink.exe') }
    }
    # Older launchers embed the path of the vink.exe that registered them.
    $launchers = @(
        (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Startup\vink-child-agent.vbs'),
        (Join-Path $env:LOCALAPPDATA 'vink\vink-child-agent.vbs')
    )
    foreach ($launcher in $launchers) {
        if (Test-Path -LiteralPath $launcher) {
            $match = Select-String -LiteralPath $launcher -Pattern '"""([^"]+\.exe)""' | Select-Object -First 1
            if ($match) {
                [pscustomobject]@{ Launcher = $launcher; Exe = $match.Matches[0].Groups[1].Value }
            }
        }
    }
    # Elevated autostart runs a protected copy in Program Files and records
    # which user installation registered it.
    $marker = Join-Path (Get-ElevatedDir) 'installed-from.txt'
    if (Test-Path -LiteralPath $marker) {
        [pscustomobject]@{ Launcher = $marker; Exe = (Get-Content -LiteralPath $marker -Raw).Trim() }
    }
}

function Get-ElevatedDir {
    $root = if ($env:ProgramW6432) { $env:ProgramW6432 } else { $env:ProgramFiles }
    return Join-Path $root 'vink'
}

function Get-ElevatedVersion {
    $elevatedExe = Join-Path (Get-ElevatedDir) 'vink.exe'
    if (Test-Path -LiteralPath $elevatedExe) {
        return (& $elevatedExe --version)
    }
    return $null
}

function Move-Aside([string]$Path) {
    # A running .exe cannot be overwritten, but it can be renamed.
    $backup = "$Path$OldSuffix"
    if (Test-Path -LiteralPath $backup) {
        try { Remove-Item -LiteralPath $backup -Force } catch { $backup = "$Path$OldSuffix.$PID" }
    }
    Move-Item -LiteralPath $Path -Destination $backup -Force
    return $backup
}

function Get-ExpectedHash([string]$ChecksumsText, [string]$FileName) {
    $lines = $ChecksumsText.Replace("`r`n", "`n").Split("`n")
    foreach ($line in $lines) {
        $trimmed = $line.Trim()
        if (-not $trimmed) { continue }
        $parts = @($trimmed -split '\s+')
        if ($parts.Count -eq 2 -and $parts[0] -match '^[0-9a-fA-F]{64}$' -and $parts[1].TrimStart('*') -ceq $FileName) {
            return $parts[0].ToLowerInvariant()
        }
    }
    return $null
}

# Extracts the archive and returns the relative path of each file. Refuses
# entries that would land outside the folder, as `vink update` does.
function Expand-ReleaseArchive([string]$ArchivePath, [string]$StagingDir) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    New-Item -ItemType Directory -Path $StagingDir -Force | Out-Null
    $stagingFull = [IO.Path]::GetFullPath($StagingDir).TrimEnd('\') + '\'
    $zip = [IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        foreach ($entry in $zip.Entries) {
            $rawName = $entry.FullName
            $normalized = $rawName.Replace('\', '/')
            if ($normalized.StartsWith('/')) {
                throw "Refusing unsafe path in release archive: $rawName"
            }
            $segments = @($normalized.Split('/') | Where-Object { $_ -and $_ -ne '.' })
            foreach ($seg in $segments) {
                if ($seg -eq '..' -or $seg.Contains(':')) {
                    throw "Refusing unsafe path in release archive: $rawName"
                }
            }
            if ($rawName.EndsWith('/') -or $rawName.EndsWith('\') -or $segments.Count -eq 0) {
                continue
            }
            $relPath = $segments -join '\'
            $dest = [IO.Path]::GetFullPath((Join-Path $StagingDir $relPath))
            if (-not $dest.StartsWith($stagingFull, [StringComparison]::OrdinalIgnoreCase)) {
                throw "Refusing unsafe path in release archive: $rawName"
            }
            New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true)
            $relPath
        }
    } finally {
        $zip.Dispose()
    }
}

function Select-Release {
    $headers = @{ Accept = 'application/vnd.github+json'; 'X-GitHub-Api-Version' = '2022-11-28' }
    if ($Version) {
        $tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
        return Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/tags/$tag" -Headers $headers -UseBasicParsing
    }
    # GitHub lists releases newest first; /releases/latest skips prereleases.
    # Assign first: Invoke-RestMethod writes a JSON array to the pipeline as a
    # single object, so piping it directly would filter the whole array at once.
    $all = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases?per_page=50" -Headers $headers -UseBasicParsing
    $releases = @($all | Where-Object { -not $_.draft })
    $stable = @($releases | Where-Object { -not $_.prerelease })
    if (-not $Prerelease -and $stable.Count -gt 0) {
        return $stable[0]
    }
    if ($releases.Count -eq 0) {
        throw "No releases of vink were found in $Repo."
    }
    if (-not $Prerelease) {
        Write-Host "No stable release yet; installing the newest prerelease." -ForegroundColor Yellow
    }
    return $releases[0]
}

function Resolve-ReleaseSources {
    if ($SourceDir) {
        if (-not (Test-Path -LiteralPath $SourceDir -PathType Container)) {
            throw "Source directory does not exist: $SourceDir"
        }
        $resolvedSource = (Resolve-Path -LiteralPath $SourceDir).Path
        if ($Version) {
            $tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
            $archiveName = "vink-$tag-windows-x64.zip"
        } else {
            $zips = @(Get-ChildItem -LiteralPath $resolvedSource -Filter 'vink-*-windows-x64.zip' -File)
            if ($zips.Count -eq 0) {
                throw "No vink-*-windows-x64.zip archive found in $resolvedSource."
            }
            if ($zips.Count -gt 1) {
                throw "Multiple release archives found in $resolvedSource; pass -Version <tag> to pick one."
            }
            $archiveName = $zips[0].Name
            $tag = $archiveName.Substring(5, $archiveName.Length - 5 - '-windows-x64.zip'.Length)
        }
        $archivePath = Join-Path $resolvedSource $archiveName
        $sumsPath = Join-Path $resolvedSource $ChecksumsAsset
        $sigPath = Join-Path $resolvedSource $ChecksumsSignatureAsset
        if (-not (Test-Path -LiteralPath $archivePath -PathType Leaf)) { throw "Release $tag has no $archiveName in $resolvedSource." }
        if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) { throw "Release $tag has no $ChecksumsAsset; refusing to install an unverified release." }
        if (-not (Test-Path -LiteralPath $sigPath -PathType Leaf)) {
            throw "Release $tag $UnsignedRelease"
        }
        return [pscustomobject]@{
            IsLocal     = $true
            Tag         = $tag
            ArchiveName = $archiveName
            Archive     = $archivePath
            Sums        = $sumsPath
            Sig         = $sigPath
        }
    }

    Write-Step 'Finding the release'
    $release = Select-Release
    $tag = $release.tag_name
    $archiveName = "vink-$tag-windows-x64.zip"
    $archiveAsset = $release.assets | Where-Object { $_.name -eq $archiveName } | Select-Object -First 1
    $sumsAsset = $release.assets | Where-Object { $_.name -eq $ChecksumsAsset } | Select-Object -First 1
    $sigAsset = $release.assets | Where-Object { $_.name -eq $ChecksumsSignatureAsset } | Select-Object -First 1
    if (-not $archiveAsset) { throw "Release $tag has no $archiveName asset." }
    if (-not $sumsAsset) { throw "Release $tag has no $ChecksumsAsset; refusing to install an unverified download. Try a newer release." }
    if (-not $sigAsset) {
        throw "Release $tag $UnsignedRelease"
    }
    return [pscustomobject]@{
        IsLocal     = $false
        Tag         = $tag
        ArchiveName = $archiveName
        Archive     = $archiveAsset.browser_download_url
        Sums        = $sumsAsset.browser_download_url
        Sig         = $sigAsset.browser_download_url
    }
}

function Copy-OrDownload([bool]$IsLocal, [string]$Source, [string]$Dest) {
    if ($IsLocal) {
        Copy-Item -LiteralPath $Source -Destination $Dest -Force
    } else {
        Invoke-WebRequest -Uri $Source -OutFile $Dest -UseBasicParsing
    }
}

function Install-Vink {
    if ([Environment]::Is64BitOperatingSystem -eq $false) {
        throw 'vink requires 64-bit Windows.'
    }
    $trustedKey = $ReleasePublicKey
    if ($PublicKey) {
        Write-Host 'Trusting the key passed with -PublicKey instead of the official vink release key.' -ForegroundColor Yellow
        $trustedKey = $PublicKey
    }

    $hadInstall = Test-Path -LiteralPath (Join-Path $InstallDir 'vink.exe')
    $sources = Resolve-ReleaseSources
    $tag = $sources.Tag
    $archiveName = $sources.ArchiveName

    Initialize-MinisignVerifier

    $work = Join-Path ([IO.Path]::GetTempPath()) "vink-install-$PID-$([IO.Path]::GetRandomFileName())"
    New-Item -ItemType Directory -Path $work | Out-Null
    try {
        $sums = Join-Path $work $ChecksumsAsset
        $sig = Join-Path $work $ChecksumsSignatureAsset
        $archive = Join-Path $work $archiveName

        # Verify the signed checksums before downloading the archive or touching $InstallDir.
        Write-Step "Fetching checksums and signature for vink $tag"
        Copy-OrDownload $sources.IsLocal $sources.Sums $sums
        Copy-OrDownload $sources.IsLocal $sources.Sig $sig

        Write-Step 'Verifying the release signature'
        $sumsBytes = [IO.File]::ReadAllBytes($sums)
        $sigText = [IO.File]::ReadAllText($sig, [Text.Encoding]::UTF8)
        [Vink.ReleaseVerifier.Minisign]::Verify($sumsBytes, $sigText, $trustedKey)

        $sumsText = [Text.Encoding]::UTF8.GetString($sumsBytes)
        $expected = Get-ExpectedHash $sumsText $archiveName
        if (-not $expected) { throw "$ChecksumsAsset has no entry for $archiveName." }

        Write-Step "Fetching vink $tag"
        Copy-OrDownload $sources.IsLocal $sources.Archive $archive

        Write-Step 'Verifying the SHA-256 checksum'
        $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) { throw "Checksum mismatch for ${archiveName}: expected $expected, got $actual." }

        $staging = Join-Path $work 'staging'
        $files = @(Expand-ReleaseArchive $archive $staging)
        if (-not (Test-Path -LiteralPath (Join-Path $staging 'vink.exe'))) { throw 'The release archive does not contain vink.exe.' }

        Write-Step "Installing to $InstallDir"
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        $applied = New-Object System.Collections.Generic.List[object]
        try {
            foreach ($relative in $files) {
                $dest = Join-Path $InstallDir $relative
                New-Item -ItemType Directory -Path (Split-Path -Parent $dest) -Force | Out-Null
                $backup = $null
                if (Test-Path -LiteralPath $dest) {
                    $backup = Move-Aside $dest
                }
                $applied.Add([pscustomobject]@{ Dest = $dest; Backup = $backup })
                Copy-Item -LiteralPath (Join-Path $staging $relative) -Destination $dest
            }
        } catch {
            # Put the previous files back, so a failed copy does not leave a mix of versions.
            for ($i = $applied.Count - 1; $i -ge 0; $i--) {
                $item = $applied[$i]
                Remove-Item -LiteralPath $item.Dest -Force -ErrorAction SilentlyContinue
                if ($item.Backup) {
                    try {
                        Move-Item -LiteralPath $item.Backup -Destination $item.Dest -Force
                    } catch {
                        Write-Warning "Could not restore $($item.Dest); its previous version is in $($item.Backup)."
                    }
                }
            }
            throw
        }
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }

    $userProfiles = Join-Path $env:APPDATA 'vink\profiles'
    New-Item -ItemType Directory -Path $userProfiles -Force | Out-Null
    Get-ChildItem -LiteralPath (Join-Path $InstallDir 'profiles') -Filter '*.toml' -ErrorAction SilentlyContinue | ForEach-Object {
        $dest = Join-Path $userProfiles $_.Name
        if (-not (Test-Path -LiteralPath $dest)) {
            Copy-Item -LiteralPath $_.FullName -Destination $dest
            Write-Host "    Added example profile $dest"
        }
    }

    if (-not $NoPath) {
        if (Add-ToUserPath $InstallDir) {
            Write-Step 'Added vink to your user PATH'
        }
        if (-not (($env:Path -split ';') | Where-Object { $_ -and (Test-SamePath $_ $InstallDir) })) {
            $env:Path = "$env:Path;$InstallDir"
        }
    }

    $exe = Join-Path $InstallDir 'vink.exe'
    $installed = & $exe --version
    Write-Host ''
    Write-Host "Installed $installed to $InstallDir" -ForegroundColor Green
    Write-Host "Edit your profiles in $userProfiles"

    $stale = @(Get-AutostartTargets | Where-Object { -not (Test-SamePath $_.Exe $exe) })
    if ($stale.Count -gt 0) {
        Write-Host ''
        Write-Host 'Your vink autostart still points to another vink.exe:' -ForegroundColor Yellow
        $stale | ForEach-Object { Write-Host "    $($_.Exe)" }
        Write-Host 'Register it again with the installed version (--elevated asks Windows for administrator approval):'
        Write-Host '    vink autostart install --elevated'
    } elseif ((Get-ElevatedVersion) -and (Get-ElevatedVersion) -ne $installed) {
        Write-Host ''
        Write-Host "The elevated agent in $(Get-ElevatedDir) still runs $(Get-ElevatedVersion)." -ForegroundColor Yellow
        Write-Host 'Update it (Windows asks for administrator approval):'
        Write-Host '    vink autostart install --elevated'
    } elseif (-not (Get-AutostartTargets)) {
        Write-Host ''
        Write-Host 'Next steps (see the README for details):'
        Write-Host '    vink init                  # one UAC prompt; add --elevated for admin apps'
    }
    if ($hadInstall) {
        Write-Host ''
        Write-Host 'If a vink session was running, restart it with `vink shutdown` and `vink up` to use the new version.'
        Write-Host 'Next time, `vink update --restart` does this for you.'
    }
    if (-not $NoPath) {
        Write-Host ''
        Write-Host 'Open a new terminal to use `vink` from any folder.'
    }
}

function Uninstall-Vink {
    $exe = Join-Path $InstallDir 'vink.exe'
    if (Test-Path -LiteralPath $exe) {
        Write-Step 'Stopping vink'
        & $exe shutdown | Out-Null

        # Autostart is registered per user, not per install: only remove it
        # when it launches the vink.exe being uninstalled.
        $targets = @(Get-AutostartTargets)
        if (@($targets | Where-Object { Test-SamePath $_.Exe $exe }).Count -gt 0) {
            $status = & $exe autostart status | ConvertFrom-Json
            if ($status.elevated_task_installed -and -not (Test-Administrator)) {
                throw 'The elevated vink autostart task is installed. Run the uninstall from an administrator PowerShell so it can be removed.'
            }
            Write-Step 'Removing autostart'
            & $exe autostart remove | Out-Null
        } elseif ($targets.Count -gt 0) {
            Write-Host "    Autostart launches another vink.exe ($($targets[0].Exe)); left unchanged."
        }
    }

    if (Remove-FromUserPath $InstallDir) {
        Write-Step 'Removed vink from your user PATH'
    }

    if (Test-Path -LiteralPath $InstallDir) {
        Write-Step "Deleting $InstallDir"
        try {
            Remove-Item -LiteralPath $InstallDir -Recurse -Force
        } catch {
            throw "Could not delete $InstallDir. Close any running vink processes (such as an MCP client using ``vink mcp``) and run the uninstall again."
        }
    }
    Write-Host ''
    Write-Host 'vink was uninstalled.' -ForegroundColor Green
    Write-Host "Your profiles in $(Join-Path $env:APPDATA 'vink') were kept. Delete that folder to remove them."
}

# Windows PowerShell 5.1 may default to TLS 1.0, which GitHub rejects.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

if ($Uninstall) {
    Uninstall-Vink
} else {
    Install-Vink
}
}
