<#
Launch one Windows build once and measure its boot.

Starts the exe with standard error captured and polls for its first visible window and the
engine's `amper:first-present` mark (the first frame with the scene, not the placeholder), then
keeps watching for $Settle seconds: a window that stops answering for 5 s is hung, which catches a
game that freezes while it loads. With `AMPER_FRAME_HEARTBEAT` set, the engine prints a presented
frame count every second; a count that stops for 5 s is a frozen picture, even while Windows still
reports the window as responding. -Watch goes on for up to that many seconds after the menu, until the engine
has built every pipeline. Then it screenshots the window and closes it.
Prints one JSON object on standard output. The caller owns profile isolation.
#>
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $OutDir,
    [Parameter(Mandatory)] [string] $Name,
    [string[]] $GameArgs = @(),
    [int] $MaxWait = 90,
    [int] $HangAfter = 60,
    [int] $Settle = 15,
    [int] $Watch = 0
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class BootWin {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    // The process's largest visible top-level window: the game window, not a helper.
    public static IntPtr Largest(uint pid) {
        IntPtr best = IntPtr.Zero; long area = 0;
        EnumWindows((h, l) => {
            uint owner; GetWindowThreadProcessId(h, out owner);
            RECT r;
            if (owner == pid && IsWindowVisible(h) && GetWindowRect(h, out r)) {
                long a = (long)(r.R - r.L) * (r.B - r.T);
                if (a > area) { area = a; best = h; }
            }
            return true;
        }, IntPtr.Zero);
        return best;
    }
}
'@
[void][BootWin]::SetProcessDPIAware()

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$err = Join-Path $OutDir "$Name.stderr.txt"
$out = Join-Path $OutDir "$Name.stdout.txt"
$shot = Join-Path $OutDir "$Name.png"

