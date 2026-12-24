{
  description = "Reproducible PDF inspection, overlays, rendering, and verification via JSON manifests";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-parts.url = "github:hercules-ci/flake-parts";
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs@{ flake-parts, ... }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      imports = [ inputs.treefmt-nix.flakeModule ];

      perSystem =
        { pkgs, ... }:
        {
          packages.default = pkgs.rustPlatform.buildRustPackage {
            pname = "document-packet";
            version = "0.1.1";
            src = pkgs.lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.makeWrapper ];
            nativeCheckInputs = [ pkgs.poppler-utils ];
            DOCUMENT_PACKET_REQUIRE_POPPLER = "1";
            postInstall = ''
              wrapProgram "$out/bin/document-packet" \
                --prefix PATH : ${pkgs.lib.makeBinPath [ pkgs.poppler-utils ]}
            '';
            meta = {
              description = "Reproducible PDF inspection, overlays, rendering, and verification via JSON manifests";
              homepage = "https://github.com/conao3/rust-document-packet";
              license = pkgs.lib.licenses.asl20;
              mainProgram = "document-packet";
              platforms = pkgs.lib.platforms.unix;
            };
          };

          devShells.default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              cargo-deny
              clippy
              poppler-utils
              rust-analyzer
              rustc
              rustfmt
            ];
          };

          treefmt.programs = {
            nixfmt.enable = true;
            rustfmt = {
              enable = true;
              edition = "2024";
            };
          };
        };
    };
}
