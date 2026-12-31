{
  description = "Neodymium - self-hosted torrent indexer and Torznab server";

  inputs = {
    nixpkgs.url = "nixpkgs";
  };

  outputs = { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = f:
        nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;

      mkNeodymium = pkgs:
        let
          inherit (pkgs) lib stdenv rustPlatform pnpm pnpmConfigHook fetchPnpmDeps nodejs_22;
          frontendSrc = lib.fileset.toSource {
            root = ./web;
            fileset = lib.fileset.unions [
              ./web/package.json
              ./web/pnpm-lock.yaml
              ./web/pnpm-workspace.yaml
              ./web/index.html
              ./web/tsconfig.json
              ./web/vite.config.ts
              ./web/public
              ./web/src
            ];
          };
          frontend = stdenv.mkDerivation {
            pname = "neodymium-web";
            inherit version;
            src = frontendSrc;
            pnpmDeps = fetchPnpmDeps {
              pname = "neodymium-web";
              inherit version pnpm;
              src = frontendSrc;
              fetcherVersion = 5;
              hash = "sha256-HCxGqwxGhqBDDtknvGNJjjIqjg/pAXxFW9Csgm9YsK8=";
            };
            nativeBuildInputs = [ nodejs_22 pnpm pnpmConfigHook ];
            buildPhase = ''
              runHook preBuild
              pnpm run build
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              mkdir -p $out
              cp -r dist $out/dist
              runHook postInstall
            '';
          };
        in
        rustPlatform.buildRustPackage {
          pname = "neodymium";
          inherit version;
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./LICENSE
              ./build.rs
              ./sites
              ./src
            ];
          };
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.zstd ];
          preBuild = ''
            mkdir -p web
            cp -r ${frontend}/dist web/dist
          '';
          doCheck = false;
          postInstall = ''
            install -Dm644 LICENSE $out/share/licenses/neodymium/LICENSE
          '';
          meta = with lib; {
            description = "Self-hosted BitTorrent DHT crawler, meta-search indexer, and Torznab server";
            homepage = "https://github.com/kapsikkum/neodymium";
            license = licenses.mit;
            mainProgram = "neodymium";
            platforms = platforms.linux ++ platforms.darwin;
          };
        };
    in
    {
      packages = forAllSystems (pkgs:
        let neodymium = mkNeodymium pkgs; in {
          inherit neodymium;
          default = neodymium;
        });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            rustc
            cargo
            clippy
            rustfmt
            pkg-config
            nodejs_22
            pnpm
          ];
        };
      });

      nixosModules = {
        default = import ./nix/module.nix { inherit self; };
        neodymium = self.nixosModules.default;
      };

      overlays.default = final: prev: {
        neodymium = self.packages.${final.system}.default;
      };
    };
}
