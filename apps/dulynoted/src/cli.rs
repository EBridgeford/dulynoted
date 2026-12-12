//! The command line: one hand-written parser, one USAGE string, one command per verb.
//!
//! [`parse`] is pure: it turns the arguments after the program name into an [`Invocation`] or
//! one sentence saying what is wrong, so every value is checked before anything touches the
//! database. Exit codes are part of the contract: 0 ok, 1 runtime error, 2 usage error (which
//! also prints [`USAGE`]).
mod device;
mod notes;
mod pair;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use dulynoted_store::{Location, Status, Store, valid_name};

use crate::mcp::Level;

/// The version `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How many notes `list` shows when `--limit` is absent: one screenful for the inbox.
const DEFAULT_LIMIT: usize = 20;

/// How many change rows `changes` prints when `--limit` is absent.
const DEFAULT_CHANGES_LIMIT: usize = 100;

/// Loopback only: the phone reaches the page through the tunnel, which forwards here.
const DEFAULT_BIND: &str = "127.0.0.1:8788";

/// The one hand-maintained help text.
pub const USAGE: &str = "\
dulynoted <command> [options]

Notes on this machine: one SQLite file, this command line, a page for the phone and an MCP
server. Notes are added, edited and marked handled; a phone pairs once by scanning a QR code.

USAGE:
  dulynoted [--db PATH] [--node NAME] <command>

GLOBAL OPTIONS (before the command):
  --db PATH      Database file. Without it: the path this build was compiled with, else
                 ${XDG_DATA_HOME:-$HOME/.local/share}/dulynoted/notes.db. No environment
                 variable selects the database.
  --node NAME    Name this machine in every write; a database remembers its node

Only `serve` and `init` create a database; every other command opens one that exists.

COMMANDS:
  init
        Create an empty database at the resolved path, named by --node. Prints
        created <path>; refuses a path where a database already exists.
  list [--status unhandled|handled|all] [--limit N] [--json]
        Print live notes, one block each: id, created time (UTC), origin, handled state
        and outcome, text. Status defaults to unhandled and limit to 20; --json prints
        the store's note objects.
  show ID [--json]
        Print one live note.
  add [--id ID] [TEXT...]
        Add a note from the words joined by spaces, or from stdin when there are none.
        Prints created, edited or unchanged and the id.
  edit ID [TEXT...]
        Replace a note's text from the words or stdin; origin \"cli\". Prints created,
        edited or unchanged and the id.
  delete ID
        Tombstone a note; it stays deleted everywhere it has synced.
  handle ID [--outcome TEXT]
        Mark a note handled, with an optional outcome of at most 2000 bytes.
  unhandle ID
        Clear the handled mark.
  changes [--after CURSOR] [--limit N] [--json]
        Print the rows changed after CURSOR, tombstones included, then the new cursor
        (<store id>-<rev>). A cursor from another database, or one ahead of it, must be
        dropped: run again without --after.
  stats [--json]
        Print the note counters, the change counter, the node, the store id, the database
        path and where it came from, and whether a service is serving it.
  pair NAME [--url URL] [--ttl-minutes N]
        Make a one-time pairing code for a device named NAME. A running `serve` must hold
        this database, or the code could never be redeemed. The URL comes from --url only
        and must start with https:// or be loopback http; with it, the page link and its QR
        code are printed too. N is 1 to 60 and defaults to 10.
  device list [--json]
        Print paired devices: name, created time, last seen.
  device revoke NAME
        Forget a device and its credential.
  serve [--bind ADDR] [--proxy-protocol]
        Serve the page and the HTTP API; the address defaults to 127.0.0.1:8788.
  mcp [--tools read|triage|all]
        Serve MCP on stdin and stdout; triage tools by default (read, plus marking
        handled and unhandling); all adds writing and deleting.

  --help         Print this text.
  --version      Print the version and the build revision.
";

/// The global flags plus the command they apply to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub db: Option<PathBuf>,
    pub node: Option<String>,
    pub command: Command,
}

