# dulynoted

Notes that live in one place and reach every other place. One Rust service on `amd` owns one
SQLite database: a page for the phone over a public HTTPS address, a command line, an MCP server
for agents, and a replication daemon that copies the store to other machines over iroh on the
local network.

A note is text you typed or dictated plus two independent facts: its content (the current text, or
a delete) and whether it has been handled, with a one-line outcome. Both are last-writer-wins
registers stamped by a hybrid logical clock, so two devices editing the same note resolve by that
clock, not by wall time.

## The project rule

> This project should have no steps taken to ensure backwards compatbility. During this stage it has no users, data
> does not need to work even between commits, we only fall forward. This to prevent cruft from accumulating early on
> in the process when it serves no value. When I say and only after that do we concern ourselves with backwards
> compatbility.

[AGENTS.md](AGENTS.md) spells out what that means for every agent working here. In short: there is
no version field or negotiation anywhere, no upgrade path, and no code that reads an older shape.
All components run the same commit; if the stored shape changes, the database and the page's local
state are thrown away and recreated by hand.

## Layout

| path | what it is |
| --- | --- |
| `crates/dulynoted-store` | SQLite store: notes, the hybrid logical clock, merge, the change cursor, devices and pairing codes. The only SQL in the tree. |
| `apps/dulynoted` | binary `dulynoted`: the CLI, `serve` (HTTP API and page), `mcp` (stdio), `pair`, `device` |
| `apps/dulynoted/src/page.rs` | the page's HTML, written in Rust with maud; no HTML file exists |
| `apps/dulynoted-sync` | binary `dulynoted-sync`: the iroh replication daemon |
| `web/` | only what Rust cannot do in the browser: `core.js` (offline queue logic), `app.js` (binds it to the maud-rendered DOM), `sw.js`, `style.css`, manifest, icons ([web/README.md](web/README.md)) |
| `nix/` | package and NixOS modules ([nix/README.md](nix/README.md)) |
| `scripts/` | the gates |
| `docs/` | [design](docs/design.md), [deploy](docs/deploy.md), [security](docs/security.md), [automation](docs/automation.md) |

## Build and test

`scripts/gate.sh` is the one command a person runs. It prints one line per stage and ends with
`GATE: PASS` or `GATE: FAIL <stage>`; it runs every stage even after a failure, from the repo
root:

| stage | what it runs | what it proves |
| --- | --- | --- |
| fmt | `cargo fmt --all --check` | formatting |
| clippy | `cargo clippy --locked --workspace --all-targets -- -D warnings` | no lint, no `unwrap` outside tests, no `unsafe` |
| test | `cargo test --locked --workspace` | store, CLI, HTTP, MCP, sync and the property tests |
| web | `scripts/web-test.sh` | the page's JS: examples, property tests, the tear model test, static checks |
| e2e | `scripts/e2e.sh` | the real binaries over loopback: serve, pair, sync, MCP, revoke, PROXY header, replication, kill -9 |
| browser | `scripts/browser-e2e.sh` | the real page in headless chromium against the real service |
| nix | `scripts/nix-check.sh` | the flake's packages build, the NixOS module evaluates, and the module runs in a VM under real systemd |
| tunnel | `scripts/tunnel-check.sh` | the tunnel module, its seeded route and the wrapper, offline |

`scripts/gate.sh --quick` runs only fmt, clippy, test and web. On `amd` every compile goes
through the machine's build lane: the gate scripts wrap their `cargo` and `nix` calls in
`orch-build` themselves. The web stage needs the network once, to install `@anomaly/tear` under
`bun`; nothing else in the gate touches the network.

## Try it on loopback

From a fresh shell in a clone of the repository (`git clone https://github.com/EBridgeford/dulynoted`):

```sh
cargo build --locked --workspace
DB=/tmp/dulynoted-demo/notes.db
./target/debug/dulynoted --db $DB serve   # creates the store, prints the no-PROXY notice,
                                          # then: dulynoted: serving on http://127.0.0.1:8788
```

`serve` is one of the two commands that create a database (`dulynoted init` is the other); every
other command opens one that exists and says so when it does not. In a second shell:

```sh
DB=/tmp/dulynoted-demo/notes.db
curl -s http://127.0.0.1:8788/healthz           # ok
./target/debug/dulynoted --db $DB stats         # database /tmp/dulynoted-demo/notes.db, source --db, served yes
./target/debug/dulynoted --db $DB add "first note"   # created n1a26bb9fe81-3d797df5
./target/debug/dulynoted --db $DB list               # id, created, origin, handled, text
./target/debug/dulynoted --db $DB handle <id> --outcome "done"
./target/debug/dulynoted --db $DB pair laptop --url http://127.0.0.1:8788
# device laptop / expires in 10 minutes / link http://127.0.0.1:8788/#pair=XXXXX-XXXXX + QR code
```

With no `--db`, a `cargo build` uses the per-user default, `$XDG_DATA_HOME/dulynoted/notes.db` or
`~/.local/share/dulynoted/notes.db`, and `./target/debug/dulynoted init` creates the store there
(`created <path>`). A packaged build may instead carry a default compiled in
(`--version` says `db=<path>` rather than `db=per-user`), which is how a deployed machine makes the
shell, the MCP server and the service agree on one file: `nix/module.nix` builds exactly that.

Open that link in a browser on this machine: the page pairs itself, strips the fragment and says
so. A phone only reaches the page over HTTPS, so its real setup is the tunnel address from
[docs/deploy.md](docs/deploy.md); the credential cookie is `Secure`, and plain HTTP on a LAN
address is not a secure context. Add `--proxy-protocol` to `serve` only when something in front
of it sends a PROXY header (the tunnel does); then plain `curl` gets no answer and
`curl --haproxy-protocol` does.

The whole deployment — units, tunnel, pairing the phone, MCP registration, replication to other
machines, updates, troubleshooting — is [docs/deploy.md](docs/deploy.md).
