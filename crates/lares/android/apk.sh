#!/usr/bin/env bash
# Builds and signs the Lares APK for phones (arm64) and emulators (x86_64). Run inside `nix develop .#android`;
# the result is target/lares.apk.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
cd "$root"
tools=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
build=$ANDROID_HOME/build-tools/35.0.0

# The APK ships the baked lighting, so phones never bake; bake it here if it is missing or stale.
cargo run --release -p lares -- --bake

staging=target/apk
rm -rf "$staging"
mkdir -p "$staging/assets"
for pair in aarch64-linux-android:arm64-v8a x86_64-linux-android:x86_64; do
    target=${pair%%:*}
    abi=${pair##*:}
    variable=$(echo "$target" | tr 'a-z-' 'A-Z_')
    export "CARGO_TARGET_${variable}_LINKER=$tools/${target}30-clang"
    export "CC_${target//-/_}=$tools/${target}30-clang"
    export "AR_${target//-/_}=$tools/llvm-ar"
    cargo build --release -p lares --lib --target "$target"
    mkdir -p "$staging/lib/$abi"
    cp "target/$target/release/liblares.so" "$staging/lib/$abi/"
done
cp crates/lares/assets/baked/lighting.bin "$staging/assets/"
"$build/aapt2" link -o "$staging/base.apk" --manifest crates/lares/android/AndroidManifest.xml \
    -I "$ANDROID_HOME/platforms/android-35/android.jar"
# Native code is stored uncompressed and page aligned so it loads in place; the lighting is compressed.
(cd "$staging" && zip -q -0 base.apk lib/*/liblares.so && zip -q -9 base.apk assets/lighting.bin)
"$build/zipalign" -f -P 16 4 "$staging/base.apk" "$staging/aligned.apk"

keystore=${LARES_KEYSTORE:-$HOME/.android/lares-debug.keystore}
if [ ! -f "$keystore" ]; then
    mkdir -p "$(dirname "$keystore")"
    keytool -genkeypair -keystore "$keystore" -storepass android -keypass android -alias lares \
        -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Lares Debug" >/dev/null
fi
"$build/apksigner" sign --ks "$keystore" --ks-pass pass:android --ks-key-alias lares \
    --out target/lares.apk "$staging/aligned.apk"
"$build/apksigner" verify target/lares.apk
ls -la target/lares.apk