function Shot([IntPtr] $h) {
    $r = New-Object BootWin+RECT
    if (-not [BootWin]::GetWindowRect($h, [ref] $r)) { return $null }
    $w = $r.R - $r.L; $hgt = $r.B - $r.T
    if ($w -le 0 -or $hgt -le 0) { return $null }
    $bmp = New-Object System.Drawing.Bitmap $w, $hgt
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
    $bmp.Save($shot, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    return $shot
}

function Frames {
    if (-not (Test-Path $err)) { return $null }
    $line = Select-String -Path $err -Pattern '^amper:frames [0-9.]+ms count=([0-9]+)' -ErrorAction SilentlyContinue | Select-Object -Last 1
    if ($line) { return [long]$line.Matches[0].Groups[1].Value }
    return $null
}

function Mark([string] $name) {
    if (-not (Test-Path $err)) { return $null }
    $line = Select-String -Path $err -Pattern "^amper:$name ([0-9.]+)ms" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($line) { return [double]$line.Matches[0].Groups[1].Value / 1000 }
    return $null
}

# A build without `amper:pipelines-ready` has every pipeline once its first scene is there. Its line
# then does not count the materials left.
function AllBuilt {
    if (Mark 'pipelines-ready') { return $true }
    if (-not (Mark 'first-scene')) { return $false }
    return -not (Select-String -Path $err -Pattern '^amper:first-scene .* materials_left=' -Quiet -ErrorAction SilentlyContinue)
}

$wd = Split-Path -Parent $Exe
$sw = [Diagnostics.Stopwatch]::StartNew()
$startArgs = @{ FilePath = $Exe; WorkingDirectory = $wd; PassThru = $true; RedirectStandardError = $err; RedirectStandardOutput = $out }
if ($GameArgs.Count -gt 0) { $startArgs.ArgumentList = $GameArgs }
$p = Start-Process @startArgs

$window = $null; $present = $null; $menu = $null; $exited = $false; $hung = $false
$handle = [IntPtr]::Zero; $stuckSince = $null; $hangCpu = $null; $lastCpu = 0.0; $lastAt = 0.0
$cpuCores = $null; $settled = $false; $frozen = $false; $frames = $null; $framesAt = $null
while ($sw.Elapsed.TotalSeconds -lt $MaxWait) {
    Start-Sleep -Milliseconds 250
    $p.Refresh()
    if ($p.HasExited) { $exited = $true; break }
    $now = $sw.Elapsed.TotalSeconds
    $cpu = $p.TotalProcessorTime.TotalSeconds
    $cpuCores = if ($now -gt $lastAt) { ($cpu - $lastCpu) / ($now - $lastAt) } else { 0 }
    $lastCpu = $cpu; $lastAt = $now
    if (-not $window) {
        # A window counts once it is bigger than an icon: helper windows are tiny.
        $h = [BootWin]::Largest([uint32]$p.Id)
        $r = New-Object BootWin+RECT
        if ($h -ne [IntPtr]::Zero -and [BootWin]::GetWindowRect($h, [ref] $r) -and ($r.R - $r.L) -ge 320) { $window = $now; $handle = $h }
    }
    if (-not $present) { $present = Mark 'first-present' }
    if ($window) {
        # A window that stops answering for 5 s is hung: the main thread is stuck, usually in the driver.
        if (-not $p.Responding) {
            if (-not $stuckSince) { $stuckSince = $now }
            elseif ($now - $stuckSince -ge 5) { $hung = $true; $hangCpu = [math]::Round($cpuCores, 2); break }
        } else { $stuckSince = $null }
    }
    if ($present -and -not $menu) { $menu = $now }
    if ($menu) {
        # A presented frame count that stops for 5 s is a frozen picture. Builds without the
        # heartbeat never print a count, and the check is skipped for them.
        $count = Frames
        if ($null -ne $count) {
            if ($null -eq $frames -or $count -gt $frames) { $frames = $count; $framesAt = $now }
            elseif ($now - $framesAt -ge 5) { $frozen = $true; $hangCpu = [math]::Round($cpuCores, 2); break }
        }
    }
    # Keep watching after the first scene frame: a game that freezes while it loads stops answering.
    if ($menu -and $now -ge $menu + $Settle -and $p.Responding -and ($now -ge $menu + $Watch -or (AllBuilt))) { $settled = $true; break }
    if ($now -ge $HangAfter -and -not $present) { $hung = $true; $hangCpu = [math]::Round($cpuCores, 2); break }
}

$responding = $null; $png = $null
if (-not $exited) {
    $p.Refresh(); $responding = $p.Responding
    $h = [BootWin]::Largest([uint32]$p.Id)
    if ($h -ne [IntPtr]::Zero) { $handle = $h }
    if ($handle -ne [IntPtr]::Zero) {
        [void][BootWin]::SetForegroundWindow($handle); Start-Sleep -Milliseconds 300
        $png = Shot $handle
    }
}

$killed = 'exited'
if (-not $p.HasExited) {
    [void]$p.CloseMainWindow()
    if ($p.WaitForExit(10000)) { $killed = 'closed' }
    else { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue; [void]$p.WaitForExit(10000); $killed = 'forced' }
}
$exitCode = $null
try { $exitCode = $p.ExitCode } catch {}

$errors = @()
if (Test-Path $err) {
    $errors = @(Select-String -Path $err -Pattern '(?i)\b(error|panicked|fatal|thread .* panicked)\b' -ErrorAction SilentlyContinue |
        Select-Object -First 8 | ForEach-Object { $_.Line.Substring(0, [math]::Min(240, $_.Line.Length)) })
}
$adapter = $null
if (Test-Path $err) {
    # The engine's own line. The last one counts: it may start again on another backend.
    $a = Select-String -Path $err -Pattern '^Amper: backend (\w+) ' -ErrorAction SilentlyContinue | Select-Object -Last 1
    if ($a) { $adapter = $a.Matches[0].Groups[1].Value }
}

[pscustomobject]@{
    name = $Name
    window_s = if ($window) { [math]::Round($window, 2) } else { $null }
    menu_s = if ($menu) { [math]::Round($menu, 2) } else { $null }
    settled = $settled
    first_present_s = Mark 'first-present'
    first_scene_s = Mark 'first-scene'
    pipelines_ready_s = Mark 'pipelines-ready'
    responding = $responding
    hung = $hung
    frozen = $frozen
    frames = $frames
    hang_cpu_cores = $hangCpu
    last_cpu_cores = if ($null -ne $cpuCores) { [math]::Round($cpuCores, 2) } else { $null }
    exited_early = $exited
    exit_code = $exitCode
    stop = $killed
    backend_seen = $adapter
    errors = $errors
    screenshot = $png
    stderr = $err
} | ConvertTo-Json -Compress
