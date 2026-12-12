#!/usr/bin/env bash
# scripts/gate.sh — the one command a person runs before handing work over.
#
# Stages run in order from the repo root. Every stage runs even when an earlier one
# failed, so one invocation reports everything; the final line names the first stage
# that failed. `--quick` runs only fmt, clippy, test and web.
#
#   fmt      cargo fmt --all --check
#   clippy   cargo clippy --locked --workspace --all-targets -- -D warnings
#   test     cargo test --locked --workspace
#   web      scripts/web-test.sh
#   e2e      scripts/e2e.sh
#   browser  scripts/browser-e2e.sh   (MISSING fails the gate)
#   nix      scripts/nix-check.sh
#   tunnel   scripts/tunnel-check.sh
set -uo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=scripts/lib.sh
. "$SCRIPT_DIR/lib.sh"

ROOT=$(repo_root)
cd "$ROOT" || { echo "GATE: FAIL cannot enter $ROOT"; exit 1; }

QUICK=0
for arg in "$@"; do
  case "$arg" in
    --quick) QUICK=1 ;;
    *)
      echo "gate: unknown argument $arg (only --quick)" >&2
      exit 2
      ;;
  esac
done

FAILED=()

stage() { # <name> <command...>
  local name=$1
  shift
  local rc=0
  "$@" || rc=$?
  if [ "$rc" -eq 0 ]; then
    echo "$name: PASS"
  else
    echo "$name: FAIL (exit $rc)"
    FAILED+=("$name")
  fi
}

stage fmt build_lane cargo fmt --all --check
stage clippy build_lane cargo clippy --locked --workspace --all-targets -- -D warnings
stage test build_lane cargo test --locked --workspace
stage web "$SCRIPT_DIR/web-test.sh"

if [ "$QUICK" -eq 0 ]; then
  stage e2e "$SCRIPT_DIR/e2e.sh"
  if [ -f "$SCRIPT_DIR/browser-e2e.sh" ]; then
    stage browser "$SCRIPT_DIR/browser-e2e.sh"
  else
    echo "browser: MISSING (scripts/browser-e2e.sh does not exist)"
    FAILED+=("browser")
  fi
  stage nix "$SCRIPT_DIR/nix-check.sh"
  stage tunnel "$SCRIPT_DIR/tunnel-check.sh"
fi

if [ "${#FAILED[@]}" -eq 0 ]; then
  echo "GATE: PASS"
  exit 0
fi
if [ "${#FAILED[@]}" -gt 1 ]; then
  echo "gate: failed stages: ${FAILED[*]}"
fi
echo "GATE: FAIL ${FAILED[0]}"
exit 1