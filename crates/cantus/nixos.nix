{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.cantus;
  settingsFormat = pkgs.formats.toml { };
  settingsOptions = import ./generated-options.nix { inherit lib; };
  settingsFile = settingsFormat.generate "cantus.toml" (
    lib.filterAttrs (_: value: value != null) cfg.settings
  );
in
{
  options.programs.cantus = {
    enable = lib.mkEnableOption "the Cantus Wayland music widget";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.cantus;
      defaultText = lib.literalExpression "inputs.cantus.packages.${pkgs.stdenv.hostPlatform.system}.cantus";
      description = "Cantus package to install.";
    };

    autoStart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Start Cantus in graphical user sessions.";
    };

    settings = lib.mkOption {
      type = lib.types.nullOr (lib.types.submodule { options = settingsOptions; });
      default = null;
      description = "Cantus settings passed to the user service from a generated Nix store file.";
      example = lib.mapAttrs (_: option: option.default) settingsOptions;
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    environment.etc."xdg/cantus/cantus.toml" = lib.mkIf (cfg.settings != null) {
      source = settingsFile;
    };

    systemd.user.services.cantus = lib.mkIf cfg.autoStart {
      description = "Cantus Wayland music widget";
      wantedBy = [ "graphical-session.target" ];
      partOf = [ "graphical-session.target" ];
      after = [ "graphical-session-pre.target" ];
      enableDefaultPath = false;
      restartTriggers = lib.optional (cfg.settings != null) settingsFile;

      serviceConfig = {
        ExecStart = lib.escapeShellArgs (
          [ (lib.getExe cfg.package) ]
          ++ lib.optionals (cfg.settings != null) [
            "--config"
            (toString settingsFile)
          ]
        );
        Restart = "on-failure";
        NoNewPrivileges = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectKernelLogs = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        SystemCallArchitectures = "native";
        CapabilityBoundingSet = "";
      };
    };
  };
}
