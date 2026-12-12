# Build, deploy and run on amd

Every command below was run on `amd` from a fresh shell in the repo unless it is in a block titled
**You run this**. Those blocks need the machine owner: they rebuild the system, create the public
tunnel, touch a phone, register an MCP server or create an automation, and no agent may run them.
They are marked with what they do; they were **not** run while writing this page. (The `git clone`
line in step 1 only says where the repository is; it is not one of the commands that was re-run.)

## 0. What you end up with

Three units, one of them optional:

| unit | what it runs | listener |
| --- | --- | --- |
| `dulynoted.service` | `dulynoted --db /var/lib/dulynoted/notes.db --node amd serve --bind 127.0.0.1:8788 --proxy-protocol` | loopback TCP 8788 |
| `dulynoted-tunnel.service` | `opentunnel --profile dulynoted serve` | outbound TLS to the relay; loopback in |
| `dulynoted-sync.service` (optional) | `dulynoted-sync run --db /var/lib/dulynoted/notes.db --node amd --peer … --bind 0.0.0.0:47810 --discovery local --interval-secs 60` | UDP 47810, plus mDNS 5353 |

Data:

- `/var/lib/dulynoted/notes.db` — the store, mode `0600` in a `0700` directory owned by the user
  the units run as (the module's `dataDir`, created by tmpfiles). `sync.key` sits beside it once
  the sync daemon has run.
- `/var/lib/dulynoted-tunnel/` — the tunnel's identity: relay token, TLS private key, certificate,
  the seeded route file, logs. `0700`, same user, never in the Nix store.
- `/run/dulynoted-tunnel/` — the client's control socket and lock, created per boot.

The public address is `https://<route>.<id>.opentunnel.xyz`; it exists after step 4. Everything
listens on loopback and is reached through that address, or through `/var/lib/dulynoted` directly
on this machine.

The module is `nix/module.nix` (service and sync) and `nix/tunnel-module.nix` (the tunnel and the
`dulynoted-tunnel` wrapper); `flake.nix` exports both as one `nixosModules.default` and pins the
packages to this flake's build.

### Which database am I using?

Every dulynoted process resolves the file the same way: `--db PATH`, else the path compiled into
the binary, else the per-user default. The module builds every binary on the machine with
`/var/lib/dulynoted/notes.db` compiled in, so a shell, the units and the MCP server open that file
and nothing in a session can point them elsewhere:

```sh
dulynoted stats             # … database /var/lib/dulynoted/notes.db
                            #   source this build's default
                            #   served yes
dulynoted --version         # dulynoted 0.1.0 rev=<revision> db=/var/lib/dulynoted/notes.db
dulynoted-sync --version    # dulynoted-sync 0.1.0 rev=<revision> db=/var/lib/dulynoted/notes.db
```

`db=per-user` instead means that binary carries no built-in path: it will use
`$XDG_DATA_HOME/dulynoted/notes.db` or `~/.local/share/dulynoted/notes.db`, a different store from
the one the units serve. `stats` adds `served yes|no` — a service is holding that file right now —
and `dulynoted-sync id` reads the key beside the same resolved database.

## 1. Build and test from the repo

```sh
git clone https://github.com/EBridgeford/dulynoted
cd dulynoted
scripts/gate.sh --quick    # fmt, clippy, test, web
scripts/e2e.sh             # the real binaries over loopback
scripts/browser-e2e.sh     # the real page in headless chromium
scripts/nix-check.sh       # builds both packages, evaluates the module
scripts/tunnel-check.sh    # the tunnel module and wrapper, offline
```

The final lines on this machine:

```
$ scripts/gate.sh --quick
fmt: PASS
clippy: PASS
test: PASS
web: PASS
GATE: PASS
$ scripts/e2e.sh
E2E: PASS wall=3s
$ scripts/browser-e2e.sh
BROWSER_E2E: PASS
$ scripts/nix-check.sh
NIX_CHECK: PASS
$ scripts/tunnel-check.sh
TUNNEL_CHECK: PASS
```

`scripts/gate.sh` runs every stage — fmt, clippy, test, web, e2e, browser, nix and tunnel — and
`--quick` runs the first four; see [../README.md](../README.md) for the stage table. The web stage needs the network once
(`bun install` of `@anomaly/tear`); everything else is offline.

A flake only sees files git tracks, so commit before building the package: an untracked file is
invisible to `nix build` and the resulting binary is quietly older than the tree.

## 2. Add to the NixOS config

**You run this.** The integration is one flake input and one file in the owner's config,
[eric-nixos](https://github.com/EBridgeford/eric-nixos), then one rebuild. That repo is flake-parts
plus `import-tree`: `flake.nix` declares the inputs, every `.nix` file under `modules/` is a
flake-parts module, and `modules/flake.nix` turns `config.configurations.nixos.<name>` into
`flake.nixosConfigurations.<name>`.

1. In `flake.nix`, next to the other project inputs:

   ```nix
   inputs.dulynoted.url = "github:EBridgeford/dulynoted";
   inputs.dulynoted.inputs.nixpkgs.follows = "nixpkgs";
   ```

   `follows` keeps one nixpkgs. The input tracks the repository's default branch; step 9 moves it.

2. `modules/dulynoted.nix` — one flake-parts module is the whole deployment: it imports
   `inputs.dulynoted.nixosModules.default` into the `amd` configuration, sets
   `services.dulynoted`, and registers the MCP server for OpenCode through home-manager (step 7).
   The NixOS half is this:

   ```nix
   { inputs, ... }:
   {
     configurations.nixos.amd =
       { ... }:
       {
         imports = [ inputs.dulynoted.nixosModules.default ];

         services.dulynoted = {
           enable = true;
           user = "…";             # the login user: the service, the sync daemon, the
           tunnel.enable = true;   # `dulynoted mcp` OpenCode starts and your shell share one uid
           sync = {
             enable = true;
             peers = [ ];          # each other machine's endpoint id, added in this file (step 8)
             openFirewall = false; # nothing to let in until a peer is listed
           };
         };
       };
   }
   ```

3. Rebuild from a shell in `~/eric-nixos`:

   ```sh
   nh os switch           # or: sudo nixos-rebuild switch --flake ~/eric-nixos#amd
   ```

   A rebuild restarts services and kills whatever runs inside them, so do not run it while agents
   are working on this machine.

The options you are most likely to touch (all in `nix/module.nix`):

| option | default | what it does |
| --- | --- | --- |
| `services.dulynoted.user` | — (required) | the one uid that owns and opens the database |
| `services.dulynoted.dataDir` | `/var/lib/dulynoted` | where `notes.db` and `sync.key` live; it must stay outside `/home` |
| `services.dulynoted.node` | hostname | this machine's name inside the store, fixed when the database is created |
| `services.dulynoted.bind` | `127.0.0.1:8788` | must be loopback; the assertion refuses anything else |
| `services.dulynoted.proxyProtocol` | follows the tunnel | read a PROXY header; it and the tunnel's own setting must agree or every visitor connection breaks |
| `services.dulynoted.tunnel.enable` | `false` | turns on `dulynoted-tunnel` with the same user, group and bind address |
| `services.dulynoted.sync.*` | off | the replication daemon: `peers`, `bind`, `discovery`, `intervalSecs`, `openFirewall` |

**How far this was verified.** `scripts/nix-check.sh` evaluates the module (both files, six
variants including three that must fail their assertions) in minimal NixOS systems and builds both
packages from the flake — `NIX_CHECK: PASS` above. Nothing past that was observed: no unit has
been started under real systemd, no tunnel has been provisioned, no phone has been paired and no
OpenCode client has connected to the MCP server.

### Any other NixOS flake

Two lines in the flake and three in a module; nothing else is needed:

```nix
inputs.dulynoted.url = "github:EBridgeford/dulynoted";
inputs.dulynoted.inputs.nixpkgs.follows = "nixpkgs";
```

```nix
{ inputs, ... }:
{
  imports = [ inputs.dulynoted.nixosModules.default ];

  services.dulynoted = {
    enable = true;
    user = "alice";          # the uid that owns the database
    tunnel.enable = true;    # publish the loopback API through the tunnel unit
  };
}
```

## 3. Check the service locally

With the tunnel on, `dulynoted.service` starts with `--proxy-protocol`, so a connection that does
not begin with a PROXY header is closed before HTTP:

```sh
curl --haproxy-protocol http://127.0.0.1:8788/healthz     # ok
curl http://127.0.0.1:8788/healthz                        # no answer: curl exits 52
```

Both were run here against a `serve --proxy-protocol` on `127.0.0.1:8788`. Without
`--proxy-protocol` (a local `serve`, or a tunnel configured with `proxyProtocol = null`) a plain
`curl` answers:

```sh
curl -s http://127.0.0.1:8788/healthz
# ok
curl -i http://127.0.0.1:8788/healthz
# HTTP/1.1 200 OK
# content-type: text/plain; charset=utf-8
# cache-control: no-cache
# content-security-policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; …
```

**You run this** — after step 2, for the unit itself:

```sh
systemctl status dulynoted --no-pager
journalctl -u dulynoted -n 50 --no-pager
```

The unit logs one line per request, `METHOD /path status device=<name|-> ip=<addr>`, and nothing
else; query strings, bodies, cookies, pairing codes and note text never reach it.

## 4. Create the tunnel

**You run this**, once. The unit is already running (step 2) and has seeded a random 16-hex route
name pointing at `127.0.0.1:8788`; the identity (token, key, certificate) does not exist yet, and
only the relay can issue it.

```sh
dulynoted-tunnel setup
```

What happens, in order: the wrapper insists it is being run as the unit's user and that
`dulynoted-tunnel.service` is active; it then sends `route add 127.0.0.1:8788 --proxy-protocol v2`
for the profile, which creates the tunnel (`POST /api/tunnel`), submits a certificate signing
request, prints `Waiting for certificate verification (this can take a few minutes)` with dots
while the relay completes a DNS-01 ACME order, and finally prints the public URL as its **last
line**:

```
Added route <route> → 127.0.0.1:8788
https://<route>.<id>.opentunnel.xyz
```

The address is always `https://<route>.<id>.opentunnel.xyz`: the relay picks the 12-character
`<id>` and the certificate covers exactly `<id>.opentunnel.xyz` and its wildcard, so **`<id>` is
published in Certificate Transparency logs**; the 16-hex `<route>` never appears in a certificate
and is the only unguessable part. Treat the full URL as private anyway — it is the address of the
service, not a credential.

Then confirm the bridge, not just the URL:

```sh
dulynoted-tunnel status        # Service: connected, 0 active connection(s) + one line per route
dulynoted-tunnel url           # only the https://… line
curl -s "$(dulynoted-tunnel url)/healthz"   # ok
```

If `setup` printed a URL but `status` says the service is not connected, read the unit's warnings
and errors with `journalctl -u dulynoted-tunnel -n 50 --no-pager` (it runs the client at `warn`, and
keeps no log file of its own). For a one-off look at the connection events themselves, add
`Environment=RUST_LOG=info` with `sudo systemctl edit --runtime dulynoted-tunnel` until the next
restart, which writes the route name and each visitor's address to the journal. Anything else is
passed through to the client: `dulynoted-tunnel route list`, `dulynoted-tunnel route remove <name>`.

## 5. Pair the phone

**You run this.** The code is one-time and short-lived; the link carries it in the URL fragment,
which the browser never sends to the server.

```sh
dulynoted pair phone --url "$(dulynoted-tunnel url)"
```

It prints `device phone`, `expires in 10 minutes`, `link https://<route>.<id>.opentunnel.xyz/#pair=<code>`,
the QR code for that link in the terminal, and the code itself as `XXXXX-XXXXX`.

1. Scan the QR code with the iPhone camera and open the link. The page posts the code once, the
   service sets the credential cookie, the page strips the fragment from the address bar and says
   it is paired, telling you to use Share → Add to Home Screen.
2. **Then** tap Share → Add to Home Screen, and open the icon. The order matters: iOS copies
   cookies into the installed web app at the moment `Add` is tapped, and nothing else — no
   IndexedDB, no service worker, no local storage. Pair first, add second (iOS 17.2 and later).
3. If the installed app says **Not paired**, the cookie copy did not happen (added before pairing,
   added twice, or an iOS bug): make a second code and type it into the app's pair panel —
   `dulynoted pair phone2 --url "$(dulynoted-tunnel url)"` — then type the code in lower case
   without the dash. Each install is its own data store, so this is normal, not a failure.

A laptop browser pairs exactly the same way: open the same link (or paste the code into the pair
panel if you opened `/` first).

```sh
dulynoted device list              # NAME  created …  last seen …
dulynoted device revoke phone      # forget one device and its credential
```

Lost or replaced phone: `dulynoted device revoke phone` and pair again. Revoking the last device
does not lock you out of the machine — the CLI and `dulynoted mcp` do not use device credentials.

## 6. Use it

- **The page.** The list is the inbox, oldest first. Tap a note's text to edit it in place, **Done**
  marks it handled (with an optional one-line outcome), **Delete** asks once, **All** shows handled
  and unhandled together. With no network it keeps working: the note goes into the queue, the
  status line says it is waiting, and it is sent when the connection comes back.
- **The CLI** (with `--db` omitted it opens the database compiled into the binary, which the module
  makes `/var/lib/dulynoted/notes.db` for every dulynoted on the machine; `dulynoted stats` says
  which file, and `dulynoted init` creates an empty one somewhere else):

  ```sh
  dulynoted add "buy oat milk"                 # created n1a26bb58639-d904ea3c
  dulynoted add                                # reads the text from stdin
  dulynoted list                               # unhandled, oldest first, 20 at a time
  dulynoted list --status handled --json
  dulynoted show <id> --json
  dulynoted edit <id> "new text"
  dulynoted handle <id> --outcome "ordered on the way home"
  dulynoted unhandle <id>
  dulynoted delete <id>
  dulynoted changes --after <store id>-<rev>   # what changed since a cursor
  dulynoted stats                              # total / unhandled / handled / deleted / head rev / node / store
  ```

- **Where the data is.** `/var/lib/dulynoted/notes.db` plus SQLite's `-wal` and `-shm` while the
  service runs. The tunnel's secrets are in `/var/lib/dulynoted-tunnel/`.

- **Backup.** Never `cp` a live database: the file, its WAL and its SHM make one snapshot and a
  copy of the first is not it. Use SQLite's own copy:

  ```sh
  nix shell nixpkgs#sqlite -c sqlite3 /var/lib/dulynoted/notes.db \
      ".backup '$HOME/notes-$(date +%F).db'"
  # or, into a fresh file with no free pages:
  nix shell nixpkgs#sqlite -c sqlite3 /var/lib/dulynoted/notes.db \
      "VACUUM INTO '$HOME/notes-$(date +%F).db'"
  ```

  Both were run here against a database with a WAL beside it, and the copy opens with the same
  rows. A copy is a
  snapshot to keep, not a replica: two copies that both keep taking writes diverge, and nothing
  merges them later except the sync daemon between *running* databases.

## 7. MCP for OpenCode

**You run this.** OpenCode's config on this machine is generated by home-manager, and
`modules/dulynoted.nix` in [eric-nixos](https://github.com/EBridgeford/eric-nixos) adds the server
to it through `opencode.settings`, next to `browse`, `crypt` and `whatsup` — not with
`opencode mcp add`:

```nix
opencode.settings.mcp.servers.dulynoted = {
  type = "local";
  command = [
    (lib.getExe' config.services.dulynoted.finalPackage "dulynoted")   # the one build the module runs
    "mcp"                                                              # triage is the default
  ];
  cwd = config.home.homeDirectory;
  pool = true;
};
```

`lib.getExe'` names a package, so there is no store path to paste, and `finalPackage` is the one
build on the machine: the module's `package` with `/var/lib/dulynoted/notes.db` compiled in, the
same build `environment.systemPackages` installs and both units execute. No `--db`, therefore, and
no environment variable: the path is a property of the binary, and an argument here would be a
second place that can drift from the units'. `services.dulynoted.package` would be the wrong name —
that is the build before the path is put in.

`mcp` alone is the `triage` level: `notes_list`, `notes_get`, `notes_changes`, `notes_stats`,
`notes_mark_handled`, `notes_unhandle`. That is what an unattended agent should get, and the six
tools are all [automation.md](automation.md) uses.

An interactive session that should also write passes `--tools all`, which adds `notes_add`,
`notes_edit` and `notes_delete`:

```nix
    "mcp" "--tools" "all"                 # in place of "mcp"
```

If you register `all` for an automation, deny the three write tools in the OpenCode permission
rules so an injected note cannot use them; [automation.md](automation.md) has the block that
denies `dulynoted_notes_add`, `dulynoted_notes_edit` and `dulynoted_notes_delete`.

The command carries no `--db`, and that is the point: the binary opens the file the units serve
whatever environment an MCP client starts it in, because the path is compiled in. Nothing in the
system environment names the database, so an MCP client started from an old session cannot resolve
a second store either.

Then rebuild and check:

```sh
nh os switch
opencode mcp list          # expect a connected dulynoted entry
```

**Not done here:** no OpenCode client was ever connected to this server, so that
`opencode mcp list` shows it as connected is the expected end state, not an observed one. The
wire, the tool list and the revision are covered by `apps/dulynoted/tests/mcp_*.rs`.

## 8. Other machines (replication)

**You run this** on `amd` to turn replication on, and on the other machine to join.

On `amd`, in `modules/dulynoted.nix` of
[eric-nixos](https://github.com/EBridgeford/eric-nixos), next to the options from step 2:

```nix
services.dulynoted.sync = {
  enable = true;
  peers = [ "<the other machine's id>" ];   # id alone: found with mDNS on the LAN
  openFirewall = true;                      # UDP 47810, plus 5353 for mDNS
};
```

`dulynoted-sync id` prints a machine's endpoint id, read from `sync.key` beside the database. It
never creates that key: the daemon does, on its first start (`dulynoted-sync run`, which the unit
runs; `dulynoted-sync once` does the same), and `id` exits 1 naming the key path when there is none
yet. Put each machine's id in the other's `peers`; a peer may also carry an address
(`<id>@192.168.1.20:47810`), which is what `--discovery off` needs.

```sh
dulynoted-sync id                    # 64 hex characters, stable for this sync.key
dulynoted-sync --version             # dulynoted-sync 0.1.0 rev=<build revision> db=<path|per-user>
dulynoted-sync run --db /var/lib/dulynoted/notes.db --node amd \
    --peer <other id>@192.168.1.20:47810 --bind 0.0.0.0:47810 --discovery local
dulynoted-sync once --db /var/lib/dulynoted/notes.db --peer <other id>@192.168.1.20:47810 \
    --bind 127.0.0.1:47812 --discovery off
```

The same two commands, with loopback addresses and `--discovery off`, moved a note between two
databases here (`peer=… pulled=1 pushed=1 cursor=1`); the unit's exact argv was not run against a
second machine. Both `run` and `once` bind a socket of their own, so a `once` on the machine that
already runs the unit needs a different port (47812 above) or it fails to bind.

`once` exits 0 only when every configured peer synced; a peer that failed, or that was skipped as
undialable under the chosen discovery, makes it exit 1. A row stamped more than a day in the
future, or a created/edited/handled time before the epoch, fails that session instead of moving
this machine's clock; a machine whose clock is more than a day ahead cannot sync until its clock
is fixed.

Firewall: **47810/udp in** on every machine that accepts, and **5353/udp in and out** for mDNS when
`discovery = "local"`. No TCP port and no DNS: relays are disabled and nothing reaches a public
service.

A second Linux machine runs the same package: import `inputs.dulynoted.nixosModules.default`, set
`services.dulynoted = { enable = true; user = "…"; sync = { enable = true; peers = [ "<amd's id>" ]; openFirewall = true; }; }`
and rebuild. Its own service and tunnel options are independent of `amd`'s; a machine that only
replicates can leave `tunnel.enable` off and run no HTTP service on the public internet, or run
one on its own address.

The MacBook: documented, **not verified**. There is no `launchd` unit and nothing was built for
`aarch64-darwin`. A binary from this flake on macOS carries no built-in path, so every command
there resolves the per-user default, `$XDG_DATA_HOME/dulynoted/notes.db` or
`~/.local/share/dulynoted/notes.db` — there is no macOS-specific directory in the code. Create that
one file and use it for every command on the machine:

```sh
dulynoted init                                                  # created ~/.local/share/dulynoted/notes.db
dulynoted-sync run --peer <amd's id> --bind 0.0.0.0:47810       # creates sync.key beside it
dulynoted-sync id                                               # this Mac's endpoint id
```

Pass the same `--db` to every command instead if the file should live somewhere else (for example
`--db "$HOME/Library/Application Support/dulynoted/notes.db"`); what must not happen is two lists,
one created by `init` with no flag and one by a command carrying a `--db`. `dulynoted stats` on the
Mac says which file a command opened. The application firewall has to allow incoming UDP for the
binary (macOS asks on first run), and `mDNSResponder` already holds 5353 — the discovery crate
shares it, which the crate is written for but which was never run on that machine.

## 9. Updating

```sh
cd ~/eric-nixos && nix flake update dulynoted && nh os switch
```

**You run this** — the rebuild restarts the units. The input is `github:EBridgeford/dulynoted`, so
`nix flake update dulynoted` re-resolves the default branch and rewrites `flake.lock`; the
packages, the modules and this page come from that one commit. Pin a rev in
`inputs.dulynoted.url` instead when a machine should not follow.

A change to the **stored shape** (a column, a field, a meaning) is not something the code hides: per
the project rule there is no version field and no conversion, so an old database is simply wrong.
Stop the service, move the database aside and start again; every replica and the page's local state
are recreated the same way.

```sh
sudo systemctl stop dulynoted dulynoted-sync dulynoted-tunnel
sudo mv /var/lib/dulynoted/notes.db        /var/lib/dulynoted/notes.db.old
sudo rm -f /var/lib/dulynoted/notes.db-wal /var/lib/dulynoted/notes.db-shm
sudo systemctl start dulynoted dulynoted-tunnel
# each other machine: move its database aside too, and re-pair the phones
```

Nothing reads `notes.db.old`; it is kept only until you are sure the new store is the one you want.
A phone that still holds a cursor from the old store is handled: the sync response says
`reset: true` and the page drops its cached notes.

If only code changed, nothing on disk changes: pull, rebuild, done.

## 10. Troubleshooting

| symptom | check |
| --- | --- |
| `dulynoted-tunnel status` says not connected, or `setup` printed a URL but nothing answers | `systemctl status dulynoted-tunnel`, then `journalctl -u dulynoted-tunnel -n 50 --no-pager` for the client's warnings and errors (it runs at `warn`, so connection events are not in it); a URL printed before the bridge attached is normal for a few seconds |
| `curl https://…/healthz` times out | is `dulynoted.service` up (`systemctl status dulynoted`)? is the route pointing at the address the service binds (`dulynoted-tunnel route list` vs `services.dulynoted.bind`)? |
| every page load fails while `curl` on loopback works | the tunnel sends a PROXY header: `serve` must have `--proxy-protocol`, and `services.dulynoted.proxyProtocol` must match the tunnel's `proxyProtocol` (the module's assertion enforces it) |
| the phone page says "Not paired" after installing | pair first, add to the home screen second; otherwise make a new code and type it into the app (step 5) |
| `pair` answers 429, or the CLI prints a rate error | pairing is limited to 5 attempts a minute per visiting address and 60 a minute in total, spent only when a redeem fails; wait for `Retry-After` |
| a request answers 503 `{"error":"too many connections"}` | with `--proxy-protocol` one address holds at most 16 connections (256 overall); wait `Retry-After: 5`. Over the tunnel this is a stuck or reloading client, not the phone's normal load |
| a sync answers 507 `{"error":"store full"}` | the store holds 50 000 note rows, tombstones included, and the batch was refused whole. Deleting notes does not free rows (a delete is a tombstone); recreating the store is the only way down |
| a peer's sync is refused with `a peer's timestamp is more than a day after this machine's clock` (or `before the epoch`) | that peer's rows carry a stamp outside the believable window, so the whole batch was refused; fix the clock on the machine that is ahead. A machine whose clock is more than a day ahead cannot sync until its clock is fixed |
| the CLI prints `a device named … is already paired` | that name still has a device; use a new name or `dulynoted device revoke <name>` |
| a device is missing from `device list` | it was revoked, or its code was never redeemed (a code that is only printed pairs nothing) |
| `mcp` tools are missing in OpenCode | `--tools` level in the command; `opencode mcp list`; a tool above the level is not listed and answers `-32602` |
| the sync daemon cannot find `amd` | both units running, `--peer` on both sides, UDP 47810 allowed in, 5353 allowed in and out for `--discovery local`; a peer with no address is skipped with one line under `--discovery off` |
| a note is missing on another machine | it syncs within `--interval-secs` (60 s) of being written; `dulynoted changes` on both shows whether the row ever existed; a deleted note is a tombstone and is expected to be absent from `list` |
| `dulynoted: …: the database file does not exist (nothing was created)` | the command opens an existing store and the resolved path does not exist. Only `dulynoted serve` and `dulynoted init` create a database; `dulynoted stats` says which file the command resolved and why (the sentence names the path and its source), so start the service, or `dulynoted init` a store at that path, or pass the `--db` the units use |
| `dulynoted: …: no dulynoted service is serving this database …` | `pair` refuses to store a code in a file nothing is holding, because no service would ever see it. `dulynoted stats` on the same path prints `served no`; start `dulynoted.service` (`systemctl status dulynoted`), or pass `--db` with the file the service uses |
| `POST /api/pair` answers `403` right after pairing | the code was stored in a different database from the one the service serves. Compare `dulynoted stats` (the path, its source, `served`) with the `--db` in `systemctl cat dulynoted`, then make a new code against the served file; `dulynoted --version` says what each binary carries |
| `dulynoted: …: another dulynoted serve already has this database` | a service (or a stray `serve`) already holds this file's `serve.lock`. Look for it with `systemctl status dulynoted` and `pgrep -a dulynoted`; stop the extra one rather than deleting `serve.lock` — the kernel drops the lock with the process, and the file is not a secret |
| `dulynoted: …: owned by another user (uid N); run this as that user` | the database file belongs to another uid, usually because a command ran under `sudo` and would leave root-owned WAL files beside it. Run it as `services.dulynoted.user`; if root already wrote beside the store, check with `ls -l /var/lib/dulynoted` and fix the ownership |
| `dulynoted: …: the database belongs to node "amd", not "other"` | the file was created with a different `--node`; use the name the module uses (`services.dulynoted.node`, the hostname by default), or recreate the database |
