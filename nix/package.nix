{
  lib,
  rustPlatform,
  rev ? "unknown",
  # The database this build opens when no --db is given, compiled in. Null
  # means this build has none, so it falls back to the per-user default, which
  # is what a plain `cargo build` and `nix run` should do. A deployment passes
  # the path its units use (services.dulynoted.finalPackage builds this with
  # dataDir/notes.db), so no process on that machine needs a flag or an
  # environment variable to reach the store.
  defaultDb ? null,
}:

# Both binaries from one workspace and one lockfile: the service (CLI, serve,
# mcp) and the iroh replication daemon. The crates' test suite is the cargo
# gate, not this build.
rustPlatform.buildRustPackage rec {
  pname = "dulynoted";
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

  # Only what the build reads: the manifests, the workspace members and the
  # web/ assets the page embeds with include_str!. The browser tests under
  # web/test are not part of the binary.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../crates
      ../apps
      (lib.fileset.difference ../web (lib.fileset.maybeMissing ../web/test))
    ];
  };

  cargoLock = {
    lockFile = ../Cargo.lock;
    # All three tear crates are one checkout at one rev, so they share its hash.
    outputHashes = {
      "tear-pbt-0.1.0" = "sha256-abnKVsG1EVkbiXMrmYTry2eQc5MUlFkOU/jcfrZ5YwU=";
      "tear-pbt-core-0.1.0" = "sha256-abnKVsG1EVkbiXMrmYTry2eQc5MUlFkOU/jcfrZ5YwU=";
      "tear-pbt-macros-0.1.0" = "sha256-abnKVsG1EVkbiXMrmYTry2eQc5MUlFkOU/jcfrZ5YwU=";
    };
  };

  # The two binaries and nothing from the dev-dependencies (the property tests
  # are the cargo gate's job).
  cargoBuildFlags = [
    "-p"
    "dulynoted"
    "--bin"
    "dulynoted"
    "-p"
    "dulynoted-sync"
    "--bin"
    "dulynoted-sync"
  ];

  # rusqlite compiles the bundled SQLite source. nixpkgs' cargo hook otherwise
  # links a system libsqlite3 instead, which changes the SQLite version and adds
  # a runtime dependency the store does not expect.
  preBuild = ''
    unset LIBSQLITE3_SYS_USE_PKG_CONFIG
  '';

  # Printed by --version, and the second is read at compile time by
  # option_env! in crates/dulynoted-store: the one place either binary learns a
  # default database. Without the variable both binaries say `db=per-user`.
  env = {
    DULYNOTED_REV = rev;
  } // lib.optionalAttrs (defaultDb != null) {
    DULYNOTED_DEFAULT_DB = defaultDb;
  };

  # What this build carries, for the module's assertion and for a reader of the
  # flake: null is a build that has no default database.
  passthru.defaultDb = defaultDb;

  doCheck = false;

  meta = {
    description = "Dictated notes in one local store, served as a page and over MCP, replicated over iroh";
    license = lib.licenses.mit;
    mainProgram = "dulynoted";
    platforms = lib.platforms.unix;
  };
}
