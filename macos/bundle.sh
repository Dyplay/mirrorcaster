#!/bin/sh
# Builds MirrorCaster and wraps it into MirrorCaster.app, next to this script.
#
#   ./bundle.sh              for this Mac's own processor
#   ./bundle.sh --universal  for Intel and Apple Silicon Macs alike, to hand out; needs
#                            rustup target add x86_64-apple-darwin aarch64-apple-darwin
#
# The bundle matters for more than looks: its Info.plist carries the text macOS shows
# when it asks whether the app may use the local network. Without that permission the
# phone never finds the Mac.
set -eu
cd "$(dirname "$0")"

if [ "${1:-}" = "--universal" ]; then
    cargo build --release --target x86_64-apple-darwin
    cargo build --release --target aarch64-apple-darwin
    binary=target/mirrorcaster-universal
    lipo -create -output "$binary" \
        target/x86_64-apple-darwin/release/mirrorcaster \
        target/aarch64-apple-darwin/release/mirrorcaster
else
    cargo build --release
    binary=target/release/mirrorcaster
fi

app=MirrorCaster.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
mkdir -p "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/MirrorCaster"
cp ../assets/MirrorCaster.icns "$app/Contents/Resources/MirrorCaster.icns"

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>MirrorCaster</string>
    <key>CFBundleDisplayName</key>
    <string>MirrorCaster</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.mirrorcaster</string>
    <key>CFBundleExecutable</key>
    <string>MirrorCaster</string>
    <key>CFBundleIconFile</key>
    <string>MirrorCaster</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>10.13</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>MirrorCaster announces this Mac on your network so an iPhone or iPad can mirror its screen to it.</string>
    <key>NSBonjourServices</key>
    <array>
        <string>_airplay._tcp</string>
        <string>_raop._tcp</string>
    </array>
</dict>
</plist>
EOF

# An ad-hoc signature: enough for this Mac to remember the app's permissions.
codesign --force --sign - "$app" >/dev/null 2>&1 || echo "note: could not sign $app"
echo "built $(pwd)/$app"
