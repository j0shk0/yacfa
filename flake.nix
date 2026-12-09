{
  description = "yafca developer shell";
  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
  };
  outputs =
    {
      nixpkgs,
      rust-overlay,
      flake-utils,
      ...
    }:
    flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };
        rustToolchain = pkgs.rust-bin.stable."1.96.1".default.override {
          extensions = [
            "rust-src"
            "clippy"
            "rustfmt"
          ];
        };
      in
      {
        devShells.default = pkgs.mkShell {
          nativeBuildInputs = [ rustToolchain ];
          buildInputs = with pkgs; [
            cargo-about
            pkg-config
            rust-analyzer
          ];
          shellHook = ''
            toolchainDir="$HOME/.rust-rover/nix-toolchain"
            if [ "$(cat "$toolchainDir/.stamp" 2>/dev/null)" != "${rustToolchain}" ]; then
              chmod -R u+w "$toolchainDir" 2>/dev/null || true
              rm -rf "$toolchainDir"
              mkdir -p "$toolchainDir"
              cp -rs ${rustToolchain} "$toolchainDir/toolchain"
              echo "${rustToolchain}" > "$toolchainDir/.stamp"
            fi
            export RUST_SRC_PATH="$toolchainDir/toolchain/lib/rustlib/src/rust/library"
          '';
        };
      }
    );
}
