{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.mmx-apps;
  runtime = "/run/mmx-apps";
  hostname = lib.types.strMatching "[a-zA-Z0-9]([a-zA-Z0-9.-]*[a-zA-Z0-9])?";
  hosts = builtins.attrValues cfg.hosts;
  nginxConfig = pkgs.writeText "mmx-apps-nginx.conf" (
    builtins.replaceStrings
      [
        "\${WALLET_HOST}"
        "\${EXPLORER_HOST}"
        "\${WEBSITE_HOST}"
        "\${WEBSITE_WWW_HOST}"
        "\${NGINX_WORKER_CONNECTIONS}"
        "listen unix:/tmp/mmx-apps/nginx.sock default_server;"
        "listen unix:/tmp/mmx-apps/nginx.sock;"
        "    # Only the private HAProxy socket can supply the address used in logs.\n"
        "    set_real_ip_from unix:;\n"
        "    real_ip_header X-Mmx-Client;\n"
        "/tmp/mmx-apps"
        "/etc/nginx/mmx"
        "/etc/nginx/mime.types"
        "/srv/mmx"
        "types { application/manifest+json webmanifest; }"
      ]
      [
        cfg.hosts.wallet
        cfg.hosts.explorer
        cfg.hosts.website
        cfg.hosts.websiteWww
        "4096"
        "listen 0.0.0.0:${toString cfg.port} default_server;\n        listen [::]:${toString cfg.port} default_server;"
        "listen 0.0.0.0:${toString cfg.port};\n        listen [::]:${toString cfg.port};"
        ""
        ""
        ""
        runtime
        "${cfg.package}/etc/nginx/mmx"
        "${pkgs.mailcap}/etc/nginx/mime.types"
        "${cfg.package}/share/mmx-apps"
        # Nix's mailcap already supplies webmanifest and needs a larger hash.
        "types_hash_max_size 4096;"
      ]
      (builtins.readFile ../deploy/apps/nginx.conf.template)
  );
  check = pkgs.callPackage ./apps-test.nix {
    inherit nginxConfig;
    inherit (cfg)
      package
      hosts
      port
      ;
  };
in
{
  options.services.mmx-apps = {
    enable = lib.mkEnableOption "the MMX website, web wallet and explorer";
    package = lib.mkOption {
      type = lib.types.package;
      description = "Static apps and generated NGINX policies built by nix/apps-package.nix.";
    };
    port = lib.mkOption {
      type = lib.types.port;
      default = 80;
      description = "Plain HTTP origin port; terminate HTTPS at the gateway.";
    };
    hosts = {
      wallet = lib.mkOption {
        type = hostname;
        default = "wallet.mmx.network";
      };
      explorer = lib.mkOption {
        type = hostname;
        default = "explore.mmx.network";
      };
      website = lib.mkOption {
        type = hostname;
        default = "mmx.network";
      };
      websiteWww = lib.mkOption {
        type = hostname;
        default = "www.mmx.network";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = lib.length (lib.unique (map lib.toLower hosts)) == lib.length hosts;
        message = "MMX app hostnames must be distinct (case insensitive).";
      }
    ];
    networking.firewall.allowedTCPPorts = [ cfg.port ];
    users.groups.mmx-apps = { };
    users.users.mmx-apps = {
      isSystemUser = true;
      group = "mmx-apps";
    };
    # Build-time HTTP checks gate GhostRack generations without adding test
    # tools to the running system's closure.
    system.checks = [ check ];
    system.build.mmx-apps-check = check;

    systemd.services.mmx-apps-nginx = {
      description = "MMX static web apps";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" ];
      serviceConfig = {
        User = "mmx-apps";
        Group = "mmx-apps";
        Restart = "on-failure";
        RestartSec = 2;
        LimitNOFILE = 32768;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        RuntimeDirectory = "mmx-apps";
        RuntimeDirectoryMode = "0700";
        ExecStartPre = "${pkgs.nginx}/bin/nginx -t -e stderr -c ${nginxConfig}";
        ExecStart = "${pkgs.nginx}/bin/nginx -e stderr -c ${nginxConfig} -g 'daemon off;'";
        AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
        CapabilityBoundingSet = [ "CAP_NET_BIND_SERVICE" ];
      };
    };
  };
}
