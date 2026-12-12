//! Where the database path comes from: every branch of the pure resolver, and the lock that
//! says whether a service is holding a database.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use dulynoted_store::{Error, Location, ServeLock, Source, resolve, served};

fn os(text: &str) -> Option<OsString> {
    Some(OsString::from(text))
}

#[test]
fn the_flag_is_used_and_says_so() {
    let location = resolve(
        Some(PathBuf::from("/tmp/flag.db")),
        Some("/var/lib/dulynoted/notes.db"),
        os("/tmp/xdg"),
        os("/tmp/home"),
    )
    .unwrap();
    assert_eq!(location.path, PathBuf::from("/tmp/flag.db"));
    assert_eq!(location.source, Source::Flag);
    assert_eq!(location.describe(), "/tmp/flag.db (--db)");
    assert_eq!(location.source.key(), "flag");
}

#[test]
fn the_built_in_default_wins_over_the_environment() {
    // A build with a default never looks at XDG_DATA_HOME, HOME or anything else: that is
    // the whole point, because the service and a shell must resolve one path.
    for (xdg, home) in [
        (os("/tmp/xdg"), os("/tmp/home")),
        (None, os("/tmp/home")),
        (os("/tmp/xdg"), None),
        (None, None),
        (os(""), os("")),
    ] {
        let location = resolve(None, Some("/var/lib/dulynoted/notes.db"), xdg, home).unwrap();
        assert_eq!(location.path, PathBuf::from("/var/lib/dulynoted/notes.db"));
        assert_eq!(location.source, Source::BuiltIn);
        assert_eq!(
            location.describe(),
            "/var/lib/dulynoted/notes.db (this build's default)"
        );
        assert_eq!(location.source.key(), "built-in");
    }
}

#[test]
fn without_a_build_default_the_per_user_directory_is_used() {
    let from_xdg = resolve(None, None, os("/tmp/data"), os("/tmp/home")).unwrap();
    assert_eq!(from_xdg.path, PathBuf::from("/tmp/data/dulynoted/notes.db"));
    assert_eq!(from_xdg.source, Source::UserDefault);
    assert_eq!(from_xdg.source.key(), "user-default");

    // An empty XDG_DATA_HOME is not a directory: fall through to HOME.
    let from_home = resolve(None, None, os(""), os("/tmp/home")).unwrap();
    assert_eq!(
        from_home.path,
        PathBuf::from("/tmp/home/.local/share/dulynoted/notes.db")
    );
    assert_eq!(from_home.source, Source::UserDefault);

    // An empty build default is the same as none.
    let empty_build = resolve(None, Some(""), os("/tmp/data"), None).unwrap();
    assert_eq!(
        empty_build.path,
        PathBuf::from("/tmp/data/dulynoted/notes.db")
    );
    assert_eq!(empty_build.source, Source::UserDefault);
}

#[test]
fn with_no_flag_no_build_default_and_no_home_it_refuses() {
    for (xdg, home) in [(None, None), (os(""), os(""))] {
        let error = resolve(None, None, xdg, home).unwrap_err();
        assert!(matches!(error, Error::NoDatabase), "{error}");
        assert_eq!(error.to_string(), "no database: pass --db PATH");
    }
}

#[test]
fn the_missing_sentence_names_the_path_and_the_source() {
    let location = Location::new("/tmp/x/notes.db", Source::UserDefault);
    let sentence = location.missing();
    assert!(
        sentence.starts_with("/tmp/x/notes.db (the per-user default): the database file does not exist (nothing was created)"),
        "{sentence}"
    );
    assert!(sentence.contains("run: dulynoted init"), "{sentence}");
    assert!(
        !sentence.contains("\n"),
        "the sentence is one line: {sentence}"
    );
}

#[test]
fn served_reports_whether_a_lock_is_held() {
    let dir = std::env::temp_dir().join(format!(
        "dulynoted-location-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db: PathBuf = dir.join("notes.db");

    assert!(!served(&db).unwrap(), "nothing holds the lock yet");
    let lock = ServeLock::acquire(&db).unwrap();
    assert!(served(&db).unwrap(), "a held lock is a served store");

    // The probe must not keep the lock: taking it again right after still finds it held.
    assert!(served(&db).unwrap());
    let busy = ServeLock::acquire(&db).unwrap_err();
    assert!(
        busy.to_string()
            .ends_with(": another dulynoted serve already has this database"),
        "{busy}"
    );

    drop(lock);
    assert!(!served(&db).unwrap(), "the lock goes with the holder");
    // The file stays, empty and 0600: deleting it would let a second service take a fresh one
    // while the first still held the old.
    let lock_path = dulynoted_store::lock_path(&db);
    assert!(lock_path.is_file(), "{}", lock_path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn the_lock_lives_beside_the_database() {
    assert_eq!(
        dulynoted_store::lock_path(Path::new("/tmp/x/notes.db")),
        Path::new("/tmp/x/serve.lock")
    );
    assert_eq!(
        dulynoted_store::lock_path(Path::new("notes.db")),
        Path::new("./serve.lock")
    );
}
