//! Device pairing and credentials.
//!
//! A pairing code is shown to a person once and the database keeps only its sha256.
//! Redeeming it deletes the code and inserts the device in one transaction, so a code works
//! once even when two processes race for it. The device's credential is 32 random bytes as
//! 64 hex, also stored only as sha256 and compared against every stored hash in constant
//! time.
use rusqlite::{OptionalExtension, params};

use crate::schema::begin;
use crate::secret::{
    constant_time_eq, hex, normalize_code, pairing_code, parse_hex32, random_bytes, sha256_hex,
};
use crate::{Error, Store, valid_name};

/// How stale `last_seen_ms` may be before a verified request rewrites it. The page syncs
/// often, and a write per request would be a write per second on a busy device.
const LAST_SEEN_REFRESH_MS: i64 = 3_600_000;

/// A paired client, as `device list` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub created_ms: i64,
    pub last_seen_ms: Option<i64>,
}

/// What a redeemed pairing code produced. The credential is returned once and never again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paired {
    pub device: String,
    pub credential: String,
}

/// What a verified credential produced. `refreshed` says `last_seen_ms` was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub device: String,
    pub refreshed: bool,
}

fn format_code(compact: &str) -> String {
    let (head, tail) = compact.split_at(5);
    format!("{head}-{tail}")
}

impl Store {
    /// Make a pairing code for `device`, expiring after `ttl_ms`. A pending code for the
    /// same name is replaced, so re-running the command is safe; a device that is already
    /// paired is an error, because its credential is the only way in.
    pub fn pairing_create(
        &mut self,
        device: &str,
        ttl_ms: i64,
        now_ms: i64,
    ) -> Result<String, Error> {
        if !valid_name(device) {
            return Err(Error::Invalid(
                "a device name must be 1 to 64 characters of letters, digits, '.', '_' or '-'"
                    .to_owned(),
            ));
        }
        // "cli" and "mcp" are the origins this machine writes as; a paired device using one
        // would make its notes indistinguishable from a local write.
        if matches!(device, "cli" | "mcp") {
            return Err(Error::Invalid(format!(
                "{device:?} is reserved: it marks notes written on this machine"
            )));
        }
        let tx = begin(self)?;
        tx.execute("DELETE FROM pairings WHERE expires_ms <= ?1", [now_ms])?;
        let paired: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE name = ?1)",
            [device],
            |row| row.get(0),
        )?;
        if paired {
            // Commit anyway: the expiry purge above is worth keeping.
            tx.commit()?;
            return Err(Error::Invalid(format!(
                "a device named {device:?} is already paired"
            )));
        }
        tx.execute("DELETE FROM pairings WHERE device = ?1", [device])?;
        let compact = pairing_code()?;
        let expires_ms = now_ms.saturating_add(ttl_ms);
        tx.execute(
            "INSERT INTO pairings(code_sha256, device, expires_ms) VALUES (?1, ?2, ?3)",
            params![sha256_hex(&compact), device, expires_ms],
        )?;
        tx.commit()?;
        Ok(format_code(&compact))
    }

    /// Redeem a pairing code. `None` for an unknown or expired code. The code is deleted and
    /// the device inserted in one transaction, so a code is single use.
    pub fn pairing_redeem(&mut self, code: &str, now_ms: i64) -> Result<Option<Paired>, Error> {
        let Some(compact) = normalize_code(code) else {
            return Ok(None);
        };
        let hash = sha256_hex(&compact);
        let tx = begin(self)?;
        tx.execute("DELETE FROM pairings WHERE expires_ms <= ?1", [now_ms])?;
        let device: Option<String> = tx
            .query_row(
                "SELECT device FROM pairings WHERE code_sha256 = ?1",
                [&hash],
                |row| row.get(0),
            )
            .optional()?;
        let Some(device) = device else {
            tx.commit()?;
            return Ok(None);
        };
        tx.execute("DELETE FROM pairings WHERE code_sha256 = ?1", [&hash])?;
        let credential = hex(&random_bytes(32)?);
        tx.execute(
            "INSERT INTO devices(name, sha256, created_ms, last_seen_ms) VALUES (?1, ?2, ?3, NULL)",
            params![device, sha256_hex(&credential), now_ms],
        )?;
        tx.commit()?;
        Ok(Some(Paired { device, credential }))
    }

    /// The device a credential belongs to, or `None`. Every stored hash is compared, with
    /// no early exit, so the comparison does not leak which device prefix matched.
    pub fn device_verify(&mut self, credential: &str, now_ms: i64) -> Result<Option<Seen>, Error> {
        let presented = parse_hex32(&sha256_hex(credential)).unwrap_or([0u8; 32]);
        let devices: Vec<(String, String, Option<i64>)> = {
            let mut statement = self
                .conn
                .prepare("SELECT name, sha256, last_seen_ms FROM devices")?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut matched: Option<(String, Option<i64>)> = None;
        for (name, stored, last_seen_ms) in devices {
            let candidate = parse_hex32(&stored).unwrap_or([0u8; 32]);
            if constant_time_eq(&candidate, &presented) {
                matched = Some((name, last_seen_ms));
            }
        }
        let Some((device, last_seen_ms)) = matched else {
            return Ok(None);
        };
        let stale = match last_seen_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) > LAST_SEEN_REFRESH_MS,
        };
        if stale {
            self.conn.execute(
                "UPDATE devices SET last_seen_ms = ?2 WHERE name = ?1",
                params![device, now_ms],
            )?;
        }
        Ok(Some(Seen {
            device,
            refreshed: stale,
        }))
    }

    /// Every paired device, name-sorted.
    pub fn device_list(&self) -> Result<Vec<Device>, Error> {
        let mut statement = self
            .conn
            .prepare("SELECT name, created_ms, last_seen_ms FROM devices ORDER BY name")?;
        let rows = statement.query_map([], |row| {
            Ok(Device {
                name: row.get(0)?,
                created_ms: row.get(1)?,
                last_seen_ms: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Drop a device and its credential. `false` when there was no such device.
    pub fn device_revoke(&mut self, name: &str) -> Result<bool, Error> {
        let changed = self
            .conn
            .execute("DELETE FROM devices WHERE name = ?1", [name])?;
        Ok(changed > 0)
    }
}
