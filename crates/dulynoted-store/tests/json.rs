//! The JSON shape that travels in sync frames and `--json`: camelCase and strict.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{Hlc, Note};

use common::{EPOCH, remote_note};

#[test]
fn note_json_is_camel_case() {
    let note = remote_note("n1", "text", "phone", "peer", EPOCH);
    let json = serde_json::to_value(&note).expect("serialize");
    assert_eq!(
        json,
        serde_json::json!({
            "id": "n1",
            "createdMs": EPOCH,
            "text": "text",
            "deleted": false,
            "origin": "phone",
            "editedMs": EPOCH,
            "edit": {"wallMillis": EPOCH, "counter": 0, "node": "peer"},
            "handledMs": null,
            "handledOutcome": null,
            "handled": {"wallMillis": EPOCH, "counter": 0, "node": "peer"}
        })
    );
}

#[test]
fn a_note_round_trips_through_json() {
    let mut note = remote_note("n1", "text", "phone", "peer", EPOCH);
    note.handled_ms = Some(EPOCH + 5);
    note.handled_outcome = Some("done".to_owned());
    note.handled = Hlc::new(EPOCH + 5, 2, "peer");
    let text = serde_json::to_string(&note).expect("serialize");
    let back: Note = serde_json::from_str(&text).expect("deserialize");
    assert_eq!(back, note);
}

#[test]
fn note_json_rejects_unknown_fields() {
    // deny_unknown_fields: a peer row with a local rev is not silently read.
    let json =
        serde_json::to_value(remote_note("n1", "text", "phone", "peer", EPOCH)).expect("json");
    let mut extra = json.clone();
    extra["rev"] = 3.into();
    assert!(serde_json::from_value::<Note>(extra).is_err());
    let mut missing = json;
    missing.as_object_mut().expect("object").remove("edit");
    assert!(serde_json::from_value::<Note>(missing).is_err());
}

#[test]
fn hlc_json_is_camel_case() {
    let stamp = Hlc::new(EPOCH, 3, "node");
    assert_eq!(
        serde_json::to_value(&stamp).expect("serialize"),
        serde_json::json!({"wallMillis": EPOCH, "counter": 3, "node": "node"})
    );
    let back: Hlc = serde_json::from_value(serde_json::json!({
        "wallMillis": EPOCH,
        "counter": 3,
        "node": "node"
    }))
    .expect("deserialize");
    assert_eq!(back, stamp);
}
