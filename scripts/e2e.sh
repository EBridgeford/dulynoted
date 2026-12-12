#!/usr/bin/env bash
# scripts/e2e.sh — the loopback end-to-end gate.
#
# One machine, 127.0.0.1 only, free ports picked at run time, everything under a
# mktemp directory removed on exit, every started process killed on exit. It builds
# the workspace once and drives the two real binaries through the contract:
#
#   a  HTTP surface: health, page, assets, security headers, 404, 405
#   b  an unauthenticated sync reveals nothing
#   c  pairing: link, wrong code, one-time cookie, a repeated pairing refused
#   d  sync with the cookie, the CLI agreeing, and cursor paging
#   e  cross-site, content-type, size and shape refusals leave the store alone
#   f  pair-code guessing hits the rate limit
#   g  MCP over stdio and its note travelling to the HTTP sync
#   h  revoke and logout
#   i  PROXY protocol on a dedicated instance
#   j  iroh replication between two databases, and an unknown peer refused
#   k  durability across kill -9
#   l  no pairing code or cookie on disk, none in the logs, no note text in the logs
#   m  one store: a shell with no --db and an empty HOME invents nothing, and a code made
#      against the running service lands in the file it serves
#
# One summary line: E2E: PASS wall=Ns or E2E: FAIL ...
set -uo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=scripts/lib.sh
. "$SCRIPT_DIR/lib.sh"

ROOT=$(repo_root)
cd "$ROOT" || { echo "E2E: FAIL cannot enter $ROOT"; exit 1; }
BIN="$ROOT/target/debug"
START=$(date +%s)
RC=0
PIDS=()
TMP=""
LAST_PID=""
JQ=()

finish() {
  local wall=$(( $(date +%s) - START ))
  if [ "$RC" -eq 0 ]; then
    echo "E2E: PASS wall=${wall}s"
  else
    echo "E2E: FAIL wall=${wall}s"
  fi
  exit "$RC"
}

# A failed assertion: what was expected, what was seen, then the FAIL line.
fail() { # <what> <expected> <seen>
  printf 'e2e: %s\n  expected: %s\n  seen: %s\n' "$1" "$2" "$3" >&2
  RC=1
  finish
}

cleanup() {
  local pid
  for pid in "${PIDS[@]}"; do
    [ -n "$pid" ] || continue
    kill -9 "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
  done
  if [ -n "$TMP" ]; then
    rm -rf "$TMP"
  fi
}
trap cleanup EXIT

ok() { echo "ok $*"; }

preview() { head -c 400 "${1:-$TMP/last.body}" 2>/dev/null | tr '\n' ' '; }

expect_eq() { # <what> <expected> <actual>
  [ "$2" = "$3" ] || fail "$1" "$2" "$3"
}

expect_status() { # <what> <want> <got>
  [ "$2" = "$3" ] || fail "$1" "HTTP $2" "HTTP $3 body=$(preview)"
}

request() { # <method> <url> [curl args...]; body and headers into $TMP
  local method=$1 url=$2
  shift 2
  curl -sS --max-time 20 -X "$method" -o "$TMP/last.body" -D "$TMP/last.hdr" \
    -w '%{http_code}' "$@" "$url"
}

post_json() { # <url> <cookie|-> <body> [curl args...]
  local url=$1 cookie=$2 body=$3
  shift 3
  local auth=()
  if [ "$cookie" != "-" ]; then
    auth=(-H "Cookie: __Host-dulynoted=$cookie")
  fi
  request POST "$url" "${auth[@]}" -H 'Content-Type: application/json' \
    --data-binary "$body" "$@"
}

header() { # <header file> <lowercase name> -> last value, CR stripped
  awk -v name="$2" '
    tolower($1) == name ":" {
      sub(/\r$/, "")
      sub(/^[^:]*:[ ]*/, "")
      value = $0
    }
    END { print value }' "$1"
}

expect_header() { # <file> <name> <value> <what>
  local got
  got=$(header "$1" "$2")
  [ "$got" = "$3" ] || fail "$4" "header $2: $3" "header $2: ${got:-<absent>}"
}

set_cookie_line() { # <header file> -> the last Set-Cookie line, CR stripped
  tr -d '\r' < "$1" | grep -i '^set-cookie:' | tail -n 1
}

cookie_from() { # <header file> -> the 64-hex credential, or empty
  set_cookie_line "$1" \
    | sed -n 's/^[Ss]et-[Cc]ookie: __Host-dulynoted=\([0-9a-f]\{64\}\).*/\1/p'
}

jq_check() { # <file> <what> <expression>
  if ! "${JQ[@]}" -e "$3" "$1" >/dev/null 2>&1; then
    fail "$2" "jq '$3'" "$(tr '\n' ' ' < "$1" | head -c 1200)"
  fi
}

jq_slurp_check() { # <file> <what> <expression over all lines>
  if ! "${JQ[@]}" -s -e "$3" "$1" >/dev/null 2>&1; then
    fail "$2" "jq -s '$3'" "$(tr '\n' ' ' < "$1" | head -c 1200)"
  fi
}

jq_value() { "${JQ[@]}" -r "$2" "$1"; }

start_serve() { # <db> <port> <log> [serve args...]
  "$BIN/dulynoted" --db "$1" --node e2ehost serve --bind "127.0.0.1:$2" "${@:4}" \
    >/dev/null 2>"$3" &
  LAST_PID=$!
  PIDS+=("$LAST_PID")
}

start_bg() { # <log> <command...>
  local log=$1
  shift
  "$@" >/dev/null 2>"$log" &
  LAST_PID=$!
  PIDS+=("$LAST_PID")
}

wait_http() { # <url> [curl args...]
  local url=$1
  shift
  local i
  for i in $(seq 1 400); do
    if [ "$(curl -s -o /dev/null -w '%{http_code}' --max-time 1 "$@" "$url")" = "200" ]; then
      return 0
    fi
    sleep 0.05
  done
  return 1
}

