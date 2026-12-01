#!/bin/sh
# Builds lmux.app and zips it into the directory given (default target/macos).
set -eu

cd "$(dirname "$0")/.."
out=${1:-target/macos}

cargo build --release --locked

version=${LMUX_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}
app=target/macos/lmux.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out"
cp dist/lmux.icns "$app/Contents/Resources/"
# Side by side, which is how they find each other.
cp target/release/lmux-app target/release/lmux target/release/lmuxd "$app/Contents/MacOS/"
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>lmux</string>
    <key>CFBundleIdentifier</key><string>io.github.pertinate.lmux</string>
    <key>CFBundleExecutable</key><string>lmux-app</string>
    <key>CFBundleIconFile</key><string>lmux</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# An ad-hoc signature. Distribution without warnings needs a Developer ID and
# notarisation.
codesign --force --deep --sign - "$app"
ditto -c -k --keepParent "$app" "$out/lmux-$version-macos-$(uname -m).zip"
