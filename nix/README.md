# MMX on NixOS

The flake builds the Rust node and its companion binaries in Cargo release mode
for x86-64 Linux. The deploy commands below build the current Rust source on
`main`. The lock file pins VNX and the MMX v1.5.3 chain configuration and genesis
data. Keep the VNX input and the `vendor/vnx-rust` submodule revision in sync
when updating the dependency.

The `apps` profile builds the website, browser wallet and explorer separately
from the node, with production wallet WASM and pinned npm dependencies.

| Profile | Services |
| --- | --- |
| `private` | The Rust node with its default settings. HTTP and VNX RPC stay on loopback. |
| `public-rpc` | Mainnet REST on plain HTTP port 80 via NGINX, with 200 concurrent HTTP connections. Outbound peers only. |
| `public-seed` | Mainnet TCP 11337, with an inbound admission limit of 500 peer connections, including outbound and pending sockets. |
| `apps` | Website, web wallet and explorer on HTTP port 80, selected by hostname. No node or database. |

The public node profiles run without wallet, farming, or timelord services.
The node and public RPC NGINX services have a soft and hard open-file limit
of 65,536.

## GhostRack

```bash
ghost nixos deploy "$INSTANCE" \
  --flake-ref 'github:mmx-network/mmx-rust-node/main#apps'

ghost nixos deploy "$INSTANCE" \
  --flake-ref 'github:mmx-network/mmx-rust-node/main#public-rpc'

ghost nixos deploy "$INSTANCE" \
  --flake-ref 'github:mmx-network/mmx-rust-node/main#public-seed'
```

For `public-rpc`, point the gateway HTTP proxy at guest port 80 and terminate
TLS at the gateway. Clients request paths such as `/node/info`. NGINX forwards
these under `/wapi/` on the node's loopback HTTP listener. Requests return HTTP
503 while the node is catching up with mainnet.

For `public-seed`, make TCP 11337 reachable on the instance's public IP.
Peers connect directly on that port.

For `apps`, route `mmx.network`, `www.mmx.network`, `wallet.mmx.network`, and
`explore.mmx.network` through the HTTPS gateway to guest port 80, preserving
the hostname. GhostRack owns visitor admission and rate limits; the guest runs
NGINX directly. See [web apps on NixOS](../docs/web-apps-nixos.md) for automatic
branch-following deployments, build checks and rollback.

## Standalone

The standalone `private` configuration assumes UEFI, an ext4 root filesystem
labeled `nixos`, and a FAT EFI partition labeled `EFI`. Adapt
[host.nix](host.nix) for a different layout, or import
`mmx-rust-node.nixosModules.private`, `mmx-rust-node.nixosModules.public-rpc`,
or `mmx-rust-node.nixosModules.public-seed` into an existing NixOS host.

```bash
nixos-rebuild build --flake .#private
sudo nixos-rebuild switch --flake .#private
```

## Database state

NixOS preserves `/var/lib/mmx-rust` across rebuilds. The default mainnet
database is at `/var/lib/mmx-rust/mainnet/db`. Use the `mmx-rust` account for
ownership when restoring Rust node state while the service is stopped. The C++
database uses a different on-disk format. A fresh Rust state directory syncs
from genesis.