sync_id() { # <db> -> the endpoint id; the key is created the way a first daemon start does
  local db=$1
  "$BIN/dulynoted-sync" once --db "$db" --bind 127.0.0.1:0 --discovery off \
    >/dev/null 2>"$TMP/sync-key.err" \
    || fail "creating the sync key for $db" "exit 0" "$(cat "$TMP/sync-key.err")"
  "$BIN/dulynoted-sync" id --db "$db" 2>"$TMP/sync-id.err" \
    || fail "dulynoted-sync id ($db)" "an endpoint id" "$(cat "$TMP/sync-id.err")"
}

wait_log() { # <file> <fixed text>
  local file=$1 needle=$2 i
  for i in $(seq 1 600); do
    grep -qF -- "$needle" "$file" 2>/dev/null && return 0
    sleep 0.05
  done
  return 1
}

pair_device() { # <name> <db> <url>; sets PAIR_CODE and PAIR_LINK
  local out
  out=$("$BIN/dulynoted" --db "$2" pair "$1" --url "$3" 2>"$TMP/pair-$1.err")
  [ $? -eq 0 ] || fail "pair $1" "the CLI to print a code" "$(cat "$TMP/pair-$1.err")"
  PAIR_CODE=$(printf '%s\n' "$out" | sed -n 's/^code //p' | head -n 1)
  PAIR_LINK=$(printf '%s\n' "$out" | sed -n 's/^link //p' | head -n 1)
  case "$PAIR_CODE" in
    ?????-?????) ;;
    *) fail "pair $1" "a XXXXX-XXXXX pairing code" "${PAIR_CODE:-<none>}" ;;
  esac
  [ -n "$PAIR_LINK" ] || fail "pair $1" "a link line" "$out"
}

redeem() { # <url> <code>; sets PAIRED_COOKIE after checking every cookie attribute
  local url=$1 code=$2 status line attr
  status=$(post_json "$url/api/pair" - '{"code":"'"$code"'"}')
  expect_status "redeeming the pairing code" 200 "$status"
  line=$(set_cookie_line "$TMP/last.hdr")
  case "$line" in
    *"__Host-dulynoted="*) ;;
    *) fail "pairing Set-Cookie" "a __Host-dulynoted cookie" "${line:-<absent>}" ;;
  esac
  for attr in "Path=/" "Secure" "HttpOnly" "SameSite=Strict"; do
    case "$line" in
      *"$attr"*) ;;
      *) fail "pairing Set-Cookie attributes" "$attr in the cookie" "$line" ;;
    esac
  done
  PAIRED_COOKIE=$(cookie_from "$TMP/last.hdr")
  [ "${#PAIRED_COOKIE}" -eq 64 ] \
    || fail "pairing cookie" "64 hex characters" "${#PAIRED_COOKIE} characters"
  case "$PAIRED_COOKIE" in
    *[!0-9a-f]*) fail "pairing cookie" "lowercase hex" "$PAIRED_COOKIE" ;;
  esac
}

# --- tools and build -------------------------------------------------------

command -v curl >/dev/null 2>&1 || { echo "E2E: FAIL curl is required"; exit 1; }
command -v python3 >/dev/null 2>&1 || { echo "E2E: FAIL python3 is required (free ports)"; exit 1; }
resolve_jq || { echo "E2E: FAIL jq is required (nix can lend it)"; exit 1; }

echo "e2e: building the workspace (orch-build when present)"
build_lane cargo build --locked --workspace
[ $? -eq 0 ] || fail "cargo build --locked --workspace" "exit 0" "non-zero"

[ -x "$BIN/dulynoted" ] || fail "the dulynoted binary" "$BIN/dulynoted" "missing"
[ -x "$BIN/dulynoted-sync" ] || fail "the dulynoted-sync binary" "$BIN/dulynoted-sync" "missing"

TMP=$(mktemp -d "${TMPDIR:-/tmp}/dulynoted-e2e.XXXXXX") || fail "mktemp" "a directory" "failed"
mkdir -p "$TMP/a" "$TMP/f" "$TMP/i" "$TMP/j/b" "$TMP/j/c" "$TMP/k"

A_DB="$TMP/a/notes.db"
A_PORT=$(free_port)
A_URL="http://127.0.0.1:$A_PORT"
CSP="default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"

# --- a. the HTTP surface ---------------------------------------------------

start_serve "$A_DB" "$A_PORT" "$TMP/a-server.log"
wait_http "$A_URL/healthz" || fail "serve" "healthz 200" "$(cat "$TMP/a-server.log")"

status=$(request GET "$A_URL/healthz")
expect_status "GET /healthz" 200 "$status"
expect_eq "the healthz body" ok "$(cat "$TMP/last.body")"

status=$(request GET "$A_URL/")
expect_status "GET /" 200 "$status"
expect_header "$TMP/last.hdr" content-type "text/html; charset=utf-8" "the page content type"
expect_header "$TMP/last.hdr" content-security-policy "$CSP" "the page CSP"
security_headers=(
  "x-content-type-options|nosniff"
  "referrer-policy|no-referrer"
  "x-frame-options|DENY"
  "cross-origin-opener-policy|same-origin"
  "cross-origin-resource-policy|same-origin"
  "x-robots-tag|noindex, nofollow"
  "strict-transport-security|max-age=31536000"
)
for entry in "${security_headers[@]}"; do
  expect_header "$TMP/last.hdr" "${entry%%|*}" "${entry#*|}" "the page security headers"
done

