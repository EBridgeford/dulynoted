//! Which database file a command uses, and where that choice came from.
//!
//! One function for both binaries. The order is `--db`, then the path compiled into this
//! build (the deployment's package sets it), then the per-user data directory. Nothing in
//! the environment names the database: a service and a shell that disagree about the path
//! is how a second store appears, so a build that carries its own default never consults
//! `XDG_DATA_HOME`, `HOME` or the working directory at all.
use std::ffi::OsString;
use std::path::PathBuf;

use crate::Error;

/// Where the resolved path came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The explicit `--db` flag.
    Flag,
    /// `option_env!("DULYNOTED_DEFAULT_DB")`, compiled in by the package.
    BuiltIn,
    /// `${XDG_DATA_HOME:-$HOME/.local/share}/dulynoted/notes.db`.
    UserDefault,
}

impl Source {
    /// The sentence a person reads after the path.
    pub fn sentence(self) -> &'static str {
        match self {
            Source::Flag => "--db",
            Source::BuiltIn => "this build's default",
            Source::UserDefault => "the per-user default",
        }
    }

    /// The machine-readable form in `stats --json`.
    pub fn key(self) -> &'static str {
        match self {
            Source::Flag => "flag",
            Source::BuiltIn => "built-in",
            Source::UserDefault => "user-default",
        }
    }
}

/// A resolved database path and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub source: Source,
}

impl Location {
    pub fn new(path: impl Into<PathBuf>, source: Source) -> Location {
        Location {
            path: path.into(),
            source,
        }
    }

    /// `<path> (<source>)`: the prefix every message about this database carries, so a
    /// person can see which store a command is talking about and why it is that one.
    pub fn describe(&self) -> String {
        format!("{} ({})", self.path.display(), self.source.sentence())
    }

    /// The sentence for a database file that is not there. The CLI, `mcp` and the sync
    /// daemon all say it the same way.
    pub fn missing(&self) -> String {
        format!(
            "{}: the database file does not exist (nothing was created); the service creates it, or run: \
             dulynoted init",
            self.describe()
        )
    }
}

/// The default compiled into this binary, when the build set one. `option_env!` is read
/// here and nowhere else, so both binaries report the same value.
pub fn built_in_default() -> Option<&'static str> {
    option_env!("DULYNOTED_DEFAULT_DB").filter(|path| !path.is_empty())
}

/// `--db`, else the built-in default, else the per-user default, else an error.
///
/// Pure: the compiled-in value and the environment arrive as arguments, so every branch is
/// unit-testable without touching the process environment.
pub fn resolve(
    flag: Option<PathBuf>,
    built_in: Option<&str>,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
) -> Result<Location, Error> {
    if let Some(path) = flag {
        return Ok(Location::new(path, Source::Flag));
    }
    if let Some(path) = built_in.filter(|path| !path.is_empty()) {
        return Ok(Location::new(path, Source::BuiltIn));
    }
    let data = xdg_data_home
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|dir| !dir.is_empty())
                .map(|home| PathBuf::from(home).join(".local").join("share"))
        });
    match data {
        Some(dir) => Ok(Location::new(
            dir.join("dulynoted").join("notes.db"),
            Source::UserDefault,
        )),
        // No flag, no build default and no home: refuse instead of guessing a relative
        // path in whatever directory the command happened to run from.
        None => Err(Error::NoDatabase),
    }
}

/// [`resolve`] fed this build's compiled-in default and the process environment.
pub fn locate(flag: Option<PathBuf>) -> Result<Location, Error> {
    resolve(
        flag,
        built_in_default(),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
}
