#!/bin/bash
# Builds Prammm.app and Prammm-<version>.dmg on a Mac (Apple Silicon), into dist-macos/.
#   scripts/make-macos-app.sh            build, then package
#   scripts/make-macos-app.sh --no-build package the existing release build
# llama.cpp's llama-server (Metal build) goes inside the app, so summaries need no download;
# the models are downloaded on first start (scripts/fetch-models.sh, in Terminal).
# Signing, from the environment (CI sets both, see .github/workflows/build.yml):
#   MACOS_SIGN_IDENTITY   a "Developer ID Application" identity in the keychain. Without it the
#                         app is signed ad hoc: fine on this Mac, blocked by Gatekeeper on others.
#   MACOS_NOTARY_PROFILE  a `notarytool store-credentials` profile: Apple checks the disk image
#                         and its ticket is attached. MACOS_NOTARY_KEYCHAIN is the keychain that
#                         holds the profile, if not the default one.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cd "$repo"
out="$repo/dist-macos"
app="$out/Prammm.app"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

if [ "${1:-}" != "--no-build" ]; then
    cargo build --release --locked
fi

rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for exe in prammm prammm-tray prammm-ui; do
    cp "target/release/$exe" "$app/Contents/MacOS/"
done
sed "s/__VERSION__/$version/g" installer/macos/Info.plist > "$app/Contents/Info.plist"
cp scripts/fetch-models.sh LICENSE THIRD-PARTY-NOTICES.txt "$app/Contents/Resources/"
chmod +x "$app/Contents/Resources/fetch-models.sh"

# The icon, from the 1024 px logo.
iconset="$out/prammm.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size assets/prammm-1024.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double assets/prammm-1024.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/prammm.icns"
rm -rf "$iconset"

# llama.cpp's server for Apple Silicon (Metal), with its libraries next to it.
llama="$app/Contents/MacOS/llama"
mkdir -p "$llama"
# The "latest" release is not always one with every build: take the newest that has it.
releases_json=$(curl -sSL ${GH_TOKEN:+-H "Authorization: Bearer $GH_TOKEN"} "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=30")
found=$(printf '%s' "$releases_json" | python3 -c '
import json, re, sys
# The b-numbered builds are marked as pre-releases; they are what llama.cpp ships.
for release in json.load(sys.stdin):
    for a in release["assets"]:
        name = a["name"].lower()
        if "macos" in name and "arm64" in name and re.search(r"\.(zip|tar\.gz)$", name) and "xcframework" not in name:
            print(release["tag_name"], a["browser_download_url"], a.get("digest") or "")
            sys.exit()')
if [ -z "$found" ]; then
    echo "No recent llama.cpp release has a macOS arm64 build. Assets of the newest releases:" >&2
    printf '%s' "$releases_json" | python3 -c '
import json, sys
data = json.load(sys.stdin)
if isinstance(data, dict):
    print(data)
for release in data[:3] if isinstance(data, list) else []:
    print(release["tag_name"], [a["name"] for a in release["assets"]])' >&2
    exit 1
fi
read -r tag url digest <<< "$found"
archive="$out/$(basename "$url")"
curl -sSL --fail -o "$archive" "$url"
if [[ "$digest" == sha256:* ]] && [ "$(shasum -a 256 "$archive" | cut -d' ' -f1)" != "${digest#sha256:}" ]; then
    echo "llama.cpp download is damaged" >&2
    exit 1
fi
unpacked="$out/llama-unpacked"
mkdir -p "$unpacked"
case "$archive" in
    *.zip) unzip -q "$archive" -d "$unpacked" ;;
    *) tar -xzf "$archive" -C "$unpacked" ;;
