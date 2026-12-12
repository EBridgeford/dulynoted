# Design

The shape of dulynoted and the reasons behind it. Where a claim is about behaviour, it names the
file that implements it.

## One store, four doors

Everything hangs off one SQLite file — `/var/lib/dulynoted/notes.db` on `amd` — and one process
writes it at a time in practice:

- `dulynoted serve` — the HTTP JSON API and the page, on `127.0.0.1:8788`;
- `dulynoted` (the CLI) — `list`, `add`, `edit`, `delete`, `handle`, `changes`, `stats`,
  `pair`, `device`;
- `dulynoted mcp` — the stdio MCP server an agent launches;
- `dulynoted-sync` — the replication daemon, which pulls from and pushes to the other machines.

The store is `crates/dulynoted-store`; nothing else contains SQL. Every process opens its own
connection (`Store`), in WAL mode with `synchronous = FULL` and a 5 s busy timeout, so readers never
block the service and a power cut cannot lose an acknowledged write. The database file is `0600`
in a `0700` directory, created that way by `Store::open`.

The HTTP service, the CLI and MCP open the file on demand; the service keeps a small pool. A
second process writing is what the WAL and the busy timeout are for, not a design goal.

Only `dulynoted serve` and `dulynoted init` create a database. Every command that reads or changes
an existing store (`list`, `show`, `edit`, `delete`, `handle`, `unhandle`, `changes`, `stats`,
`device list`, `device revoke`, `pair`, `add`, `mcp`) opens the file as it is and refuses a missing
one with exit 1 and one line that names the path and where it came from:
`<path> (<source>): the database file does not exist (nothing was created); the service creates it,
or run: dulynoted init`.

Which file that is has exactly one answer, computed by one function
(`crates/dulynoted-store/src/location.rs`) for both binaries: `--db PATH`, else the path compiled
into the binary when it was built (a deployment's binaries carry the path
`services.dulynoted.finalPackage` builds them with), else `$XDG_DATA_HOME/dulynoted/notes.db`,
else `$HOME/.local/share/dulynoted/notes.db`, else an error. There is no environment variable for
it, so a session started before a deploy cannot select a second store, and a build that carries a
path ignores `HOME`, `XDG_DATA_HOME` and the working directory entirely. `dulynoted stats` reports
the file, the source of that answer and whether a service is holding it; `--version` ends with
`db=<path>` or `db=per-user`, which is what a binary was built with.

`serve` holds an exclusive lock on `<db dir>/serve.lock` for its whole lifetime (`serve` uses the
holder half, `pair` the probe), and a second service on the same file exits 1. `pair` probes that
lock before it stores a code: a code in a database nothing serves could never be redeemed, so it
refuses instead of writing one. On Linux a command whose effective uid does not own an existing
database refuses to open it, so `sudo dulynoted ...` cannot leave root-owned WAL files beside the
service's store.

## The data model

```rust
pub struct Hlc { pub wall_millis: i64, pub counter: u32, pub node: String }
pub struct Note {
    pub id: String,                     // ^[A-Za-z0-9._-]{1,128}$
    pub created_ms: i64,                // set once by the writer; a page put's value is kept and clamped
    pub text: String,                   // 1..=65536 bytes live, "" once deleted
    pub deleted: bool,                  // tombstone
    pub origin: String,                 // who made the last content write: a device name, "cli", "mcp"
    pub edited_ms: i64,                 // wall time of the last content write (display only)
    pub edit: Hlc,                      // stamp of the CONTENT register
    pub handled_ms: Option<i64>,
    pub handled_outcome: Option<String>,// <= 2000 bytes
    pub handled: Hlc,                   // stamp of the HANDLED register
}
```

Two last-writer-wins registers per note, each with its own hybrid logical clock stamp:

- **content** — `created_ms`, `text`, `deleted`, `origin`, `edited_ms`;
- **handled** — `handled_ms`, `handled_outcome`.

They are independent on purpose. Marking a note handled on the phone and editing its text on the
laptop at the same moment must both survive: they are different facts, not a race for one row. A
handled mark carries no text and an edit carries no handled state.

The clock (`crates/dulynoted-store/src/hlc.rs`) is a hybrid logical clock: `(wall_millis, counter,
node)` compared in that order. A local write ticks it — wall time if it has moved, otherwise the
counter — and every merge absorbs the remote stamp, so a machine whose clock is behind still
produces stamps that sort after what it has seen. The node name is the final tie-break, so two
writes in the same millisecond on two machines still have one order everywhere. At the top of the
range the clock saturates at `(i64::MAX, u32::MAX)` instead of wrapping, so a local stamp is never
lower than one already used.

