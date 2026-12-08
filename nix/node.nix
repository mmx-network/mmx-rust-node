{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.mmx-rust-node;
  stateDir = "/var/lib/mmx-rust";
  localConfig = "${stateDir}/config/local";
  mmxRoot = "${cfg.package}/share/mmx-rust-node";
  json = pkgs.formats.json { };

  settingsDirectory = pkgs.linkFarm "mmx-rust-node-settings" (
    lib.mapAttrsToList (name: value: {
      inherit name;
      path = json.generate name value;
    }) cfg.settings
  );

  startNode = pkgs.writeShellScript "start-mmx-rust-node" ''
    set -e
    args=(--mmx-root "${mmxRoot}")
    ${lib.optionalString (cfg.settings != { }) ''
      args+=(--network mainnet -c "${mmxRoot}/config/mainnet" "${mmxRoot}/config/node")
      if [ -d "${localConfig}" ]; then
        args+=("${localConfig}")
      fi
      args+=("${settingsDirectory}")
    ''}
    exec "${lib.getExe cfg.package}" "''${args[@]}"
  '';
in
{
  options.services.mmx-rust-node = {
    enable = lib.mkEnableOption "the Rust MMX node";
    package = lib.mkOption {
      type = lib.types.package;
      description = "The Rust MMX node package.";
    };
    settings = lib.mkOption {
      type = lib.types.attrsOf json.type;
      default = { };
      description = "Mainnet configuration files keyed by filename, applied after local configuration.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    users.groups.mmx-rust = { };
    users.users.mmx-rust = {
      isSystemUser = true;
      group = "mmx-rust";
      home = stateDir;
    };

    systemd.services.mmx-rust-node = {
      description = "MMX Rust node";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      path = [ pkgs.coreutils ];

      environment = {
        MMX_HOME = stateDir;
        LD_LIBRARY_PATH = lib.makeLibraryPath [ pkgs.ocl-icd ];
      };

      serviceConfig = {
        User = "mmx-rust";
        Group = "mmx-rust";
        StateDirectory = "mmx-rust";
        StateDirectoryMode = "0700";
        WorkingDirectory = stateDir;
        ExecStart = startNode;
        KillSignal = "SIGINT";
        Restart = "on-failure";
        RestartSec = 10;
        TimeoutStopSec = 300;
        LimitNOFILE = 65536;
        UMask = "0077";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "full";
        ProtectHome = true;
      };
    };
  };
}
