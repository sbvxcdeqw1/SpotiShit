param([switch]$Background, [string]$OwnerJob, [switch]$SkipKeyPage)
$ErrorActionPreference = 'Stop'
$soloist = Join-Path $PSScriptRoot 'soloist\soloist.exe'
if (-not (Test-Path -LiteralPath $soloist -PathType Leaf)) {
    if (-not $Background) { Start-Process 'https://developer.spotify.com/personal/documentation/soloist/reference/downloads-and-updates' }
    throw 'Put the official Windows soloist.exe in the soloist folder alongside this script.'
}
if ($OwnerJob) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

public static class PsstSoloistOwner {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr OpenJobObject(uint access, bool inherit, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool member);
    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    public static void Join(string name, IntPtr process) {
        IntPtr job = OpenJobObject(5, false, name);
        if (job == IntPtr.Zero) throw new Win32Exception();
        try {
            bool member;
            if (!IsProcessInJob(process, job, out member)) throw new Win32Exception();
            if (!member && !AssignProcessToJobObject(job, process)) throw new Win32Exception();
        } finally {
            CloseHandle(job);
        }
    }
}
'@
    # Join before starting Soloist. Windows puts the child in the same job automatically.
    [PsstSoloistOwner]::Join($OwnerJob, [Diagnostics.Process]::GetCurrentProcess().Handle)
}
$data = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Psst\soloist'
New-Item -ItemType Directory -Force -Path $data | Out-Null
$keyPath = Join-Path $data 'key.dpapi'
if ($PSVersionTable.PSEdition -eq 'Desktop') {
    Add-Type -AssemblyName System.Security
} else {
    Add-Type -AssemblyName System.Security.Cryptography.ProtectedData
}
if (Test-Path -LiteralPath $keyPath) {
    $protected = [Convert]::FromBase64String((Get-Content -LiteralPath $keyPath -Raw).Trim())
    $bytes = [Security.Cryptography.ProtectedData]::Unprotect($protected, $null, 'CurrentUser')
    try { $plain = [Text.Encoding]::UTF8.GetString($bytes) }
    finally { [Array]::Clear($bytes, 0, $bytes.Length) }
} else {
    if ($Background) { throw 'Spotify Soloist has not been configured.' }
    if (-not $SkipKeyPage) { Start-Process 'https://developer.spotify.com/dashboard/soloist' }
    $key = Read-Host 'Paste your Spotify Soloist API Key here (hidden)' -AsSecureString
    if ($key.Length -eq 0) { throw 'A Spotify Soloist API key is required.' }
    $buffer = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($key)
    try { $plain = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($buffer) }
    finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($buffer) }
}
$state = Join-Path $data 'ws.port'
if (Test-Path -LiteralPath $state) {
    $port = 0
    if ([int]::TryParse((Get-Content -LiteralPath $state -Raw).Trim(), [ref]$port) -and $port -gt 0 -and $port -le 65535) {
        $socket = [System.Net.Sockets.TcpClient]::new()
        try {
            $probe = $socket.ConnectAsync('127.0.0.1', $port)
            if ($probe.Wait(500) -and $socket.Connected) {
                if ($OwnerJob) {
                    $daemonId = 0
                    $pidFile = Join-Path $data 'soloist.pid'
                    if (-not (Test-Path -LiteralPath $pidFile) -or
                        -not [int]::TryParse((Get-Content -LiteralPath $pidFile -Raw).Trim(), [ref]$daemonId)) {
                        throw 'Could not verify the running SpotiShit Soloist process.'
                    }
                    $daemon = Get-Process -Id $daemonId
                    if ($daemon.Path -ne $soloist) {
                        throw 'The playback port does not belong to SpotiShit Soloist.'
                    }
                    [PsstSoloistOwner]::Join($OwnerJob, $daemon.Handle)
                }
                Write-Host 'SpotiShit Soloist is already running.'
                return
            }
        } catch [System.AggregateException] {
            # A stale port file can remain after an unclean shutdown.
        } finally {
            $socket.Dispose()
        }
    }
}
$settings = [System.Diagnostics.ProcessStartInfo]::new($soloist)
$settings.UseShellExecute = $false
$settings.CreateNoWindow = $true
$settings.Arguments = '--device-name "SpotiShit" --data-dir "' + $data + '" --cache-dir "' + (Join-Path $data 'cache') + '" --ws 127.0.0.1:0'
$encrypted = $null
try {
    if ($plain -match '[^\x21-\x7E]|["\\]') { throw 'Invalid key format. Copy the key directly from Spotify for Developers.' }
    if (-not (Test-Path -LiteralPath $keyPath)) {
        $bytes = [Text.Encoding]::UTF8.GetBytes($plain)
        try { $encrypted = [Security.Cryptography.ProtectedData]::Protect($bytes, $null, 'CurrentUser') }
        finally { [Array]::Clear($bytes, 0, $bytes.Length) }
    }
    $settings.Arguments += ' --api-key ' + $plain
    $process = [System.Diagnostics.Process]::Start($settings)
} finally {
    $plain = $null
    $settings.Arguments = ''
}
if ($process.WaitForExit(2000)) {
    if ($process.ExitCode -eq 10) { throw 'Spotify Soloist build expired. Download a new version from Spotify for Developers.' }
    throw ('Spotify Soloist failed to start (exit code ' + $process.ExitCode + '). Check the key and data folder.')
}
if ($encrypted) { [Convert]::ToBase64String($encrypted) | Set-Content -LiteralPath $keyPath -Encoding ascii }
Write-Host 'In the official Spotify app, open Devices and select SpotiShit. Then click a track in SpotiShit.'