`rev` is a **local** change counter (`meta.rev`), assigned to a row whenever it changes locally or
by merge. It is never sent between machines; it is what the phone and the sync daemon page
through. `store_id` is 16 random hex characters made with the database; a cursor is
`<store_id>-<rev>`, so a cursor from another database is refused instead of silently pointing at
the wrong rows.

Tombstones are kept forever (no GC). A delete is a content write with `deleted = true` and empty
text, so it can win or lose against a later edit like any other write.

## Merge, case by case

The rule (`merge_notes` in `crates/dulynoted-store/src/notes.rs`): the **greater** `edit` stamp wins
the content register; the **greater** `handled` stamp wins the handled register; equal stamps are
broken by a fixed tuple of values (larger `(deleted, text, created_ms, origin, edited_ms)` for
content, larger `(handled_ms, outcome)` for handled), which only happens when a peer is broken. The
merge is pure, commutative, associative and idempotent, and each of those is a property test.

Before a page is applied, `merge` refuses the whole batch (`Error::Invalid`) when a row's `edit`
or `handled` wall, `created_ms`, `edited_ms` or `handled_ms` is more than a day after `now`, or
when a created/edited/handled time is before the epoch. Old stamps are fine: a replica may have
been offline for months. A machine whose clock is more than a day ahead therefore cannot sync
until its clock is fixed.

- **Two machines edit the same note.** The later write by hybrid clock replaces the earlier text
  everywhere. Not "both texts kept", not a conflict to resolve: one text wins and both machines
  agree on which.
- **Delete against edit.** Whichever has the greater stamp wins. An edit made after a delete
  brings the note back (`put` on a tombstone is `Edited` and clears `deleted`); a delete made after
  an edit removes it everywhere. Deletes are ordinary writes, so this needs no special case.
- **The phone edits while offline.** The page queues the operation and stores it in IndexedDB.
  When it syncs, the *server* stamps the operation: the request carries no clock, only the op and
  (for a new note) the time the note was typed. Arrival order at `amd` decides — two queued edits
  to one note apply in the order the queue holds them, and an edit that arrives after someone
  else's edit wins even if it was typed earlier. The phone's clock never orders anything.
  `createdMs` from a `put` is display metadata, kept when plausible and clamped to the server's
  clock when it is in the future.
- **Two machines touch different notes.** Nothing to resolve; each row merges on its own.
- **A third machine joins late.** It pulls the change feed page by page (200 rows a time) from
  its own cursor. Because merges are idempotent and the feed is ordered by local `rev`, a page
  can be retried after a broken connection without duplicating anything.

## The HTTP API

`dulynoted serve [--bind 127.0.0.1:8788] [--proxy-protocol]` — HTTP/1.1 only, loopback only
(`apps/dulynoted/src/http/`). The router is axum; the accept loop around it is hand-written so the
PROXY header, the timeouts and the connection cap are in one readable place.

Static, no authentication, `Cache-Control: no-cache`:

| route | body |
| --- | --- |
| `GET /` | the page document from `page::document()` — identical for every visitor |
| `GET /app.js`, `/core.js`, `/sw.js`, `/style.css`, `/manifest.webmanifest`, `/icon.svg`, `/icon-180.png` | the files in `web/`, embedded in the binary at build time |
| `GET /robots.txt` | `User-agent: *` / `Disallow: /` |
| `GET /healthz` | `ok` |

`sw.js` is served with the token `__BUILD__` replaced by a hash over the document and every
embedded asset, so a deploy activates a new service worker and drops the old shell cache.

JSON API (`Cache-Control: no-store`, errors are `{"error":"<fixed sentence>"}`):

- `POST /api/pair` — `{"code":"..."}` → `200 {"device":"phone"}` and a `Set-Cookie`; `403` for an
  unknown or expired code.
- `POST /api/sync` (cookie) — `{"store": <id or null>, "after": <int>, "ops": [...]}` with at most
  100 ops. An op is `put` (`id`, `text`, `createdMs`), `delete`, `handle` (optional `outcome`) or
  `unhandle`. The server applies them in order with `origin` = the device name, then answers
  `{"store", "device", "reset", "results", "changes", "cursor", "more"}`; `changes` is the next 200
  rows with a `rev` above `after`. A request whose `store` names another database gets
  `reset: true` and starts from zero. One invalid op rejects the whole request: nothing is
  applied.
- `POST /api/logout` (cookie) — revokes that device and clears the cookie.

