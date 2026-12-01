#!/usr/bin/env bash
set -euo pipefail

# Phase 0 build script for a minimal Cremona native-activity APK.
# Usage:
#   scripts/build-android.sh examples/android-native/main.cremona
#
# Requires the Android SDK/NDK and JDK already installed. Adjust paths below
# or set ANDROID_SDK / ANDROID_NDK / JAVA_HOME.

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ENTRY="$(cd "$ROOT" && realpath "${1:-examples/android-native/main.cremona}")"
PROJECT_DIR="$(dirname "$ENTRY")"
MANIFEST="${MANIFEST:-$PROJECT_DIR/AndroidManifest.xml}"
if [ ! -f "$MANIFEST" ]; then
    MANIFEST="$ROOT/examples/android-native/AndroidManifest.xml"
fi
ABI="${ABI:-arm64-v8a}"
API="${API:-21}"
NDK="${ANDROID_NDK:-$ROOT/../toolchain/android-sdk/ndk/29.0.14206865}"
SDK="${ANDROID_SDK:-$ROOT/../toolchain/android-sdk}"
JAVA_HOME="${JAVA_HOME:-$ROOT/../toolchain/jdk-21.0.13.1+2}"
export PATH="$JAVA_HOME/bin:$SDK/platform-tools:$SDK/build-tools/37.0.0:$PATH"

STEM="main"
GEN="$ROOT/target/cremona"
WORK="/tmp/opencode/android-build-$STEM"
rm -rf "$WORK"; mkdir -p "$WORK"
cd "$WORK"

# 1. Lower Cremona to C plus inline Rust. The normal build also links a host
# executable, which can fail for Android-only symbols; the generated sources
# are still written before linking.
"$ROOT/target/debug/cremona" build "$ENTRY" >/dev/null || true
if [ ! -f "$GEN/$STEM.c" ] || [ ! -f "$GEN/$STEM.inline_rust.rs" ]; then
    echo "error: Cremona did not generate Android sources" >&2
    exit 1
fi

# 2. Compile C to an object.
CLANG="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android${API}-clang"
"$CLANG" -c -O2 -fPIC "$GEN/$STEM.c" -o "$WORK/main.o"

# 3. Compile inline Rust to a static library.
RUST_TARGET="aarch64-linux-android"
rustc --edition=2021 --crate-name=cremona_inline_rust --crate-type=staticlib \
  --target="$RUST_TARGET" -C opt-level=2 \
  -o "$WORK/libcremona_rs.a" "$GEN/$STEM.inline_rust.rs"

# 4. Link a shared library for NativeActivity.
"$CLANG" -shared -o "$WORK/libmain.so" "$WORK/main.o" "$WORK/libcremona_rs.a" \
  -llog -landroid

# 5. Package APK.
ANDROID_JAR="$(find "$SDK/platforms" -name android.jar | sort | tail -1)"
"$SDK/build-tools/37.0.0/aapt2" link -o "$WORK/unsigned.apk" \
  -I "$ANDROID_JAR" \
  --manifest "$MANIFEST"

mkdir -p "$WORK/lib/$ABI"
cp "$WORK/libmain.so" "$WORK/lib/$ABI/"
(cd "$WORK/lib" && zip -r "$WORK/unsigned.apk" "$ABI" >/dev/null)

# 6. Align and sign.
"$SDK/build-tools/37.0.0/zipalign" -f 4 "$WORK/unsigned.apk" "$WORK/aligned.apk"
if [ ! -f "$WORK/debug.keystore" ]; then
  keytool -genkeypair -v -keystore "$WORK/debug.keystore" -storepass android \
    -alias androiddebugkey -keypass android -keyalg RSA -keysize 2048 \
    -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null 2>&1
fi
"$SDK/build-tools/37.0.0/apksigner" sign \
  --ks "$WORK/debug.keystore" --ks-pass pass:android --key-pass pass:android \
  "$WORK/aligned.apk"

echo "Built $WORK/aligned.apk"
echo "Install with: adb install -r $WORK/aligned.apk"