Read ../AGENTS.md first: this project falls forward and keeps no compatibility code.

# web/

The page the Rust service serves. Static files only: no framework, no build step, no inline script or
style (the server sends `default-src 'none'; script-src 'self'; style-src 'self'`). The service embeds
these files with `include_str!`, so the names are fixed.

| File | What it is |
|---|---|
| `index.html` | The whole UI shell: status line, new-note box, filter, list, pair panel, unpair button. |
| `style.css` | System font, light and dark via `prefers-color-scheme`, safe-area insets, 44px tap targets. |
| `app.js` | Glue only: IndexedDB (one record holding the whole state), `fetch`, DOM built with `textContent`, timers, service worker registration. |
| `core.js` | The state machine, pure ES module: local actions, the next request, a response applied, failures, what to render. No DOM, no fetch, no storage, no clock, no randomness. |
| `sw.js` | Offline shell: precaches `/` and the assets, network first with a 3 s timeout, never touches `/api/` or `/healthz`. |
| `manifest.webmanifest` | `start_url` `/`, standalone, the two icons. |
| `icon.svg`, `icon-180.png` | The mark: a checked note. The PNG (opaque 180x180, for `apple-touch-icon`) is generated from the same shapes, not hand-edited. |
| `test/` | `bun test` files for `core.js` and for the shipped files, the tear property tests and the tear model test, plus `fake-server.js` for poking the page by hand. |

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
```

There is no `node` on this machine, which is why tear runs as `bun node_modules/.bin/tear`.

## Poking it by hand

```sh
bun web/test/fake-server.js 8788    # prints the pairing code and the URL
```

It serves `web/` on 127.0.0.1 with the same paths, the same CSP header and an in-memory `/api` that
implements the contract; the pairing cookie is not `Secure` so plain http works. Open the printed
`http://127.0.0.1:8788/#pair=<code>` URL to see the pairing flow.