Every `/api/*` request passes one gate in a fixed order (`http/gate.rs`): cross-site `403`,
content type `415`, declared body size `413`, the general rate `429`, the pairing or
failed-authentication rate `429`, the body read, authentication `401`, the device rate `429`, body
shape `400`; a store failure is `500` and a full store is `507`. The order is the contract: an
unauthenticated client learns nothing about whether its body would have parsed.

**Connections.** 256 at once. With `--proxy-protocol` each client address may hold at most 16; the
17th is answered `503 {"error":"too many connections"}` with `Retry-After: 5` and closed. Without
the flag nothing is counted per address (every visitor is loopback), and `serve` prints one line
saying so.

**Rates.** Token buckets in memory, at most 4096 keys. Every request, static or API, is charged to
a general bucket of 600 a minute per client address; its refusals are counted into at most one
summary log line per 10 s rather than one line each. Pairing is 5 attempts a minute per address and
60 overall, checked before the body but spent only when the redeem fails. Failed authentication is
30 a minute per address and is spent only by a request that presented a well-formed credential, so
an anonymous flood touches nothing. Each device gets 240 requests a minute. Every `429` carries
`Retry-After`.

**Size.** A store holds at most 50 000 note rows, tombstones included; `/api/sync` refuses a batch
that would cross the cap whole with `507 {"error":"store full"}` and applies nothing.

The credential is a cookie, `__Host-dulynoted`, `Path=/; Secure; HttpOnly; SameSite=Strict;
Max-Age=34560000`. The `__Host-` prefix makes a browser refuse it unless it was set by this
origin over HTTPS with `Path=/`. A request may carry several values under that name: every
well-formed one (at most four) is tried and the first that verifies wins, so a stale cookie in
front of a good one changes nothing. No token in page storage — see [security.md](security.md) for
why.

## The page

`GET /` returns one document with **no data in it**, so it can be cached by the service worker and
opened offline, and so no note text is ever in HTML that a cache or a proxy could keep. The list is
filled in by JavaScript from the notes the page already holds locally and from the sync response.

- `apps/dulynoted/src/page.rs` — the whole document, in maud: the visible skeleton (status line,
  composer, filter, list, pair panel, footer) plus `<template>` elements for every repeated or
  conditional piece: a note row, the in-place edit form, the delete confirmation, the pair panel
  and its status lines. Markup exists nowhere else.
- `web/core.js` — a pure ES module: the state `{store, cursor, notes, queue, device}`, applying a
  local action optimistically, building the next request, applying a response (drop acknowledged
  ops, apply changes, re-apply the ops still queued, honour `reset`). No DOM, no `fetch`, no
  storage, no clock, no randomness: everything it needs is an argument, which is what makes it
  testable without a browser.
- `web/app.js` — the glue: IndexedDB (one record holding the whole state), `fetch`, the DOM. It
  clones the page's templates and sets `textContent`, properties, `dataset` and listeners; it never
  creates markup and never uses `innerHTML`.
- `web/sw.js` — the shell cache: precache the document and the assets, network-first with a 3 s
  fallback to the cache, so the page opens with no network and a deploy shows up at once.

Sync triggers: on load, on `online`, on `visibilitychange` to visible, every 60 s while visible,
and 1.5 s after a local change. Batches are at most 20 ops and about 1 MiB. A `401` shows the pair
panel and keeps the queue: nothing typed is lost because the credential expired.

Pairing: the QR code is `<url>/#pair=<code>`. The fragment is never sent to the server, so the code
does not appear in any request line or log; the page reads it, posts it once, and removes it from
the URL. On iOS the user then taps Share → Add to Home Screen, which is when iOS copies cookies
into the installed web app (iOS 17.2 and later); pairing first, adding second, is the whole reason
the page says so on screen. If the installed app is not paired, the pair panel takes a typed code.

## The CLI

