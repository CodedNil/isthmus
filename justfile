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

# Builds the Android APK; run inside `nix develop .#android`.
laresapk:
    crates/lares/android/apk.sh
