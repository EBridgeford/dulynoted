//! `dulynoted mcp`. (Stub: the MCP unit replaces this file.)
use std::path::Path;

/// Which tools the server offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Read,
    Triage,
    All,
}

impl Level {
    pub fn parse(text: &str) -> Option<Level> {
        match text {
            "read" => Some(Level::Read),
            "triage" => Some(Level::Triage),
            "all" => Some(Level::All),
            _ => None,
        }
    }
}

pub fn serve(_db: &Path, _node: Option<&str>, _level: Level) -> Result<(), String> {
    Err("mcp is not built yet".to_owned())
}