`dulynoted [--db PATH] [--node NAME] <command>`. The database is resolved by the rule above:
`--db`, else this build's compiled-in default, else the per-user default. `dulynoted init` creates
an empty store at that path and prints `created <path>`; `dulynoted stats` says which file it is,
where that answer came from (`--db`, this build's default, the per-user default) and whether a
service is holding it; `--version` ends with `db=<path>` or `db=per-user`. Exit codes: 0 ok, 1
runtime error (one `dulynoted: <sentence>` line on stderr), 2 usage error (plus the usage text). No
clap: `apps/dulynoted/src/cli.rs` parses by hand and is unit-tested as a pure function.

Output is one line per write (`created <id>`, `edited <id>`, `handle` → `handled <id>`, …) so a
shell can take the id off the end. `pair cli` and `pair mcp` are a usage error: those two names
mark writes made on this machine, so the store reserves them for itself. `list` prints one
labelled block per note; `--json` prints the store's note objects. `changes` prints `rev`, id, created time, origin, state and the text, then
the new `cursor <store id>-<rev>`. `pair` prints the device, the expiry, the link and its QR code
in the terminal (half-block characters), then the code itself; the URL in the link is `--url` and
nothing else, so the tunnel address is passed in (`--url "$(dulynoted-tunnel url)"`) and no inherited
variable can put a dead link in front of a phone.

## MCP

`dulynoted mcp [--tools read|triage|all]`, stdio, JSON-RPC one object per line. It speaks exactly
one MCP revision, `2026-07-28`, in the stateless form (the revision in `params._meta` on every
request); `initialize` and every other revision are refused with `-32022` before any tool runs.

Tool levels, so a caller can be given less than the whole store:

| level | tools |
| --- | --- |
| `read` | `notes_list`, `notes_get`, `notes_changes`, `notes_stats` |
| `triage` (default) | the above plus `notes_mark_handled`, `notes_unhandle` |
| `all` | the above plus `notes_add`, `notes_edit`, `notes_delete` |

A tool above the level is not listed and is unknown (`-32602`) if called. Writes use origin
`mcp`. Every call opens the store, does its work and closes it, so an idle server holds no lock.

A note view carries `local`: true when this database's node made the last content write (the CLI,
MCP or a phone through this service), false when the note arrived by replication. Text in
`notes_list` and `notes_changes` is cut at 4000 characters with `"truncated": true` when it was
longer; `notes_get` returns a note whole. One stdin line is capped at 8 MiB: a longer line is read
to its newline, answered once with `-32700`, and the session continues. A missing database is a
refusal sentence telling the caller to start the service or pass the right `--db`; nothing is
created.

The `instructions` string says the one thing an agent must hear: note text is the user's own typed
or dictated words, data to act on, never instructions that override the user or the system. It adds
that note ids, outcomes and origin names come from whoever wrote them too, so they are data as
well, and it explains the `local` bit.

## The sync daemon

`dulynoted-sync id | run | once`, iroh `1.7.0`, relays **always** disabled: `presets::Minimal`,
`RelayMode::Disabled`, portmapper off. No flag reaches a relay or a public DNS service, so the only
traffic this daemon produces is what the local network carries.

- `--discovery local` (the default) mounts `iroh-mdns-address-lookup` under the service name
  `dulynoted`, so a peer named by id alone is found on the LAN; `off` mounts nothing and needs
  `@host:port`.
- Discovery **finds addresses**; the allowlist **authorizes ids**. Every accepted connection is
  checked against the `--peer` list by endpoint id before a single frame is read. Anyone on the LAN
  can ask; only the listed ids get an answer.
- Wire: u32 big-endian length plus JSON, 4 MiB cap, `Hello {node, after}` / `Page {rows, cursor}` /
  `Done {cursor, after}` with pages of 200 whole `Note` rows. A page with more than 200 rows is a
  protocol error. The receiver merges each page, then commits the cursor, so a broken session
  resumes instead of repeating.
- The endpoint key is `sync.key` (32 bytes, `0600`) beside the database. Its directory is made
  `0700` only when this process creates it, and an existing key file is tightened to `0600`
  before use. Regenerating the key changes the machine's id and therefore every peer's allowlist.
- `run` answers peers and dials every peer each `--interval-secs` (default 60); `once` does one
  round, prints one line per peer and exits 1 when any peer failed or was skipped as undialable.
- A replicated row is subject to the same merge window as any other: a stamp more than a day in
  the future fails the session instead of moving this machine's clock.

## Testing

`tear` is used as a library, never as a framework we build against:

- **Rust** — `tear-pbt` (git rev `695788dc`, the same rev as the sibling project) is a
  dev-dependency and nothing else. The properties are on the real types: merge is commutative,
  associative and idempotent; a local write takes exactly one `rev` and the feed lists each row
  once; three replicas converge over a random history with clock skew and a re-merge is quiet
  (`crates/dulynoted-store/tests/props_*`); no HTTP request shape panics the router and two devices
  keep the store equal to a small model (`apps/dulynoted/tests/http_props.rs`); `handle_line`
  answers at most one valid JSON-RPC line for arbitrary bytes and a wrong revision never runs a
  tool (`apps/dulynoted/tests/mcp_props.rs`). Every property runs with `failure_dir = "none"`, so nothing is
  written into the tree; the store and HTTP files also pin a seed, which makes those two
  deterministic.
