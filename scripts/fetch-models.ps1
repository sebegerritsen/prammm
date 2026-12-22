# Downloads what Prammm needs besides its own exe files, skipping what is already there:
#   - llama.cpp's llama-server (Vulkan build) into <Dest>\llama, for summaries
#   - Qwen3.5-4B (Q4_K_M, about 2.7 GB) for summaries
#   - Parakeet TDT 0.6B v3 (int8, about 0.7 GB) and Silero VAD for transcription
# Models go to %LOCALAPPDATA%\prammm\models. Downloads resume when run again.
param(
    # Where prammm.exe is installed.
    [string]$Dest = (Join-Path $env:LOCALAPPDATA 'Programs\prammm'),
    # Download the latest llama-server even when one is installed.
    [switch]$UpdateLlama,
    # Leave this window open at the end (the installer runs it in its own window).
    [switch]$Pause
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with it on
# Prammm used to be called Scribe: move its folders (models, audio, settings) to the new names
# first, so nothing is downloaded again. Prammm itself does the same when it starts.
foreach ($base in $env:LOCALAPPDATA, $env:APPDATA) {
    $old = Join-Path $base 'scribe'
    $new = Join-Path $base 'prammm'
    if ((Test-Path $old) -and -not (Test-Path $new)) {
        try { Move-Item $old $new } catch { Write-Host "Could not move $old to ${new}: $_" }
    }
}
$models = Join-Path $env:LOCALAPPDATA 'prammm\models'
$llamaDir = Join-Path $Dest 'llama'
$asrBase = 'https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models'
New-Item -ItemType Directory -Force $models | Out-Null

# A file with curl.exe (resumes, retries), checked against an expected SHA-256 when there is one.
function Get-File([string]$Url, [string]$OutFile, [string]$Sha256 = '') {
    curl.exe -L --fail --retry 3 -C - -o "$OutFile.part" $Url
    if ($LASTEXITCODE -ne 0) { throw "Download failed: $Url. Run this again to resume." }
    if ($Sha256 -and (Get-FileHash "$OutFile.part" -Algorithm SHA256).Hash -ne $Sha256.ToUpper()) {
        Remove-Item "$OutFile.part"
        throw "The download of $Url is damaged. Run this again."
    }
    Move-Item "$OutFile.part" $OutFile -Force
}

try {
    # llama.cpp's server: uses the GPU (Intel, AMD or NVIDIA) through Vulkan, or the CPU.
    $server = Join-Path $llamaDir 'llama-server.exe'
    if ($UpdateLlama -or -not (Test-Path $server)) {
        # The newest release with a Windows Vulkan build ("latest" is a release without binaries; the bNNNN builds are pre-releases).
        $releases = Invoke-RestMethod 'https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=30'
        $release = $releases | Where-Object { ($_.assets.name -match '-bin-win-vulkan-x64\.zip$') } | Select-Object -First 1
        if (-not $release) { throw "No recent llama.cpp release has a Windows Vulkan build" }
        $asset = $release.assets | Where-Object { $_.name -match '-bin-win-vulkan-x64\.zip$' } | Select-Object -First 1
        Write-Host "Downloading llama-server $($release.tag_name)..."
        $zip = Join-Path $env:TEMP $asset.name
        $sha = if ($asset.digest -match '^sha256:(.+)$') { $Matches[1] } else { '' }
        Get-File $asset.browser_download_url $zip $sha
        if (Test-Path $llamaDir) { Remove-Item $llamaDir -Recurse -Force }
        Expand-Archive $zip $llamaDir
        Remove-Item $zip
        # Some builds put the files in a subfolder.
        if (-not (Test-Path $server)) {
            $found = Get-ChildItem $llamaDir -Filter llama-server.exe -Recurse | Select-Object -First 1
            if (-not $found) { throw "llama-server.exe is not in $($asset.name)" }
            Get-ChildItem $found.DirectoryName | Move-Item -Destination $llamaDir
        }
        Set-Content (Join-Path $llamaDir 'VERSION') $release.tag_name
    }

    # The summary model. Hugging Face gives the file's SHA-256 in X-Linked-Etag.
    $modelFile = 'Qwen3.5-4B-Q4_K_M.gguf'
    $model = Join-Path $models $modelFile
    if (-not (Test-Path $model)) {
        $url = "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/$modelFile"
        Write-Host "Downloading the summary model ($modelFile, about 2.7 GB)..."
        $etag = curl.exe -sI $url | Select-String -Pattern '^x-linked-etag:\s*"?([0-9a-f]{64})' | Select-Object -First 1
        Get-File $url $model $(if ($etag) { $etag.Matches[0].Groups[1].Value } else { '' })
    }

    # The speech recognition model.
    $parakeet = Join-Path $models 'parakeet-tdt-0.6b-v3'
    if (-not (Test-Path (Join-Path $parakeet 'encoder.int8.onnx'))) {
        Write-Host "Downloading the speech recognition model (Parakeet, about 0.7 GB)..."
        $name = 'sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8'
        $archive = Join-Path $env:TEMP "$name.tar.bz2"
        Get-File "$asrBase/$name.tar.bz2" $archive
        tar.exe -xjf $archive -C $models
        if ($LASTEXITCODE -ne 0) { throw "Cannot unpack $archive" }
        Remove-Item $archive
        if (Test-Path $parakeet) { Remove-Item $parakeet -Recurse -Force }
        Rename-Item (Join-Path $models $name) 'parakeet-tdt-0.6b-v3'
        Remove-Item (Join-Path $parakeet 'test_wavs') -Recurse -Force -ErrorAction SilentlyContinue
    }

    # Voice activity detection, used with Parakeet.
    $vad = Join-Path $models 'silero-vad\silero_vad.onnx'
    if (-not (Test-Path $vad)) {
        New-Item -ItemType Directory -Force (Split-Path $vad) | Out-Null
        Get-File "$asrBase/silero_vad.onnx" $vad
    }
    Write-Host "Prammm's models are ready in $models."
    $code = 0
} catch {
    Write-Host "ERROR: $_" -ForegroundColor Red
    Write-Host "Run the download again from the Start menu: Prammm > Download models."
    $code = 1
}
if ($Pause) { Read-Host 'Press Enter to close' | Out-Null }
exit $code
