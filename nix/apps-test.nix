{
  runCommand,
  python3,
  nodejs_24,
  nginx,
  haproxy,
  package,
  nginxConfig,
  haproxyConfig,
  hosts,
  port,
  clientIpHeader,
}:
runCommand "mmx-apps-http-check"
  {
    nativeBuildInputs = [
      python3
      nodejs_24
      nginx
      haproxy
    ];
  }
  ''
    export PYTHONDONTWRITEBYTECODE=1
    node --test ${../deploy/apps}/prepare.test.mjs ${../deploy/apps}/fingerprint.test.ts
    python ${../deploy/apps}/test-limits.py -v
    python ${../deploy/apps}/test-nixos.py \
      --package ${package} --nginx-config ${nginxConfig} --haproxy-config ${haproxyConfig} \
      --port ${toString port} --rpc-origin ${package.rpcUrl} \
      --client-ip-header ${clientIpHeader} \
      --wallet ${hosts.wallet} --explorer ${hosts.explorer} \
      --website ${hosts.website} --website-www ${hosts.websiteWww}
    touch "$out"
  ''
