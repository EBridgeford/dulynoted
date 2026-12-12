Agents: read ../AGENTS.md before changing anything in this directory.

- `nix/package.nix` — package: the workspace built once as `dulynoted` (pname),
  with both binaries `dulynoted` and `dulynoted-sync`. The version comes from
  the workspace `Cargo.toml`; `src` is the flake's own source filtered down to
  the manifests, the workspace members and `web/` (minus `web/test`, the browser
  tests); the lock's git crates (tear) carry their `outputHashes`; SQLite stays
  bundled. `DULYNOTED_REV` is the flake revision, printed by `--version`.
- `nix/module.nix` — NixOS module `services.dulynoted`: the `dulynoted serve`
  unit on a loopback address, the `dulynoted-sync` unit when `sync.enable`, the
  `DULYNOTED_DB` environment variable, the data directory via tmpfiles, the
  firewall ports for sync and mDNS, and `tunnel.enable`, one switch that turns
  on the tunnel module below. Both units run as `services.dulynoted.user`, the
  login user, because they share one SQLite file with the user's shell and the
  MCP server OpenCode starts. All three units share one hardening set (no core
  dump, private keyring, no IPC left behind, no setuid/setgid gains, protected
  clock, hostname and kernel log); only the HTTP service also hides other
  processes (`ProtectProc`, `ProcSubset`). `SystemCallFilter` and
  `PrivateUsers` are deliberately not set: they need a real run of iroh and
  mDNS under the unit to validate.
- `nix/tunnel-module.nix` — NixOS module `services.dulynoted-tunnel`: one systemd
  unit running `opentunnel serve`, which publishes
  `https://<route>.<id>.opentunnel.xyz` to the loopback HTTP service, plus the
  `dulynoted-tunnel` wrapper for the one-time provisioning command.
- `nix/opentunnel.nix` — package: the opentunnel client pinned to v0.7.0, CLI and
  per-profile daemon only (the relay server is not built).
- `flake.nix` — inputs: nixpkgs only. Outputs: `packages.<system>.{dulynoted,
  opentunnel, default}` for x86_64-linux and aarch64-darwin, and
  `nixosModules.{dulynoted, default}`, which imports both modules and defaults
  the two `package` options to this flake's builds for the host system.
- `nix/tests/module-eval.nix` — the modules evaluated in minimal systems: the
  full deployment, the service alone, the module without the tunnel module, and
  three variants that must fail their assertions. `scripts/nix-check.sh` reads
  the generated units and firewall rules from it.
- `nix/tests/tunnel-eval.nix` — the tunnel module evaluated in a minimal system;
  `scripts/tunnel-check.sh` reads the generated unit and script paths from it.
  It also builds a second copy of the control script with a stub binary through
  the module's internal `services.dulynoted-tunnel.mkCtl` (a function of the
  opentunnel path), so the wrapper the gate ships never reads an environment
  variable for the program it runs.
- `scripts/nix-check.sh` — the offline gate for the flake, the package and the
  modules: builds both package outputs, checks the binaries and their linkage,
  evaluates the module variants and checks the flake. It never touches the
  running system or opens a listener.
- `scripts/tunnel-check.sh` — the offline gate for the tunnel package and module:
  builds the client, evaluates the module and runs the generated scripts in a
  temp dir. It never contacts the relay.

No configuration in this repository imports the modules. The flake is public at
github.com/EBridgeford/dulynoted, and the owner's config
(github.com/EBridgeford/eric-nixos) consumes it from `modules/dulynoted.nix`:
`inputs.dulynoted.url = "github:EBridgeford/dulynoted"`, then
`imports = [ inputs.dulynoted.nixosModules.default ]` and
`services.dulynoted = { enable = true; user = "<login user>"; ... }` for the host.
On a machine with the tunnel on, provisioning and pairing are:

    systemctl status dulynoted --no-pager
    dulynoted-tunnel setup                         # creates the tunnel; last line is the URL
    dulynoted pair phone --url "$(dulynoted-tunnel url)"

Deployment itself is a system configuration change on the machine that runs
the service, so it is described with the rest of the project's operation, not
here.