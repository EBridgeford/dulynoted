#!/usr/bin/env bash
# The page's gate: bun tests (examples, property tests, static checks) and the tear model test.
# Needs the network once, for bun install; nothing after that.
set -u

cd "$(dirname "$0")/.." || exit 1

if [ ! -d node_modules ]; then
  bun install --frozen-lockfile || {
    echo "WEB_TEST: FAIL"
    exit 1
  }
fi

PBT_FAILURE_DIR=none bun test web/test || {
  echo "WEB_TEST: FAIL"
  exit 1
}

bun node_modules/.bin/tear test web/test/sync.tear.ts --runs 50 || {
  echo "WEB_TEST: FAIL"
  exit 1
}

echo "WEB_TEST: PASS"
