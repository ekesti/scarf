{ pkgs, ... }:

{
  # Keep Go explicit instead of languages.go (which forces GOTOOLCHAIN=local)
  # so go.mod's go/toolchain directives work as expected.
  env = {
    CGO_ENABLED = "0";
    GOTOOLCHAIN = "auto";
  };

  languages = {
    nix = {
      enable = true;
      lsp.enable = true;
    };

    rust = {
      enable = true;
      toolchainFile = ./rust-toolchain.toml;
    };
  };

  packages = with pkgs; [
    bun
    delve
    go
    gofumpt
    golangci-lint
    gopls
    gotools
    just
    nixfmt-tree
    tombi
    yaml-language-server
  ];
}