asset_paths=(/app.js /core.js /sw.js /style.css /manifest.webmanifest /icon.svg /icon-180.png /robots.txt)
asset_types=(
  "text/javascript; charset=utf-8"
  "text/javascript; charset=utf-8"
  "text/javascript; charset=utf-8"
  "text/css; charset=utf-8"
  "application/manifest+json"
  "image/svg+xml"
  "image/png"
  "text/plain; charset=utf-8"
)
for i in "${!asset_paths[@]}"; do
  status=$(request GET "$A_URL${asset_paths[$i]}")
  expect_status "GET ${asset_paths[$i]}" 200 "$status"
  expect_header "$TMP/last.hdr" content-type "${asset_types[$i]}" "the content type of ${asset_paths[$i]}"
  if [ "${asset_paths[$i]}" = "/sw.js" ] && grep -q '__BUILD__' "$TMP/last.body"; then
    fail "/sw.js" "no literal __BUILD__" "found __BUILD__"
  fi
done

status=$(request GET "$A_URL/no-such-page")
expect_status "GET an unknown path" 404 "$status"

status=$(request GET "$A_URL/api/sync")
expect_status "GET /api/sync" 405 "$status"
expect_header "$TMP/last.hdr" allow POST "the 405 Allow header"
ok a

# --- b. an unauthenticated sync reveals nothing ----------------------------

STORE_ID=$("$BIN/dulynoted" --db "$A_DB" stats --json | "${JQ[@]}" -r .storeId)
NODE_NAME=$("$BIN/dulynoted" --db "$A_DB" stats --json | "${JQ[@]}" -r .node)
VERSION=$("$BIN/dulynoted" --version | sed -n 's/^dulynoted \([^ ]*\) .*/\1/p')
[ -n "$STORE_ID" ] || fail "the store id" "16 hex characters" "empty"
[ -n "$VERSION" ] || fail "--version" "dulynoted <version> rev=..." "empty"

status=$(post_json "$A_URL/api/sync" - '{"store":null,"after":0,"ops":[]}')
expect_status "an unauthenticated sync" 401 "$status"
for needle in "$STORE_ID" "$NODE_NAME" "$VERSION" phone tablet desk durable; do
  if grep -qF -- "$needle" "$TMP/last.body" || grep -qiF -- "$needle" "$TMP/last.hdr"; then
    fail "an unauthenticated sync reveals nothing" "no '$needle' in body or headers" \
      "$(preview) / $(tr -d '\r' < "$TMP/last.hdr" | head -c 400)"
  fi
done
if grep -qi '^set-cookie:' "$TMP/last.hdr"; then
  fail "an unauthenticated sync" "no Set-Cookie" "$(set_cookie_line "$TMP/last.hdr")"
fi
ok b

# --- c. pairing ------------------------------------------------------------

pair_device phone "$A_DB" "$A_URL"
PHONE_CODE=$PAIR_CODE
expect_eq "the pairing link" "$A_URL/#pair=$PAIR_CODE" "$PAIR_LINK"

WRONG_CODE=AAAAA-AAAAA
[ "$WRONG_CODE" != "$PHONE_CODE" ] || WRONG_CODE=BBBBB-BBBBB
status=$(post_json "$A_URL/api/pair" - '{"code":"'"$WRONG_CODE"'"}')
expect_status "a wrong pairing code" 403 "$status"

redeem "$A_URL" "$PHONE_CODE"
PHONE_COOKIE=$PAIRED_COOKIE
jq_check "$TMP/last.body" "the pairing response" '.device == "phone"'

status=$(post_json "$A_URL/api/pair" - '{"code":"'"$PHONE_CODE"'"}')
expect_status "the same pairing code again" 403 "$status"

"$BIN/dulynoted" --db "$A_DB" pair phone >/dev/null 2>"$TMP/c-pair-again.err"
rc=$?
expect_eq "pairing an already paired name" 1 "$rc"
grep -qi 'already paired' "$TMP/c-pair-again.err" \
  || fail "pairing an already paired name" "a sentence about the existing device" "$(cat "$TMP/c-pair-again.err")"
ok c

# --- d. sync with the cookie, the CLI and cursor paging --------------------

D_OPS='{"store":null,"after":0,"ops":[
  {"op":"put","id":"d1","text":"buy oat milk","createdMs":1},
  {"op":"put","id":"d2","text":"cancel the gym","createdMs":2},
  {"op":"put","id":"d1","text":"buy oat milk and a lemon","createdMs":1},
  {"op":"delete","id":"d2"},
  {"op":"handle","id":"d1","outcome":"bought it"}
]}'
status=$(post_json "$A_URL/api/sync" "$PHONE_COOKIE" "$D_OPS")
expect_status "sync with the cookie" 200 "$status"
jq_check "$TMP/last.body" "the sync results" '
  (.results | map(.result)) == ["created","created","edited","deleted","changed"]
  and (.results | map(.id)) == ["d1","d2","d1","d2","d1"]
  and .device == "phone" and .reset == false and .more == false'
D_STORE=$(jq_value "$TMP/last.body" .store)
D_REV=$(jq_value "$TMP/last.body" .cursor)
expect_eq "the sync store id" "$STORE_ID" "$D_STORE"

"$BIN/dulynoted" --db "$A_DB" list --status all --json > "$TMP/d-list.json" \
  || fail "CLI list" "exit 0" "non-zero"
jq_check "$TMP/d-list.json" "the CLI list" '
  length == 1
  and .[0].id == "d1"
  and .[0].text == "buy oat milk and a lemon"
  and .[0].handledMs != null
  and .[0].handledOutcome == "bought it"
  and .[0].origin == "phone"'

"$BIN/dulynoted" --db "$A_DB" show d1 --json > "$TMP/d-show.json" \
  || fail "CLI show" "exit 0" "non-zero"
jq_check "$TMP/d-show.json" "the CLI show" '
  .text == "buy oat milk and a lemon"
  and .handledOutcome == "bought it"
  and .origin == "phone"'

