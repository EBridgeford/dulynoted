//! Pairing codes and device credentials: shape, single use, expiry, replacement, refusal,
//! normalization, verification, the last-seen throttle and what reaches the disk.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{Seen, Store, normalize_code};

use common::{EPOCH, Scratch, database_bytes};

const ALPHABET: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

fn store() -> Store {
    Store::open_in_memory("amd").expect("open")
}

#[test]
fn a_pairing_code_has_the_documented_shape_and_redeems_once() {
    let mut store = store();
    let code = store
        .pairing_create("phone", 600_000, EPOCH)
        .expect("pairing");
    assert_eq!(code.len(), 11, "XXXXX-XXXXX");
    let (head, tail) = code.split_once('-').expect("separator");
    assert_eq!((head.len(), tail.len()), (5, 5));
    assert!(
        code.chars().all(|ch| ch == '-' || ALPHABET.contains(ch)),
        "code {code}"
    );
    let paired = store
        .pairing_redeem(&code, EPOCH)
        .expect("redeem")
        .expect("paired");
    assert_eq!(paired.device, "phone");
    assert_eq!(paired.credential.len(), 64);
    assert!(
        paired
            .credential
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert!(
        store
            .pairing_redeem(&code, EPOCH)
            .expect("redeem")
            .is_none(),
        "single use"
    );
    let devices = store.device_list().expect("list");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].name, "phone");
    assert_eq!(devices[0].created_ms, EPOCH);
    assert_eq!(devices[0].last_seen_ms, None);
}

#[test]
fn a_code_expires_at_its_deadline() {
    let mut store = store();
    let code = store
        .pairing_create("phone", 1_000, EPOCH)
        .expect("pairing");
    assert!(
        store
            .pairing_redeem(&code, EPOCH + 999)
            .expect("redeem")
            .is_some()
    );
    let code = store
        .pairing_create("watch", 1_000, EPOCH + 10)
        .expect("pairing");
    assert!(
        store
            .pairing_redeem(&code, EPOCH + 1_010)
            .expect("redeem")
            .is_none(),
        "expired"
    );
    assert!(
        store
            .device_list()
            .expect("list")
            .iter()
            .all(|device| device.name != "watch")
    );
}

#[test]
fn a_pending_code_is_replaced_but_a_paired_device_is_refused() {
    let mut store = store();
    let first = store
        .pairing_create("phone", 600_000, EPOCH)
        .expect("pairing");
    let second = store
        .pairing_create("phone", 600_000, EPOCH + 1)
        .expect("pairing");
    assert_ne!(first, second);
    assert!(
        store
            .pairing_redeem(&first, EPOCH + 2)
            .expect("redeem")
            .is_none(),
        "replaced"
    );
    assert!(
        store
            .pairing_redeem(&second, EPOCH + 2)
            .expect("redeem")
            .is_some()
    );
    assert!(
        store.pairing_create("phone", 600_000, EPOCH + 3).is_err(),
        "already paired"
    );
}

#[test]
fn pairing_refuses_an_invalid_device_name() {
    let mut store = store();
    assert!(store.pairing_create("", 600_000, EPOCH).is_err());
    assert!(store.pairing_create("two words", 600_000, EPOCH).is_err());
}

#[test]
fn normalize_code_folds_case_separators_and_confusable_letters() {
    assert_eq!(normalize_code("abcde-fghjk").as_deref(), Some("ABCDEFGHJK"));
    assert_eq!(normalize_code("ABCDE FGHJK").as_deref(), Some("ABCDEFGHJK"));
    assert_eq!(normalize_code("ABCDEFGHJK").as_deref(), Some("ABCDEFGHJK"));
    assert_eq!(normalize_code("OIL01L2345").as_deref(), Some("0110112345"));
    assert_eq!(
        normalize_code("oil-01l-2345").as_deref(),
        Some("0110112345")
    );
    assert_eq!(normalize_code(""), None);
    assert_eq!(normalize_code("SHORT"), None);
    assert_eq!(normalize_code("ABCDEFGHJ"), None, "nine symbols");
    assert_eq!(normalize_code("ABCDEFGHJKL"), None, "eleven symbols");
    assert_eq!(
        normalize_code("ABCDEFGHJU"),
        None,
        "U is not in the alphabet"
    );
    assert_eq!(normalize_code("ABCDEFGHJ!"), None);
}

#[test]
fn a_typed_code_redeems_with_lowercase_spaces_and_confusables() {
    let mut store = store();
    let code = store
        .pairing_create("phone", 600_000, EPOCH)
        .expect("pairing");
    let typed: String = code
        .chars()
        .map(|ch| match ch {
            '0' => 'O',
            '1' => 'l',
            '-' => ' ',
            other => other.to_ascii_lowercase(),
        })
        .collect();
    let paired = store
        .pairing_redeem(&typed, EPOCH)
        .expect("redeem")
        .expect("paired");
    assert_eq!(paired.device, "phone");
}