esac
server=$(find "$unpacked" -name llama-server -type f | head -n 1)
[ -n "$server" ] || { echo "llama-server is not in $(basename "$archive")" >&2; exit 1; }
# Only the server and the libraries beside it (found through @loader_path / @rpath): the
# app's code folder may hold nothing but code, or the signature fails. Licences go to Resources.
bin="$(dirname "$server")"
cp "$server" "$llama/"
find "$bin" -maxdepth 1 -name '*.dylib' -exec cp -R {} "$llama/" \;
licences="$app/Contents/Resources/llama-licences"
mkdir -p "$licences"
find "$unpacked" -iname 'LICENSE*' -type f -exec cp {} "$licences/" \;
echo "$tag" > "$licences/VERSION"
rm -rf "$unpacked" "$archive"
echo "llama.cpp $tag"

# Sign everything (Apple Silicon runs nothing unsigned), inside out. Notarization requires the
# hardened runtime and a timestamp; under that runtime only programs with the entitlement may
# use the microphone, so Prammm's own programs get it and llama-server doesn't.
identity="${MACOS_SIGN_IDENTITY:--}"
notary_profile="${MACOS_NOTARY_PROFILE:-}"
if [ "$identity" = "-" ] && [ -n "$notary_profile" ]; then
    echo "Notarization needs MACOS_SIGN_IDENTITY too" >&2
    exit 1
fi
sign=(codesign --force --sign "$identity")
if [ "$identity" != "-" ]; then
    sign+=(--options runtime --timestamp)
fi
entitlements=(--entitlements installer/macos/entitlements.plist)
while IFS= read -r -d '' file; do
    "${sign[@]}" "$file"
done < <(find "$llama" -type f -print0)
for exe in prammm prammm-ui prammm-tray; do
    "${sign[@]}" "${entitlements[@]}" "$app/Contents/MacOS/$exe"
done
"${sign[@]}" "${entitlements[@]}" "$app"
codesign --verify --deep --strict "$app"
# Both start from inside the bundle (libraries found, signatures accepted).
"$llama/llama-server" --version
"$app/Contents/MacOS/prammm" --version

# The disk image: the app and a link to Applications in a window with our background.
# dmgbuild writes the window's layout itself, so no Finder is needed; it lives in its own venv.
dmg="$out/Prammm-$version.dmg"
venv="$out/venv"
python3 -m venv "$venv"
"$venv/bin/pip" install --quiet --disable-pip-version-check dmgbuild==2.0.0
"$venv/bin/dmgbuild" -s installer/macos/dmg-settings.py -D app="$app" Prammm "$dmg"
rm -rf "$venv"

if [ "$identity" != "-" ]; then
    codesign --force --timestamp --sign "$identity" "$dmg"
fi
if [ -n "$notary_profile" ]; then
    # Apple checks the image and the app in it. Usually minutes; an account's first can take hours.
    notary=(--keychain-profile "$notary_profile")
    if [ -n "${MACOS_NOTARY_KEYCHAIN:-}" ]; then
        notary+=(--keychain "$MACOS_NOTARY_KEYCHAIN")
    fi
    result="$out/notary.json"
    xcrun notarytool submit "$dmg" "${notary[@]}" --wait --timeout 3h --output-format json > "$result" || true
    cat "$result"
    field() { python3 -c 'import json, sys; print(json.load(open(sys.argv[1])).get(sys.argv[2], ""))' "$result" "$1" 2>/dev/null || true; }
    if [ "$(field status)" != "Accepted" ]; then
        echo "Apple did not accept the disk image" >&2
        id=$(field id)
        [ -z "$id" ] || xcrun notarytool log "$id" "${notary[@]}" >&2 || true
        exit 1
    fi
    rm "$result"
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
fi

# The app survived the copy: its signature still holds inside the image.
mount=$(mktemp -d)
hdiutil attach "$dmg" -nobrowse -readonly -mountpoint "$mount" >/dev/null
codesign --verify --deep --strict "$mount/Prammm.app"
if [ -n "$notary_profile" ]; then
    # What Gatekeeper decides on a user's Mac.
    spctl --assess --type execute --verbose=2 "$mount/Prammm.app"
fi
hdiutil detach "$mount" >/dev/null
echo "Built $dmg"
