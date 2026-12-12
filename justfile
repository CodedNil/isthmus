alias u := update

default: cantus

update:
    cargo update
    crate2nix generate

cantus:
    cargo run --locked -p cantus --features rebuild-shaders -- --update-nix-options

paries:
    cargo run -p paries

lares:
    cargo run -p lares

# Builds the Android APK with the Android dev shell.
lares-apk:
    crates/lares/android/apk.sh

# Connect to Wireless debugging. Pass the pairing dialog address as the second argument on first use.
lares-adb address pairing_address="":
    nix develop .#android --command bash -ec 'adb="$ANDROID_HOME/platform-tools/adb"; if [[ -n $2 ]]; then "$adb" pair "$2"; fi; "$adb" connect "$1"; "$adb" -s "$1" get-state' bash {{ quote(address) }} {{ quote(pairing_address) }}