/// What the user asked for, fully checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    Init,
    List {
        status: Status,
        limit: usize,
        json: bool,
    },
    Show {
        id: String,
        json: bool,
    },
    Add {
        id: Option<String>,
        words: Vec<String>,
    },
    Edit {
        id: String,
        words: Vec<String>,
    },
    Delete {
        id: String,
    },
    Handle {
        id: String,
        outcome: Option<String>,
    },
    Unhandle {
        id: String,
    },
    Changes {
        after: Option<String>,
        limit: usize,
        json: bool,
    },
    Stats {
        json: bool,
    },
    Pair {
        name: String,
        url: Option<String>,
        ttl_minutes: i64,
    },
    DeviceList {
        json: bool,
    },
    DeviceRevoke {
        name: String,
    },
    Serve {
        bind: String,
        proxy_protocol: bool,
    },
    Mcp {
        level: Level,
    },
}

/// The one line `--version` prints. The revision and the database default are baked in by
/// the package build; a plain `cargo build` has neither and says so.
pub fn version_line() -> String {
    let revision = option_env!("DULYNOTED_REV").unwrap_or("unknown");
    let db = dulynoted_store::built_in_default().unwrap_or("per-user");
    format!("dulynoted {VERSION} rev={revision} db={db}")
}

/// Read the process arguments, parse them and run the command. Only this function and the
/// command functions write to stdout/stderr or exit.
pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse(&args) {
        Ok(invocation) => run(invocation),
        Err(message) => usage_error(&message),
    }
}

/// Reads the arguments after the program name: global flags first, then exactly one command.
pub fn parse(args: &[String]) -> Result<Invocation, String> {
    let mut rest = args;
    let mut db: Option<PathBuf> = None;
    let mut node: Option<String> = None;
    while let [flag, tail @ ..] = rest {
        match flag.as_str() {
            "--db" => {
                let [value, tail @ ..] = tail else {
                    return Err("--db needs a path".to_owned());
                };
                if db.is_some() {
                    return Err("--db given twice".to_owned());
                }
                if value.is_empty() {
                    return Err("--db needs a path".to_owned());
                }
                db = Some(PathBuf::from(value));
                rest = tail;
            }
            "--node" => {
                let [value, tail @ ..] = tail else {
                    return Err("--node needs a name".to_owned());
                };
                if node.is_some() {
                    return Err("--node given twice".to_owned());
                }
                node = Some(checked_name("node", value)?.to_owned());
                rest = tail;
            }
            "--help" | "-h" => return alone(tail, flag, Command::Help, db, node),
            "--version" => return alone(tail, flag, Command::Version, db, node),
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other:?}; run `dulynoted --help`"));
            }
            _ => break,
        }
    }
    let command = match rest {
        [] => return Err("missing a command; run `dulynoted --help`".to_owned()),
        [word, tail @ ..] => match word.as_str() {
            "help" => {
                if !tail.is_empty() {
                    return Err("help takes no arguments".to_owned());
                }
                Command::Help
            }
            "list" => list_command(tail)?,
            "show" => show_command(tail)?,
            "add" => add_command(tail)?,
            "edit" => edit_command(tail)?,
            "delete" => delete_command(tail)?,
            "handle" => handle_command(tail)?,
            "unhandle" => unhandle_command(tail)?,
            "changes" => changes_command(tail)?,
            "init" => {
                if !tail.is_empty() {
                    return Err("init takes no arguments".to_owned());
                }
                Command::Init
            }
            "stats" => Command::Stats {
                json: json_flag(tail, "stats")?,
            },
            "pair" => pair::command(tail)?,
            "device" => device::command(tail)?,
            "serve" => serve_command(tail)?,
            "mcp" => mcp_command(tail)?,
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other:?}; run `dulynoted --help`"));
            }
            other => {
                return Err(format!("unknown command {other:?}; run `dulynoted --help`"));
            }
        },
    };
    Ok(Invocation { db, node, command })
}

/// `--help` and `--version` take nothing after them.
fn alone(
    tail: &[String],
    flag: &str,
    command: Command,
    db: Option<PathBuf>,
    node: Option<String>,
) -> Result<Invocation, String> {
    if !tail.is_empty() {
        return Err(format!("{flag} takes no arguments"));
    }
    Ok(Invocation { db, node, command })
}

/// Runs one parsed invocation.
fn run(invocation: Invocation) -> ExitCode {
    let Invocation { db, node, command } = invocation;
    let node = node.as_deref();
    match command {
        Command::Help => emit(USAGE),
        Command::Version => emit(&format!("{}\n", version_line())),
        Command::Init => init(db, node),
        command => {
            let location = match locate(db) {
                Ok(location) => location,
                Err(message) => return fail(&message),
            };
            run_at(&location, node, command)
        }
    }
}

