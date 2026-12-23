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
# A fixed build. From b13598 on, llama.cpp's Metal library no longer links MetalKit, and with it
# CoreGraphics (ggml-org/llama.cpp#34287). Without CoreGraphics macOS can give a command line
# program no GPU: on macOS 14 llama-server then stops with "failed to create command queue".
# To take a newer build, change both lines; the check below says whether it links one of them.
tag=b13597
digest=3bbd1c19990ab24a46a4b1642ccaf8cb4aacd15b8ec00cf941d77dc30fb7d2d9
url="https://github.com/ggml-org/llama.cpp/releases/download/$tag/llama-$tag-bin-macos-arm64.tar.gz"
archive="$out/$(basename "$url")"
curl -sSL --fail -o "$archive" "$url"
if [ "$(shasum -a 256 "$archive" | cut -d' ' -f1)" != "$digest" ]; then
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
if ! otool -L "$llama/libggml-metal.dylib" | grep -qE '/(MetalKit|CoreGraphics)\.framework/'; then
    echo "llama.cpp $tag links neither MetalKit nor CoreGraphics: no GPU on older macOS" >&2
    exit 1
fi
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
"$llama/llama-server" --list-devices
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
