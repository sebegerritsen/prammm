# Builds Prammm, installs it for this user and starts it at logon.
# Run from the repo:  powershell -ExecutionPolicy Bypass -File scripts\install.ps1
param(
    # Use the existing release build.
    [switch]$NoBuild,
    # Stop Prammm even while it is recording a call (the recording so far is kept).
    [switch]$Force,
    # Don't download llama-server or the models (scripts\fetch-models.ps1 does it later).
    [switch]$NoModels,
    # Download the latest llama-server even when one is installed.
    [switch]$UpdateLlama
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $env:LOCALAPPDATA 'Programs\prammm'
$audio = Join-Path $env:LOCALAPPDATA 'prammm\audio'
# Prammm used to be called Scribe. Its data moves to the new folders when Prammm first starts.
$oldDest = Join-Path $env:LOCALAPPDATA 'Programs\scribe'
$oldAudio = Join-Path $env:LOCALAPPDATA 'scribe\audio'
$llamaDir = Join-Path $dest 'llama'

# Don't cut a call short.
$recording = Get-ChildItem $audio, $oldAudio -Filter call.json -Recurse -ErrorAction SilentlyContinue |
    Where-Object { (Get-Content $_.FullName -Raw) -match '"status":\s*"recording"' }
if ($recording -and -not $Force -and (Get-Process prammm-tray, scribe-tray -ErrorAction SilentlyContinue)) {
    Write-Host "Prammm is recording a call. Run this again after the call, or add -Force."
    exit 1
}

# Stop the tray, the window, any transcription in progress (it is retried at the next start)
# and the MCP servers Claude started; their exe files are locked while they run.
$running = @(Get-Process prammm-tray, prammm, prammm-ui, scribe-tray, scribe, scribe-ui -ErrorAction SilentlyContinue)
$running += @(Get-Process llama-server -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and ($_.Path.StartsWith($llamaDir, [StringComparison]::OrdinalIgnoreCase) -or
        $_.Path.StartsWith($oldDest, [StringComparison]::OrdinalIgnoreCase)) })
if ($running.Count -gt 0) {
    Write-Host "Stopping the running Prammm..."
    $running | Stop-Process -Force
    Start-Sleep -Seconds 1
}

# Prammm used to be called Scribe: move its folders (models, audio, settings) to the new names
# first, so nothing is downloaded again. Prammm itself does the same when it starts.
foreach ($base in $env:LOCALAPPDATA, $env:APPDATA) {
    $old = Join-Path $base 'scribe'
    $new = Join-Path $base 'prammm'
    if ((Test-Path $old) -and -not (Test-Path $new)) {
        try { Move-Item $old $new } catch { Write-Host "Could not move $old to ${new}: $_" }
    }
}

if (-not $NoBuild) {
    Push-Location $repo
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    } finally { Pop-Location }
}

New-Item -ItemType Directory -Force $dest | Out-Null
# Reuse the old install's llama-server instead of downloading it again.
$oldLlama = Join-Path $oldDest 'llama'
if ((Test-Path $oldLlama) -and -not (Test-Path $llamaDir)) { Move-Item $oldLlama $llamaDir }
foreach ($exe in 'prammm.exe', 'prammm-tray.exe', 'prammm-ui.exe') {
    Copy-Item (Join-Path $repo "target\release\$exe") $dest -Force
}

if (-not $NoModels) {
    $fetch = @{ Dest = $dest }
    if ($UpdateLlama) { $fetch.UpdateLlama = $true }
    & (Join-Path $PSScriptRoot 'fetch-models.ps1') @fetch
    if ($LASTEXITCODE -ne 0) { Write-Host "Some downloads failed; run scripts\fetch-models.ps1 later." }
}

# Let Claude Code and the Claude desktop app read meetings through `prammm mcp`.
& (Join-Path $dest 'prammm.exe') connect-claude
if ($LASTEXITCODE -ne 0) { Write-Host "Claude registration failed; run: $dest\prammm.exe connect-claude" }

# Start at logon (current user only), and no longer start the old Scribe.
Remove-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'Scribe' -ErrorAction SilentlyContinue
if (Test-Path $oldDest) { Remove-Item $oldDest -Recurse -Force -ErrorAction SilentlyContinue }
Set-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name 'Prammm' -Value "`"$dest\prammm-tray.exe`""

Start-Process (Join-Path $dest 'prammm-tray.exe')
Write-Host "Prammm installed in $dest and started. It starts at logon from now on."
Write-Host "Click the tray icon to open the Prammm window."
Write-Host "Command line: $dest\prammm.exe --help"