"$BIN/dulynoted" --db "$A_DB" stats --json > "$TMP/d-stats.json" \
  || fail "CLI stats" "exit 0" "non-zero"
jq_check "$TMP/d-stats.json" "the CLI stats" '
  .total == 1 and .unhandled == 0 and .handled == 1 and .deleted == 1'
expect_eq "the CLI head rev" "$D_REV" "$(jq_value "$TMP/d-stats.json" .headRev)"

page1=$("$BIN/dulynoted" --db "$A_DB" changes --after "$STORE_ID-0" --limit 1 --json) \
  || fail "CLI changes, first page" "exit 0" "non-zero"
printf '%s\n' "$page1" > "$TMP/d-page1.json"
jq_check "$TMP/d-page1.json" "the first change page" '.changes | length == 1 and .[0].rev == 4'
PAGE_CURSOR=$(jq_value "$TMP/d-page1.json" .cursor)
expect_eq "the first page cursor" "$STORE_ID-4" "$PAGE_CURSOR"
page2=$("$BIN/dulynoted" --db "$A_DB" changes --after "$PAGE_CURSOR" --limit 1 --json) \
  || fail "CLI changes, second page" "exit 0" "non-zero"
printf '%s\n' "$page2" > "$TMP/d-page2.json"
jq_check "$TMP/d-page2.json" "the second change page" '.changes | length == 1 and .[0].rev == 5'
expect_eq "the CLI change cursor agrees with the API cursor" \
  "$STORE_ID-$D_REV" "$(jq_value "$TMP/d-page2.json" .cursor)"
D_CURSOR="$STORE_ID-$D_REV"
ok d

# --- e. hostile shapes change nothing --------------------------------------

"$BIN/dulynoted" --db "$A_DB" stats --json > "$TMP/e-before.json" \
  || fail "CLI stats" "exit 0" "non-zero"
BEFORE=$( "${JQ[@]}" -S -c . "$TMP/e-before.json")
E_BODY='{"store":null,"after":0,"ops":[]}'

status=$(post_json "$A_URL/api/sync" "$PHONE_COOKIE" "$E_BODY" -H 'Origin: https://evil.example')
expect_status "a cross-site Origin" 403 "$status"
status=$(post_json "$A_URL/api/sync" "$PHONE_COOKIE" "$E_BODY" -H 'Sec-Fetch-Site: cross-site')
expect_status "a cross-site Sec-Fetch-Site" 403 "$status"
status=$(request POST "$A_URL/api/sync" \
  -H "Cookie: __Host-dulynoted=$PHONE_COOKIE" \
  -H 'Content-Type: text/plain' --data-binary "$E_BODY")
expect_status "a text/plain body" 415 "$status"

head -c 3145728 /dev/zero | tr '\0' 'a' > "$TMP/e-big.json"
status=$(request POST "$A_URL/api/sync" \
  -H "Cookie: __Host-dulynoted=$PHONE_COOKIE" \
  -H 'Content-Type: application/json' --data-binary @"$TMP/e-big.json")
expect_status "a 3 MiB body" 413 "$status"

status=$(request POST "$A_URL/api/sync" \
  -H "Cookie: __Host-dulynoted=$PHONE_COOKIE" \
  -H 'Content-Type: application/json' --data-binary '{not json')
expect_status "broken JSON" 400 "$status"

"$BIN/dulynoted" --db "$A_DB" stats --json > "$TMP/e-after.json" \
  || fail "CLI stats" "exit 0" "non-zero"
AFTER=$( "${JQ[@]}" -S -c . "$TMP/e-after.json")
expect_eq "the refused requests changed nothing" "$BEFORE" "$AFTER"
ok e

# --- f. pair-code guessing -------------------------------------------------

F_DB="$TMP/f/notes.db"
F_PORT=$(free_port)
F_URL="http://127.0.0.1:$F_PORT"
start_serve "$F_DB" "$F_PORT" "$TMP/f-server.log"
wait_http "$F_URL/healthz" || fail "the rate-limit serve" "healthz 200" "$(cat "$TMP/f-server.log")"

FIRST_429=""
RETRY_AFTER=""
for i in $(seq 1 30); do
  status=$(post_json "$F_URL/api/pair" - '{"code":"AAAAA-AAAAA"}')
  case "$status" in
    403) ;;
    429)
      FIRST_429=$i
      RETRY_AFTER=$(header "$TMP/last.hdr" retry-after)
      break
      ;;
    *) fail "pair-code guess $i" "403 or 429" "HTTP $status" ;;
  esac
done
# Five pairing attempts per address per minute: the sixth is refused.
[ -n "$FIRST_429" ] || fail "pair-code guessing" "a 429 within 30 wrong codes" "never"
[ "$FIRST_429" -eq 6 ] || fail "pair-code guessing" "the first 429 on attempt 6" \
  "the first 429 was attempt $FIRST_429"
case "$RETRY_AFTER" in
  ''|*[!0-9]*) fail "the 429 Retry-After" "a whole number of seconds" "${RETRY_AFTER:-<absent>}" ;;
esac
[ "$RETRY_AFTER" -ge 1 ] || fail "the 429 Retry-After" "at least 1" "$RETRY_AFTER"

"$BIN/dulynoted" --db "$F_DB" device list --json > "$TMP/f-devices.json" \
  || fail "device list on the rate-limited store" "exit 0" "non-zero"
jq_check "$TMP/f-devices.json" "guessing paired no device" 'length == 0'

# The pairing and failed-auth budgets are separate, and a request with no cookie never touches
# the failed-auth one: a paired device keeps syncing through a flood of anonymous requests and
# through a few guessed codes.
G_DB="$TMP/f/f2/notes.db"
mkdir -p "$TMP/f/f2"
G_PORT=$(free_port)
G_URL="http://127.0.0.1:$G_PORT"
start_serve "$G_DB" "$G_PORT" "$TMP/f2-server.log"
wait_http "$G_URL/healthz" || fail "the budget serve" "healthz 200" "$(cat "$TMP/f2-server.log")"
pair_device f2tablet "$G_DB" "$G_URL"
F2_CODE=$PAIR_CODE
redeem "$G_URL" "$F2_CODE"
F2_COOKIE=$PAIRED_COOKIE

