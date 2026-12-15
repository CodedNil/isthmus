{
  pkgs,
  rust,
  wildLinkerFlags,
}:
let
  inherit (pkgs) lib;
  linuxMeta = {
    license = lib.licenses.gpl3Plus;
    platforms = lib.platforms.linux;
  };
  vulkanRpath = lib.makeLibraryPath [ pkgs.vulkan-loader ];
  laresDesktopItem = pkgs.makeDesktopItem {
    name = "lares";
    desktopName = "Lares";
    comment = "Smart-home floor plan";
    exec = "lares";
    icon = "lares";
    terminal = false;
    categories = [ "Utility" ];
  };
  cargoLock = {
    lockFile = ./Cargo.lock;
    outputHashes."ash-0.38.0+1.4.352" =
      (lib.importJSON ./crate-hashes.json)
      ."git+https://github.com/ash-rs/ash.git?rev=69caaf042f4a570e0a353ad6d5b72878fb0c77fa#ash@0.38.0+1.4.352";
  };
  workspace = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./crate-hashes.json
      ./LICENSE
      (lib.fileset.fileFilter (file: file.name != ".env" && !lib.hasPrefix ".env." file.name) ./crates)
    ];
  };
  # Rust-GPU invokes Cargo for the generated shader crate and the pinned sysroot.
  shaderVendor = pkgs.symlinkJoin {
    name = "isthmus-shader-vendor";
    paths = [
      (pkgs.rustPlatform.importCargoLock cargoLock)
      (pkgs.rustPlatform.importCargoLock {
        lockFile = "${rust}/lib/rustlib/src/rust/library/Cargo.lock";
      })
    ];
  };
  inherit (import "${pkgs.crate2nix.src}/tools.nix" { inherit pkgs; }) appliedCargoNix;
  generated = appliedCargoNix {
    name = "isthmus";
    src = workspace;
  };
  cargo = generated.override {
    buildRustCrateForPkgs =
      builderPkgs:
      builderPkgs.buildRustCrate.override {
        rustc = rust;
        cargo = rust;
      };
    defaultCrateOverrides = pkgs.defaultCrateOverrides // {
      ash =
        attrs:
        lib.optionalAttrs (attrs.version == "0.38.0+1.4.352") {
          postUnpack = ''
            sourceRoot="$sourceRoot/ash"
          '';
        };
      proc-macro-crate = _: {
        postPatch = ''
          substituteInPlace src/lib.rs --replace-fail 'env::var("CARGO")' \
            'Ok::<_, core::convert::Infallible>("${rust}/bin/cargo")'
        '';
      };
      wayland-sys = _: {
        nativeBuildInputs = [ pkgs.pkg-config ];
        propagatedBuildInputs = [ pkgs.wayland ];
      };
      dav1d-sys = _: {
        nativeBuildInputs = [ pkgs.pkg-config ];
        propagatedBuildInputs = [ pkgs.dav1d ];
      };
      xkbcommon = _: {
        propagatedBuildInputs = [ pkgs.libxkbcommon ];
      };
      cantus = _: {
        src = workspace;
        postUnpack = ''
          sourceRoot="$sourceRoot/crates/cantus"
        '';
        nativeBuildInputs = with pkgs; [
          autoPatchelfHook
          makeWrapper
        ];
        buildInputs = [ pkgs.aws-lc ];
        runtimeDependencies = [ pkgs.vulkan-loader ];
        postFixup = ''
          wrapProgram "$out/bin/cantus" --prefix PATH : "${
            lib.makeBinPath [
              pkgs.pipewire
              pkgs.wireplumber
              pkgs.xdg-utils
            ]
          }"
        '';
        meta = linuxMeta // {
          description = "Interactive music widget for Wayland";
          homepage = "https://github.com/CodedNil/cantus";
          maintainers = [ lib.maintainers.CodedNil ];
          mainProgram = "cantus";
        };
      };
      lares =
        attrs:
        if builtins.elem "client" attrs.features then
          {
            src = workspace;
            postUnpack = ''
              sourceRoot="$sourceRoot/crates/lares"
            '';
            preConfigure = ''
              export CARGO_HOME="$NIX_BUILD_TOP/cargo-home"
              mkdir -p "$CARGO_HOME"
              substitute ${shaderVendor}/.cargo/config.toml "$CARGO_HOME/config.toml" \
                --replace-fail '"cargo-vendor-dir"' '"${shaderVendor}"'
              export CARGO_NET_OFFLINE=true
              export CARGO_BUILD_JOBS="$NIX_BUILD_CORES"
              export LD_LIBRARY_PATH="$PWD/target/buildDeps:${rust}/lib"
            '';
            nativeBuildInputs = [ pkgs.spirv-tools ];
            extraRustcOpts = wildLinkerFlags ++ [ "--remap-path-prefix=${rust}=/rustc" ];
            postFixup = ''
              patchelf --add-rpath "${vulkanRpath}" "$out/bin/lares"
              install -Dm644 ${./crates/lares/assets/lares.svg} "$out/share/icons/hicolor/scalable/apps/lares.svg"
              mkdir -p "$out/share/applications"
              ln -s ${laresDesktopItem}/share/applications/lares.desktop "$out/share/applications/lares.desktop"
            '';
            meta = linuxMeta // {
              description = "Interactive smart-home floor plan for Wayland";
              mainProgram = "lares";
            };
          }
        else
          {
            type = [ "rlib" ];
            meta = linuxMeta // {
              description = "Headless Lares smart-home server";
              mainProgram = "lares";
            };
          };
    };
  };
in
{
  cantus = cargo.workspaceMembers.cantus.build.override {
    runTests = true;
    testPreRun = ''
      export SSL_CERT_FILE="${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
    '';
  };
  lares = cargo.workspaceMembers.lares.build;
  lares-desktop = cargo.workspaceMembers.lares.build.override { features = [ "client" ]; };
  lares-server = cargo.workspaceMembers.lares.build.override { features = [ "server" ]; };
}
