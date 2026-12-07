{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  server = config.services.lares;
  desktop = config.programs.lares;
  packages = self.packages.${pkgs.stdenv.hostPlatform.system};
  runtimeFile = lib.types.nullOr (lib.types.strMatching "/.*");
  packageOption =
    name:
    lib.mkOption {
      type = lib.types.package;
      default = packages.${name};
      defaultText = lib.literalExpression "inputs.isthmus.packages.${pkgs.stdenv.hostPlatform.system}.${name}";
      description = "Lares package to use.";
    };
  accessTokenFile = lib.mkOption {
    type = runtimeFile;
    default = null;
    description = "Path to a file containing the shared Lares connection token.";
  };
  credentials = lib.filterAttrs (_: file: file != null) {
    HA_ACCESS_TOKEN = server.homeAssistantTokenFile;
    LARES_ACCESS_TOKEN = server.accessTokenFile;
    LARES_ENV = server.environmentFile;
  };
  desktopLauncher = pkgs.symlinkJoin {
    name = "lares-desktop-configured";
    paths = [ desktop.package ];
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "lares";
    postBuild = ''
      wrapProgram "$out/bin/lares" ${
        lib.escapeShellArgs (
          [
            "--set"
            "LARES_SERVER_ADDR"
            desktop.server
          ]
          ++ lib.optionals (desktop.accessTokenFile != null) [
            "--set"
            "LARES_ACCESS_TOKEN_FILE"
            desktop.accessTokenFile
          ]
        )
      }
    '';
  };
in
{
  options.services.lares = {
    enable = lib.mkEnableOption "the headless Lares server";
    package = packageOption "lares-server";

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8765";
      example = "10.0.0.2:8765";
      description = "Address and port to bind the Lares WebSocket server to.";
    };

    homeAssistantTokenFile = lib.mkOption {
      type = runtimeFile;
      default = null;
      example = "/run/secrets/home-assistant-token";
      description = "Path to a file containing only the Home Assistant access token.";
    };

    environmentFile = lib.mkOption {
      type = runtimeFile;
      default = null;
      example = "/run/secrets/lares.env";
      description = "Optional dotenv file for HA_ACCESS_TOKEN, HA_WS_URL, LARES_LIGHT_MAP, and LARES_AUTO_LIGHTS.";
    };

    inherit accessTokenFile;
  };

  options.programs.lares = {
    enable = lib.mkEnableOption "the Lares Wayland client";
    package = packageOption "lares-desktop";

    server = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8765";
      example = "wss://lares.example.org";
      description = "Lares server host and port or ws:// or wss:// URL.";
    };

    autoStart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Start the Lares client in graphical user sessions.";
    };

    inherit accessTokenFile;
  };

  config = lib.mkMerge [
    (lib.mkIf server.enable {
      assertions = [
        {
          assertion =
            lib.hasPrefix "127." server.listenAddress
            || lib.hasPrefix "[::1]:" server.listenAddress
            || server.accessTokenFile != null;
          message = "services.lares.accessTokenFile is required for a non-loopback listenAddress.";
        }
      ];
      systemd.services.lares = {
        description = "Lares smart-home server";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ];
        environment = {
          LARES_LISTEN_ADDR = server.listenAddress;
          TZDIR = "${pkgs.tzdata}/share/zoneinfo";
        }
        // lib.mapAttrs' (name: _: lib.nameValuePair "${name}_FILE" "%d/${name}") credentials;
        serviceConfig = {
          ExecStart = "${lib.escapeShellArg (lib.getExe server.package)} --server";
          LoadCredential = lib.mapAttrsToList (name: file: "${name}:${file}") credentials;
          DynamicUser = true;
          Restart = "on-failure";
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
        };
      };
    })

    (lib.mkIf desktop.enable {
      environment.systemPackages = [ desktopLauncher ];

      systemd.user.services.lares = lib.mkIf desktop.autoStart {
        description = "Lares Wayland client";
        wantedBy = [ "graphical-session.target" ];
        partOf = [ "graphical-session.target" ];
        after = [ "graphical-session-pre.target" ];
        serviceConfig = {
          ExecStart = "${lib.escapeShellArg (lib.getExe desktopLauncher)} --client";
          Restart = "on-failure";
          NoNewPrivileges = true;
        };
      };
    })
  ];
}
