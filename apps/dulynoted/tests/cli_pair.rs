#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `pair` and `device`: the code, the link, the QR code, and the device it creates.

mod cli_support;

use cli_support::{Output, TempDir, create_db, on_db, on_db_env, open, pair_code, serve_lock};
use dulynoted_store::Paired;

fn redeem(db: &std::path::Path, code: &str) -> Option<Paired> {
    open(db)
        .pairing_redeem(code, dulynoted::now_ms())
        .expect("redeem")
}

/// The QR lines between the blank line after the link and the blank line before the code.
fn qr_lines(output: &Output) -> Vec<String> {
    let lines: Vec<&str> = output.stdout.lines().collect();
    let link = lines
        .iter()
        .position(|line| line.starts_with("link "))
        .expect("a link line");
    assert!(lines[link + 1].is_empty(), "a blank line after the link");
    let mut drawing = Vec::new();
    for line in &lines[link + 2..] {
        if line.is_empty() {
            break;
        }
        drawing.push((*line).to_owned());
    }
    drawing
}

#[test]
fn pair_with_a_url_prints_the_link_and_a_qr_code_and_the_code_redeems() {
    let dir = TempDir::new("pair");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);
    let output = on_db(
        &db,
        &["pair", "phone", "--url", "https://notes.example.com/"],
    );
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(output.stderr.is_empty(), "{}", output.stderr);

    let code = pair_code(&output.stdout);
    assert_eq!(code.len(), 11, "{code}");
    assert_eq!(&code[5..6], "-", "{code}");
    assert!(
        code.chars().filter(|character| *character != '-').count() == 10,
        "{code}"
    );

    let link = format!("https://notes.example.com/#pair={code}");
    let device_at = output.stdout.find("device phone").expect("the device line");
    let expires_at = output
        .stdout
        .find("expires in 10 minutes")
        .expect("the expiry line");
    let link_at = output
        .stdout
        .find(&format!("link {link}"))
        .expect("the link line");
    let code_at = output
        .stdout
        .find(&format!("code {code}"))
        .expect("the code line");
    assert!(device_at < expires_at && expires_at < link_at && link_at < code_at);
    assert!(
        output.stdout.contains("if the QR code cannot be scanned"),
        "{}",
        output.stdout
    );

    // Piped stdout is not a terminal: plain half blocks, no ANSI escapes.
    assert!(!output.stdout.contains('\u{1b}'), "{}", output.stdout);
    let drawing = qr_lines(&output);
    assert!(drawing.len() > 8, "{drawing:?}");
    let width = drawing[0].chars().count();
    assert!(width > 8, "{width}");
    assert!(
        drawing[0].chars().all(|character| character == ' '),
        "{drawing:?}"
    );
    for line in &drawing {
        assert_eq!(line.chars().count(), width, "{line:?}");
        assert!(
            line.chars()
                .all(|character| matches!(character, ' ' | '\u{2588}' | '\u{2580}' | '\u{2584}')),
            "{line:?}"
        );
    }
    assert!(
        drawing
            .iter()
            .any(|line| line.chars().any(|character| character != ' ')),
        "{drawing:?}"
    );

    // The code the CLI printed is the code the store can redeem, once.
    let paired = redeem(&db, &code).expect("a live code");
    assert_eq!(paired.device, "phone");
    assert_eq!(paired.credential.len(), 64);
    assert!(redeem(&db, &code).is_none(), "a code works once");
}

#[test]
fn pair_twice_for_one_name_replaces_the_pending_code() {
    let dir = TempDir::new("pair-twice");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);
    let first = on_db(&db, &["pair", "phone"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    let second = on_db(&db, &["pair", "phone"]);
    assert_eq!(second.code, 0, "{}", second.stderr);
    let first_code = pair_code(&first.stdout);
    let second_code = pair_code(&second.stdout);
    assert_ne!(first_code, second_code);

    assert!(redeem(&db, &first_code).is_none(), "the old code is gone");
    assert_eq!(redeem(&db, &second_code).unwrap().device, "phone");
}

#[test]
fn a_paired_device_must_be_revoked_before_pairing_again() {
    let dir = TempDir::new("pair-paired");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);
    let output = on_db(&db, &["pair", "phone"]);
    let code = pair_code(&output.stdout);
    redeem(&db, &code).expect("a live code");

    let again = on_db(&db, &["pair", "phone"]);
    assert_eq!(again.code, 1, "{}", again.stdout);
    assert!(again.stdout.is_empty(), "{}", again.stdout);
    assert!(again.stderr.contains("already paired"), "{}", again.stderr);
    assert!(
        again
            .stderr
            .contains("revoke it first with: dulynoted device revoke phone"),
        "{}",
        again.stderr
    );

    // Revoking frees the name for a new pairing.
    assert_eq!(on_db(&db, &["device", "revoke", "phone"]).code, 0);
    let after = on_db(&db, &["pair", "phone"]);
    assert_eq!(after.code, 0, "{}", after.stderr);
}