for i in $(seq 1 100); do
  status=$(post_json "$G_URL/api/sync" - '{"store":null,"after":0,"ops":[]}')
  [ "$status" = "401" ] \
    || fail "cookie-less sync $i" "HTTP 401" "HTTP $status"
done
status=$(post_json "$G_URL/api/sync" "$F2_COOKIE" '{"store":null,"after":0,"ops":[]}')
expect_status "a paired sync after 100 cookie-less requests" 200 "$status"

for i in 1 2 3 4; do
  status=$(post_json "$G_URL/api/pair" - '{"code":"AAAAA-AAAAA"}')
  expect_status "guessed code $i before a valid sync" 403 "$status"
done
status=$(post_json "$G_URL/api/sync" "$F2_COOKIE" '{"store":null,"after":0,"ops":[]}')
expect_status "a paired sync after four guessed codes" 200 "$status"
ok f

# --- g. MCP over stdio -----------------------------------------------------

MCP_IN="$TMP/g-mcp-in.jsonl"
{
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"dulynoted-e2e","version":"0.0.0"},"io.modelcontextprotocol/clientCapabilities":{}}}}'
  printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
  printf '%s\n' '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"notes_add","arguments":{"id":"g1","text":"note from mcp"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
  printf '%s\n' '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"notes_list","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
  printf '%s\n' '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"notes_mark_handled","arguments":{"id":"g1","outcome":"handled over mcp"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
  printf '{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"notes_changes","arguments":{"after":"%s"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}\n' "$D_CURSOR"
} > "$MCP_IN"

# Triage is the default level, so writing needs `all`; the session below adds a note.
"$BIN/dulynoted" --db "$A_DB" mcp --tools all < "$MCP_IN" > "$TMP/g-mcp-out.jsonl" 2> "$TMP/g-mcp.err" \
  || fail "the MCP session" "exit 0" "$(cat "$TMP/g-mcp.err")"
expect_eq "one JSON line per MCP request" 6 "$(wc -l < "$TMP/g-mcp-out.jsonl" | tr -d ' ')"
jq_slurp_check "$TMP/g-mcp-out.jsonl" "the MCP answers" '
  length == 6
  and (map(.jsonrpc) | all(. == "2.0"))
  and (map(.id) == [1,2,3,4,5,6])
  and (.[0].result.supportedVersions | index("2026-07-28")) != null
  and (.[1].result.tools | map(.name) | index("notes_add")) != null
  and (.[2].result.structuredContent | .id == "g1" and .result == "created")
  and (.[3].result.structuredContent | .count == 1 and .notes[0].id == "g1" and .notes[0].origin == "mcp")
  and (.[4].result.structuredContent | .id == "g1" and .changed == true and .handled == true)
  and (.[5].result.structuredContent | (.changes | length == 1) and (.changes[0].id == "g1") and (.changes[0].origin == "mcp") and (.changes[0].handled == true))'

G_BODY=$(printf '{"store":"%s","after":%s,"ops":[]}' "$STORE_ID" "$D_REV")
status=$(post_json "$A_URL/api/sync" "$PHONE_COOKIE" "$G_BODY")
expect_status "the HTTP sync after the MCP write" 200 "$status"
jq_check "$TMP/last.body" "the MCP note over HTTP" '
  .changes | map(select(.id == "g1"))[0]
  | .origin == "mcp" and .text == "note from mcp" and .handled == true and .deleted == false'
MCP_CURSOR=$(jq_value "$TMP/last.body" .cursor)
expect_eq "the cursor after the MCP add and handle" "$((D_REV + 2))" "$MCP_CURSOR"

{
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
  printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"notes_add","arguments":{"text":"not allowed"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
  printf '%s\n' '{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}'
} > "$TMP/g-read-in.jsonl"
"$BIN/dulynoted" --db "$A_DB" mcp --tools read < "$TMP/g-read-in.jsonl" \
  > "$TMP/g-read-out.jsonl" 2> "$TMP/g-read.err" \
  || fail "the read-level MCP session" "exit 0" "$(cat "$TMP/g-read.err")"
jq_slurp_check "$TMP/g-read-out.jsonl" "the read level" '
  length == 3
  and (.[0].result.tools | map(.name) | index("notes_add")) == null
  and (.[1].error.code == -32602)
  and (.[1].error.message | contains("notes_add"))
  and (.[2].error.code == -32022)'
ok g

# --- h. revoke and logout --------------------------------------------------

"$BIN/dulynoted" --db "$A_DB" device revoke phone > "$TMP/h-revoke.out" 2>&1 \
  || fail "device revoke" "exit 0" "$(cat "$TMP/h-revoke.out")"
status=$(post_json "$A_URL/api/sync" "$PHONE_COOKIE" '{"store":null,"after":0,"ops":[]}')
expect_status "the revoked cookie" 401 "$status"

pair_device tablet "$A_DB" "$A_URL"
TABLET_CODE=$PAIR_CODE
redeem "$A_URL" "$TABLET_CODE"
TABLET_COOKIE=$PAIRED_COOKIE
jq_check "$TMP/last.body" "pairing the second device" '.device == "tablet"'
status=$(post_json "$A_URL/api/sync" "$TABLET_COOKIE" \
  "$(printf '{"store":"%s","after":0,"ops":[]}' "$STORE_ID")")
expect_status "sync as the second device" 200 "$status"

status=$(post_json "$A_URL/api/logout" "$TABLET_COOKIE" '{}')
expect_status "logout" 200 "$status"
jq_check "$TMP/last.body" "the logout body" '.ok == true'
line=$(set_cookie_line "$TMP/last.hdr")
case "$line" in
  *"__Host-dulynoted=;"*"Max-Age=0"*) ;;
  *) fail "the logout Set-Cookie" "an expired __Host-dulynoted cookie" "${line:-<absent>}" ;;
