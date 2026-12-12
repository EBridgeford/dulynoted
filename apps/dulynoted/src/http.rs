//! `dulynoted serve`. (Stub: the HTTP unit replaces this file.)
use std::path::Path;

pub fn serve(
    _db: &Path,
    _node: Option<&str>,
    _bind: &str,
    _proxy_protocol: bool,
) -> Result<(), String> {
    Err("serve is not built yet".to_owned())
}
