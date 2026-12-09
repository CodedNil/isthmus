{
  pkgs,
  rust,
  wildLinkerFlags,
}:
let
  inherit (pkgs) lib;
  laresDesktopItem = pkgs.makeDesktopItem {
    name = "lares";
    desktopName = "Lares";
    comment = "Smart-home floor plan";
    exec = "lares";
    terminal = false;
    categories = [ "Utility" ];
  };
  rustPlatform = pkgs.makeRustPlatform {
    rustc = rust;
    cargo = rust;
  };
  workspace = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./LICENSE
      (lib.fileset.fileFilter (file: file.name != ".env" && !lib.hasPrefix ".env." file.name) ./crates)
    ];
  };
  # Rust-GPU invokes Cargo for the generated shader crate and the pinned sysroot.
  shaderVendor = pkgs.symlinkJoin {
    name = "isthmus-shader-vendor";
    paths = [
      (rustPlatform.importCargoLock {
        lockFile = ./Cargo.lock;
        outputHashes."ash-0.38.0+1.4.352" =
          (lib.importJSON ./crate-hashes.json)
          ."git+https://github.com/ash-rs/ash.git?rev=80e5856982af6651d56337f9a10e46308145c2d2#ash@0.38.0+1.4.352";
      })
      (rustPlatform.importCargoLock {
        lockFile = "${rust}/lib/rustlib/src/rust/library/Cargo.lock";
      })
    ];
  };
  shaderApp = name: extra: {
    src = workspace;
    postUnpack = ''
      sourceRoot="$sourceRoot/crates/${name}"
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
    nativeBuildInputs = [ pkgs.spirv-tools ] ++ (extra.nativeBuildInputs or [ ]);
    extraRustcOpts = wildLinkerFlags ++ [ "--remap-path-prefix=${rust}=/rustc" ];
    postFixup = ''
      patchelf --add-rpath "${lib.makeLibraryPath [ pkgs.vulkan-loader ]}" "$out/bin/${name}"
      ${extra.postFixup or ""}
    '';
    meta = extra.meta // {
      license = lib.licenses.gpl3Plus;
      platforms = lib.platforms.linux;
      mainProgram = name;
    };
  };
  cargo = import ./Cargo.nix {
    inherit pkgs;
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
      dav1d-sys = _: {
        nativeBuildInputs = [ pkgs.pkg-config ];
        propagatedBuildInputs = [ pkgs.dav1d ];
      };
      wayland-sys = _: {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.wayland ];
        propagatedBuildInputs = [ pkgs.wayland ];
      };
      xkbcommon = _: {
        buildInputs = [ pkgs.libxkbcommon ];
        propagatedBuildInputs = [ pkgs.libxkbcommon ];
      };
      cantus =
        _:
        shaderApp "cantus" {
          nativeBuildInputs = [ pkgs.makeWrapper ];
          postFixup = ''
            wrapProgram "$out/bin/cantus" --prefix PATH : "${
              lib.makeBinPath [
                pkgs.pipewire
                pkgs.wireplumber
                pkgs.xdg-utils
              ]
            }"
          '';
          meta = {
            description = "Interactive music widget for Wayland";
            homepage = "https://github.com/CodedNil/cantus";
            maintainers = [ lib.maintainers.CodedNil ];
          };
        };
      lares =
        attrs:
        if builtins.elem "client" attrs.features then
          shaderApp "lares" {
            postFixup = ''
              mkdir -p "$out/share/applications"
              ln -s ${laresDesktopItem}/share/applications/lares.desktop "$out/share/applications/lares.desktop"
            '';
            meta.description = "Interactive smart-home floor plan for Wayland";
          }
        else
          {
            type = [ "rlib" ];
            meta = {
              description = "Headless Lares smart-home server";
              mainProgram = "lares";
              license = lib.licenses.gpl3Plus;
              platforms = lib.platforms.linux;
            };
          };
    };
  };
in
{
  cantus = cargo.workspaceMembers.cantus.build;
  lares = cargo.workspaceMembers.lares.build;
  lares-desktop = cargo.workspaceMembers.lares.build.override { features = [ "client" ]; };
  lares-server = cargo.workspaceMembers.lares.build.override { features = [ "server" ]; };
}
