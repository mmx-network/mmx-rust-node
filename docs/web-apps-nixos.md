# MMX web apps on NixOS

Deploy `github:mmx-network/mmx-rust-node/main#apps` to a GhostRack NixOS
instance. It builds the website, production web wallet (including Rust/WASM),
and explorer from the pinned Cargo/npm dependencies. Docker and a local Nix
installation are not required when using GhostRack's hosted builder.

| HTTPS hostname at the gateway | Guest HTTP port | App |
| --- | --- | --- |
| `mmx.network`, `www.mmx.network` | 80 | Website |
| `wallet.mmx.network` | 80 | Web wallet |
| `explore.mmx.network` | 80 | Explorer |

The guest serves static files only. It does not run a node, wallet daemon, or
database and contains no wallet keys. Browsers contact `https://rpc.mmx.network`
directly. Wallet keys stay in the browser. Existing Docker deployments remain
available as a fallback; this profile does not migrate or stop them.

## Deploy and route the four hostnames

Create or select a **NixOS** instance, then deploy the profile:

```sh copy Copy Deployment Command
ghost nixos deploy "$INSTANCE" \
  --flake-ref 'github:mmx-network/mmx-rust-node/main#apps'
```

In GhostRack, route all four HTTPS hostnames to **guest port 80**, preserving
the public `Host` header. Terminate TLS at the gateway; the guest does not obtain
certificates or redirect HTTP. Keep public HTTPS enabled for the wallet's
browser crypto and clipboard APIs. If retaining a CDN, use the HTTPS gateway
as its origin with the matching hostname, or a reachable guest HTTP origin as
appropriate for that instance's networking. Do not send the old Docker port
8080 to this profile.

`GET /healthz` returns `200 ok` for any hostname, through both HAProxy and NGINX.
Other requests with unknown hostnames return 404. Configure gateway readiness
against `/healthz` on port 80. Keep the existing origin available until the new
gateway routes and all four public hostnames have been checked.

## Follow main automatically

Use an instance-scoped **Deploy key** in GhostRack and its key ID below. The
automation rule refers to the ID, not the secret. With a current GhostRack CLI,
this example follows verified source events on `main`, with at most four builds
per UTC day and one hour per build:

```sh copy Copy Automation Commands
ghost nixos automation set "$INSTANCE" \
  --deploy-key "$DEPLOY_KEY_ID" \
  --source 'github:mmx-network/mmx-rust-node' \
  --kind branch --reference main \
  --output nixosConfigurations.apps.config.system.build.toplevel \
  --events --daily-limit 4 --max-seconds 3600

ghost nixos automation status "$INSTANCE"
```

Alternatively, configure a scheduled rule by replacing `--events` with
`--time 00:00 --repeat-hours 24`. Times use **UTC**, so 00:00 UTC is 07:00 in
Bangkok. Setting a rule enables future deployments; it is a separate action from
adding this profile to the repository. Inspect the rule's latest build and
deployment status after enabling it. Source events do not wait for GitHub CI;
the system build itself requires the HTTP checks described below to pass.

To pause, read the current rule version from `automation status`, then run
`ghost nixos automation pause "$INSTANCE" --version "$VERSION"`. Pause the rule
before rolling back so the next event cannot immediately replace the rollback.
Use `ghost nixos rollback "$INSTANCE" "$GENERATION"` for a retained generation.

## Override hostnames, RPC, or trusted proxies

Import `mmx-rust-node.nixosModules.apps` into your own flake together with the
GhostRack guest module. These options are declarative replacements for the
Docker environment variables:

```nix
services.mmx-apps = {
  port = 80;
  hosts = {
    wallet = "wallet.example.org";
    explorer = "explore.example.org";
    website = "example.org";
    websiteWww = "www.example.org";
  };
  package = mmx-rust-node.packages.x86_64-linux.apps.override {
    rpcUrl = "https://rpc.example.org/api";
  };
  # Use only the actual immediate gateway's source address or narrow CIDR.
  # trustedProxyCidrs = [ "192.0.2.10/32" ];
  # clientIpHeader = "X-Forwarded-For";
};
```

The default trusts **no forwarded IP headers**. Behind a gateway, visitors share
the gateway's source-IP budget until you set its actual immediate-peer CIDR and
the header it supplies. That header must contain one validated visitor IP, not
an arbitrary `X-Forwarded-For` chain. Never trust all source addresses to avoid
rate limits. The guest cannot count browser connections terminating at the
gateway, only connections and requests reaching the guest. See the
[origin admission policy](web-apps-docker.md#connection-and-request-limits)
for the shared IPv4/IPv6 limits and proxy trust contract.

The RPC URL is compiled into the wallet and explorer and their security
policies, so changing it rebuilds the apps. Hostname overrides change routing;
the apps' public links, canonical URLs, and sitemaps still name `mmx.network`.

## Build checks gate each generation

```sh copy Copy Build Commands
nix build --cores 2 --max-jobs 1 \
  .#nixosConfigurations.apps.config.system.build.toplevel
nix build --cores 2 --max-jobs 1 .#checks.x86_64-linux.apps-custom
```

`system.checks` runs the built NGINX and HAProxy with the generated configuration
and production files in an isolated loopback fixture before accepting a system
build. It checks all three sites, host isolation, wallet popup/SDK policies,
gzip delivery through a proxy, cache/error headers, exact WASM bytes and ranges,
and recovery after restarting NGINX. The existing admission tests exercise
connection caps, request rates, IPv6 prefixes, deadlines, and forwarded-header
handling with the Nix binaries. CI also builds custom hostnames, port and RPC URL.
These checks do not boot a guest or prove gateway, DNS, TLS, or CDN configuration.

When changing an app's `package-lock.json`, update its `npmHashes` entry in
`nix/apps-package.nix`. Set that entry to `lib.fakeHash`, build the app, then
replace it with the `got: sha256-...` value reported by Nix's hash mismatch.
The dependency hash deliberately rejects lockfile changes until it is updated.

The pinned npm fetcher uses HTTP/1.1 for dependency downloads to avoid HTTP/2
framing failures that it does not retry. HTTPS, the pinned cache format and
dependency hashes remain unchanged. This setting affects builds only, not
browser or gateway connections.

NGINX and HAProxy run as `mmx-apps` under separate systemd services with restart
on failure, read-only system protection and a shared private `/run/mmx-apps`
socket. Only HAProxy can bind privileged ports. Both have a 32,768-descriptor
limit. Inspect startup and request logs with:

```sh copy Copy Log Command
journalctl -u mmx-apps-nginx -u mmx-apps-haproxy -f
```

Build outputs and security policies live in the immutable Nix store. Runtime
files are disposable; no application state needs migration. As with the Docker
origin, one generation serves one asset set. Retain old hashed assets at the
CDN/object origin if older open browser sessions must load lazy chunks after an
upgrade. No cold-file latency, throughput, or memory parity claim is made for
the NixOS deployment.
