#!/bin/bash
# Downloads Prammm's models on macOS, skipping what is already there:
#   - Qwen3.5-4B (Q4_K_M, about 2.7 GB) for summaries
#   - Parakeet TDT 0.6B v3 (int8, about 0.7 GB) and Silero VAD for transcription
# They go to ~/Library/Application Support/prammm/models. Downloads resume when run again.
# Prammm's menu bar app runs this on its first start and from Download models.
# llama-server comes inside Prammm.app, so it is not downloaded here.
set -euo pipefail

models="$HOME/Library/Application Support/prammm/models"
asr_base="https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models"
mkdir -p "$models"

# A file with curl (resumes, retries), checked against an expected SHA-256 when there is one.
get_file() {
    local url="$1" out="$2" sha="${3:-}"
    curl -L --fail --retry 3 -C - -o "$out.part" "$url"
    if [ -n "$sha" ] && [ "$(shasum -a 256 "$out.part" | cut -d' ' -f1)" != "$sha" ]; then
        rm -f "$out.part"
        echo "The download of $url is damaged. Run this again." >&2
        return 1
    fi
    mv -f "$out.part" "$out"
}

fail() {
    echo
    echo "ERROR: the download stopped. Run it again from Prammm's menu: Download models."
    exit 1
}
trap fail ERR

# The summary model. Hugging Face gives the file's SHA-256 in X-Linked-Etag.
model_file="Qwen3.5-4B-Q4_K_M.gguf"
if [ ! -f "$models/$model_file" ]; then
    url="https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/$model_file"
    echo "Downloading the summary model ($model_file, about 2.7 GB)..."
    sha=$( (curl -sIL "$url" | tr -d '\r' | grep -i '^x-linked-etag:' | grep -oE '[0-9a-f]{64}' | head -n 1) || true)
    get_file "$url" "$models/$model_file" "$sha"
fi

# The speech recognition model.
parakeet="$models/parakeet-tdt-0.6b-v3"
if [ ! -f "$parakeet/encoder.int8.onnx" ]; then
    echo "Downloading the speech recognition model (Parakeet, about 0.7 GB)..."
    name="sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8"
    archive="${TMPDIR:-/tmp}/$name.tar.bz2"
    get_file "$asr_base/$name.tar.bz2" "$archive"
    tar -xjf "$archive" -C "$models"
    rm -f "$archive"
    rm -rf "$parakeet"
    mv "$models/$name" "$parakeet"
    rm -rf "$parakeet/test_wavs"
fi

# Voice activity detection, used with Parakeet.
vad="$models/silero-vad/silero_vad.onnx"
if [ ! -f "$vad" ]; then
    mkdir -p "$(dirname "$vad")"
    get_file "$asr_base/silero_vad.onnx" "$vad"
fi

echo "Prammm's models are ready in $models."
