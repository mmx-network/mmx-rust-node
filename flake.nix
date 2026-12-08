{
  description = "Private, public RPC, and public seed NixOS configurations for the Rust MMX node";

  inputs = {
    ghostrack.url = "github:GhostRack-io/nixos-ghostrack";
    nixpkgs.follows = "ghostrack/nixpkgs";

    # GitHub flake references do not include the checked-out VNX submodule.
    vnx-rust = {
      url = "github:mmx-network/vnx-rust/2403c60da9ac40d4e2688ad0cc5ba2565920801a";
      flake = false;
    };
    network-data = {
      url = "github:madMAx43v3r/mmx-node/v1.5.3";
      flake = false;
    };
  };

  outputs =
    {
      self,
      ghostrack,
      nixpkgs,
      vnx-rust,
      network-data,
    }:
    let
      system = "x86_64-linux";
      package = nixpkgs.legacyPackages.${system}.callPackage ./nix/package.nix {
        inherit vnx-rust network-data;
        revision = self.rev or (self.dirtyRev or "rust");
      };

      private = {
        imports = [ ./nix/node.nix ];
        services.mmx-rust-node = {
          enable = true;
          inherit package;
        };
      };

      publicNode = {
        imports = [ private ];
        services.mmx-rust-node.settings = {
          wallet = false;
          timelord = false;
        };
      };

      public-rpc = {
        imports = [
          publicNode
          ./nix/public-rpc.nix
        ];
      };

      public-seed = {
        imports = [ publicNode ];

        services.mmx-rust-node.settings."Router.json" = {
          host = "0.0.0.0";
          port = 11337;
          max_connections = 500;
        };

        networking.firewall.allowedTCPPorts = [ 11337 ];
      };

      ghostrackGuest = {
        imports = [ ghostrack.nixosModules.ghostrack ];
        system.stateVersion = "26.11";
        networking.firewall.enable = true;
      };

      configuration = modules: nixpkgs.lib.nixosSystem { inherit system modules; };
    in
    {
      packages.${system}.default = package;

      nixosModules = {
        inherit private public-rpc public-seed;
      };

      nixosConfigurations = {
        private = configuration [
          ./nix/host.nix
          private
        ];
        public-rpc = configuration [
          ghostrackGuest
          public-rpc
        ];
        public-seed = configuration [
          ghostrackGuest
          public-seed
        ];
      };
    };
}