/// The database this invocation uses: `--db`, else this build's default, else the per-user
/// default. A build with neither and a process with no home gets a sentence, not a guess.
fn locate(flag: Option<PathBuf>) -> Result<Location, String> {
    dulynoted_store::locate(flag).map_err(|error| error.to_string())
}

/// `init`: create the database, and print where. Refusing to overwrite is the point: a
/// second store at a path that already holds one is how a person loses track of which is
/// which.
fn init(flag: Option<PathBuf>, node: Option<&str>) -> ExitCode {
    let location = match locate(flag) {
        Ok(location) => location,
        Err(message) => return fail(&message),
    };
    if location.path.exists() {
        return fail(&format!(
            "{}: a database already exists",
            location.path.display()
        ));
    }
    let store = match Store::open(&location.path, node) {
        Ok(store) => store,
        Err(error) => return fail(&format!("{}: {error}", location.describe())),
    };
    // A fresh store is empty; reading its counters proves the file really opened.
    match store.stats() {
        Ok(_) => emit(&format!("created {}\n", location.path.display())),
        Err(error) => fail(&format!("{}: {error}", location.describe())),
    }
}

/// Run a command against the resolved database.
fn run_at(location: &Location, node: Option<&str>, command: Command) -> ExitCode {
    match command {
        // `run` answers these before it resolves a database; the arms keep the match whole.
        Command::Help => emit(USAGE),
        Command::Version => emit(&format!("{}\n", version_line())),
        Command::Init => init(Some(location.path.clone()), node),
        Command::List {
            status,
            limit,
            json,
        } => notes::list(location, node, status, limit, json),
        Command::Show { id, json } => notes::show(location, node, &id, json),
        Command::Add { id, words } => notes::add(location, node, id.as_deref(), &words),
        Command::Edit { id, words } => notes::edit(location, node, &id, &words),
        Command::Delete { id } => notes::delete(location, node, &id),
        Command::Handle { id, outcome } => notes::handle(location, node, &id, outcome.as_deref()),
        Command::Unhandle { id } => notes::unhandle(location, node, &id),
        Command::Changes { after, limit, json } => {
            notes::changes(location, node, after.as_deref(), limit, json)
        }
        Command::Stats { json } => notes::stats(location, node, json),
        Command::Pair {
            name,
            url,
            ttl_minutes,
        } => pair::run(location, node, &name, url, ttl_minutes),
        Command::DeviceList { json } => device::list(location, node, json),
        Command::DeviceRevoke { name } => device::revoke(location, node, &name),
        Command::Serve {
            bind,
            proxy_protocol,
        } => result(crate::http::serve(location, node, &bind, proxy_protocol)),
        Command::Mcp { level } => result(crate::mcp::serve(location, node, level)),
    }
}

/// Route a command that only has the success case of its own.
fn result(outcome: Result<(), String>) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

/// Write the whole document at once; a broken pipe is a runtime error, not a panic.
fn emit(text: &str) -> ExitCode {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    match lock.write_all(text.as_bytes()).and_then(|()| lock.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(&format!("write: {error}")),
    }
}

fn emit_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(text) => emit(&format!("{text}\n")),
        Err(error) => fail(&format!("json: {error}")),
    }
}

/// A runtime error: one line, exit 1.
fn fail(message: &str) -> ExitCode {
    eprintln!("dulynoted: {message}");
    ExitCode::from(1)
}

/// A usage error: the sentence and the whole USAGE, exit 2.
fn usage_error(message: &str) -> ExitCode {
    eprintln!("dulynoted: {message}");
    eprint!("{USAGE}");
    ExitCode::from(2)
}

/// Open a database that already exists: only `serve` and `init` create one, so a typo in
/// `--db` is an error instead of an empty success at a path nobody meant. The sentence names
/// the path and where it came from, because a wrong path is the mistake worth making loud.
fn open_existing(location: &Location, node: Option<&str>) -> Result<Store, String> {
    Store::open_existing(&location.path, node).map_err(|error| match error {
        dulynoted_store::Error::Missing(_) => location.missing(),
        other => format!("{}: {other}", location.describe()),
    })
}

/// One name that follows the store's rule, or the sentence saying why not.
fn checked_name<'a>(what: &str, name: &'a str) -> Result<&'a str, String> {
    if valid_name(name) {
        Ok(name)
    } else {
        Err(format!(
            "a {what} name must be 1 to 64 characters of letters, digits, '.', '_' or '-'"
        ))
    }
}

