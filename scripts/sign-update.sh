#!/bin/bash
# Prints the signature (hex) that Prammm checks before it installs an update on Windows.
#   scripts/sign-update.sh <private key.pem> <installer> <version>
# The signed lines are the ones in signed_text in src/update.rs.
set -euo pipefail
hash=$(openssl dgst -sha256 -r "$2" | cut -d' ' -f1)
printf 'prammm-update\nwindows\n%s\n%s\n' "$3" "$hash" | openssl dgst -sha256 -sign "$1" | od -An -v -tx1 | tr -d ' \r\n'
