{
  description = "mihomo control plane: node agent, quota controller and subscription server";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      build = pkgs: pkgs.rustPlatform.buildRustPackage {
        pname = "xctrl";
        version = "0.1.0";
        src = self;
        cargoLock.lockFile = ./Cargo.lock;
        meta = {
          description = "mihomo control plane driven by a NixOS flake";
          homepage = "https://github.com/NONPLAYT/xctrl";
          license = pkgs.lib.licenses.mit;
          mainProgram = "xctrl";
          platforms = systems;
        };
      };
    in
    {
      packages = forAllSystems (pkgs: {
        default = build pkgs;
      } // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isx86_64 {
        aarch64 = build pkgs.pkgsCross.aarch64-multiplatform;
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc rustfmt clippy rust-analyzer ];
        };
      });
    };
}
