{
  description = "modde development inputs (formatter, LSP shell, and visual-rubric docs tooling)";

  inputs = {
    nixpkgs-dev.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs-dev";
    };

    nix-opencode-lsp = {
      url = "github:caniko/nix-opencode-lsp/trunk";
      inputs.nixpkgs.follows = "nixpkgs-dev";
    };

    visual-rubric = {
      url = "github:caniko/visual-rubric";
      inputs.nixpkgs.follows = "nixpkgs-dev";
      inputs.treefmt-nix.follows = "treefmt-nix";
      inputs.harbor-rs.url = "github:caniko/harbor-rs/a65fc1b30ae9cd9bce0eab45d9fcb1f0c4cc2d2a";
      inputs.plinth.url = "github:caniko/plinth/7ee19cff0f32637071b8b0e5badb8099ee8511fc";
      inputs.plinth.inputs.harbor-rs.follows = "visual-rubric/harbor-rs";
    };
  };

  outputs = _: {};
}
