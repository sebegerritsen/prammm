#!/bin/bash
# Writes THIRD-PARTY-NOTICES.txt, which goes into both installers. Run it after changing
# Cargo.lock. Needs cargo-about: cargo install cargo-about --locked --features cli
# licences/native.txt covers the C++ libraries inside sherpa-onnx; check it when that crate changes.
set -euo pipefail
cd "$(dirname "$0")/.."
crates=$(mktemp)
trap 'rm -f "$crates"' EXIT
cargo about generate -c licences/about.toml licences/about.hbs -o "$crates"
{
    cat licences/header.txt
    echo "================================================================================"
    echo "Schibsted Grotesk"
    echo "--------------------------------------------------------------------------------"
    cat assets/fonts/SchibstedGrotesk-OFL.txt
    echo
    cat licences/native.txt "$crates"
} | tr -d '\r' > THIRD-PARTY-NOTICES.txt
