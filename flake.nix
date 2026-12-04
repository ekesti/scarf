{
  description = "rustbridge - Rust <-> purego zero-CGO typed FFI bridge for Etch";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      devSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forDevSystems = nixpkgs.lib.genAttrs devSystems;
    in
    {
      devShells = forDevSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              go_1_27
              rustc
              cargo
              rustfmt
              clippy
            ];

            CGO_ENABLED = "0";
          };
        }
      );

      formatter = forDevSystems (system: nixpkgs.legacyPackages.${system}.nixfmt-tree);
    };
}
