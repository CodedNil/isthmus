#!/usr/bin/env bash
# Build and sign target/lares.apk in the Android dev shell.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
cd "$root"
tools=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
build=$ANDROID_HOME/build-tools/35.0.0

staging=target/apk
rm -rf "$staging"
mkdir -p "$staging"
for pair in aarch64-linux-android:arm64-v8a x86_64-linux-android:x86_64; do
    target=${pair%%:*}
    abi=${pair##*:}
    variable=$(echo "$target" | tr 'a-z-' 'A-Z_')
    export "CARGO_TARGET_${variable}_LINKER=$tools/${target}30-clang"
    export "CC_${target//-/_}=$tools/${target}30-clang"
    export "AR_${target//-/_}=$tools/llvm-ar"
    cargo build --release -p lares --lib --no-default-features --features client --target "$target"
    mkdir -p "$staging/lib/$abi"
    cp "target/$target/release/liblares.so" "$staging/lib/$abi/"
done
package_id=$(cargo pkgid --locked -p lares)
version=${package_id##*[@#]}
"$build/aapt2" link -o "$staging/base.apk" --manifest crates/lares/android/AndroidManifest.xml \
    --version-name "$version" -I "$ANDROID_HOME/platforms/android-35/android.jar"
# Native code is stored uncompressed and page aligned so it loads in place.
(cd "$staging" && zip -q -0 base.apk lib/*/liblares.so)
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
