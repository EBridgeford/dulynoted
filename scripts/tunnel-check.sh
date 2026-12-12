#!/usr/bin/env bash
# Offline gate for the tunnel package and its NixOS module.
#
# It builds the pinned client, evaluates the module in a minimal system, and
# runs the generated seed and wrapper scripts against a throwaway directory.
# Nothing here contacts the relay, creates a tunnel or opens a listener: every
# opentunnel call only reads local files (never `serve`, `up` or `route add`
# against the real binary).
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1

fail() {
  printf 'TUNNEL_CHECK: FAIL: %s\n' "$*" >&2
  exit 1
}

# Compiles go through the machine's build lane when it exists.
build() {
  if command -v orch-build >/dev/null 2>&1; then
    orch-build "$@"
  else
    "$@"
  fi
}

jq_() {
  if command -v jq >/dev/null 2>&1; then
    jq "$@"
  else
    nix shell nixpkgs#jq -c jq "$@"
  fi
}

# Last /nix/store path printed, ignoring any build-log noise.
last_store_path() {
  grep -E '^/nix/store/[a-z0-9]+-' | tail -n 1
}

tmp=$(mktemp -d /tmp/dnt.XXXXXX) || fail "mktemp"
trap 'rm -rf "$tmp"' EXIT

echo "== package"
if ! pkg=$(build nix build --impure --no-link --print-out-paths \
  --expr '(builtins.getFlake "nixpkgs").legacyPackages.x86_64-linux.callPackage ./nix/opentunnel.nix { }' \
  2>"$tmp/package.log"); then
  cat "$tmp/package.log" >&2
  fail "opentunnel package did not build"
fi
pkg=$(printf '%s\n' "$pkg" | last_store_path)
[ -x "$pkg/bin/opentunnel" ] || fail "package has no bin/opentunnel"
version=$("$pkg/bin/opentunnel" --version 2>&1) || fail "opentunnel --version failed"
case "$version" in
  opentunnel\ *) ;;
  *) fail "unexpected --version output: $version" ;;
esac
echo "package: $pkg ($version)"

echo "== module evaluation"
# The stub path is only a string to the eval: the gate writes the script it
# points at below, and a second ctl is built from the module's own mkCtl with it.
eval_json=$(nix eval --impure --json -f nix/tests/tunnel-eval.nix \
  --apply "f: f { stub = \"$tmp/stub\"; }" 2>"$tmp/eval.log") \
  || { cat "$tmp/eval.log" >&2; fail "the module did not evaluate"; }

check() {
  local name=$1 filter=$2
  printf '%s' "$eval_json" | jq_ -e "$filter" >/dev/null || fail "module: $name"
  echo "module: $name"
}

check "user and group" '.user == "tester" and .group == "tester"'
check "state and runtime directories" \
  '.stateDirectory == "dulynoted-tunnel" and .stateDirectoryMode == "0700" and .runtimeDirectory == "dulynoted-tunnel" and .runtimeDirectoryMode == "0700"'
check "the five XDG/HOME variables" \
  '.environment.HOME == "/var/lib/dulynoted-tunnel"
   and .environment.XDG_DATA_HOME == "/var/lib/dulynoted-tunnel/data"
   and .environment.XDG_CONFIG_HOME == "/var/lib/dulynoted-tunnel/config"
   and .environment.XDG_STATE_HOME == "/var/lib/dulynoted-tunnel/state"
   and .environment.XDG_RUNTIME_DIR == "/run/dulynoted-tunnel"'
# At the client's own default for `serve` (info) the journal would hold the route
# name and every visitor's address; the unit pins warn.
check "RUST_LOG keeps connection events out of the journal" \
  '.environment.RUST_LOG == "warn"'
check "ExecStart runs serve for the profile" \
  '.execStart | test("^\"[^\"]*/bin/opentunnel\" \"--profile\" \"dulynoted\" \"serve\"$")'
check "ExecStart does not take --proxy-protocol" \
  '(.execStart | contains("--proxy-protocol")) | not'
check "wants and after include the API and the network" \
  '(.wants | index("network-online.target")) != null
   and (.wants | index("dulynoted.service")) != null
   and (.after | index("network-online.target")) != null
   and (.after | index("dulynoted.service")) != null'
check "hardening" \
  '.hardening.noNewPrivileges == true
   and .hardening.protectSystem == "strict"
   and .hardening.protectHome == true
   and .hardening.privateTmp == true
   and .hardening.privateDevices == true
   and .hardening.lockPersonality == true
   and .hardening.restrictNamespaces == true
   and .hardening.restrictSUIDSGID == true
   and .hardening.limitCORE == 0
   and .hardening.protectClock == true
   and .hardening.protectHostname == true
   and .hardening.protectKernelLogs == true
   and .hardening.keyringMode == "private"
   and .hardening.removeIPC == true
   and (.hardening.restrictAddressFamilies | sort) == ["AF_INET", "AF_INET6", "AF_UNIX"]
   and .hardening.umask == "0077"
   and .hardening.restart == "always"'
