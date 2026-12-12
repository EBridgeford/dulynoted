#!/usr/bin/env bash
# The page in a real browser: build the binary, serve a throwaway database on loopback, pair over
# HTTP and drive chromium through every scenario the page must survive. Prints BROWSER_E2E: PASS
# only when every step held, and cleans up its server, its browser and its temp directory.
set -u

cd "$(dirname "$0")/.." || exit 1

fail() {
  echo "BROWSER_E2E: FAIL"
  exit 1
}

WORK=$(mktemp -d "${TMPDIR:-/tmp}/dulynoted-browser-e2e.XXXXXX") || fail
SERVER_PID=""

cleanup() {
  if [ -n "$SERVER_PID" ]; then
    kill "$SERVER_PID" 2>/dev/null
    wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=""
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

echo "chromium: $(chromium --version 2>/dev/null || echo 'not found')" >&2

orch-build cargo build --locked -p dulynoted >&2 || fail
BIN=./target/debug/dulynoted

# A free port: bind 0, read the number, give it back.
PORT=$(bun -e 'const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("") }); console.log(server.port); server.stop(true);') || fail
[ -n "$PORT" ] || fail
URL="http://127.0.0.1:$PORT"

"$BIN" --db "$WORK/notes.db" serve --bind "127.0.0.1:$PORT" >"$WORK/serve.log" 2>&1 &
SERVER_PID=$!

for _ in $(seq 1 400); do
  curl -fsS "$URL/healthz" >/dev/null 2>&1 && break
  sleep 0.05
done
curl -fsS "$URL/healthz" >/dev/null 2>&1 || {
  cat "$WORK/serve.log" >&2
  fail
}

CODE=$("$BIN" --db "$WORK/notes.db" pair e2e --url "$URL" | sed -n 's/^code //p')
[ -n "$CODE" ] || fail

bun web/test/browser/e2e.js "$URL" "$WORK/notes.db" "$BIN" "$CODE" "$WORK" || fail

cleanup
trap - EXIT INT TERM
echo "BROWSER_E2E: PASS"
