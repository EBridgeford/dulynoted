//! Command-line parsing for the daemon: `std::env::args`, no clap.
//!
//! Why hand-rolled: two subcommands worth of flags do not justify a dependency, and the parse
//! errors are user-facing text this file writes itself (exit 2 is usage, see `main.rs`).
//! `--db` is parsed into an `Option`: the path is resolved by `dulynoted_store::locate`
//! once `main` runs, so this parser stays pure and this daemon and the `dulynoted` binary
//! cannot disagree about which file one environment names.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::str::FromStr;

use iroh::EndpointId;

/// What the process was asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Print this machine's endpoint id (creating the key on first run).
    Id,
    /// Accept connections and dial every peer every interval until a signal.
    Run,
    /// One round against every peer, then exit.
    Once,
}

/// How a peer that was named without an address is found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Discovery {
    /// mDNS on the local network: an endpoint id alone is enough to dial.
    Local,
    /// No address lookup. A peer needs `@host:port`; nothing but the configured peers
    /// is ever contacted.
    Off,
}

impl std::fmt::Display for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Discovery::Local => write!(f, "local"),
            Discovery::Off => write!(f, "off"),
        }
    }
}

/// One peer: its EndpointId, and the direct address to dial it at when it is not found on the
/// local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub id: EndpointId,
    pub address: Option<String>,
}

impl Peer {
    /// Can this peer be reached under `discovery`? Without a lookup an address is
    /// mandatory; with `local` the id alone is enough.
    pub fn dialable(&self, discovery: Discovery) -> bool {
        self.address.is_some() || discovery == Discovery::Local
    }

    /// Five bytes of the id, the form used in logs and in the `once` line.
    pub fn short(&self) -> String {
        self.id.fmt_short().to_string()
    }
}

/// A parsed command line.
#[derive(Clone, Debug)]
pub struct Config {
    pub command: Command,
    /// `--db`, resolved later by the same function the `dulynoted` binary uses.
    pub db: Option<PathBuf>,
    /// Node name for a database that does not exist yet (the store refuses a name that
    /// disagrees with the stored one).
    pub node: Option<String>,
    pub peers: Vec<Peer>,
    pub bind: SocketAddr,
    pub discovery: Discovery,
    pub interval_secs: u64,
}

/// The three things a command line can ask for.
#[derive(Clone, Debug)]
pub enum Parsed {
    Help,
    Version,
    Run(Config),
}

pub const USAGE: &str = "\
usage: dulynoted-sync <id|run|once> [--db PATH] [--node NAME]
                      [--peer ENDPOINT[@HOST:PORT]]... [--bind ADDR]
                      [--discovery local|off] [--interval-secs N]

commands:
  id     print this machine's endpoint id (reads sync.key; the daemon creates it)
  run    answer the allowlisted peers and dial every peer each interval
  once   one round against every peer, then exit

options:
  --db PATH               database file (default: the path this build was
                          compiled with, else $XDG_DATA_HOME/dulynoted/notes.db,
                          else ~/.local/share/dulynoted/notes.db); run and once
                          open an existing database, they never create one
  --node NAME             node name for a database that does not exist yet
  --peer ENDPOINT[@HOST:PORT]
                          a machine allowed to sync (repeatable); with no
                          address it is found on the local network
  --bind ADDR             UDP address to listen on (default 0.0.0.0:47810)
  --discovery local|off   local: find peers with mDNS on the local network
                          (default); off: only ENDPOINT@HOST:PORT peers are
                          dialed or answered
  --interval-secs N       seconds between rounds in run (default 60)
  --version               print the version and exit
  --help                  print this help and exit";

pub const DEFAULT_BIND: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 47810);
pub const DEFAULT_INTERVAL_SECS: u64 = 60;

/// Parse everything after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut args = args.into_iter();
    let command = match args.next() {
        Some(name) => match name.as_str() {
            "id" => Command::Id,
            "run" => Command::Run,
            "once" => Command::Once,
            "--help" | "-h" | "help" => return Ok(Parsed::Help),
            "--version" | "-V" => return Ok(Parsed::Version),
            other => return Err(format!("unknown command {other:?}")),
        },
        None => return Err("missing command".to_owned()),
    };

    let mut db = None;
    let mut node = None;
    let mut peers = Vec::new();
    let mut bind = None;
    let mut discovery = Discovery::Local;
    let mut interval_secs = DEFAULT_INTERVAL_SECS;

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--db" => db = Some(PathBuf::from(value(&mut args, "--db")?)),
            "--node" => node = Some(value(&mut args, "--node")?),
            "--peer" => peers.push(parse_peer(&value(&mut args, "--peer")?)?),
            "--bind" => bind = Some(parse_bind(&value(&mut args, "--bind")?)?),
            "--discovery" => discovery = parse_discovery(&value(&mut args, "--discovery")?)?,
            "--interval-secs" => {
                let raw = value(&mut args, "--interval-secs")?;
                let seconds =
                    u64::from_str(&raw).map_err(|_| format!("invalid --interval-secs {raw:?}"))?;
                if seconds == 0 {
                    return Err("--interval-secs must be at least 1".to_owned());
                }
                interval_secs = seconds;
            }
            "--help" | "-h" => return Ok(Parsed::Help),
            "--version" | "-V" => return Ok(Parsed::Version),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }

    if node
        .as_deref()
        .is_some_and(|name| !dulynoted_store::valid_name(name))
    {
        return Err(
            "--node must be 1 to 64 characters of letters, digits, '.', '_' or '-'".to_owned(),
        );
    }

    Ok(Parsed::Run(Config {
        command,
        db,
        node,
        peers,
        bind: bind.unwrap_or(DEFAULT_BIND),
        discovery,
        interval_secs,
    }))
}

fn value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next().ok_or_else(|| format!("{flag} needs a value"))
}

fn parse_bind(raw: &str) -> Result<SocketAddr, String> {
    raw.parse()
        .map_err(|_| format!("invalid --bind {raw:?} (want HOST:PORT)"))
}

fn parse_discovery(raw: &str) -> Result<Discovery, String> {
    match raw {
        "local" => Ok(Discovery::Local),
        "off" => Ok(Discovery::Off),
        other => Err(format!("unknown --discovery {other:?} (want local or off)")),
    }
}

/// `ENDPOINT` or `ENDPOINT@HOST:PORT`. The id is validated here so a typo is a
/// usage error instead of a dial failure every interval.
fn parse_peer(raw: &str) -> Result<Peer, String> {
    let (id, address) = match raw.split_once('@') {
        Some((id, address)) => {
            if address.is_empty() {
                return Err(format!("invalid --peer {raw:?}: empty address"));
            }
            (id, Some(address.to_owned()))
        }
        None => (raw, None),
    };
    let id = EndpointId::from_str(id)
        .map_err(|_| format!("invalid --peer {raw:?}: not an endpoint id"))?;
    Ok(Peer { id, address })
}