check "the tunnel keeps all of /proc" \
  '.hardening.protectProc == null and .hardening.procSubset == null'
check "wrapper is a store path" '.wrapper | test("^/nix/store/[a-z0-9]+-dulynoted-tunnel$")'
check "plain variant keeps the same ExecStart" '.plainExecStart == .execStart'

echo "== generated scripts"
seed_drv=$(printf '%s' "$eval_json" | jq_ -r .execStartPreDrv)
wrapper_drv=$(printf '%s' "$eval_json" | jq_ -r .wrapperDrv)
plain_seed_drv=$(printf '%s' "$eval_json" | jq_ -r .plainExecStartPreDrv)
stub_ctl_drv=$(printf '%s' "$eval_json" | jq_ -r .stubCtlDrv)
for drv in "$seed_drv" "$wrapper_drv" "$plain_seed_drv" "$stub_ctl_drv"; do
  build nix-store --realise "$drv" >/dev/null 2>"$tmp/realise.log" \
    || { cat "$tmp/realise.log" >&2; fail "could not build $drv"; }
done
seed=$(printf '%s' "$eval_json" | jq_ -r .execStartPre)
wrapper=$(printf '%s' "$eval_json" | jq_ -r .wrapper)/bin/dulynoted-tunnel
plain_seed=$(printf '%s' "$eval_json" | jq_ -r .plainExecStartPre)
[ -x "$seed" ] || fail "seed script is not executable"
[ -x "$wrapper" ] || fail "wrapper script is not executable"
[ -x "$plain_seed" ] || fail "plain seed script is not executable"

ctl=$(grep -o '/nix/store/[a-z0-9]*-dulynoted-tunnel-ctl' "$wrapper" | head -n 1)
[ -n "$ctl" ] || fail "the wrapper does not exec the ctl script"
[ -x "$ctl" ] || fail "ctl script $ctl is not executable"

grep -q 'bin/id' "$wrapper" || fail "the wrapper has no user guard"
grep -q 'systemctl is-active' "$wrapper" || fail "the wrapper has no unit guard"
grep -q '^unset DBUS_SESSION_BUS_ADDRESS$' "$wrapper" || fail "the wrapper keeps the user bus"
grep -q 'XDG_RUNTIME_DIR=/run/dulynoted-tunnel' "$wrapper" || fail "the wrapper exports the unit's runtime dir"

# The shipped ctl runs the package's binary and nothing else: no environment
# variable may choose the program a shipped tool executes.
if grep -q 'DULYNOTED_TUNNEL_OPENTUNNEL' "$ctl"; then
  fail "the shipped ctl script reads an environment override for the binary"
fi
grep -qF "$pkg/bin/opentunnel" "$ctl" || fail "the shipped ctl script does not run $pkg/bin/opentunnel"

stub_ctl=$(printf '%s' "$eval_json" | jq_ -r .stubCtl)
[ -x "$stub_ctl" ] || fail "the stub ctl script is not executable"
case "$(cat "$stub_ctl")" in
  *"$tmp/stub"*) ;;
  *) fail "the stub ctl script does not run $tmp/stub" ;;
esac

echo "== seeded route"
XDG_CONFIG_HOME="$tmp/config" "$seed" || fail "the seed script failed"
route_file="$tmp/config/opentunnel/dulynoted.toml"
[ -f "$route_file" ] || fail "the seed wrote no route file"
mode=$(stat -c %a "$route_file")
[ "$mode" = "600" ] || fail "the route file is mode $mode, not 600"
route=$(sed -n '2s/^\([0-9a-f]\{16\}\) = .*$/\1/p' "$route_file")
[ -n "$route" ] || fail "the seeded route name is not 16 lowercase hex chars"
grep -qxF "$route = { target = \"127.0.0.1:8788\", proxy_protocol = \"v2\" }" "$route_file" \
  || fail "the seeded route line is not a v2 proxy-protocol table"
before=$(cat "$route_file")
XDG_CONFIG_HOME="$tmp/config" "$seed" || fail "the seed script failed on a second run"
[ "$before" = "$(cat "$route_file")" ] || fail "the seed changed an existing route file"

XDG_CONFIG_HOME="$tmp/plainconfig" "$plain_seed" || fail "the plain seed script failed"
plain_route_file="$tmp/plainconfig/opentunnel/dulynoted.toml"
grep -Eq '^[0-9a-f]{16} = "127\.0\.0\.1:8788"$' "$plain_route_file" \
  || fail "with proxyProtocol = null the seed wrote no plain target"

