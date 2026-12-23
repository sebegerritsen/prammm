#!/bin/bash
# Plays a whole update in the build workflow: an old Prammm runs, finds a newer release, and
# makes way for it. The old one is a debug build with the feature `update-test`, which takes a
# pretend release from a local web server. It changes this user's Prammm, so CI only.
#   scripts/test-update.sh <new installer or disk image> <its version>
# Windows: the installer that was just built, signed with a throwaway key.
# macOS: a disk image from a real release, because the update insists on our Apple signature.
set -euo pipefail
[ "${CI:-}" = "true" ] || { echo "This replaces the installed Prammm; it is for CI" >&2; exit 1; }
cd "$(dirname "$0")/.."

installer="$1"
version="$2"
name=$(basename "$installer")
work=$(mktemp -d)
mkdir "$work/site"
cp "$installer" "$work/site/$name"
python=$(command -v python3 || command -v python)

case "$(uname -s)" in
    Darwin)
        data="$HOME/Library/Application Support/prammm"
        exe=
        app="$HOME/Applications/Prammm.app"
        programs="$app/Contents/MacOS"
        rm -rf "$app"
        mkdir -p "$programs" "$app/Contents/Resources"
        sed "s/__VERSION__/0.0.1/g" installer/macos/Info.plist > "$app/Contents/Info.plist"
        # The tray would download the models first.
        mkdir -p "$data/models/parakeet-tdt-0.6b-v3"
        [ -e "$data/models/parakeet-tdt-0.6b-v3/encoder.int8.onnx" ] || touch "$data/models/parakeet-tdt-0.6b-v3/encoder.int8.onnx"
        ;;
    *)
        data="$(cygpath "$LOCALAPPDATA")/prammm"
        exe=.exe
        programs="$(cygpath "$LOCALAPPDATA")/Programs/prammm"
        MSYS2_ARG_CONV_EXCL='*' "$installer" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART '/TASKS='
        taskkill //F //IM prammm-tray.exe || true
        ;;
esac
for program in prammm prammm-tray prammm-ui; do
    cp "target/debug/$program$exe" "$programs/"
done
if [ "$(uname -s)" = Darwin ]; then
    codesign --force --deep --sign - "$app"
fi

# The pretend release, with the signature as build.yml makes it.
openssl genrsa -out "$work/key.pem" 2048
PRAMMM_TEST_KEY=$(openssl rsa -in "$work/key.pem" -pubout)
scripts/sign-update.sh "$work/key.pem" "$work/site/$name" "$version" > "$work/site/$name.sig"
"$python" - "$work/site" "$name" "$version" <<'EOF'
import json, os, sys
site, name, version = sys.argv[1:]
assets = [{"name": n, "state": "uploaded", "size": os.path.getsize(os.path.join(site, n)),
           "browser_download_url": f"http://127.0.0.1:8717/{n}"} for n in (name, name + ".sig")]
release = {"tag_name": "v" + version, "draft": False, "prerelease": False, "assets": assets}
with open(os.path.join(site, "releases.json"), "w") as f:
    json.dump([release], f)
EOF
"$python" -m http.server 8717 --bind 127.0.0.1 --directory "$work/site" > "$work/server.log" 2>&1 &
server=$!
claude=
log="$data/logs/prammm.log"
finish() {
    kill "$server" ${claude:+"$claude"} 2>/dev/null || true
    echo "--- prammm.log"
    cat "$log" || true
    [ ! -e "$data/updates/install.log" ] || tail -n 80 "$data/updates/install.log"
}
trap finish EXIT
sleep 2

# Claude's connection: it must survive the update.
sleep 900 2> /dev/null | "$programs/prammm$exe" mcp > /dev/null 2>&1 &
claude=$!

mkdir -p "$data/logs"
rm -rf "$log" "$data/updates"
export PRAMMM_TEST_KEY PRAMMM_TEST_VERSION=0.0.1 PRAMMM_TEST_RELEASES=http://127.0.0.1:8717/releases.json
"$programs/prammm-tray$exe" > /dev/null 2>&1 &

# The new version starts its service: the second "service started" in the log.
for _ in $(seq 1 90); do
    [ "$(grep -c 'service started' "$log" 2>/dev/null)" != 2 ] || break
    sleep 2
done
[ "$(grep -c 'service started' "$log")" = 2 ] || { echo "the new version did not start" >&2; exit 1; }
grep -q "service stopped for an update" "$log"
kill -0 "$claude" || { echo "the update stopped Claude's connection" >&2; exit 1; }
found=$("$programs/prammm$exe" --version | tr -d '\r')
[ "$found" = "prammm $version" ] || { echo "installed: $found" >&2; exit 1; }
if [ "$(uname -s)" = Darwin ]; then
    pgrep -f "$programs/prammm-tray" > /dev/null
    pkill -f "$programs/prammm-tray"
    rm -rf "$app"
else
    grep -q "update: now $version" "$log"
    taskkill //F //IM prammm-tray.exe

    # An update that fails halfway leaves the old programs. A folder in the place of a file
    # makes it fail.
    rm "$programs/LICENSE.txt"
    mkdir -p "$programs/LICENSE.txt/x"
    before=$(sha256sum "$programs"/prammm*.exe)
    if MSYS2_ARG_CONV_EXCL='*' "$installer" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /update=1; then
        echo "the installer did not fail" >&2
        exit 1
    fi
    [ "$(sha256sum "$programs"/prammm*.exe)" = "$before" ] || { ls -l "$programs"; echo "the old programs are not back" >&2; exit 1; }
    rm -r "$programs/LICENSE.txt"
fi
echo "Updated to $version"
