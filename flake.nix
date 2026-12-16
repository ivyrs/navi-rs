{
  description = "navi-rs: a Discord music bot backed by a Navidrome library";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "x86_64-darwin" "aarch64-darwin" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: let
        web = pkgs.buildNpmPackage {
          pname = "navi-rs-web";
          version = "0.2.0";
          src = ./web;
          npmDeps = pkgs.importNpmLock { npmRoot = ./web; };
          npmConfigHook = pkgs.importNpmLock.npmConfigHook;
          installPhase = ''
            runHook preInstall
            mkdir -p $out
            cp -r dist/* $out/
            runHook postInstall
          '';
        };
      in {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "navi-rs";
          version = "0.2.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ pkgs.pkg-config pkgs.cmake ];
          buildInputs = [ pkgs.libopus pkgs.sqlite ];
          postInstall = ''
            mkdir -p $out/share/navi-rs/web/dist
            cp -r ${web}/* $out/share/navi-rs/web/dist/
          '';
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc clippy rustfmt rust-analyzer pkg-config cmake libopus nodejs ];
        };
      });
    };
}
