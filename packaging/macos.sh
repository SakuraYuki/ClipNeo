#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo build --release --locked
version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' packaging/Info.plist)
release="dist/ClipNeo-$version"
mkdir -p target/macos.noindex "$release"
stage=$(mktemp -d target/macos.noindex/build.XXXXXX)
trap 'rm -rf "$stage"' EXIT
app="$stage/ClipNeo.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp packaging/Info.plist "$app/Contents/Info.plist"
cp packaging/ClipNeo.icns "$app/Contents/Resources/"
cp src/panel/files/LICENSE "$app/Contents/Resources/file-icons-LICENSE.txt"
cp vendor/gpui_platform_apple/LICENSE-APACHE "$app/Contents/Resources/gpui-platform-apple-LICENSE.txt"
cp target/release/clipneo "$app/Contents/MacOS/ClipNeo"
identity=${CLIPNEO_SIGN_IDENTITY:-}
if [ -z "$identity" ] && [ -f packaging/.signing-identity ]; then
    identity=$(cat packaging/.signing-identity)
    test -n "$identity"
fi
codesign --force --sign "${identity:--}" "$app"
codesign --verify --deep --strict "$app"
archive="ClipNeo-$version-macOS-$(uname -m).zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$stage/$archive"
mv "$stage/$archive" "$release/$archive"
echo "$release/$archive"
