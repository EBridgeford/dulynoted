#!/usr/bin/env bash
# Offline gate for the flake, the dulynoted package and its NixOS modules.
#
# It builds the package outputs, checks the two binaries (linkage and version
# output), evaluates the module in minimal systems (three of which must fail
# their assertions), runs the module on a VM under real systemd, and checks the
# flake itself. The VM is the only part that starts a service; it is a build, so
# nothing here touches the running system.
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1

fail() {
  printf 'NIX_CHECK: FAIL: %s\n' "$*" >&2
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

# A flake only sees files git tracks; the first build on a fresh checkout would
# silently miss them.
untracked=$(git ls-files --others --exclude-standard -- \
  flake.nix flake.lock Cargo.toml Cargo.lock crates apps web nix 2>/dev/null)
if [ -n "$untracked" ]; then
  fail "the flake does not see untracked files; git add: $(printf '%s' "$untracked" | tr '\n' ' ')"
fi

tmp=$(mktemp -d /tmp/dulynoted-nix.XXXXXX) || fail "mktemp"
trap 'rm -rf "$tmp"' EXIT

# Both binaries print "dulynoted[-sync] <version> rev=<revision> db=<path|per-user>",
# the revision and the default database baked in by the package build.
version_ok() {
  case "$1" in
    "dulynoted "*" rev="*) return 0 ;;
    "dulynoted-sync "*" rev="*) return 0 ;;
  esac
  return 1
}

