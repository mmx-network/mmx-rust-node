{
  lib,
  stdenvNoCC,
  rustPlatform,
  buildNpmPackage,
  fetchNpmDeps,
  prefetch-npm-deps,
  nodejs_24,
  wasm-bindgen-cli_0_2_127,
  lld,
  util-linux,
  vnx-rust,
  rpcUrl ? "https://rpc.mmx.network",
}:
let
  walletWasm = rustPlatform.buildRustPackage {
    pname = "mmx-wallet-wasm";
    version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions [
        ../Cargo.toml
        ../Cargo.lock
        ../crates
        ../schema
        ../apps/wallet/scripts/build-wasm.sh
      ];
    };
    cargoLock.lockFile = ../Cargo.lock;
    nativeBuildInputs = [
      wasm-bindgen-cli_0_2_127
      util-linux
    ];
    auditable = false;
    doCheck = false; # Browser bindings cannot run as native Cargo tests.
    dontStrip = true;
    env.CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_LINKER = "${lld}/bin/wasm-ld";
    postUnpack = ''
      mkdir -p "$sourceRoot/vendor"
      cp -r ${vnx-rust} "$sourceRoot/vendor/vnx-rust"
    '';
    buildPhase = ''
      runHook preBuild
      bash apps/wallet/scripts/build-wasm.sh
      runHook postBuild
    '';
    installPhase = ''
      runHook preInstall
      mkdir -p "$out"
      cp -r apps/wallet/src/backend/web/pkg/. "$out/"
      runHook postInstall
    '';
  };

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../apps
      ../deploy/apps/fingerprint.ts
    ];
  };
  npmHashes = {
    wallet = "sha256-8aoxMYjSbiEVae9miARJTQjArKPSRe39RmpuSd8Ix/Q=";
    explorer = "sha256-GFRNf2hHGe89sLTprDW7S9rgDIPzybpp7WtO58OXzKg=";
    website = "sha256-1fnU4Bi4bMTv2qFvLWqk6JZj19oMqlsBGC2lyZzI97A=";
  };
  frontend =
    name:
    (buildNpmPackage.override {
      fetchNpmDeps = fetchNpmDeps.override {
        # isahc treats HTTP/2 stream errors as permanent, bypassing retries.
        # Limit only registry fetching to HTTP/1.1; keep the pinned cache format.
        prefetch-npm-deps = prefetch-npm-deps.overrideAttrs (old: {
          postPatch = (old.postPatch or "") + ''
            substituteInPlace src/util.rs \
              --replace-fail 'Request::get(url.as_str()).redirect_policy' \
                'Request::get(url.as_str()).version_negotiation(isahc::config::VersionNegotiation::http11()).redirect_policy'
          '';
        });
      };
    })
      {
        pname = "mmx-${name}-web";
        version = (lib.importJSON (../apps + "/${name}/package.json")).version;
        inherit src;
        nodejs = nodejs_24;
        sourceRoot = "source/apps/${name}";
        npmDepsHash = npmHashes.${name};
        npmBuildScript = if name == "wallet" then "build:web" else "build";
        env = {
          VITE_RPC_URL = rpcUrl;
          GOMAXPROCS = "2";
          UV_THREADPOOL_SIZE = "2";
          PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD = "1";
        };
        preBuild = lib.optionalString (name == "wallet") ''
          mkdir -p src/backend/web/pkg
          cp -r ${walletWasm}/. src/backend/web/pkg/
        '';
        installPhase = ''
          runHook preInstall
          mkdir -p "$out"
          cp -r dist/${lib.optionalString (name == "wallet") "web/"}. "$out/"
          runHook postInstall
        '';
      };
  sites = lib.genAttrs [ "wallet" "explorer" "website" ] frontend;
in
stdenvNoCC.mkDerivation {
  pname = "mmx-apps";
  version = "1.0.0";
  dontUnpack = true;
  nativeBuildInputs = [ nodejs_24 ];
  buildPhase = ''
    mkdir -p deploy/apps apps/wallet/dist apps/explorer apps/website
    cp -r ${sites.wallet} apps/wallet/dist/web
    cp -r ${sites.explorer} apps/explorer/dist
    cp -r ${sites.website} apps/website/dist
    chmod -R u+w apps
    node ${../deploy/apps/prepare.mjs} "$PWD"
  '';
  installPhase = ''
    mkdir -p "$out/share/mmx-apps" "$out/etc/nginx"
    cp -r apps/wallet/dist/web "$out/share/mmx-apps/wallet"
    cp -r apps/explorer/dist "$out/share/mmx-apps/explorer"
    cp -r apps/website/dist "$out/share/mmx-apps/website"
    cp -r deploy/apps/generated "$out/etc/nginx/mmx"
    cp ${../deploy/apps/locations.conf} "$out/etc/nginx/mmx/locations.conf"
  '';
  passthru = { inherit walletWasm sites rpcUrl; };
  meta = {
    description = "MMX website, web wallet and explorer static origin";
    license = lib.licenses.asl20;
    platforms = lib.platforms.linux;
  };
}
