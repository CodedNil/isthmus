#!/usr/bin/env bash
# Build and sign target/lares.apk in the Android dev shell.
set -euo pipefail
cd "$(dirname "$0")/../../.."
if [[ -z ${ANDROID_HOME:-} || -z ${ANDROID_NDK_HOME:-} ]]; then
    exec nix develop .#android --command bash crates/lares/android/apk.sh
fi

# Build Android dependencies with the NDK even when launched from the desktop shell.
unset AWS_LC_SYS_USE_SYSTEM
tools=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin
build=$ANDROID_HOME/build-tools/35.0.0

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$tools/aarch64-linux-android30-clang"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS=-Clink-arg=-Wl,-z,max-page-size=16384
export CC_aarch64_linux_android="$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
export AR_aarch64_linux_android="$tools/llvm-ar"
cargo build --locked --release -p lares --lib --no-default-features --features android --target aarch64-linux-android

package_id=$(cargo pkgid --locked -p lares)
version=${package_id##*[@#]}
keystore=${LARES_KEYSTORE:-$HOME/.android/lares-debug.keystore}
if [ ! -f "$keystore" ]; then
    mkdir -p "$(dirname "$keystore")"
    keytool -genkeypair -keystore "$keystore" -storepass android -keypass android -alias lares \
        -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Lares Debug" >/dev/null
fi
library=${CARGO_TARGET_DIR:-target}/aarch64-linux-android/release/liblares.so
manifest=crates/lares/android/AndroidManifest.xml
platform=$ANDROID_HOME/platforms/android-35/android.jar
apk=target/lares.apk
stamp=$apk.inputs
inputs=$({
    printf '%s\n' "$version" "$build"
    sha256sum "$library" "$manifest" "$platform" "$keystore" crates/lares/android/apk.sh
} | sha256sum)
if [[ -f $apk && -f $apk.idsig && -f $stamp ]] \
    && [[ $(cat "$stamp") == "$inputs $(sha256sum "$apk" "$apk.idsig")" ]]; then
    printf '%s is up to date\n' "$apk"
    exit 0
fi

mkdir -p target
staging=$(mktemp -d target/apk.XXXXXX)
trap 'rm -rf -- "$staging"' EXIT
mkdir -p "$staging/lib/arm64-v8a"
cp "$library" "$staging/lib/arm64-v8a/"
"$build/aapt2" link -o "$staging/base.apk" --manifest "$manifest" --version-name "$version" -I "$platform"
# Store native code uncompressed and page aligned so Android can load it in place.
(cd "$staging" && zip -q -0 base.apk lib/arm64-v8a/liblares.so)
"$build/zipalign" -f -P 16 4 "$staging/base.apk" "$staging/aligned.apk"
"$build/apksigner" sign --ks "$keystore" --ks-pass pass:android --ks-key-alias lares --v4-signing-enabled true \
    --out "$staging/lares.apk" "$staging/aligned.apk"
"$build/apksigner" verify "$staging/lares.apk"
mv "$staging/lares.apk" "$apk"
mv "$staging/lares.apk.idsig" "$apk.idsig"
printf '%s %s\n' "$inputs" "$(sha256sum "$apk" "$apk.idsig")" > "$staging/inputs"
mv "$staging/inputs" "$stamp"
ls -lh "$apk"
