{
  description = "dulynoted: dictated notes in one local store, served as a page and over MCP, replicated over iroh";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs =
    {
      self,
      nixpkgs,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];

      packagesFor =
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};

          dulynoted = pkgs.callPackage ./nix/package.nix {
            rev = self.shortRev or self.dirtyShortRev or "unknown";
          };
        in
        {
          inherit dulynoted;
          opentunnel = pkgs.callPackage ./nix/opentunnel.nix { };
          default = dulynoted;
        };

      # The built check: a VM with the module, real systemd and a shell whose
      # environment names nothing. Linux only, because it needs KVM.
      checksFor =
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          # nix/tests/vm.nix builds the test itself (pkgs.testers.runNixOSTest
          # with this flake's package), so this is its derivation.
          vm = import ./nix/tests/vm.nix {
            inherit pkgs;
            dulynoted = self.packages.${system}.dulynoted;
          };
        };

      # One module for the whole deployment: the service, the sync daemon and
      # the tunnel in front of it. Both packages are pinned to this flake's
      # build for the evaluating system; everything else stays a per-machine
      # option.
      dulynotedModule =
        { lib, pkgs, ... }:
        {
          imports = [
            ./nix/module.nix
            ./nix/tunnel-module.nix
          ];

          services.dulynoted.package =
            lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.dulynoted;
          services.dulynoted-tunnel.package =
            lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.opentunnel;
        };
    in
    {
      packages = nixpkgs.lib.genAttrs systems packagesFor;

      checks = nixpkgs.lib.genAttrs [ "x86_64-linux" ] checksFor;

      nixosModules = {
        dulynoted = dulynotedModule;
        default = dulynotedModule;
      };
    };
}
