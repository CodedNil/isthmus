default: cantus

cantus:
    cargo run -p cantus -- --generate-nix-options
    cargo run -p cantus

paries:
    cargo run -p paries

lares:
    cargo run -p lares

# Builds the Android APK; run inside `nix develop .#android`.
laresapk:
    crates/lares/android/apk.sh
