#!/usr/bin/env python3
"""Check the NixOS origin with its built apps, native binaries and rendered configs.

Only listeners and runtime paths move to a disposable directory/port. Reuse the
image's content checks so the two deployment paths enforce the same HTTP policy.
"""

import argparse
import gzip
import importlib.util
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("image_test", HERE / "test-image.py")
http = importlib.util.module_from_spec(spec)
spec.loader.exec_module(http)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ["package", "nginx-config", "haproxy-config", "rpc-origin",
                 "wallet", "explorer", "website", "website-www", "client-ip-header"]:
        parser.add_argument(f"--{name}", required=True)
    parser.add_argument("--port", type=int, required=True)
    args = parser.parse_args()
    rpc = urlsplit(args.rpc_origin)
    rpc_origin = f"{rpc.scheme}://{rpc.netloc}"
    unknown = "unknown.invalid"
    while unknown in {host.lower() for host in [args.wallet, args.explorer, args.website, args.website_www]}:
        unknown = "x." + unknown

    # A fixture may stand in for a configured loopback proxy. Always supply a
    # single synthetic visitor IP; untrusted listeners must ignore it. This
    # keeps the shared content checks usable with either trust configuration.
    request_once = http.request_once

    def visitor_request(port, host, path="/", method="GET", headers=None):
        return request_once(port, host, path, method,
                            {args.client_ip_header: "198.18.0.1", **(headers or {})})

    http.request_once = visitor_request

    with tempfile.TemporaryDirectory(prefix="mmx-apps-") as temp:
        root = Path(temp)
        # Reserve an ephemeral port only for the fixture. No privileged port or
        # writable /run is needed in the build sandbox.
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        nginx = root / "nginx.conf"
        frontend = root / "haproxy.cfg"
        nginx.write_text(Path(args.nginx_config).read_text().replace("/run/mmx-apps", temp))
        frontend.write_text(Path(args.haproxy_config).read_text()
                            .replace("/run/mmx-apps", temp)
                            .replace(f":{args.port}", f":{port}"))
        subprocess.run(["nginx", "-t", "-e", "stderr", "-c", str(nginx)], check=True)
        subprocess.run(["haproxy", "-c", "-f", str(frontend)], check=True)
        processes = []
        with (root / "log").open("w+") as log:
            try:
                for command in [["nginx", "-e", "stderr", "-c", str(nginx), "-g", "daemon off;"],
                                ["haproxy", "-db", "-f", str(frontend)]]:
                    processes.append(subprocess.Popen(command, stdout=log, stderr=log))
                for _ in range(100):
                    assert all(p.poll() is None for p in processes), "origin exited during startup"
                    try:
                        if http.request(port, unknown, "/healthz")[0] == 200:
                            break
                    except OSError:
                        pass
                    time.sleep(0.05)
                else:
                    raise AssertionError("origin did not become ready")

                for host, wallet, website in [(args.wallet, True, False),
                                              (args.explorer, False, False),
                                              (args.website, False, True)]:
                    http.check_site(port, host, rpc_origin, wallet, website)
                assert http.request(port, args.website_www)[2] == http.request(port, args.website)[2]
                status, headers, _ = http.request(port, unknown)
                assert status == 404 and headers["cache-control"] == "no-store"

                wallet_root = Path(args.package) / "share/mmx-apps/wallet"
                wasm, = (wallet_root / "assets").glob("*.wasm")
                path = "/" + str(wasm.relative_to(wallet_root))
                expected = wasm.read_bytes()
                status, headers, body = http.request(port, args.wallet, path)
                assert status == 200 and body == expected and body[:4] == b"\x00asm"
                assert headers["content-type"] == "application/wasm"
                assert headers["cache-control"] == "public, max-age=31536000, immutable"
                status, _, body = http.request(port, args.wallet, path, headers={"Range": "bytes=7-30"})
                assert status == 206 and body == expected[7:31]
                status, headers, body = http.request(port, args.wallet, path,
                                                    headers={"Accept-Encoding": "gzip", "Via": "gateway"})
                assert status == 200 and headers["content-encoding"] == "gzip"
                assert gzip.decompress(body) == expected
                for host in [args.explorer, args.website]:
                    assert http.request(port, host, path)[0] == 404
                # Replacing a service process must not require rebuilding or
                # mutating the store, or leave a stale socket that blocks it.
                processes[0].terminate()
                processes[0].wait(timeout=5)
                processes[0] = subprocess.Popen(
                    ["nginx", "-e", "stderr", "-c", str(nginx), "-g", "daemon off;"],
                    stdout=log, stderr=log)
                for _ in range(100):
                    if http.request(port, args.wallet, "/healthz")[0] == 200:
                        break
                    time.sleep(0.05)
                else:
                    raise AssertionError("origin did not recover after NGINX restart")
            except BaseException:
                log.flush()
                log.seek(0)
                print(log.read())
                raise
            finally:
                for process in reversed(processes):
                    if process.poll() is None:
                        process.terminate()
                    process.wait(timeout=5)
    print("NixOS origin: routing, isolation, policies, caching, gzip, exact WASM/ranges and restart passed")


if __name__ == "__main__":
    main()