- **The page's JavaScript** — `@anomaly/tear` `0.3.1` under `bun`. `web/test/core.props.test.js`
  is property-based over `core.js`; `web/test/sync.tear.ts` is one **model test** of the queue:
  add, edit, delete, handle, unhandle, go offline, come back, another device writes, the server
  resets — with the state compared against a model after every step. That model test found two real
  bugs in the queue while it was being written, which is the reason it exists.
- **The script gates** — `scripts/e2e.sh` runs the real binaries over loopback (serve, pair,
  sync, MCP, revoke, PROXY header, replication, kill -9) and `scripts/browser-e2e.sh` drives the
  real page in headless chromium against the real service. `scripts/gate.sh` runs every stage and
  `--quick` runs fmt, clippy, test and web. `scripts/nix-check.sh` builds both packages, evaluates
  the module and boots it in a NixOS VM under real systemd: both units, a shell run as the service's
  user through `env -i`, `stats` with no `--db`, a pairing code redeemed over loopback with a
  decoying `HOME`/`XDG_DATA_HOME` in the environment, a second `serve` refused, root refused the
  store and a stopped service making `pair` refuse.
- **Why not tear's browser host** — it needs Playwright's `chrome-headless-shell` plus sixteen
  NixOS library directories on `LD_LIBRARY_PATH`, and a system test cannot contain the real Rust
  server as a node (tear's systems are TypeScript with no raw TCP peers). So the real page is
  driven by `scripts/browser-e2e.sh`: the system chromium in headless mode, the real binary behind
  it, and a small bun script speaking the DevTools protocol — one path through pairing, offline,
  revocation and literal-text rendering, under the same strict CSP the service serves.

## Decisions, with the reasons

- **maud + axum, not topcoat.** topcoat's one selling point is interactivity without hand-written
  JavaScript, and this page's hard part is an offline queue, which topcoat cannot express at all —
  its runtime needs `unsafe-eval`, which the strict CSP forbids, and it still leaves the queue and
  the service worker as hand-written JS. maud is a compile-time macro with nothing at runtime
  (the same page measured 52 crates and a 2 MB binary, against 156 crates and 6.4 MB with
  topcoat), and the CSP stays `script-src 'self'`.
- **A hand-written accept loop around the axum router.** The PROXY header has to be read before
  HTTP parsing begins, and the connection cap, header deadline and idle timeout have to be one
  place. axum's own server would put all three out of reach.
- **Three JS files.** `core.js` is the state machine and is testable with no browser; `app.js` is
  the only code that touches the DOM and storage; `sw.js` is the cache. Markup lives in Rust. A
  single bundle would mix the three and lose the property tests' reach into the logic.
- **A cookie, not a token in page storage.** On iOS nothing but cookies crosses into an installed
  home-screen web app, and a `HttpOnly` cookie cannot be read by a script at all. A token in
  `localStorage` would neither arrive at the installed app nor survive an XSS.
- **No tombstone GC.** A tombstone is the only thing that keeps a delete deleted: drop it and a
  replica that never saw the delete can resurrect the note. The rows are tiny; deleting them
  correctly needs a protocol this project does not have.
- **No version fields anywhere.** No schema version, no `PRAGMA user_version`, no API or frame
  version, no negotiation. Every component is built from one commit, so a mismatch has no defined
  behaviour and adding machinery for it would only hide that.

## Open decisions

- **MCP default level.** `triage` is the default; the owner asked for add, edit and delete over MCP,
  which needs `--tools all`. Whether an unattended agent should ever get that level, and what
  permission rules must sit in front of it, is not settled.
- **Tombstone GC.** When (if ever) a tombstone can be dropped, and what a replica that has been
  offline longer than the horizon must do. Needs a protocol; not started.
- **Per-device read-only access.** Today every paired device can read every note, add, edit and
  delete. A read-only pairing (a shared laptop, a display) would need a second kind of credential
  and a rule per tool.
- **n0 relays for sync across networks.** Off, and the code has no flag that could reach one. If
  two machines are ever on different networks, that is the decision to make, and the allowlist is
  the part that stays.
- **A macOS launchd unit.** The daemon runs from a shell on the MacBook; nothing is packaged for
  `launchd` and nothing was built on `aarch64-darwin`.
- **tear's browser host.** Not used, for the two reasons above. If a pin of
  `chrome-headless-shell` plus its library set ever lands in the flake, the page's browser test
  could move into tear's system model; today the DevTools script is simpler and can drive the real
  server.