esac
"$BIN/dulynoted" --db "$A_DB" device list --json > "$TMP/h-devices.json" \
  || fail "device list" "exit 0" "non-zero"
jq_check "$TMP/h-devices.json" "the device list after revoke and logout" '
  (map(.name) | index("phone")) == null and (map(.name) | index("tablet")) == null'
status=$(post_json "$A_URL/api/sync" "$TABLET_COOKIE" '{"store":null,"after":0,"ops":[]}')
expect_status "the logged-out cookie" 401 "$status"

pair_device desk "$A_DB" "$A_URL"
DESK_CODE=$PAIR_CODE
redeem "$A_URL" "$DESK_CODE"
DESK_COOKIE=$PAIRED_COOKIE
jq_check "$TMP/last.body" "pairing the desk device" '.device == "desk"'
ok h

# --- i. PROXY protocol -----------------------------------------------------

I_DB="$TMP/i/notes.db"
I_PORT=$(free_port)
I_URL="http://127.0.0.1:$I_PORT"
start_serve "$I_DB" "$I_PORT" "$TMP/i-server.log" --proxy-protocol
wait_http "$I_URL/healthz" --haproxy-protocol \
  || fail "the proxy-protocol serve" "healthz 200 with the PROXY header" "$(cat "$TMP/i-server.log")"

plain=$(curl -sS --max-time 5 -o "$TMP/i-plain.body" -w '%{http_code}' "$I_URL/healthz" 2>"$TMP/i-plain.err")
plain_rc=$?
if [ "$plain_rc" -eq 0 ] && [ "$plain" != "000" ]; then
  fail "a plain HTTP request to --proxy-protocol" "the connection closed with no HTTP answer" \
    "curl exit 0, HTTP $plain"
fi

status=$(curl -sS --max-time 5 --haproxy-protocol -o "$TMP/i-body" -w '%{http_code}' "$I_URL/healthz")
haproxy_rc=$?
expect_eq "curl --haproxy-protocol" 0 "$haproxy_rc"
expect_status "healthz with a PROXY v1 header" 200 "$status"
expect_eq "the healthz body through the PROXY header" ok "$(cat "$TMP/i-body")"
ok i

# --- j. replication --------------------------------------------------------

J_DIR="$TMP/j"
B_DB="$J_DIR/b/notes.db"
# Only `init` and `serve` create a database.
"$BIN/dulynoted" --db "$B_DB" --node boxb init >/dev/null 2>"$J_DIR/create-b.err" \
  || fail "creating database B" "exit 0" "$(cat "$J_DIR/create-b.err")"
A_ID=$(sync_id "$A_DB") || fail "dulynoted-sync id (A)" "an endpoint id" "failed"
B_ID=$(sync_id "$B_DB") || fail "dulynoted-sync id (B)" "an endpoint id" "failed"
for id in "$A_ID" "$B_ID"; do
  [ "${#id}" -eq 64 ] || fail "a sync identity" "64 hex characters" "$id"
  case "$id" in
    *[!0-9a-f]*) fail "a sync identity" "lowercase hex" "$id" ;;
  esac
done
[ "$A_ID" != "$B_ID" ] || fail "two sync identities" "two different ids" "both $A_ID"

A_SYNC_PORT=$(free_udp_port)
B_SYNC_PORT=$(free_udp_port)
start_bg "$J_DIR/a-sync.log" "$BIN/dulynoted-sync" run --db "$A_DB" --peer "$B_ID" \
  --bind "127.0.0.1:$A_SYNC_PORT" --discovery off --interval-secs 3600
wait_log "$J_DIR/a-sync.log" "listening on 127.0.0.1:$A_SYNC_PORT" \
  || fail "the sync daemon on A" "a listening daemon" "$(cat "$J_DIR/a-sync.log")"

timeout 120 "$BIN/dulynoted-sync" once --db "$B_DB" --peer "$A_ID@127.0.0.1:$A_SYNC_PORT" \
  --bind "127.0.0.1:$B_SYNC_PORT" --discovery off \
  > "$J_DIR/b-once1.out" 2> "$J_DIR/b-once1.err"
rc=$?
expect_eq "the first replication round (B pulls A)" 0 "$rc"
[ "$rc" -eq 0 ] || fail "the first replication round (B pulls A)" "exit 0" "$(cat "$J_DIR/b-once1.err")"

"$BIN/dulynoted" --db "$B_DB" list --status all --json > "$J_DIR/b-list1.json" \
  || fail "the CLI list on B" "exit 0" "non-zero"
jq_check "$J_DIR/b-list1.json" "B after the first round" '
  (map(.id) | sort) == ["d1","g1"]
  and (map(select(.id == "d1"))[0].handledOutcome == "bought it")
  and (map(select(.id == "d2")) | length == 0)'

"$BIN/dulynoted" --db "$B_DB" edit d1 "edited on b" >/dev/null \
  || fail "editing on B" "exit 0" "non-zero"
"$BIN/dulynoted" --db "$B_DB" add --id b1 "from b" >/dev/null \
  || fail "adding on B" "exit 0" "non-zero"
"$BIN/dulynoted" --db "$B_DB" delete g1 >/dev/null \
  || fail "deleting on B" "exit 0" "non-zero"

timeout 120 "$BIN/dulynoted-sync" once --db "$B_DB" --peer "$A_ID@127.0.0.1:$A_SYNC_PORT" \
  --bind "127.0.0.1:$B_SYNC_PORT" --discovery off \
  > "$J_DIR/b-once2.out" 2> "$J_DIR/b-once2.err"
