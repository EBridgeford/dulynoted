//! `pair`: one short-lived code, plus the link and QR code that carry it to a phone.
use std::io::IsTerminal;
use std::process::ExitCode;

use dulynoted_store::{Error as StoreError, Location, valid_name};

use super::{Command, emit, fail, open_existing};
use crate::{now_ms, qr};

/// A code is good for ten minutes by default: long enough to find the phone, short enough that
/// a code left on screen is not a standing invitation.
const DEFAULT_TTL_MINUTES: i64 = 10;
const MIN_TTL_MINUTES: i64 = 1;
const MAX_TTL_MINUTES: i64 = 60;

pub(crate) fn command(args: &[String]) -> Result<Command, String> {
    let mut name: Option<String> = None;
    let mut url: Option<String> = None;
    let mut ttl_minutes: Option<i64> = None;
    let mut rest = args;
    while let [word, tail @ ..] = rest {
        match word.as_str() {
            "--url" => {
                let [value, tail @ ..] = tail else {
                    return Err("--url needs a URL".to_owned());
                };
                if url.is_some() {
                    return Err("--url given twice".to_owned());
                }
                url = Some(check_url("--url", value)?);
                rest = tail;
            }
            "--ttl-minutes" => {
                let [value, tail @ ..] = tail else {
                    return Err("--ttl-minutes needs a number".to_owned());
                };
                if ttl_minutes.is_some() {
                    return Err("--ttl-minutes given twice".to_owned());
                }
                ttl_minutes = Some(ttl(value)?);
                rest = tail;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown argument {other:?} for `pair`"));
            }
            other => {
                if name.is_some() {
                    return Err("`pair` takes one device name".to_owned());
                }
                if !valid_name(other) {
                    return Err(format!(
                        "a device name must be 1 to 64 characters of letters, digits, '.', '_' or '-', not {other:?}"
                    ));
                }
                // "cli" and "mcp" are the origins local writes carry; a device using one
                // would make its notes indistinguishable from this machine's own.
                if matches!(other, "cli" | "mcp") {
                    return Err(format!(
                        "a device cannot be named {other:?}: that name marks notes written on this machine"
                    ));
                }
                name = Some(other.to_owned());
                rest = tail;
            }
        }
    }
    let Some(name) = name else {
        return Err("`pair` needs a device name".to_owned());
    };
    Ok(Command::Pair {
        name,
        url,
        ttl_minutes: ttl_minutes.unwrap_or(DEFAULT_TTL_MINUTES),
    })
}

/// A URL the phone can open: HTTPS, or loopback http for a local test. The trailing slash is
/// dropped because the link adds `/#pair=`.
pub(crate) fn check_url(flag: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim_end_matches('/');
    let allowed = trimmed.starts_with("https://")
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost");
    if !allowed {
        return Err(format!(
            "{flag} must start with https://, http://127.0.0.1 or http://localhost, not {value:?}"
        ));
    }
    Ok(trimmed.to_owned())
}

fn ttl(value: &str) -> Result<i64, String> {
    let problem = || {
        format!(
            "--ttl-minutes must be a whole number from {MIN_TTL_MINUTES} to {MAX_TTL_MINUTES}, not {value:?}"
        )
    };
    let parsed: i64 = value.parse().map_err(|_| problem())?;
    if (MIN_TTL_MINUTES..=MAX_TTL_MINUTES).contains(&parsed) {
        Ok(parsed)
    } else {
        Err(problem())
    }
}

pub(crate) fn run(
    location: &Location,
    node: Option<&str>,
    name: &str,
    url: Option<String>,
    ttl_minutes: i64,
) -> ExitCode {
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    // A code is only worth making for a database a service is holding: one stored in a file
    // nothing serves can never be redeemed, which is exactly how a pair looked successful and
    // then answered 403. The probe takes the lock for an instant and lets go.
    match dulynoted_store::served(&location.path) {
        Ok(true) => {}
        Ok(false) => {
            return fail(&format!(
                "{}: no dulynoted service is serving this database, so a pairing code stored here could never be redeemed; start the service, or pass --db with the database it uses",
                location.describe()
            ));
        }
        Err(error) => return fail(&format!("{}: {error}", location.describe())),
    }
    let code = match store.pairing_create(name, ttl_minutes * 60_000, now_ms()) {
        Ok(code) => code,
        // A name that is already paired is the only check the store can still fail here: the
        // CLI checked the name's shape and the reserved names before opening the database.
        Err(StoreError::Invalid(message)) => {
            return fail(&format!(
                "{message}; revoke it first with: dulynoted device revoke {name}"
            ));
        }
        Err(error) => return fail(&error.to_string()),
    };
    let minutes = if ttl_minutes == 1 {
        "minute"
    } else {
        "minutes"
    };
    let mut out = format!("device {name}\nexpires in {ttl_minutes} {minutes}\n");
    match url {
        Some(url) => {
            let link = format!("{url}/#pair={code}");
            out.push_str(&format!("link {link}\n"));
            match qr::render(&link, std::io::stdout().is_terminal()) {
                Ok(drawing) => {
                    out.push('\n');
                    out.push_str(&drawing);
                    out.push('\n');
                }
                Err(message) => return fail(&message),
            }
            out.push_str(&format!("code {code}\n"));
            out.push_str(
                "if the QR code cannot be scanned, type the code on the phone page's pair screen\n",
            );
        }
        None => {
            out.push_str(&format!("code {code}\n"));
            out.push_str(
                "no URL to put in a QR code; pass --url https://... to print a link and a QR code\n",
            );
        }
    }
    emit(&out)
}
