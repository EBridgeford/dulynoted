#!/usr/bin/env bash
# Helpers shared by scripts/e2e.sh and scripts/gate.sh (sourced, never run).
#
# Kept small on purpose: the two scripts own their own assertions, and a helper here
# is only something both need.

# The repository root, found from this file instead of the caller's working directory.
repo_root() {
  local here
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
  (cd "$here/.." && pwd)
}

# A command that can compile runs in the machine's build lane when it exists.
build_lane() {
  if command -v orch-build >/dev/null 2>&1; then
    orch-build "$@"
  else
    "$@"
  fi
}

# A free loopback TCP port. The probe listener is closed before the number is printed,
# so a caller must treat the port as "very likely free", not "reserved".
free_port() {
  python3 - <<'PY'
import socket
sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
sock.bind(("127.0.0.1", 0))
print(sock.getsockname()[1])
sock.close()
PY
}

# The same for UDP, which the sync daemon binds.
free_udp_port() {
  python3 - <<'PY'
import socket
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind(("127.0.0.1", 0))
print(sock.getsockname()[1])
sock.close()
PY
}

# Resolve jq once. It may live outside PATH in a bare shell; nix then lends it for
# the one command.
resolve_jq() {
  if [ -n "${JQ[0]:-}" ]; then
    return 0
  fi
  if command -v jq >/dev/null 2>&1; then
    JQ=(jq)
  elif command -v nix >/dev/null 2>&1; then
    JQ=(nix shell nixpkgs#jq -c jq)
  else
    return 1
  fi
}