rc=$?
expect_eq "the second replication round (B pushes)" 0 "$rc"
[ "$rc" -eq 0 ] || fail "the second replication round (B pushes)" "exit 0" "$(cat "$J_DIR/b-once2.err")"

J_BODY=$(printf '{"store":"%s","after":%s,"ops":[]}' "$STORE_ID" "$MCP_CURSOR")
status=$(post_json "$A_URL/api/sync" "$DESK_COOKIE" "$J_BODY")
expect_status "A's HTTP sync after replication" 200 "$status"
jq_check "$TMP/last.body" "A sees B's edit, add and delete" '
  .device == "desk"
  and (.changes | map(select(.id == "d1"))[0] | .text == "edited on b" and .origin == "cli")
  and (.changes | map(select(.id == "b1"))[0] | .text == "from b" and .origin == "cli" and .deleted == false)
  and (.changes | map(select(.id == "g1"))[0] | .deleted == true)'

C_DB="$J_DIR/c/notes.db"
"$BIN/dulynoted" --db "$C_DB" --node boxc init >/dev/null 2>"$J_DIR/create-c.err" \
  || fail "creating database C" "exit 0" "$(cat "$J_DIR/create-c.err")"
C_ID=$(sync_id "$C_DB") || fail "dulynoted-sync id (C)" "an endpoint id" "failed"
C_SYNC_PORT=$(free_udp_port)
"$BIN/dulynoted" --db "$A_DB" stats --json > "$J_DIR/a-stats-before.json" \
  || fail "A's stats before the stranger" "exit 0" "non-zero"
J_BEFORE=$( "${JQ[@]}" -S -c . "$J_DIR/a-stats-before.json")
timeout 120 "$BIN/dulynoted-sync" once --db "$C_DB" --peer "$A_ID@127.0.0.1:$A_SYNC_PORT" \
  --bind "127.0.0.1:$C_SYNC_PORT" --discovery off \
  > "$J_DIR/c-once.out" 2> "$J_DIR/c-once.err"
rc=$?
[ "$rc" -ne 0 ] || fail "an un-allowlisted identity" "a non-zero exit" \
  "exit 0 with: $(cat "$J_DIR/c-once.out")"
"$BIN/dulynoted" --db "$A_DB" stats --json > "$J_DIR/a-stats-after.json" \
  || fail "A's stats after the stranger" "exit 0" "non-zero"
J_AFTER=$( "${JQ[@]}" -S -c . "$J_DIR/a-stats-after.json")
expect_eq "the refused identity changed nothing" "$J_BEFORE" "$J_AFTER"
ok j

# --- k. durability ---------------------------------------------------------

K_DB="$TMP/k/notes.db"
K_PORT=$(free_port)
K_URL="http://127.0.0.1:$K_PORT"
start_serve "$K_DB" "$K_PORT" "$TMP/k-server.log"
K_PID=$LAST_PID
wait_http "$K_URL/healthz" || fail "the durability serve" "healthz 200" "$(cat "$TMP/k-server.log")"

pair_device durable "$K_DB" "$K_URL"
DURABLE_CODE=$PAIR_CODE
redeem "$K_URL" "$DURABLE_CODE"
DURABLE_COOKIE=$PAIRED_COOKIE

status=$(post_json "$K_URL/api/sync" "$DURABLE_COOKIE" \
  '{"store":null,"after":0,"ops":[{"op":"put","id":"k1","text":"survive kill -9","createdMs":1}]}')
expect_status "the acknowledged write" 200 "$status"
kill -9 "$K_PID" 2>/dev/null
wait "$K_PID" 2>/dev/null

"$BIN/dulynoted" --db "$K_DB" show k1 --json > "$TMP/k-show.json" 2> "$TMP/k-show.err"
rc=$?
expect_eq "reopening the database after kill -9" 0 "$rc"
[ "$rc" -eq 0 ] || fail "reopening the database after kill -9" "the note to be there" "$(cat "$TMP/k-show.err")"
jq_check "$TMP/k-show.json" "the note after kill -9" '.text == "survive kill -9"'
ok k

# --- l. no secrets, no note text in logs ------------------------------------

DB_FILES=()
while IFS= read -r file; do
  DB_FILES+=("$file")
done < <(find "$TMP" -type f -name 'notes.db*' | sort)
LOG_FILES=()
while IFS= read -r file; do
  LOG_FILES+=("$file")
done < <(find "$TMP" -type f -name '*.log' | sort)
[ "${#DB_FILES[@]}" -gt 0 ] || fail "the secret scan" "database files" "none found"
[ "${#LOG_FILES[@]}" -gt 0 ] || fail "the secret scan" "server logs" "none found"

scan_absent() { # <what> <needle> <files...>
  local what=$1 needle=$2
  shift 2
  local hits
  hits=$(grep -a -F -l -- "$needle" "$@" 2>/dev/null | tr '\n' ' ')
  [ -z "$hits" ] || fail "$what" "no plaintext copy of the secret" "found in $hits"
}

scan_absent "the phone pairing code on disk" "$PHONE_CODE" "${DB_FILES[@]}"
scan_absent "the tablet pairing code on disk" "$TABLET_CODE" "${DB_FILES[@]}"
scan_absent "the desk pairing code on disk" "$DESK_CODE" "${DB_FILES[@]}"
scan_absent "the durable pairing code on disk" "$DURABLE_CODE" "${DB_FILES[@]}"
scan_absent "the phone cookie on disk" "$PHONE_COOKIE" "${DB_FILES[@]}"
scan_absent "the tablet cookie on disk" "$TABLET_COOKIE" "${DB_FILES[@]}"
scan_absent "the desk cookie on disk" "$DESK_COOKIE" "${DB_FILES[@]}"
scan_absent "the durable cookie on disk" "$DURABLE_COOKIE" "${DB_FILES[@]}"

