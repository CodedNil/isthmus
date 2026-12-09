rec {
  description = "Ergonomic bridge between the CPU and GPU, write inline shaders";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.rust-overlay = {
    url = "github:oxalica/rust-overlay";
    inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };
      # Rust-GPU requires this exact nightly and the compiler development components.
      rust = pkgs.rust-bin.nightly."2026-08-15".default.override {
        extensions = [
          "clippy"
          "rustfmt"
          "rust-src"
          "rustc-dev"
          "llvm-tools"
        ];
      };
      wildLinkerFlags = [
        "-Clinker-features=-lld"
        "-Clink-arg=-B${pkgs.wild}/bin"
      ];
      inherit (import ./packages.nix { inherit pkgs rust wildLinkerFlags; })
        cantus
        lares
        lares-desktop
        lares-server
        ;
      # Lares for Android: the same nightly with the Android standard library, and an SDK with the NDK.
      androidRust = rust.override {
        targets = [
          "aarch64-linux-android"
          "x86_64-linux-android"
        ];
      };
      androidPkgs = import nixpkgs {
        inherit system;
        config = {
          allowUnfree = true;
          android_sdk.accept_license = true;
        };
      };
      android = androidPkgs.androidenv.composeAndroidPackages {
        platformVersions = [ "35" ];
        buildToolsVersions = [ "35.0.0" ];
        includeNDK = true;
        ndkVersions = [ "27.2.12479018" ];
        # An x86_64 emulator image, to run the APK on this machine.
        includeEmulator = true;
        includeSystemImages = true;
        systemImageTypes = [ "google_apis" ];
        abiVersions = [ "x86_64" ];
      };
    in
    {
      packages.${system} = {
        inherit
          cantus
          lares
          lares-desktop
          lares-server
          ;
        default = cantus;
      };

      devShells.${system} = {
        default = pkgs.mkShell {
          name = "isthmus";
          CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = builtins.concatStringsSep " " wildLinkerFlags;
          AWS_LC_SYS_USE_SYSTEM = "1";
          buildInputs = with pkgs; [
            aws-lc
            dav1d
            libxkbcommon
            wayland
          ];
          packages = with pkgs; [
            rust
            crate2nix
            just
            nixfmt
            pkg-config
            pipewire
            spirv-tools
            wireplumber
          ];
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.vulkan-loader ];
        };

        # `nix develop .#android`, then `just apk`.
        android = pkgs.mkShell {
          name = "isthmus-android";
          packages = [
            androidRust
            pkgs.just
            pkgs.jdk17_headless
            pkgs.pkg-config
            pkgs.spirv-tools
            pkgs.zip
          ];
          ANDROID_HOME = "${android.androidsdk}/libexec/android-sdk";
          ANDROID_NDK_HOME = "${android.androidsdk}/libexec/android-sdk/ndk/27.2.12479018";
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.vulkan-loader ];
        };
      };

      formatter.${system} = pkgs.nixfmt;

      nixosModules = rec {
        default = cantus;
        cantus = import ./crates/cantus/nixos.nix { inherit self; };
        lares = import ./crates/lares/nixos.nix { inherit self; };
      };
    };
}