fn set_string(flag: &str, slot: &mut Option<String>, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("{flag} given twice"));
    }
    *slot = Some(value.to_owned());
    Ok(())
}

fn set_bool(flag: &str, slot: &mut bool) -> Result<(), String> {
    if *slot {
        return Err(format!("{flag} given twice"));
    }
    *slot = true;
    Ok(())
}

/// `--limit N`: a positive whole number.
fn limit_value(flag: &str, value: &str) -> Result<usize, String> {
    let parsed: usize = value
        .parse()
        .map_err(|_| format!("{flag} must be a whole number, not {value:?}"))?;
    if parsed == 0 {
        return Err(format!("{flag} must be at least 1"));
    }
    Ok(parsed)
}

/// A command that takes nothing but `--json`.
fn json_flag(args: &[String], command: &str) -> Result<bool, String> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => set_bool("--json", &mut json)?,
            other => return Err(format!("unknown argument {other:?} for `{command}`")),
        }
    }
    Ok(json)
}

fn list_command(args: &[String]) -> Result<Command, String> {
    let mut status: Option<Status> = None;
    let mut limit: Option<usize> = None;
    let mut json = false;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match flag.as_str() {
            "--status" => {
                let [value, tail @ ..] = tail else {
                    return Err("--status needs unhandled, handled or all".to_owned());
                };
                if status.is_some() {
                    return Err("--status given twice".to_owned());
                }
                status = Some(match value.as_str() {
                    "unhandled" => Status::Unhandled,
                    "handled" => Status::Handled,
                    "all" => Status::All,
                    other => {
                        return Err(format!(
                            "unknown status {other:?}; use unhandled, handled or all"
                        ));
                    }
                });
                rest = tail;
            }
            "--limit" => {
                let [value, tail @ ..] = tail else {
                    return Err("--limit needs a number".to_owned());
                };
                if limit.is_some() {
                    return Err("--limit given twice".to_owned());
                }
                limit = Some(limit_value("--limit", value)?);
                rest = tail;
            }
            "--json" => {
                set_bool("--json", &mut json)?;
                rest = tail;
            }
            other => return Err(format!("unknown argument {other:?} for `list`")),
        }
    }
    Ok(Command::List {
        status: status.unwrap_or(Status::Unhandled),
        limit: limit.unwrap_or(DEFAULT_LIMIT),
        json,
    })
}

fn show_command(args: &[String]) -> Result<Command, String> {
    let mut id: Option<String> = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => set_bool("--json", &mut json)?,
            other if other.starts_with('-') => {
                return Err(format!("unknown argument {other:?} for `show`"));
            }
            other => {
                if id.is_some() {
                    return Err("`show` takes one id".to_owned());
                }
                id = Some(other.to_owned());
            }
        }
    }
    let Some(id) = id else {
        return Err("`show` needs an id".to_owned());
    };
    Ok(Command::Show { id, json })
}

fn add_command(args: &[String]) -> Result<Command, String> {
    let mut id: Option<String> = None;
    let words = words_with_id(args, "add", &mut id, false)?;
    Ok(Command::Add { id, words })
}

fn edit_command(args: &[String]) -> Result<Command, String> {
    let mut id: Option<String> = None;
    let words = words_with_id(args, "edit", &mut id, true)?;
    let Some(id) = id else {
        return Err("`edit` needs an id".to_owned());
    };
    Ok(Command::Edit { id, words })
}

/// The text words of `add`/[`edit`]: `--id` may come anywhere, `--` makes every later word
/// literal (so a note can start with '-'), and a leading `-` anywhere else is a flag error.
fn words_with_id(
    args: &[String],
    command: &str,
    id: &mut Option<String>,
    needs_id: bool,
) -> Result<Vec<String>, String> {
    let mut words: Vec<String> = Vec::new();
    let mut literal = false;
    let mut rest = args;
    while let [word, tail @ ..] = rest {
        if literal {
            words.push(word.clone());
            rest = tail;
            continue;
        }
        match word.as_str() {
            "--" => {
                literal = true;
                rest = tail;
            }
            "--id" => {
                let [value, tail @ ..] = tail else {
                    return Err("--id needs a note id".to_owned());
                };
                set_string("--id", id, value)?;
                rest = tail;
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(format!("unknown argument {other:?} for `{command}`"));
            }
            other => {
                if needs_id && id.is_none() {
                    *id = Some(other.to_owned());
                } else {
                    words.push(other.to_owned());
                }
                rest = tail;
            }
        }
    }
    Ok(words)
}

