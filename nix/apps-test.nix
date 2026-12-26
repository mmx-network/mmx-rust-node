{
  runCommand,
  python3,
  nodejs_24,
  nginx,
  package,
  nginxConfig,
  hosts,
  port,
}:
runCommand "mmx-apps-http-check"
  {
    nativeBuildInputs = [
      python3
      nodejs_24
      nginx
    ];
  }
  ''
    export PYTHONDONTWRITEBYTECODE=1
    node --test ${../deploy/apps}/prepare.test.mjs ${../deploy/apps}/fingerprint.test.ts
    python ${../deploy/apps}/test-nixos.py \
      --package ${package} --nginx-config ${nginxConfig} \
      --port ${toString port} --rpc-origin ${package.rpcUrl} \
      --wallet ${hosts.wallet} --explorer ${hosts.explorer} \
      --website ${hosts.website} --website-www ${hosts.websiteWww}
    touch "$out"
  ''