#[test]
fn without_a_url_only_the_code_and_an_explanation_of_url() {
    let dir = TempDir::new("pair-nourl");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);
    let output = on_db(&db, &["pair", "phone"]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(output.stdout.contains("device phone"), "{}", output.stdout);
    assert!(
        output.stdout.contains("expires in 10 minutes"),
        "{}",
        output.stdout
    );
    let code = pair_code(&output.stdout);
    assert!(!output.stdout.contains("#pair="), "{}", output.stdout);
    assert!(!output.stdout.contains('\u{1b}'), "{}", output.stdout);
    let explanation = output
        .stdout
        .lines()
        .find(|line| line.contains("--url"))
        .expect("a line explaining --url");
    // The environment names no URL: the flag is the only way to put one in the QR code.
    assert!(!explanation.contains("DULYNOTED_URL"), "{explanation}");
    assert_eq!(redeem(&db, &code).unwrap().device, "phone");
}

#[test]
fn the_url_comes_from_the_flag_only() {
    let dir = TempDir::new("pair-env");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);

    // A stale DULYNOTED_URL in the shell would print a link nobody can reach; it is ignored
    // the same way DULYNOTED_DB is.
    let from_env = on_db_env(
        &db,
        &["pair", "phone"],
        &[("DULYNOTED_URL", "https://env.example.com/")],
    );
    assert_eq!(from_env.code, 0, "{}", from_env.stderr);
    assert!(
        !from_env
            .stdout
            .lines()
            .any(|line| line.starts_with("link ")),
        "{}",
        from_env.stdout
    );
    assert!(!from_env.stdout.contains("#pair="), "{}", from_env.stdout);
    assert!(
        !from_env.stdout.contains('\u{2588}') && !from_env.stdout.contains('\u{2580}'),
        "no QR code either: {}",
        from_env.stdout
    );

    let flagged = on_db(
        &db,
        &["pair", "tablet", "--url", "https://flag.example.com"],
    );
    assert_eq!(flagged.code, 0, "{}", flagged.stderr);
    let code = pair_code(&flagged.stdout);
    assert!(
        flagged
            .stdout
            .contains(&format!("link https://flag.example.com/#pair={code}")),
        "{}",
        flagged.stdout
    );
    assert!(!qr_lines(&flagged).is_empty());
}

#[test]
fn the_ttl_is_printed_and_gates_the_code() {
    let dir = TempDir::new("pair-ttl");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);

    let short = on_db(&db, &["pair", "phone", "--ttl-minutes", "1"]);
    assert_eq!(short.code, 0, "{}", short.stderr);
    assert!(
        short.stdout.contains("expires in 1 minute\n"),
        "{}",
        short.stdout
    );
    let code = pair_code(&short.stdout);
    let later = dulynoted::now_ms() + 61_000;
    assert!(
        open(&db).pairing_redeem(&code, later).unwrap().is_none(),
        "a one-minute code expires"
    );

    let long = on_db(&db, &["pair", "tablet", "--ttl-minutes", "60"]);
    assert!(
        long.stdout.contains("expires in 60 minutes"),
        "{}",
        long.stdout
    );
    let code = pair_code(&long.stdout);
    assert_eq!(redeem(&db, &code).unwrap().device, "tablet");
}

