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
  trustedProxies = pkgs.writeText "mmx-apps-trusted-proxies" (
    lib.concatMapStrings (cidr: "${cidr}\n") cfg.trustedProxyCidrs
  );
  nginxConfig = pkgs.writeText "mmx-apps-nginx.conf" (
    builtins.replaceStrings
      [
        "\${WALLET_HOST}"
        "\${EXPLORER_HOST}"
        "\${WEBSITE_HOST}"
        "\${WEBSITE_WWW_HOST}"
        "\${NGINX_WORKER_CONNECTIONS}"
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
        runtime
        "${cfg.package}/etc/nginx/mmx"
        "${pkgs.mailcap}/etc/nginx/mime.types"
        "${cfg.package}/share/mmx-apps"
        # Nix's mailcap already supplies webmanifest and needs a larger hash.
        "types_hash_max_size 4096;"
      ]
      (builtins.readFile ../deploy/apps/nginx.conf.template)
  );
  haproxyConfig = pkgs.writeText "mmx-apps-haproxy.cfg" (
    builtins.replaceStrings
      [ "\${PORT}" "\${CLIENT_IP_HEADER}" "/tmp/mmx-apps/trusted-proxies.lst" "/tmp/mmx-apps" ]
      [ (toString cfg.port) cfg.clientIpHeader (toString trustedProxies) runtime ]
      (builtins.readFile ../deploy/apps/haproxy.cfg.template)
  );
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
    # Both units own this shared socket directory; keep it during restarts.
    RuntimeDirectoryPreserve = "restart";
  };
  check = pkgs.callPackage ./apps-test.nix {
    inherit nginxConfig haproxyConfig;
    inherit (cfg)
      package
      hosts
      port
      clientIpHeader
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
    trustedProxyCidrs = lib.mkOption {
      type = lib.types.listOf (lib.types.strMatching "[0-9a-fA-F.:]+(/[0-9]+)?");
      default = [ ];
      description = "Only these immediate peers may supply the visitor IP header. Empty trusts no proxies.";
    };
    clientIpHeader = lib.mkOption {
      type = lib.types.strMatching "[a-zA-Z0-9-]+";
      default = "X-Forwarded-For";
      description = "Single visitor IP supplied by trusted proxies, never an unvalidated header chain.";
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
      serviceConfig = serviceConfig // {
        ExecStartPre = "${pkgs.nginx}/bin/nginx -t -e stderr -c ${nginxConfig}";
        ExecStart = "${pkgs.nginx}/bin/nginx -e stderr -c ${nginxConfig} -g 'daemon off;'";
      };
    };
    systemd.services.mmx-apps-haproxy = {
      description = "MMX web app admission and request limits";
      wantedBy = [ "multi-user.target" ];
      wants = [ "mmx-apps-nginx.service" ];
      after = [
        "network.target"
        "mmx-apps-nginx.service"
      ];
      serviceConfig = serviceConfig // {
        ExecStartPre = "${pkgs.haproxy}/bin/haproxy -c -f ${haproxyConfig}";
        ExecStart = "${pkgs.haproxy}/bin/haproxy -db -f ${haproxyConfig}";
        AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
        CapabilityBoundingSet = [ "CAP_NET_BIND_SERVICE" ];
      };
    };
  };
}
