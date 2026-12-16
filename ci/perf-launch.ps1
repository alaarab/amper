# Run inside the capture lock. Keep the user's cache outside the temporary
# directory so even an interrupted restore leaves the original recoverable.
param([string]$Mode)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$env:AMPER_PRACTICE_QUIT_AFTER_FRAMES = '1'
Remove-Item Env:AMPER_PRACTICE_MENU_FIRST -ErrorAction SilentlyContinue
if ($Mode -eq 'menu') { $env:AMPER_PRACTICE_MENU_FIRST = '1' }
Remove-Item Env:WGPU_DX12_COMPILER -ErrorAction SilentlyContinue
$env:WGPU_BACKEND = 'dx12'
$cache = Join-Path $env:LOCALAPPDATA 'amper-practice\pipeline-cache\wgpu_pipeline_cache_vulkan_4318_8710.bin'
$backup = "$cache.perf-backup"
$vk = $Mode -in 'cold','warm','menu'
if ($vk) {
    $env:WGPU_BACKEND = 'vulkan'
    if (Test-Path $backup) { throw "Restore $backup before running" }
    if (Test-Path $cache) { Move-Item $cache $backup }
}
try {
    if ($Mode -eq 'warm') { Copy-Item seed.bin $cache }
    $p = Start-Process -FilePath "$PSScriptRoot\practice.exe" -PassThru -RedirectStandardError practice.log
    $null = $p.Handle # Retain the native handle for ExitCode on Windows PowerShell.
    if (!$p.WaitForExit(300000)) {
        $p.Kill()
        $null = $p.WaitForExit(5000)
        throw 'practice timeout after 300 seconds'
    }
    if ($p.ExitCode -ne 0) { Get-Content practice.log; throw "practice exited $($p.ExitCode)" }
    if ($Mode -eq 'cold') { Copy-Item $cache seed.bin -Force }
} finally {
    if ($vk) {
        if (Test-Path $cache) { Remove-Item $cache }
        if (Test-Path $backup) { Move-Item $backup $cache }
    }
}
