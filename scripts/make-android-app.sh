#!/bin/sh
# Build the Android client as dist/Fernlicht.apk. Needs the Android SDK with
# NDK, build-tools and a platform, Java 17 and the Rust target
# aarch64-linux-android. With --install, put it on the connected device.
set -eu
cd "$(dirname "$0")/.."
# The Android target belongs to rustup's toolchain, not to another one.
PATH="$HOME/.cargo/bin:$PATH"
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
newest() { ls -d "$1"/* | sort -V | tail -1; }
tools=$(newest "$sdk/build-tools")
jar=$(newest "$sdk/platforms")/android.jar
ndk=$(newest "$sdk/ndk")
clang=$(ls "$ndk"/toolchains/llvm/prebuilt/*/bin/aarch64-linux-android26-clang)

CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$clang \
CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" \
    cargo build --release --target aarch64-linux-android -p sr-android

work=target/android
rm -rf "$work"
mkdir -p "$work/classes" "$work/dex" "$work/apk/lib/arm64-v8a" dist
"$tools/aapt2" compile --dir android/res -o "$work/res.zip"
"$tools/aapt2" link "$work/res.zip" -I "$jar" --manifest android/AndroidManifest.xml \
    --min-sdk-version 26 --target-sdk-version 35 --version-code 6 --version-name 0.5.1 \
    --java "$work/gen" -o "$work/base.apk"
javac -nowarn -Xlint:-options -Xlint:-deprecation --release 17 -classpath "$jar" \
    -d "$work/classes" $(find android/src "$work/gen" -name '*.java')
"$tools/d8" --release --min-api 26 --lib "$jar" --output "$work/dex" \
    $(find "$work/classes" -name '*.class')
cp target/aarch64-linux-android/release/libfernlicht.so "$work/apk/lib/arm64-v8a/"
cp "$work/dex/classes.dex" "$work/apk/"
# The library stays uncompressed and aligned, so Android maps it directly.
(cd "$work/apk" && zip -q -X -0 ../base.apk lib/arm64-v8a/libfernlicht.so \
    && zip -q -X -9 ../base.apk classes.dex)
"$tools/zipalign" -f -P 16 4 "$work/base.apk" "$work/aligned.apk"

# Android only updates an app that is signed with the same key, so keep it.
key=${FERNLICHT_KEYSTORE:-$HOME/.android/debug.keystore}
if [ ! -f "$key" ]; then
    mkdir -p "$(dirname "$key")"
    keytool -genkeypair -keystore "$key" -storepass android -keypass android \
        -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 \
        -dname "CN=Android Debug,O=Android,C=US"
fi
"$tools/apksigner" sign --ks "$key" --ks-pass pass:android --out dist/Fernlicht.apk "$work/aligned.apk"
rm -f dist/Fernlicht.apk.idsig
echo "built: dist/Fernlicht.apk"
if [ "${1:-}" = "--install" ]; then
    "$sdk/platform-tools/adb" install -r dist/Fernlicht.apk
fi