scan_absent "the phone pairing code in a server log" "$PHONE_CODE" "${LOG_FILES[@]}"
scan_absent "the tablet pairing code in a server log" "$TABLET_CODE" "${LOG_FILES[@]}"
scan_absent "the desk pairing code in a server log" "$DESK_CODE" "${LOG_FILES[@]}"
scan_absent "the durable pairing code in a server log" "$DURABLE_CODE" "${LOG_FILES[@]}"
scan_absent "the phone cookie in a server log" "$PHONE_COOKIE" "${LOG_FILES[@]}"
scan_absent "the tablet cookie in a server log" "$TABLET_COOKIE" "${LOG_FILES[@]}"
scan_absent "the desk cookie in a server log" "$DESK_COOKIE" "${LOG_FILES[@]}"
scan_absent "the durable cookie in a server log" "$DURABLE_COOKIE" "${LOG_FILES[@]}"

for text in "buy oat milk" "note from mcp" "edited on b" "from b" "survive kill -9" \
  "handled over mcp" "bought it"; do
  scan_absent "note text in a server log" "$text" "${LOG_FILES[@]}"
done
ok l

# --- m. one store ----------------------------------------------------------

# The incident this batch exists for: a shell with no --db (and a HOME that holds nothing)
# must not invent a second store, and a code it makes against the running service must land
# in the file the service serves.
M_DIR="$TMP/m"
M_DB="$M_DIR/deployment/notes.db"
mkdir -p "$M_DIR/deployment" "$M_DIR/home"
M_PORT=$(free_port)
M_URL="http://127.0.0.1:$M_PORT"
start_serve "$M_DB" "$M_PORT" "$TMP/m-server.log"
wait_http "$M_URL/healthz" || fail "the one-store serve" "healthz 200" "$(cat "$TMP/m-server.log")"

pair_no_db() { # <log prefix> [env pairs...]
  local prefix=$1
  shift
  local rc=0
  env -i PATH="$PATH" HOME="$M_DIR/home" "$@" "$BIN/dulynoted" pair stray \
    >"$TMP/$prefix.out" 2>"$TMP/$prefix.err" || rc=$?
  expect_eq "pair with no --db ($prefix)" 1 "$rc"
  [ -s "$TMP/$prefix.out" ] \
    && fail "pair with no --db ($prefix)" "empty stdout" "$(cat "$TMP/$prefix.out")"
  grep -q 'does not exist' "$TMP/$prefix.err" \
    || fail "pair with no --db ($prefix)" "a sentence about the missing database" "$(cat "$TMP/$prefix.err")"
  grep -q '(the per-user default)' "$TMP/$prefix.err" \
    || fail "pair with no --db ($prefix)" "the source of the path" "$(cat "$TMP/$prefix.err")"
  [ -z "$(find "$M_DIR/home" -mindepth 1 -print -quit)" ] \
    || fail "pair with no --db ($prefix)" "nothing under HOME" "$(find "$M_DIR/home" -mindepth 1)"
}

pair_no_db m-cleared
# A DULYNOTED_DB in the environment selects nothing: same refusal, and no file where the
# variable pointed.
pair_no_db m-env DULYNOTED_DB="$M_DIR/decoy/notes.db"
[ -e "$M_DIR/decoy/notes.db" ] \
  && fail "DULYNOTED_DB" "no database at the variable's path" "$M_DIR/decoy/notes.db exists"

# Against the file the service holds, the same command makes a code, and the code redeems.
"$BIN/dulynoted" --db "$M_DB" pair mphone --url "$M_URL" >"$TMP/m-pair.out" 2>"$TMP/m-pair.err" \
  || fail "pair against the served store" "exit 0" "$(cat "$TMP/m-pair.err")"
M_CODE=$(sed -n 's/^code //p' "$TMP/m-pair.out" | head -n 1)
[ -n "$M_CODE" ] || fail "pair against the served store" "a code line" "$(cat "$TMP/m-pair.out")"
status=$(post_json "$M_URL/api/pair" - '{"code":"'"$M_CODE"'"}')
expect_status "redeeming the code the served store made" 200 "$status"

# stats answers which database, where the path came from and whether it is served.
"$BIN/dulynoted" --db "$M_DB" stats --json > "$TMP/m-stats.json" \
  || fail "stats on the served store" "exit 0" "non-zero"
expect_eq "stats names the database" "$M_DB" "$(jq_value "$TMP/m-stats.json" .db)"
expect_eq "stats names the source" "flag" "$(jq_value "$TMP/m-stats.json" .dbSource)"
expect_eq "stats says it is served" "true" "$(jq_value "$TMP/m-stats.json" .served)"

# A database that exists but that nothing serves refuses the code and writes no pairing row.
N_DB="$M_DIR/unserved/notes.db"
mkdir -p "$M_DIR/unserved"
"$BIN/dulynoted" --db "$N_DB" init >/dev/null 2>"$TMP/m-init.err" \
  || fail "init on a fresh path" "exit 0" "$(cat "$TMP/m-init.err")"
rc=0
"$BIN/dulynoted" --db "$N_DB" pair lonely >"$TMP/m-lonely.out" 2>"$TMP/m-lonely.err" || rc=$?
expect_eq "pair against a database nothing serves" 1 "$rc"
grep -q 'no dulynoted service is serving this database' "$TMP/m-lonely.err" \
  || fail "pair against a database nothing serves" "the sentence naming the missing service" \
    "$(cat "$TMP/m-lonely.err")"
"$BIN/dulynoted" --db "$N_DB" device list --json > "$TMP/m-devices.json" \
  || fail "device list on the unserved store" "exit 0" "non-zero"
jq_check "$TMP/m-devices.json" "pairing against an unserved store wrote no device" 'length == 0'
ok m

RC=0
finish