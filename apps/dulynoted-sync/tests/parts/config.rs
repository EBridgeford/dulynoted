//! The command line on its own: the defaults, peer parsing, the discovery policy and the
//! usage errors. No socket is opened here.
use dulynoted_sync::ALPN;
use dulynoted_sync::config::{self, Command, Discovery, Parsed};

/// A stable endpoint id from a seed: 64 hex characters, a valid public key, and obviously
/// not any machine's own.
fn peer_id(seed: u8) -> String {
    iroh::SecretKey::from_bytes(&[seed; 32])
        .public()
        .to_string()
}

fn run(args: &[&str]) -> config::Config {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    match config::parse(args) {
        Ok(Parsed::Run(config)) => config,
        other => panic!("expected a runnable config, got {other:?}"),
    }
}

fn error(args: &[&str]) -> String {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    match config::parse(args) {
        Ok(parsed) => panic!("expected a usage error, got {parsed:?}"),
        Err(message) => message,
    }
}

#[test]
fn the_defaults_are_the_contract() {
    let config = run(&["run"]);
    assert_eq!(config.command, Command::Run);
    // No --db means "resolve it later": the parser never consults the environment, and a
    // plain build has no compiled-in path, so a daemon with neither refuses to guess.
    assert_eq!(config.db, None);
    assert_eq!(config.bind.to_string(), "0.0.0.0:47810");
    assert_eq!(config.discovery, Discovery::Local);
    assert_eq!(config.interval_secs, 60);
    assert!(config.peers.is_empty());
    assert_eq!(ALPN, b"dulynoted/sync");
}

#[test]
fn every_flag_is_read() {
    let id = peer_id(1);
    let spec = format!("{id}@192.168.1.5:47810");
    let bare = id.to_string();
    let config = run(&[
        "once",
        "--db",
        "/tmp/x.db",
        "--node",
        "amd",
        "--bind",
        "127.0.0.1:0",
        "--discovery",
        "off",
        "--interval-secs",
        "5",
        "--peer",
        &spec,
        "--peer",
        &bare,
    ]);
    assert_eq!(config.command, Command::Once);
    assert_eq!(
        config.db.as_deref(),
        Some(std::path::Path::new("/tmp/x.db"))
    );
    assert_eq!(config.node.as_deref(), Some("amd"));
    assert_eq!(config.bind.to_string(), "127.0.0.1:0");
    assert_eq!(config.discovery, Discovery::Off);
    assert_eq!(config.interval_secs, 5);
    assert_eq!(config.peers.len(), 2);
    assert_eq!(
        config.peers[0].address.as_deref(),
        Some("192.168.1.5:47810")
    );
    assert_eq!(config.peers[1].address, None);
    assert_eq!(config.peers[0].short().len(), 10, "the short form in logs");
}

#[test]
fn a_peer_without_an_address_needs_discovery() {
    let id = peer_id(2);
    let config = run(&["run", "--peer", &id]);
    let peer = &config.peers[0];
    assert!(peer.dialable(Discovery::Local), "mDNS finds it on the LAN");
    assert!(!peer.dialable(Discovery::Off), "off needs @host:port");

    let spec = format!("{id}@127.0.0.1:47810");
    let config = run(&["run", "--discovery", "off", "--peer", &spec]);
    assert!(config.peers[0].dialable(Discovery::Off));
}

#[test]
fn help_and_version_need_no_command() {
    for flag in ["--help", "-h", "help"] {
        let args = vec![flag.to_owned()];
        assert!(matches!(config::parse(args), Ok(Parsed::Help)), "{flag}");
    }
    for flag in ["--version", "-V"] {
        let args = vec![flag.to_owned()];
        assert!(matches!(config::parse(args), Ok(Parsed::Version)), "{flag}");
    }
    let args = vec!["run".to_owned(), "--help".to_owned()];
    assert!(matches!(config::parse(args), Ok(Parsed::Help)));
}

#[test]
fn usage_errors_explain_themselves() {
    assert!(error(&[]).contains("missing command"));
    assert!(error(&["sync"]).contains("unknown command"));
    assert!(error(&["run", "--interval-secs", "0"]).contains("at least 1"));
    assert!(error(&["run", "--interval-secs", "soon"]).contains("invalid --interval-secs"));
    assert!(error(&["run", "--peer"]).contains("needs a value"));
    assert!(error(&["run", "--peer", "not-an-id"]).contains("not an endpoint id"));
    assert!(error(&["run", "--peer", "not-an-id@1.2.3.4:5"]).contains("not an endpoint id"));
    let id = peer_id(2);
    assert!(error(&["run", "--peer", &format!("{id}@")]).contains("empty address"));
    assert!(error(&["run", "--discovery", "n0"]).contains("unknown --discovery"));
    assert!(error(&["run", "--bind", "nonsense"]).contains("invalid --bind"));
    assert!(error(&["run", "--node", "bad name"]).contains("--node"));
}
