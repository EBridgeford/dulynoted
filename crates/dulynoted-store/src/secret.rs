//! Random material and hashing for pairing codes, device credentials and the store id.
//!
//! Why hashes and a constant-time compare: a pairing code or a credential travels through
//! a phone browser and ends up in a plain file on disk, so the database keeps only sha256
//! values and compares every stored hash without an early exit.
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::Error;

/// Crockford base32: no I, L, O or U, so a code cannot be misread as a word.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A pairing code is ten symbols of this alphabet (50 bits).
const CODE_LEN: usize = 10;

pub(crate) fn random_bytes(len: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = vec![0u8; len];
    getrandom::fill(&mut bytes)
        .map_err(|_| Error::Invalid("the system random source failed".to_owned()))?;
    Ok(bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn random_hex(len: usize) -> Result<String, Error> {
    Ok(hex(&random_bytes(len)?))
}

pub(crate) fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// A 32-byte hash read back from the database; a row that does not parse compares as
/// zeros, which no real hash equals.
pub(crate) fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks(2).enumerate() {
        bytes[index] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(bytes)
}

pub(crate) fn constant_time_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.ct_eq(right).into()
}

/// Ten Crockford base32 characters from the OS random source, without separators.
pub(crate) fn pairing_code() -> Result<String, Error> {
    // 32 divides 256, so masking a random byte with 31 picks a symbol without bias.
    let bytes = random_bytes(CODE_LEN)?;
    Ok(bytes
        .iter()
        .map(|byte| ALPHABET[(byte & 0x1f) as usize] as char)
        .collect())
}

/// Canonical form of a pairing code: uppercase, hyphens and spaces dropped, O folded to 0
/// and I or L to 1, then exactly ten Crockford base32 symbols. `None` when it cannot be a
/// code, so an unknown code costs no lookup.
pub fn normalize_code(code: &str) -> Option<String> {
    let mut out = String::with_capacity(CODE_LEN);
    for ch in code.chars() {
        if matches!(ch, '-' | ' ') {
            continue;
        }
        let upper = ch.to_ascii_uppercase();
        let folded = match upper {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        };
        if !folded.is_ascii() || !ALPHABET.contains(&(folded as u8)) {
            return None;
        }
        if out.len() == CODE_LEN {
            return None;
        }
        out.push(folded);
    }
    (out.len() == CODE_LEN).then_some(out)
}