echo "== client parses the seeded route"
ot_home="$tmp/home"
ot_data="$tmp/data"
ot_config="$tmp/config"
ot_state="$tmp/state"
ot_run="$tmp/run"
mkdir -p "$ot_home" "$ot_data" "$ot_state" "$ot_run"
chmod 700 "$ot_data" "$ot_state" "$ot_run"

ot() {
  env HOME="$ot_home" \
    XDG_DATA_HOME="$ot_data" \
    XDG_CONFIG_HOME="$ot_config" \
    XDG_STATE_HOME="$ot_state" \
    XDG_RUNTIME_DIR="$ot_run" \
    "$pkg/bin/opentunnel" "$@"
}
ctlenv() {
  env HOME="$ot_home" \
    XDG_DATA_HOME="$ot_data" \
    XDG_CONFIG_HOME="$ot_config" \
    XDG_STATE_HOME="$ot_state" \
    XDG_RUNTIME_DIR="$ot_run" \
    "$@"
}

# Without an identity the client prints the bare route name on the left of the
# arrow; with one it prepends the tunnel hostname. Either way the arrow and the
# proxy-protocol option prove the seeded TOML parsed.
listed=$(ot --profile dulynoted route list 2>&1) || fail "route list failed on the seeded config: $listed"
[ "$listed" = "$route  →  127.0.0.1:8788 (proxy protocol v2)" ] \
  || fail "route list without an identity printed '$listed'"

echo "== wrapper url"
if err=$(ctlenv "$ctl" url 2>&1); then
  fail "url succeeded without a tunnel: $err"
fi
case "$err" in
  *"has no tunnel yet"*) ;;
  *) fail "url without a tunnel said: $err" ;;
esac

identity="$ot_data/opentunnel/dulynoted"
mkdir -p "$identity"
chmod 700 "$identity"
printf '%s\n' '{"id":"abcdefghijkl","hostname":"abcdefghijkl.opentunnel.xyz","certificateExpiry":"2030-01-01T00:00:00Z"}' \
  >"$identity/tunnel.json"
printf 'rly_gate_only\n' >"$identity/token"
printf 'gate\n' >"$identity/private-key.pem"
printf 'gate\n' >"$identity/certificate.pem"
printf 'gate\n' >"$identity/chain.pem"
chmod 600 "$identity"/*

url=$(ctlenv "$ctl" url 2>&1) || fail "url failed with a hand-written identity: $url"
[ "$url" = "https://$route.abcdefghijkl.opentunnel.xyz" ] || fail "url printed '$url'"
echo "url: $url"

status=$(ctlenv "$ctl" status 2>&1) || fail "status failed: $status"
case "$status" in
  *"Hostname: abcdefghijkl.opentunnel.xyz"*) ;;
  *) fail "status lost the hostname: $status" ;;
esac
case "$status" in
  *"Service: stopped"*) ;;
  *) fail "status did not read the (absent) control socket: $status" ;;
esac

passed=$(ctlenv "$ctl" route list 2>&1) || fail "pass-through failed: $passed"
[ "$passed" = "$route.abcdefghijkl.opentunnel.xyz  →  127.0.0.1:8788 (proxy protocol v2)" ] \
  || fail "pass-through printed '$passed'"

echo "== wrapper setup argv (stub binary, never the relay)"
cat >"$tmp/stub" <<'STUB'
#!/bin/sh
printf '%s\n' "$*" >> "$STUB_LOG"
case "$*" in
  *"route add"*) echo "Route 0123456789abcdef → 127.0.0.1:8788 already exists" ;;
  *"route list"*) printf '%s\n' "$STUB_ROUTE" ;;
esac
STUB
chmod +x "$tmp/stub"
stub_log="$tmp/stub.log"
stub_route="0123456789abcdef.abcdefghijkl.opentunnel.xyz  →  127.0.0.1:8788 (proxy protocol v2)"
setup_out=$(env STUB_LOG="$stub_log" STUB_ROUTE="$stub_route" \
  "$stub_ctl" setup 2>&1) || fail "setup failed against the stub"
last_line=$(printf '%s\n' "$setup_out" | tail -n 1)
[ "$last_line" = "https://0123456789abcdef.abcdefghijkl.opentunnel.xyz" ] \
  || fail "setup's last line was '$last_line'"
grep -qxF -- '--profile dulynoted route add 127.0.0.1:8788 --proxy-protocol v2' "$stub_log" \
  || fail "setup did not run route add with the seeded target and v2: $(cat "$stub_log")"

printf 'TUNNEL_CHECK: PASS\n'