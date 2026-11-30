#!/usr/bin/env bash
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    echo "Run this script on macOS." >&2
    exit 1
fi

here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
cd "$repo"

target="${CARGO_TARGET_DIR:-target}"
destination="${1:-$target/macos}"
version="${KOMPACTER_PACKAGE_VERSION:-${KOMPACTER_VERSION:-}}"
if [[ -z "$version" ]]; then
    version="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c \
        'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "kompacter"))')"
fi
version="${version%%-*}"

# KOMPACTER_MAC_TARGET builds another architecture (x86_64-apple-darwin on Apple
# silicon), and KOMPACTER_BREW is the Homebrew whose ffmpeg matches it.
mac_target="${KOMPACTER_MAC_TARGET:-}"
read -r -a brew <<< "${KOMPACTER_BREW:-brew}"
if [[ -n "$mac_target" ]]; then
    cargo build --locked --release -p kompacter --target "$mac_target"
    built="$target/$mac_target/release/Kompacter"
else
    cargo build --locked --release -p kompacter
    built="$target/release/Kompacter"
fi
mkdir -p "$destination"
stage="$(mktemp -d "$destination/.kompacter.XXXXXXXX")"
trap 'rm -rf "$stage"' EXIT
app="$stage/Kompacter.app"
contents="$app/Contents"
macos="$contents/MacOS"
resources="$contents/Resources"
mkdir -p "$macos" "$resources"

cp "$here/Info.plist" "$contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $version" "$contents/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $version" "$contents/Info.plist"
# The bundled Homebrew FFmpeg needs at least the macOS it was built for.
minimum="$(sw_vers -productVersion | cut -d. -f1).0"
/usr/libexec/PlistBuddy -c "Set :LSMinimumSystemVersion $minimum" "$contents/Info.plist"
plutil -lint "$contents/Info.plist"
install -m 755 "$built" "$macos/Kompacter"
# Open at login starts the app quietly through this bundled agent (see macos_login.rs).
mkdir -p "$contents/Library/LaunchAgents"
install -m 644 "$here/io.github.KXZer0.Kompacter.login.plist" \
    "$contents/Library/LaunchAgents/io.github.KXZer0.Kompacter.login.plist"
plutil -lint "$contents/Library/LaunchAgents/io.github.KXZer0.Kompacter.login.plist"
cp LICENSE "$resources/Kompacter-LICENSE.txt"
cp vendor/libarchive/LICENSE.txt "$resources/libarchive-LICENSE.txt"

# macOS accepts an ICNS containing the existing 256 px app artwork.
python3 "$here/make_icon.py" "$repo/apps/kompacter/icon.ico" "$resources/Kompacter.icns"

formula="$("${brew[@]}" --prefix ffmpeg)"
python3 "$here/bundle_ffmpeg.py" "$formula/bin" "$macos" "$contents/Frameworks"
"${brew[@]}" info --json=v2 ffmpeg > "$resources/FFmpeg-Homebrew.json"

# Replacing install names invalidates the original signatures. Sign the Mach-O
# files (dylibs, ffmpeg, ffprobe, then Kompacter), then the outer bundle.
# KOMPACTER_SIGN_IDENTITY: a Developer ID Application identity in the keychain
# signs with the hardened runtime and a secure timestamp (needed for
# notarization); unset or "-" signs ad hoc for local and review builds.
identity="${KOMPACTER_SIGN_IDENTITY:--}"
sign=(codesign --force --sign "$identity")
if [[ "$identity" != - ]]; then
    sign+=(--options runtime --timestamp)
fi
while IFS= read -r -d '' binary; do
    "${sign[@]}" "$binary"
done < <(find "$contents/Frameworks" -type f -print0)
"${sign[@]}" "$macos/ffmpeg"
"${sign[@]}" "$macos/ffprobe"
"$macos/ffmpeg" -L > "$resources/FFmpeg-LICENSE.txt"
"$macos/ffmpeg" -buildconf > "$resources/FFmpeg-buildconf.txt" 2>&1
"${sign[@]}" "$macos/Kompacter"
"${sign[@]}" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# Replace just the generated app and archive in the selected output directory.
rm -rf "$destination/Kompacter.app"
mv "$app" "$destination/Kompacter.app"
archive="Kompacter-$(lipo -archs "$destination/Kompacter.app/Contents/MacOS/Kompacter").zip"
rm -f "$destination/$archive"
ditto -c -k --keepParent "$destination/Kompacter.app" "$destination/$archive"
(cd "$destination" && shasum -a 256 "$archive" > SHA256SUMS)