#[test]
fn a_wrong_code_redeems_nothing() {
    let mut store = store();
    assert!(
        store
            .pairing_redeem("ABCDE-FGHJK", EPOCH)
            .expect("redeem")
            .is_none()
    );
    let code = store
        .pairing_create("phone", 600_000, EPOCH)
        .expect("pairing");
    let mut wrong = code.clone();
    wrong.replace_range(..1, if code.starts_with('0') { "1" } else { "0" });
    assert!(
        store
            .pairing_redeem(&wrong, EPOCH)
            .expect("redeem")
            .is_none()
    );
    assert!(store.device_list().expect("list").is_empty());
}

#[test]
fn verify_refreshes_last_seen_at_most_hourly() {
    let mut store = store();
    let code = store
        .pairing_create("phone", 600_000, EPOCH)
        .expect("pairing");
    let paired = store
        .pairing_redeem(&code, EPOCH)
        .expect("redeem")
        .expect("paired");
    let same = Seen {
        device: "phone".to_owned(),
        refreshed: true,
    };
    assert_eq!(
        store
            .device_verify(&paired.credential, EPOCH)
            .expect("verify"),
        Some(same)
    );
    assert_eq!(
        store
            .device_verify(&paired.credential, EPOCH + 1_000)
            .expect("verify"),
        Some(Seen {
            device: "phone".to_owned(),
            refreshed: false
        })
    );
    // The throttle boundary is exclusive: a full hour exactly is not stale yet.
    assert_eq!(
        store
            .device_verify(&paired.credential, EPOCH + 3_600_000)
            .expect("verify"),
        Some(Seen {
            device: "phone".to_owned(),
            refreshed: false
        })
    );
    assert_eq!(
        store
            .device_verify(&paired.credential, EPOCH + 3_600_001)
            .expect("verify"),
        Some(Seen {
            device: "phone".to_owned(),
            refreshed: true
        })
    );
    assert_eq!(
        store.device_list().expect("list")[0].last_seen_ms,
        Some(EPOCH + 3_600_001)
    );
    assert_eq!(
        store.device_verify("nonsense", EPOCH).expect("verify"),
        None
    );
    assert_eq!(store.device_verify("", EPOCH).expect("verify"), None);
    // A valid-looking but wrong credential is not a device.
    let rotated = "0".repeat(64);
    assert_eq!(store.device_verify(&rotated, EPOCH).expect("verify"), None);
}

#[test]
fn revoke_removes_the_device_and_only_reports_a_change_once() {
    let mut store = store();
    let code = store
        .pairing_create("phone", 600_000, EPOCH)
        .expect("pairing");
    let paired = store
        .pairing_redeem(&code, EPOCH)
        .expect("redeem")
        .expect("paired");
    assert!(store.device_revoke("phone").expect("revoke"));
    assert!(
        !store.device_revoke("phone").expect("revoke"),
        "second revoke is a no-op"
    );
    assert!(store.device_list().expect("list").is_empty());
    assert_eq!(
        store
            .device_verify(&paired.credential, EPOCH)
            .expect("verify"),
        None
    );
    // The name is free again once the device is gone.
    assert!(store.pairing_create("phone", 600_000, EPOCH + 1).is_ok());
}

#[test]
fn codes_and_credentials_are_never_stored_in_clear() {
    let scratch = Scratch::new("secrets");
    let db = scratch.db();
    let (code, credential) = {
        let mut store = Store::open(&db, Some("amd")).expect("open");
        let code = store
            .pairing_create("phone", 600_000, EPOCH)
            .expect("pairing");
        let paired = store
            .pairing_redeem(&code, EPOCH)
            .expect("redeem")
            .expect("paired");
        (code, paired.credential)
    };
    let bytes = database_bytes(&db);
    let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
    assert!(
        !contains(code.as_bytes()),
        "the pairing code must not be written"
    );
    let compact: String = code.chars().filter(|ch| *ch != '-').collect();
    assert!(
        !contains(compact.as_bytes()),
        "the compact code must not be written"
    );
    assert!(
        !contains(credential.as_bytes()),
        "the credential must not be written"
    );
    // The credential's digest is what the store keeps.
    let hash: String = {
        use sha2::Digest;
        sha2::Sha256::digest(credential.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    assert!(
        contains(hash.as_bytes()),
        "the sha256 hex of the credential should be stored"
    );
}

#[test]
fn pairing_refuses_the_names_this_machine_writes_as() {
    let mut store = store();
    for name in ["cli", "mcp"] {
        let error = store
            .pairing_create(name, 600_000, EPOCH)
            .expect_err("a reserved name");
        assert!(error.to_string().contains("reserved"), "{error}");
    }
    assert!(store.device_list().expect("list").is_empty());
    // The rule is exact: only those two names are taken.
    assert!(store.pairing_create("cli2", 600_000, EPOCH).is_ok());
}
