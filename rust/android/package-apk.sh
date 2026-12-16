#!/bin/bash
# Package the Rust/Slint Android app into a signed APK and (optionally)
# install it on a connected device.
#
# Usage:
#   rust/android/package-apk.sh [install]
#
# Environment (with sensible defaults):
#   ANDROID_HOME / ANDROID_SDK_ROOT   SDK root (default ~/Android/Sdk)
#   ANDROID_NDK_ROOT                  NDK root   (default: newest under $ANDROID_HOME/ndk)
#   JAVA_HOME                         JDK 17+    (required by d8 and the Slint backend)
#   BUILD_TOOLS                       build-tools version (default: newest installed)
#   API                               compileSdk/targetSdk (default 36)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
ANDROID_HOME="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
if [ -z "${ANDROID_NDK_ROOT:-}" ]; then
    ANDROID_NDK_ROOT="$(ls -d "$ANDROID_HOME"/ndk/*/ 2>/dev/null | sort -V | tail -1)"
    ANDROID_NDK_ROOT="${ANDROID_NDK_ROOT%/}"
fi
API="${API:-36}"
BUILD_TOOLS="${BUILD_TOOLS:-$(ls -d "$ANDROID_HOME"/build-tools/*/ 2>/dev/null | sort -V | tail -1)}"
BUILD_TOOLS="${BUILD_TOOLS%/}"
TOOLCHAIN="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin"
ANDROID_JAR="$ANDROID_HOME/platforms/android-$API/android.jar"
WORK="$(mktemp -d /tmp/nestread-apk.XXXXXX)"
trap 'echo "work dir: $WORK"' EXIT

export JAVA_HOME="${JAVA_HOME:-$HOME/Android/jdk-17.0.16+8}"
export PATH="$JAVA_HOME/bin:$PATH"
export CC_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android28-clang"
export CXX_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android28-clang++"
export AR_aarch64_linux_android="$TOOLCHAIN/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TOOLCHAIN/aarch64-linux-android28-clang"
export ANDROID_HOME ANDROID_SDK_ROOT="$ANDROID_HOME" ANDROID_NDK_ROOT

echo "== cargo build (aarch64-linux-android, release)"
cargo build --manifest-path "$ROOT/rust/Cargo.toml" \
    --target aarch64-linux-android --release -p nestread-app --lib

mkdir -p "$WORK/lib/arm64-v8a" "$WORK/classes" "$WORK/dexdir"
cp "$ROOT/rust/target/aarch64-linux-android/release/libnestread_app.so" "$WORK/lib/arm64-v8a/"

echo "== javac BookPickerActivity"
javac -cp "$ANDROID_JAR" -d "$WORK/classes" \
    "$ROOT/rust/android/java/com/nestwhile/nestread/BookPickerActivity.java"

echo "== d8 (Slint backend classes + ours)"
# shellcheck disable=SC2046
"$BUILD_TOOLS/d8" --lib "$ANDROID_JAR" --output "$WORK/dexdir" \
    $(find "$ROOT/rust/target/aarch64-linux-android/release/build" \
        -path "*i-slint-backend-android-activity*/out/java/*" -name "*.class") \
    $(find "$WORK/classes" -name "*.class")

echo "== aapt2 link + pack"
"$BUILD_TOOLS/aapt2" compile --dir "$ROOT/rust/android/res" -o "$WORK/res.zip"
"$BUILD_TOOLS/aapt2" link -o "$WORK/base.apk" -I "$ANDROID_JAR" \
    --manifest "$ROOT/rust/android/AndroidManifest.xml" \
    --min-sdk-version 28 --target-sdk-version "$API" "$WORK/res.zip"
cp "$WORK/dexdir/classes.dex" "$WORK/classes.dex"
(cd "$WORK" && zip -qr base.apk lib/arm64-v8a/libnestread_app.so classes.dex)
"$BUILD_TOOLS/zipalign" -f 4 "$WORK/base.apk" "$WORK/aligned.apk"

KS="${KEYSTORE:-$HOME/.android/debug.keystore}"
if [ ! -f "$KS" ]; then
    mkdir -p "$(dirname "$KS")"
    keytool -genkeypair -keystore "$KS" -storepass android -alias androiddebugkey \
        -keypass android -dname "CN=Android Debug,O=Android,C=US" \
        -keyalg RSA -keysize 2048 -validity 10000 >/dev/null 2>&1
fi
"$BUILD_TOOLS/apksigner" sign --ks "$KS" --ks-pass pass:android \
    --key-pass pass:android --ks-key-alias androiddebugkey \
    --out "$WORK/signed.apk" "$WORK/aligned.apk"
"$BUILD_TOOLS/apksigner" verify "$WORK/signed.apk"
echo "APK: $WORK/signed.apk"

if [ "${1:-}" = "install" ]; then
    adb install -r "$WORK/signed.apk"
fi
