#!/bin/sh
# Build the Fernlicht client app. With --install, copy it to /Applications.
set -eu
cd "$(dirname "$0")/.."
# Homebrew's Rust breaks when its LLVM is updated.
PATH="$HOME/.cargo/bin:$PATH"
cargo build --release -p sr-client
app=dist/Fernlicht.app
mkdir -p "$app/Contents/MacOS"
cp target/release/srclient "$app/Contents/MacOS/Fernlicht"
mkdir -p "$app/Contents/Resources"
# Drawn by scripts/make-icon.swift.
cp assets/Fernlicht.icns "$app/Contents/Resources/Fernlicht.icns"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>de.fernlicht.client</string>
    <key>CFBundleName</key><string>Fernlicht</string>
    <key>CFBundleExecutable</key><string>Fernlicht</string>
    <key>CFBundleIconFile</key><string>Fernlicht</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.games</string>
    <key>LSSupportsGameMode</key><true/>
    <key>GCSupportsGameMode</key><true/>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.9.3</string>
    <key>LSMinimumSystemVersion</key><string>14.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSLocalNetworkUsageDescription</key><string>Fernlicht verbindet sich mit deinem PC im lokalen Netzwerk.</string>
</dict>
</plist>
PLIST
codesign --force --sign - "$app"
if [ "${1:-}" = "--install" ]; then
    # A new file, not new bytes in the old one: macOS kills programs whose signed
    # file was changed in place.
    rm -rf /Applications/Fernlicht.app
    cp -R "$app" /Applications/Fernlicht.app
    # Makes Finder and Dock notice a changed icon.
    touch /Applications/Fernlicht.app
    echo "installed: /Applications/Fernlicht.app"
fi
