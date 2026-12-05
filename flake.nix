{
  description = "mcBrowser development environment";
  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
  outputs = { self, nixpkgs, ... }: {
    devShells = nixpkgs.lib.genAttrs [ "aarch64-darwin" "x86_64-darwin" "aarch64-linux" "x86_64-linux" ] (system:
      let pkgs = nixpkgs.legacyPackages.${system}; in {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc nodejs pnpm pkg-config ] ++ lib.optionals stdenv.isLinux [ webkitgtk_4_1 gtk3 libayatana-appindicator openssl librsvg ];
        };
      });
  };
}
