Agents: read ../AGENTS.md before changing anything in this directory.

- `nix/opentunnel.nix` — package: the opentunnel client pinned to v0.7.0, CLI and
  per-profile daemon only (the relay server is not built).
- `nix/tunnel-module.nix` — NixOS module `services.dulynoted-tunnel`: one systemd
  unit running `opentunnel serve`, which publishes
  `https://<route>.<id>.opentunnel.xyz` to the loopback HTTP service, plus the
  `dulynoted-tunnel` wrapper for the one-time provisioning command.
- `nix/tests/tunnel-eval.nix` — the module evaluated in a minimal system; the gate
  reads the generated unit and script paths from it.
- `scripts/tunnel-check.sh` — the offline gate for the two files above: builds the
  package, evaluates the module and runs the generated scripts in a temp dir. It
  never contacts the relay.

Setup, once the module is enabled with `user = "<login user>"`:

    systemctl status dulynoted-tunnel --no-pager   # idles until a tunnel exists
    dulynoted-tunnel setup                         # creates the tunnel; last line is the URL
    dulynoted pair phone --url "$(dulynoted-tunnel url)"