fn one_id(args: &[String], command: &str) -> Result<String, String> {
    let mut id: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            other if other.starts_with('-') => {
                return Err(format!("unknown argument {other:?} for `{command}`"));
            }
            other => {
                if id.is_some() {
                    return Err(format!("`{command}` takes one id"));
                }
                id = Some(other.to_owned());
            }
        }
    }
    id.ok_or_else(|| format!("`{command}` needs an id"))
}

fn delete_command(args: &[String]) -> Result<Command, String> {
    Ok(Command::Delete {
        id: one_id(args, "delete")?,
    })
}

fn handle_command(args: &[String]) -> Result<Command, String> {
    let mut id: Option<String> = None;
    let mut outcome: Option<String> = None;
    let mut rest = args;
    while let [word, tail @ ..] = rest {
        match word.as_str() {
            "--outcome" => {
                let [value, tail @ ..] = tail else {
                    return Err("--outcome needs text".to_owned());
                };
                set_string("--outcome", &mut outcome, value)?;
                rest = tail;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown argument {other:?} for `handle`"));
            }
            other => {
                if id.is_some() {
                    return Err("`handle` takes one id".to_owned());
                }
                id = Some(other.to_owned());
                rest = tail;
            }
        }
    }
    let Some(id) = id else {
        return Err("`handle` needs an id".to_owned());
    };
    Ok(Command::Handle { id, outcome })
}

fn unhandle_command(args: &[String]) -> Result<Command, String> {
    Ok(Command::Unhandle {
        id: one_id(args, "unhandle")?,
    })
}

fn changes_command(args: &[String]) -> Result<Command, String> {
    let mut after: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut json = false;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match flag.as_str() {
            "--after" => {
                let [value, tail @ ..] = tail else {
                    return Err("--after needs a cursor".to_owned());
                };
                set_string("--after", &mut after, value)?;
                rest = tail;
            }
            "--limit" => {
                let [value, tail @ ..] = tail else {
                    return Err("--limit needs a number".to_owned());
                };
                if limit.is_some() {
                    return Err("--limit given twice".to_owned());
                }
                limit = Some(limit_value("--limit", value)?);
                rest = tail;
            }
            "--json" => {
                set_bool("--json", &mut json)?;
                rest = tail;
            }
            other => return Err(format!("unknown argument {other:?} for `changes`")),
        }
    }
    Ok(Command::Changes {
        after,
        limit: limit.unwrap_or(DEFAULT_CHANGES_LIMIT),
        json,
    })
}

fn serve_command(args: &[String]) -> Result<Command, String> {
    let mut bind: Option<String> = None;
    let mut proxy_protocol = false;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match flag.as_str() {
            "--bind" => {
                let [value, tail @ ..] = tail else {
                    return Err("--bind needs an address".to_owned());
                };
                set_string("--bind", &mut bind, value)?;
                rest = tail;
            }
            "--proxy-protocol" => {
                set_bool("--proxy-protocol", &mut proxy_protocol)?;
                rest = tail;
            }
            other => return Err(format!("unknown argument {other:?} for `serve`")),
        }
    }
    Ok(Command::Serve {
        bind: bind.unwrap_or_else(|| DEFAULT_BIND.to_owned()),
        proxy_protocol,
    })
}

