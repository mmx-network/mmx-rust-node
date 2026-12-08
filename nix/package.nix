{
  lib,
  rustPlatform,
  pkg-config,
  zstd,
  vnx-rust,
  network-data,
  revision,
}:
let
  packages = [
    "-p"
    "mmx-node"
    "-p"
    "mmx-tools"
    "-p"
    "mmxwallet"
  ];
in
rustPlatform.buildRustPackage {
  pname = "mmx-rust-node";
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../schema
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;
  cargoBuildFlags = packages;

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ zstd ];
  env = {
    MMX_NODE_COMMIT = revision;
    CARGO_BUILD_JOBS = "2";
    CARGO_INCREMENTAL = "0";
    CARGO_PROFILE_RELEASE_DEBUG = "0";
  };

  postUnpack = ''
    mkdir -p "$sourceRoot/vendor"
    cp -r ${vnx-rust} "$sourceRoot/vendor/vnx-rust"
  '';

  # Keep the prefixed jemalloc built by the locked Rust crate.
  preBuild = ''
    unset JEMALLOC_OVERRIDE
  '';

  # Run the isolated transport checks without a reference checkout.
  cargoTestFlags = [
    "-p"
    "mmx-node"
    "--test"
    "node"
    "http_"
  ];

  postInstall = ''
    install -d "$out/share/mmx-rust-node"
    cp -r ${network-data}/config ${network-data}/data "$out/share/mmx-rust-node/"
  '';

  meta = {
    description = "Rust MMX full node, peer sync, and RPC server";
    license = lib.licenses.asl20;
    mainProgram = "mmx-node";
    platforms = lib.platforms.linux;
  };
}
