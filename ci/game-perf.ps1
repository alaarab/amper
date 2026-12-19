# Windows side of ci/game-perf.sh, started through PowerShell from WSL.
#   -Mode idle:   print the desktop's idle seconds and the names of running game processes.
#   -Mode launch: start one game, wait for its amper:frame-stats line, then stop it.
param(
    [string]$Mode,
    [string]$Names = '',
    [string]$Exe,
    [string]$WorkDir,
    [string]$Log,
    [string]$ProfileDir,
    [string]$Window = '2+10',
    [int]$Timeout = 240,
    [string]$GameArgs = 'W10='
)
$ErrorActionPreference = 'Stop'

if ($Mode -eq 'idle') {
    Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class AmperIdle {
    [StructLayout(LayoutKind.Sequential)]
    struct LastInput { public uint Size; public uint Time; }
    [DllImport("user32.dll")]
    static extern bool GetLastInputInfo(ref LastInput info);
    public static long Seconds() {
        var info = new LastInput();
        info.Size = (uint)Marshal.SizeOf(info);
        if (!GetLastInputInfo(ref info)) { return -1; }
        return (long)unchecked((uint)Environment.TickCount - info.Time) / 1000;
    }
}
'@
    "idle $([AmperIdle]::Seconds())"
    foreach ($name in ($Names -split ',' | Where-Object { $_ })) {
        $running = Get-Process -Name $name -ErrorAction SilentlyContinue
        if ($running) { "running $name" }
    }
    exit 0
}

if ($Mode -ne 'launch') { throw "Unknown mode $Mode" }
$env:AMPER_PROFILE_DIR = $ProfileDir
$env:AMPER_FRAME_STATS = $Window
$env:AMPER_NO_UPDATE = '1'
# The game's arguments arrive as base64 of a JSON array, so no quoting is lost on the way from WSL.
# Windows PowerShell returns an empty JSON array as one element; the pipeline unrolls it to none.
$json = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($GameArgs))
$argv = @(ConvertFrom-Json $json | ForEach-Object { $_ })
$start = @{ FilePath = $Exe; WorkingDirectory = $WorkDir; PassThru = $true; RedirectStandardError = $Log }
if ($argv.Count) { $start.ArgumentList = $argv }
$p = Start-Process @start
$null = $p.Handle # Retain the native handle for ExitCode on Windows PowerShell.
$deadline = (Get-Date).AddSeconds($Timeout)
$seen = $false
while (!$p.HasExited -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 200
    $text = Get-Content -Raw -ErrorAction SilentlyContinue $Log
    if ($text -and $text.Contains('amper:frame-stats ')) { $seen = $true; break }
}
if (!$p.HasExited) {
    $p.Kill()
    $null = $p.WaitForExit(10000)
}
if ($seen) { exit 0 }
exit 1