fn mcp_command(args: &[String]) -> Result<Command, String> {
    let mut level: Option<Level> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match flag.as_str() {
            "--tools" => {
                let [value, tail @ ..] = tail else {
                    return Err("--tools needs read, triage or all".to_owned());
                };
                if level.is_some() {
                    return Err("--tools given twice".to_owned());
                }
                let parsed = Level::parse(value)
                    .ok_or_else(|| format!("--tools must be read, triage or all, not {value:?}"))?;
                level = Some(parsed);
                rest = tail;
            }
            other => return Err(format!("unknown argument {other:?} for `mcp`")),
        }
    }
    Ok(Command::Mcp {
        // Triage, not all: an unattended agent gets the inbox and the handled mark, but
        // rewrite and delete are opt-in.
        level: level.unwrap_or(Level::Triage),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn parsed(args: &[&str]) -> Invocation {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        parse(&owned).unwrap()
    }

    fn error(args: &[&str]) -> String {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        parse(&owned).unwrap_err()
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn help_and_version_are_commands_of_their_own() {
        assert_eq!(parsed(&["--help"]).command, Command::Help);
        assert_eq!(parsed(&["-h"]).command, Command::Help);
        assert_eq!(parsed(&["help"]).command, Command::Help);
        assert_eq!(parsed(&["--version"]).command, Command::Version);
        assert_eq!(
            parsed(&["--db", "/tmp/t.db", "--help"]).db,
            Some(PathBuf::from("/tmp/t.db"))
        );
        assert!(error(&["--help", "list"]).contains("takes no arguments"));
        assert!(error(&["help", "list"]).contains("takes no arguments"));
        assert!(error(&["--version", "x"]).contains("takes no arguments"));
    }

    #[test]
    fn global_flags_come_before_the_command() {
        let invocation = parsed(&["--db", "/tmp/t.db", "--node", "amd", "stats"]);
        assert_eq!(invocation.db, Some(PathBuf::from("/tmp/t.db")));
        assert_eq!(invocation.node.as_deref(), Some("amd"));
        assert_eq!(invocation.command, Command::Stats { json: false });
        assert_eq!(parsed(&["stats"]).db, None);
        // A global flag after the command is that command's unknown argument.
        assert!(error(&["stats", "--db", "/tmp/x"]).contains("--db"));
        assert!(error(&["--db"]).contains("--db needs a path"));
        assert!(error(&["--node"]).contains("--node needs a name"));
        assert!(error(&["--db", "a", "--db", "b", "stats"]).contains("given twice"));
        assert!(error(&["--node", "a", "--node", "b", "stats"]).contains("given twice"));
        assert!(error(&["--node", "bad name", "stats"]).contains("a node name"));
        assert!(error(&["--wat", "stats"]).contains("unknown option"));
        assert!(error(&[]).contains("missing a command"));
        assert!(error(&["frobnicate"]).contains("unknown command"));
    }

    #[test]
    fn list_defaults_and_flags() {
        assert_eq!(
            parsed(&["list"]).command,
            Command::List {
                status: Status::Unhandled,
                limit: 20,
                json: false
            }
        );
        assert_eq!(
            parsed(&["list", "--status", "handled", "--limit", "3", "--json"]).command,
            Command::List {
                status: Status::Handled,
                limit: 3,
                json: true
            }
        );
        assert_eq!(
            parsed(&["list", "--status", "all"]).command,
            Command::List {
                status: Status::All,
                limit: 20,
                json: false
            }
        );
        for bad in [
            vec!["list", "--status", "bogus"],
            vec!["list", "--limit", "abc"],
            vec!["list", "--limit", "0"],
            vec!["list", "--limit"],
            vec!["list", "--status"],
            vec!["list", "--wat"],
            vec!["list", "--json", "--json"],
            vec!["list", "--status", "all", "--status", "all"],
            vec!["list", "--limit", "1", "--limit", "2"],
            vec!["list", "extra"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn show_takes_one_id_and_json() {
        assert_eq!(
            parsed(&["show", "n1"]).command,
            Command::Show {
                id: "n1".to_owned(),
                json: false
            }
        );
        assert_eq!(
            parsed(&["show", "--json", "n1"]).command,
            Command::Show {
                id: "n1".to_owned(),
                json: true
            }
        );
        for bad in [
            vec!["show"],
            vec!["show", "a", "b"],
            vec!["show", "--json", "--json", "a"],
            vec!["show", "--wat"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn add_joins_words_and_keeps_an_optional_id() {
        assert_eq!(
            parsed(&["add", "buy", "milk"]).command,
            Command::Add {
                id: None,
                words: words(&["buy", "milk"])
            }
        );
        // No words means stdin: the command carries an empty list.
        assert_eq!(
            parsed(&["add"]).command,
            Command::Add {
                id: None,
                words: Vec::new()
            }
        );
        assert_eq!(
            parsed(&["add", "--id", "mine", "buy", "milk"]).command,
            Command::Add {
                id: Some("mine".to_owned()),
                words: words(&["buy", "milk"])
            }
        );
        // Flags may follow the text, and -- makes the rest literal.
        assert_eq!(
            parsed(&["add", "buy", "milk", "--id", "mine"]).command,
            Command::Add {
                id: Some("mine".to_owned()),
                words: words(&["buy", "milk"])
            }
        );
        assert_eq!(
            parsed(&["add", "--", "-5", "degrees"]).command,
            Command::Add {
                id: None,
                words: words(&["-5", "degrees"])
            }
        );
        for bad in [
            vec!["add", "--id"],
            vec!["add", "--id", "a", "--id", "b", "text"],
            vec!["add", "--wat", "text"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn edit_needs_an_id_and_takes_words_or_stdin() {
        assert_eq!(
            parsed(&["edit", "n1", "new", "text"]).command,
            Command::Edit {
                id: "n1".to_owned(),
                words: words(&["new", "text"])
            }
        );
        assert_eq!(
            parsed(&["edit", "n1"]).command,
            Command::Edit {
                id: "n1".to_owned(),
                words: Vec::new()
            }
        );
        assert_eq!(
            parsed(&["edit", "--id", "n1", "text"]).command,
            Command::Edit {
                id: "n1".to_owned(),
                words: words(&["text"])
            }
        );
        for bad in [
            vec!["edit"],
            vec!["edit", "--json"],
            vec!["edit", "n1", "--id", "n2", "text"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn delete_handle_and_unhandle_take_one_id() {
        assert_eq!(
            parsed(&["delete", "n1"]).command,
            Command::Delete {
                id: "n1".to_owned()
            }
        );
        assert_eq!(
            parsed(&["handle", "n1"]).command,
            Command::Handle {
                id: "n1".to_owned(),
                outcome: None
            }
        );
        assert_eq!(
            parsed(&["handle", "--outcome", "filed it", "n1"]).command,
            Command::Handle {
                id: "n1".to_owned(),
                outcome: Some("filed it".to_owned())
            }
        );
        assert_eq!(
            parsed(&["unhandle", "n1"]).command,
            Command::Unhandle {
                id: "n1".to_owned()
            }
        );
        for bad in [
            vec!["delete"],
            vec!["delete", "a", "b"],
            vec!["delete", "--wat"],
            vec!["handle"],
            vec!["handle", "a", "b"],
            vec!["handle", "n1", "--outcome"],
            vec!["handle", "n1", "--outcome", "a", "--outcome", "b"],
            vec!["unhandle"],
            vec!["unhandle", "a", "b"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn changes_takes_a_cursor_a_limit_and_json() {
        assert_eq!(
            parsed(&["changes"]).command,
            Command::Changes {
                after: None,
                limit: 100,
                json: false
            }
        );
        assert_eq!(
            parsed(&[
                "changes",
                "--after",
                "0123456789abcdef-3",
                "--limit",
                "2",
                "--json"
            ])
            .command,
            Command::Changes {
                after: Some("0123456789abcdef-3".to_owned()),
                limit: 2,
                json: true
            }
        );
        for bad in [
            vec!["changes", "--after"],
            vec!["changes", "--limit", "many"],
            vec!["changes", "--wat"],
            vec!["changes", "--json", "--json"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn stats_takes_only_json() {
        assert_eq!(parsed(&["stats"]).command, Command::Stats { json: false });
        assert_eq!(
            parsed(&["stats", "--json"]).command,
            Command::Stats { json: true }
        );
        assert!(error(&["stats", "--wat"]).contains("unknown argument"));
    }

    #[test]
    fn pair_checks_the_name_the_ttl_and_the_url() {
        assert_eq!(
            parsed(&["pair", "phone"]).command,
            Command::Pair {
                name: "phone".to_owned(),
                url: None,
                ttl_minutes: 10
            }
        );
        assert_eq!(
            parsed(&[
                "pair",
                "phone",
                "--url",
                "https://notes.example.com/",
                "--ttl-minutes",
                "1"
            ])
            .command,
            Command::Pair {
                name: "phone".to_owned(),
                url: Some("https://notes.example.com".to_owned()),
                ttl_minutes: 1
            }
        );
        // Loopback http is the only plain http allowed: the tunnel terminates TLS.
        for given in [
            "http://127.0.0.1:8788/",
            "http://localhost:8788",
            "http://127.0.0.1",
        ] {
            let invocation = parsed(&["pair", "phone", "--url", given]);
            let Command::Pair { url, .. } = invocation.command else {
                panic!("not a pair command");
            };
            assert_eq!(url.as_deref(), Some(given.trim_end_matches('/')), "{given}");
        }
        for bad in [
            vec!["pair"],
            vec!["pair", "a", "b"],
            vec!["pair", "phone", "--ttl-minutes", "0"],
            vec!["pair", "phone", "--ttl-minutes", "61"],
            vec!["pair", "phone", "--ttl-minutes", "ten"],
            vec!["pair", "phone", "--ttl-minutes"],
            vec!["pair", "phone", "--ttl-minutes", "5", "--ttl-minutes", "6"],
            vec!["pair", "phone", "--url"],
            vec!["pair", "phone", "--url", ""],
            vec!["pair", "phone", "--url", "ftp://example.com"],
            vec!["pair", "phone", "--url", "http://example.com"],
            vec!["pair", "phone", "--url", "https://a", "--url", "https://b"],
            vec!["pair", "bad name"],
            vec!["pair", "phone", "--wat"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
        let message = error(&["pair", "phone", "--url", "https://"]);
        assert!(message.contains("--url"), "{message}");
    }

    #[test]
    fn device_list_and_revoke() {
        assert_eq!(
            parsed(&["device", "list"]).command,
            Command::DeviceList { json: false }
        );
        assert_eq!(
            parsed(&["device", "list", "--json"]).command,
            Command::DeviceList { json: true }
        );
        assert_eq!(
            parsed(&["device", "revoke", "phone"]).command,
            Command::DeviceRevoke {
                name: "phone".to_owned()
            }
        );
        for bad in [
            vec!["device"],
            vec!["device", "list", "extra"],
            vec!["device", "list", "--json", "--json"],
            vec!["device", "revoke"],
            vec!["device", "revoke", "a", "b"],
            vec!["device", "revoke", "bad name"],
            vec!["device", "frobnicate"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn serve_defaults_then_bind_and_proxy_protocol() {
        assert_eq!(
            parsed(&["serve"]).command,
            Command::Serve {
                bind: "127.0.0.1:8788".to_owned(),
                proxy_protocol: false
            }
        );
        assert_eq!(
            parsed(&["serve", "--bind", "127.0.0.1:9000", "--proxy-protocol"]).command,
            Command::Serve {
                bind: "127.0.0.1:9000".to_owned(),
                proxy_protocol: true
            }
        );
        for bad in [
            vec!["serve", "--bind"],
            vec!["serve", "--bind", "a", "--bind", "b"],
            vec!["serve", "--proxy-protocol", "--proxy-protocol"],
            vec!["serve", "--wat"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mcp_tools_levels() {
        // Triage by default: reading plus the handled mark, not rewrite and delete.
        assert_eq!(
            parsed(&["mcp"]).command,
            Command::Mcp {
                level: Level::Triage
            }
        );
        assert_eq!(
            parsed(&["mcp", "--tools", "read"]).command,
            Command::Mcp { level: Level::Read }
        );
        assert_eq!(
            parsed(&["mcp", "--tools", "triage"]).command,
            Command::Mcp {
                level: Level::Triage
            }
        );
        for bad in [
            vec!["mcp", "--tools", "bogus"],
            vec!["mcp", "--tools"],
            vec!["mcp", "--tools", "all", "--tools", "all"],
            vec!["mcp", "extra"],
            vec!["mcp", "--wat"],
        ] {
            assert!(parse(&words(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_version_line_names_the_version_the_revision_and_the_database() {
        let line = version_line();
        assert_eq!(
            line,
            format!(
                "dulynoted {VERSION} rev={} db={}",
                option_env!("DULYNOTED_REV").unwrap_or("unknown"),
                dulynoted_store::built_in_default().unwrap_or("per-user")
            )
        );
        assert!(
            line.starts_with(&format!("dulynoted {VERSION} rev=")),
            "{line}"
        );
        assert!(!line.contains("rev= "), "{line}");
        assert!(line.contains(" db="), "{line}");
    }

    #[test]
    fn usage_documents_every_command_and_global_flag() {
        for needle in [
            "dulynoted [--db PATH] [--node NAME] <command>",
            "--db PATH",
            "--node NAME",
            "list [--status unhandled|handled|all] [--limit N] [--json]",
            "show ID [--json]",
            "add [--id ID] [TEXT...]",
            "edit ID [TEXT...]",
            "delete ID",
            "handle ID [--outcome TEXT]",
            "unhandle ID",
            "changes [--after CURSOR] [--limit N] [--json]",
            "stats [--json]",
            "pair NAME [--url URL] [--ttl-minutes N]",
            "device list [--json]",
            "device revoke NAME",
            "serve [--bind ADDR] [--proxy-protocol]",
            "mcp [--tools read|triage|all]",
            "--help",
            "--version",
        ] {
            assert!(USAGE.contains(needle), "USAGE is missing {needle:?}");
        }
        assert!(USAGE.ends_with('\n'));
    }
}