#[test]
fn device_list_and_revoke() {
    let dir = TempDir::new("device");
    let db = dir.db();
    create_db(&db);
    let _lock = serve_lock(&db);

    let empty = on_db(&db, &["device", "list"]);
    assert_eq!(empty.code, 0, "{}", empty.stderr);
    assert!(empty.stdout.is_empty(), "{:?}", empty.stdout);
    let empty_json: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["device", "list", "--json"]).stdout).unwrap();
    assert_eq!(empty_json, serde_json::json!([]));

    let output = on_db(&db, &["pair", "phone"]);
    let code = pair_code(&output.stdout);
    let paired = redeem(&db, &code).expect("a live code");

    let list = on_db(&db, &["device", "list"]);
    assert_eq!(list.code, 0, "{}", list.stderr);
    assert!(list.stdout.contains("phone  created "), "{}", list.stdout);
    assert!(list.stdout.contains("last seen never"), "{}", list.stdout);

    let listed: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["device", "list", "--json"]).stdout).unwrap();
    let devices = listed.as_array().expect("an array of devices");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0]["name"], "phone");
    assert!(devices[0]["createdMs"].as_i64().unwrap() > 0);
    assert!(devices[0]["lastSeenMs"].is_null());

    // A verified request records the last seen time, and the listing shows it.
    let seen = open(&db)
        .device_verify(&paired.credential, dulynoted::now_ms())
        .unwrap()
        .expect("the device");
    assert_eq!(seen.device, "phone");
    let list = on_db(&db, &["device", "list"]);
    assert!(!list.stdout.contains("last seen never"), "{}", list.stdout);

    let revoked = on_db(&db, &["device", "revoke", "phone"]);
    assert_eq!(revoked.code, 0, "{}", revoked.stderr);
    assert_eq!(revoked.stdout.trim(), "revoked phone");
    assert!(
        open(&db)
            .device_verify(&paired.credential, dulynoted::now_ms())
            .unwrap()
            .is_none()
    );

    let missing = on_db(&db, &["device", "revoke", "phone"]);
    assert_eq!(missing.code, 1, "{}", missing.stdout);
    assert!(
        missing.stderr.contains("no such device: phone"),
        "{}",
        missing.stderr
    );
}

/// The incident, in one test: a store that exists but that nothing serves can never redeem
/// a code, so `pair` refuses and leaves no pairing row behind.
#[test]
fn pair_refuses_a_database_nobody_serves_and_writes_no_pairing() {
    let dir = TempDir::new("pair-unserved");
    let db = dir.db();
    create_db(&db);

    let output = on_db(&db, &["pair", "phone"]);
    assert_eq!(output.code, 1, "{}", output.stdout);
    assert!(output.stdout.is_empty(), "{}", output.stdout);
    assert_eq!(output.stderr.lines().count(), 1, "{}", output.stderr);
    assert!(
        output.stderr.contains(&format!("{} (--db)", db.display())),
        "{}",
        output.stderr
    );
    assert!(
        output
            .stderr
            .contains("no dulynoted service is serving this database"),
        "{}",
        output.stderr
    );
    assert!(
        output.stderr.contains("start the service, or pass --db"),
        "{}",
        output.stderr
    );
    assert_eq!(open(&db).pairing_rows().unwrap(), 0, "no pairing row");

    // Under a held lock the same command writes the row.
    {
        let _lock = serve_lock(&db);
        let served = on_db(&db, &["pair", "phone"]);
        assert_eq!(served.code, 0, "{}", served.stderr);
    }
    assert_eq!(open(&db).pairing_rows().unwrap(), 1);
}

#[test]
fn a_bad_url_or_ttl_is_a_usage_error() {
    let dir = TempDir::new("pair-usage");
    let db = dir.db();
    for args in [
        vec!["pair", "phone", "--url", "ftp://example.com"],
        vec!["pair", "phone", "--url", "http://example.com"],
        vec!["pair", "phone", "--url"],
        vec!["pair", "phone", "--ttl-minutes", "0"],
        vec!["pair", "phone", "--ttl-minutes", "61"],
        vec!["pair"],
        // The two origins this machine writes as are not device names.
        vec!["pair", "cli"],
        vec!["pair", "mcp"],
    ] {
        let output = on_db(&db, &args);
        assert_eq!(output.code, 2, "{args:?}: {}", output.stderr);
        assert!(output.stdout.is_empty(), "{args:?}: {}", output.stdout);
        assert!(
            output.stderr.starts_with("dulynoted: "),
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("USAGE:"),
            "{args:?}: {}",
            output.stderr
        );
    }
}
