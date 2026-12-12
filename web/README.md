Read ../AGENTS.md first: this project falls forward and keeps no compatibility code.

# web/

What the Rust service cannot do in the browser: the offline queue, the binding to the page, the
service worker and the static assets. No framework, no build step, no inline script or style (the
server sends `default-src 'none'; script-src 'self'; style-src 'self'`). The service embeds these
files with `include_str!`, so the names are fixed.

The markup is not here. The page's HTML is written in Rust with maud in
`apps/dulynoted/src/page.rs`: one data-free document, identical for every visitor, holding the
visible skeleton and a `<template>` for every repeated or conditional piece. The hooks app.js
selects are named once in that file's `hook` module, and `apps/dulynoted/tests/page_document.rs`
checks both sides against each other.

| File | What it is |
|---|---|
| `style.css` | System font, light and dark via `prefers-color-scheme`, safe-area insets, 44px tap targets. |
| `app.js` | Glue only: IndexedDB (one record holding the whole state), `fetch`, cloning the page's templates and filling them with `textContent`, timers, service worker registration. |
| `core.js` | The state machine, pure ES module: local actions, the next request, a response applied, failures, what to render. No DOM, no fetch, no storage, no clock, no randomness. |
| `sw.js` | Offline shell: precaches `/` and the assets, network first with a 3 s timeout, never touches `/api/` or `/healthz`. |
| `manifest.webmanifest` | `start_url` `/`, standalone, the two icons. |
| `icon.svg`, `icon-180.png` | The mark: a checked note. The PNG (opaque 180x180, for `apple-touch-icon`) is generated from the same shapes, not hand-edited. |
| `test/` | `bun test` files for `core.js` and for the shipped files, the tear property tests and the tear model test, and `test/browser/` with the real-chromium end-to-end run. |

## State

`core.js` works on one plain-JSON value and `app.js` persists it under a single IndexedDB record
(`dulynoted` / `page` / `state`) next to the unsent draft:

```
{ core: { store, cursor, device, notes: { id: NoteView }, queue: Op[] }, draft: string }
```

`Op` is the wire op from the contract: `put`, `delete`, `handle`, `unhandle`. There is no version field
and no migration: if the shape changes, the record is thrown away and the page starts empty.

## Tests

```sh
bun install                                 # once; only @anomaly/tear is needed
bun test web/test                           # examples + property tests + static checks
bun node_modules/.bin/tear test web/test/sync.tear.ts --runs 50   # the model test
scripts/web-test.sh                         # both, and prints WEB_TEST: PASS
scripts/browser-e2e.sh                      # the real binary in headless chromium, BROWSER_E2E: PASS
```

There is no `node` on this machine, which is why tear runs as `bun node_modules/.bin/tear`.

The document itself (structure, hooks, no inline anything, every path it references served) is
tested from Rust: `cargo test -p dulynoted --test page_document`.

## Poking it by hand

The page is served by the real service, so there is nothing to fake:

```sh
dulynoted --db /tmp/notes.db serve --bind 127.0.0.1:8788 &
dulynoted --db /tmp/notes.db pair handset --url http://127.0.0.1:8788   # prints a link with #pair=
```

Open that link in a browser. `scripts/browser-e2e.sh` does the same thing without a person, on a
throwaway database, and exits 0 only if every scenario holds.