echo "== package"
if ! out=$(build nix build .#dulynoted --no-link --print-out-paths 2>"$tmp/package.log"); then
  cat "$tmp/package.log" >&2
  fail "nix build .#dulynoted"
fi
pkg=$(printf '%s\n' "$out" | last_store_path)
case "$pkg" in
  /nix/store/*-dulynoted-*) ;;
  *) fail "unexpected package path: $pkg" ;;
esac

for bin in dulynoted dulynoted-sync; do
  [ -x "$pkg/bin/$bin" ] || fail "package has no bin/$bin"
done
echo "package: $pkg"

if command -v ldd >/dev/null 2>&1; then
  ldd_out=$(ldd "$pkg/bin/dulynoted" 2>&1 && ldd "$pkg/bin/dulynoted-sync" 2>&1) \
    || fail "ldd failed: $ldd_out"
else
  ldd_out=$(nix shell nixpkgs#glibc -c sh -c \
    "ldd '$pkg/bin/dulynoted' && ldd '$pkg/bin/dulynoted-sync'" 2>&1) || fail "ldd failed: $ldd_out"
fi
case "$ldd_out" in
  *libsqlite3*) fail "the binaries link a system libsqlite3 instead of the bundled source" ;;
esac
[ -n "$ldd_out" ] || fail "ldd printed nothing"
echo "linkage: no libsqlite3"

for bin in dulynoted dulynoted-sync; do
  version=$("$pkg/bin/$bin" --version 2>&1) || true
  version_ok "$version" || fail "unexpected $bin --version output: $version"
  # This flake's own package carries no database: it is what `nix run` gives a
  # person, and the per-user default is the right answer there. Only the
  # module's finalPackage is built with a path.
  case "$version" in
    *" db=per-user") ;;
    *) fail "the flake's $bin has a built-in database: $version" ;;
  esac
  echo "$bin --version: $version"
done

flake_default=$(nix eval --json .#dulynoted.passthru.defaultDb 2>"$tmp/defaultdb.log") \
  || { cat "$tmp/defaultdb.log" >&2; fail "nix eval .#dulynoted.passthru.defaultDb"; }
[ "$flake_default" = "null" ] \
  || fail "the flake's package carries a built-in database: defaultDb is $flake_default"
echo "package: no built-in database (defaultDb null)"

echo "== opentunnel package"
if ! out=$(build nix build .#opentunnel --no-link --print-out-paths 2>"$tmp/opentunnel.log"); then
  cat "$tmp/opentunnel.log" >&2
  fail "nix build .#opentunnel"
fi
opentunnel=$(printf '%s\n' "$out" | last_store_path)
[ -x "$opentunnel/bin/opentunnel" ] || fail "opentunnel package has no bin/opentunnel"
echo "opentunnel: $opentunnel"

echo "== module evaluation"
eval_json=$(nix eval --impure --json -f nix/tests/module-eval.nix --apply 'f: f { }' 2>"$tmp/eval.log") \
  || { cat "$tmp/eval.log" >&2; fail "the module did not evaluate"; }

check() {
  local name=$1 filter=$2
  printf '%s' "$eval_json" | jq_ -e "$filter" >/dev/null || fail "module: $name"
  echo "module: $name"
}

# The module's own package path. It is the same derivation as the built one
# except for the revision baked into `rev` (the eval has no git revision in
# impure mode), so only the name and version are compared.
evalpkg=$(printf '%s' "$eval_json" | jq_ -r .package)
[ "${evalpkg#/nix/store/*-}" = "${pkg#/nix/store/*-}" ] \
  || fail "the module's package is $evalpkg, not this flake's dulynoted"

# The package the module installs and runs: the same build with the data
# directory's database compiled in.
evalfinal=$(printf '%s' "$eval_json" | jq_ -r .finalPackage)
case "$evalfinal" in
  /nix/store/*-dulynoted-*) ;;
  *) fail "the module's finalPackage is '$evalfinal'" ;;
esac

# Same, with that package in $pkg.
check_final() {
  local name=$1 filter=$2
  printf '%s' "$eval_json" | jq_ -e --arg pkg "$evalfinal" "$filter" >/dev/null || fail "module: $name"
  echo "module: $name"
}
check_final "the binary that carries the path is the one installed and run" \
  '(.systemPackages | index($pkg) != null)
   and (.service.execStart | startswith($pkg + "/bin/dulynoted "))
   and (.sync.execStart | startswith($pkg + "/bin/dulynoted-sync "))'
check_final "finalPackage carries the database path" \
  '.finalPackageDefaultDb == "/var/lib/dulynoted/notes.db"'
check_final "both units name the path finalPackage carries" \
  '[.service.execStart, .sync.execStart]
   | map(. as $a | ($a | split(" ")) as $w | ($w | index("--db")) as $i | $w[$i + 1])
   | . == ["/var/lib/dulynoted/notes.db", "/var/lib/dulynoted/notes.db"]'
check_final "no DULYNOTED_ variable reaches a session" \
  '[.variableNames[] | select(startswith("DULYNOTED_"))] == []'
check "the tmpfiles rule" '.tmpfiles | index("d /var/lib/dulynoted 0700 tester tester -") != null'
check "firewall opens the sync port and mDNS" '(.firewallUdpPorts | sort) == [5353, 47810]'
check "the user and group on all three units" \
  '.service.user == "tester" and .service.group == "tester"
   and .sync.user == "tester" and .sync.group == "tester"
   and .tunnel.user == "tester" and .tunnel.group == "tester"'
check "proxyProtocol follows the tunnel" '.proxyProtocol == true'
check "the tunnel gets this bind address and a seeded v2 header" \
  '.tunnel.enable == true and .tunnel.localTarget == "127.0.0.1:8788" and .tunnel.proxyProtocol == "v2"'
check "no assertion fails" '.failedAssertions == []'

check "service ordering" '.service.wantedBy == ["multi-user.target"] and .service.after == ["network.target"]'
check "sync ordering" \
  '.sync.wantedBy == ["multi-user.target"]
   and (.sync.after | sort) == ["dulynoted.service", "network-online.target"]'
check "nothing ties the units together" \
  '.service.requires == [] and .service.bindsTo == [] and .service.partOf == []
   and .sync.requires == [] and .sync.bindsTo == [] and .sync.partOf == []'

hardening_filter='.hardening.noNewPrivileges == true
  and .hardening.protectSystem == "strict"
  and .hardening.protectHome == true
  and .hardening.privateTmp == true
  and .hardening.privateDevices == true
  and .hardening.protectKernelTunables == true
  and .hardening.protectKernelModules == true
  and .hardening.protectControlGroups == true
  and (.hardening.restrictAddressFamilies | sort) == ["AF_INET", "AF_INET6", "AF_UNIX"]
  and .hardening.restrictNamespaces == true
  and .hardening.lockPersonality == true
  and .hardening.memoryDenyWriteExecute == true
  and .hardening.restrictRealtime == true
  and .hardening.restrictSUIDSGID == true
  and .hardening.limitCORE == 0
  and .hardening.protectClock == true
  and .hardening.protectHostname == true
  and .hardening.protectKernelLogs == true
  and .hardening.keyringMode == "private"
  and .hardening.removeIPC == true
  and .hardening.systemCallArchitectures == "native"
  and .hardening.capabilityBoundingSet == []
  and .hardening.umask == "0077"
  and .hardening.readWritePaths == ["/var/lib/dulynoted"]
  and .hardening.restart == "always"
  and .hardening.restartSec == 5'
check "service hardening" ".service | $hardening_filter"
check "sync hardening" ".sync | $hardening_filter"
check "the service sees only its own processes" \
  '.service.hardening.protectProc == "invisible" and .service.hardening.procSubset == "pid"'
check "the sync daemon keeps all of /proc" \
  '.sync.hardening.protectProc == null and .sync.hardening.procSubset == null'
check "the service denies every address but loopback" \
  '.service.hardening.ipAddressDeny == "any" and .service.hardening.ipAddressAllow == "localhost"'
check "the sync daemon keeps its LAN access" \
  '.sync.hardening.ipAddressDeny == null and .sync.hardening.ipAddressAllow == null'

want_service="$evalfinal/bin/dulynoted --db /var/lib/dulynoted/notes.db --node evalhost serve --bind 127.0.0.1:8788 --proxy-protocol"
got_service=$(printf '%s' "$eval_json" | jq_ -r .service.execStart)
[ "$got_service" = "$want_service" ] || fail "service ExecStart is '$got_service', want '$want_service'"
echo "module: service ExecStart"

peer_a=00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff
peer_b=ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100
want_sync="$evalfinal/bin/dulynoted-sync run --db /var/lib/dulynoted/notes.db --node evalhost --peer $peer_a --peer $peer_b@192.168.1.5:47810 --bind 0.0.0.0:47810 --discovery local --interval-secs 60"
got_sync=$(printf '%s' "$eval_json" | jq_ -r .sync.execStart)
[ "$got_sync" = "$want_sync" ] || fail "sync ExecStart is '$got_sync', want '$want_sync'"
echo "module: sync ExecStart"

echo "== module: service only"
service_json=$(nix eval --impure --json -f nix/tests/module-eval.nix \
  --apply 'f: f { variant = "service"; }' 2>"$tmp/service.log") \
  || { cat "$tmp/service.log" >&2; fail "the service-only variant did not evaluate"; }
echo "$service_json" | jq_ -e \
  '.proxyProtocol == false and .sync == null and .tunnel.enable == false
   and (.service.execStart | contains("--proxy-protocol") | not)' >/dev/null \
  || fail "module: the service-only variant"
echo "$service_json" | jq_ -e '.firewallUdpPorts == []' >/dev/null \
  || fail "module: the service-only variant opens no firewall port"
echo "module: service only"

echo "== module: no tunnel module"
bare_json=$(nix eval --impure --json -f nix/tests/module-eval.nix \
  --apply 'f: f { variant = "bare"; }' 2>"$tmp/bare.log") \
  || { cat "$tmp/bare.log" >&2; fail "the variant without the tunnel module did not evaluate"; }
echo "$bare_json" | jq_ -e \
  '.tunnel == null and .proxyProtocol == false and .sync != null
   and (.service.execStart | contains("--proxy-protocol") | not)' >/dev/null \
  || fail "module: the variant without the tunnel module"
echo "module: no tunnel module"

echo "== module: another data directory"
datadir_json=$(nix eval --impure --json -f nix/tests/module-eval.nix \
  --apply 'f: f { variant = "datadir"; }' 2>"$tmp/datadir.log") \
  || { cat "$tmp/datadir.log" >&2; fail "the variant with another dataDir did not evaluate"; }
datadir_final=$(printf '%s' "$datadir_json" | jq_ -r .finalPackage)
echo "$datadir_json" | jq_ -e --arg pkg "$datadir_final" \
  '.finalPackageDefaultDb == "/srv/notes/notes.db"
   and (.systemPackages | index($pkg) != null)
   and (.service.execStart | startswith($pkg + "/bin/dulynoted "))
   and (.service.execStart | split(" ") | (index("--db")) as $i | .[$i + 1] == "/srv/notes/notes.db")' >/dev/null \
  || fail "module: another dataDir does not reach the package the module runs"
echo "module: another data directory"

echo "== module: failing variants"
expect_fail() {
  local variant=$1 phrase=$2
  if out=$(nix eval --impure --json -f nix/tests/module-eval.nix \
    --apply "f: f { variant = \"$variant\"; }" 2>&1); then
    fail "variant $variant evaluated but must fail ($phrase)"
  fi
  case "$out" in
    *"$phrase"*) echo "module: $variant fails with '$phrase'" ;;
    *)
      printf '%s\n' "$out" >&2
      fail "variant $variant failed without the message '$phrase'"
      ;;
  esac
}
expect_fail nonloopback "services.dulynoted.bind must be a loopback address"
expect_fail unknown-user 'services.dulynoted.user must name an existing user; "nosuchuser" does not exist'
expect_fail mismatch "services.dulynoted.proxyProtocol must be true exactly when"

echo "== systemd, in a VM"
vm_start=$(date +%s)
if ! out=$(build nix build .#checks.x86_64-linux.vm --no-link --print-out-paths 2>"$tmp/vm.log"); then
  cat "$tmp/vm.log" >&2
  fail "the VM test (nix build .#checks.x86_64-linux.vm)"
fi
vm_wall=$(( $(date +%s) - vm_start ))
echo "vm: $(printf '%s\n' "$out" | last_store_path) wall=${vm_wall}s"

echo "== flake"
if ! nix flake check --no-build >"$tmp/flakecheck.log" 2>&1; then
  cat "$tmp/flakecheck.log" >&2
  fail "nix flake check --no-build"
fi
echo "flake: ok"

printf 'NIX_CHECK: PASS\n'