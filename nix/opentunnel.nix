{
  lib,
  rustPlatform,
  fetchFromGitHub,
}:

rustPlatform.buildRustPackage rec {
  pname = "opentunnel";
  version = "0.7.0";

  src = fetchFromGitHub {
    owner = "anomalyco";
    repo = "opentunnel";
    tag = "v${version}";
    hash = "sha256-6R0kJMl67c0mKq4Pk6aGoa5GKpWXDDZ5kMmU5eUM394=";
  };

  cargoLock.lockFile = "${src}/Cargo.lock";

  # Only the client/daemon is needed; the relay server (a separate, heavy
  # MySQL-backed crate) is not built. Upstream pins rust-version = 1.89.
  cargoBuildFlags = [
    "-p"
    "opentunnel-cli"
  ];

  # Upstream's tests are a full workspace run; this package is only the CLI.
  doCheck = false;

  meta = {
    description = "Client for OpenTunnel blind TLS tunnels";
    homepage = "https://github.com/anomalyco/opentunnel";
    license = lib.licenses.mit;
    mainProgram = "opentunnel";
    platforms = lib.platforms.unix;
  };
}
