//! dulynoted: the notes service. One binary with the CLI, `serve` (the HTTP API and the page, built on axum with the page's
//! HTML written in maud), and `mcp` (stdio). Every process opens the SQLite store itself through dulynoted-store.
pub mod cli;
pub mod http;
pub mod mcp;
pub mod page;
mod qr;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Wall clock as Unix milliseconds. Only the outermost layer calls this; everything below takes the time as an argument.
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

/// The database path when `--db` is absent: `$DULYNOTED_DB`, else `$XDG_DATA_HOME/dulynoted/notes.db`, else
/// `~/.local/share/dulynoted/notes.db`.
pub fn default_db_path() -> PathBuf {
    if let Some(path) = std::env::var_os("DULYNOTED_DB").filter(|path| !path.is_empty()) {
        return PathBuf::from(path);
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        });
    match data {
        Some(dir) => dir.join("dulynoted").join("notes.db"),
        None => PathBuf::from("notes.db"),
    }
}

/// UTC `yyyy-MM-ddTHH:mm:ss.SSSZ` for Unix milliseconds (one fixed format, so no date crate).
pub fn iso8601(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let seconds = rem / 1_000;
    let millis = rem % 1_000;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        seconds / 3_600,
        (seconds / 60) % 60,
        seconds % 60
    )
}

/// Days since 1970-01-01 to (year, month, day), after Howard Hinnant's civil_from_days.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// An id for a note made on this machine: time-ordered prefix plus 8 random hex characters.
pub fn new_note_id(now_ms: i64) -> Result<String, String> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random bytes: {error}"))?;
    let random: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("n{:011x}-{random}", now_ms.max(0)))
}

/// The text form of a change cursor: `<store id>-<rev>`.
pub fn cursor_format(store_id: &str, rev: i64) -> String {
    format!("{store_id}-{rev}")
}

/// Read a cursor made by `cursor_format` for the store `store_id` whose newest change is `head_rev`.
pub fn cursor_parse(text: &str, store_id: &str, head_rev: i64) -> Result<i64, String> {
    let (store, rev) = text.rsplit_once('-').ok_or("that is not a cursor")?;
    let rev: i64 = rev.parse().map_err(|_| "that is not a cursor")?;
    if store != store_id {
        return Err(
            "that cursor belongs to another database; start again without a cursor".to_owned(),
        );
    }
    if rev < 0 || rev > head_rev {
        return Err(
            "that cursor is ahead of this database; start again without a cursor".to_owned(),
        );
    }
    Ok(rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_known_values() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_765_533_600_123), "2025-12-12T10:00:00.123Z");
        assert_eq!(iso8601(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn cursor_round_trip_and_errors() {
        let text = cursor_format("0123456789abcdef", 7);
        assert_eq!(cursor_parse(&text, "0123456789abcdef", 9), Ok(7));
        assert!(cursor_parse(&text, "fedcba9876543210", 9).is_err());
        assert!(cursor_parse(&text, "0123456789abcdef", 6).is_err());
        assert!(cursor_parse("nonsense", "0123456789abcdef", 6).is_err());
    }

    #[test]
    fn note_ids_are_valid_and_distinct() {
        let a = new_note_id(1_765_533_600_123).unwrap();
        let b = new_note_id(1_765_533_600_123).unwrap();
        assert!(dulynoted_store::valid_id(&a));
        assert_ne!(a, b);
    }
}
