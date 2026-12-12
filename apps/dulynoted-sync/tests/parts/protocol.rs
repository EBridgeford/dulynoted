//! The frame layer on its own: round trip, the documented JSON shape, the 4 MiB cap,
//! `deny_unknown_fields` and the absent version field.
use dulynoted_sync::protocol::{self, Done, Hello, MAX_FRAME, Message, PAGE, Page};
use tokio::io::AsyncWriteExt;

use crate::support::note;

/// Write one raw frame body as it would arrive off the wire.
async fn write_raw<W: tokio::io::AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) {
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await
        .expect("length");
    writer.write_all(payload).await.expect("payload");
    writer.flush().await.expect("flush");
}

#[tokio::test]
async fn frames_round_trip_in_order() {
    let messages = vec![
        Message::Hello(Hello {
            node: "amd".to_owned(),
            after: 3,
        }),
        Message::Page(Page {
            rows: vec![note("X", "hello")],
            cursor: 7,
        }),
        Message::Done(Done {
            done: true,
            cursor: 9,
            after: Some(3),
        }),
        Message::Done(Done {
            done: true,
            cursor: 11,
            after: None,
        }),
    ];
    let (mut left, mut right) = tokio::io::duplex(1 << 16);
    let writer = async {
        for message in &messages {
            protocol::write_message(&mut left, message)
                .await
                .expect("write");
        }
    };
    let reader = async {
        let mut read = Vec::new();
        for _ in 0..messages.len() {
            read.push(protocol::read_message(&mut right).await.expect("read"));
        }
        read
    };
    let ((), read) = tokio::join!(writer, reader);
    assert_eq!(read, messages);
}

#[test]
fn the_wire_shape_is_the_one_the_contract_names() {
    let hello = serde_json::to_string(&Message::Hello(Hello {
        node: "amd".to_owned(),
        after: 3,
    }))
    .expect("json");
    assert_eq!(hello, r#"{"node":"amd","after":3}"#);
    let done = serde_json::to_string(&Message::Done(Done {
        done: true,
        cursor: 9,
        after: None,
    }))
    .expect("json");
    assert_eq!(done, r#"{"done":true,"cursor":9}"#);
    let page = serde_json::to_string(&Message::Page(Page {
        rows: Vec::new(),
        cursor: 2,
    }))
    .expect("json");
    assert_eq!(page, r#"{"rows":[],"cursor":2}"#);
    // No frame carries a version: the two machines are built from the same commit.
    assert!(!hello.contains("version") && !done.contains("version") && !page.contains("version"));
}

#[tokio::test]
async fn an_oversize_frame_is_refused_before_the_payload_is_read() {
    let (mut left, mut right) = tokio::io::duplex(64);
    let length = (MAX_FRAME as u32 + 1).to_be_bytes();
    left.write_all(&length).await.expect("length");
    match protocol::read_message(&mut right).await {
        Err(protocol::Error::TooLarge(len)) => assert_eq!(len, MAX_FRAME + 1),
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[tokio::test]
async fn an_unknown_key_is_rejected() {
    let (mut left, mut right) = tokio::io::duplex(4096);
    write_raw(&mut left, br#"{"node":"amd","after":0,"surprise":1}"#).await;
    assert!(matches!(
        protocol::read_message(&mut right).await,
        Err(protocol::Error::Json(_))
    ));

    let (mut left, mut right) = tokio::io::duplex(4096);
    write_raw(&mut left, br#"{"rows":[],"cursor":0,"door":"back"}"#).await;
    assert!(matches!(
        protocol::read_message(&mut right).await,
        Err(protocol::Error::Json(_))
    ));

    // A `done` that does not say done is not the end of a direction.
    let (mut left, mut right) = tokio::io::duplex(4096);
    write_raw(&mut left, br#"{"done":false,"cursor":0}"#).await;
    assert!(matches!(
        protocol::read_message(&mut right).await,
        Err(protocol::Error::Invalid(_))
    ));
}

/// The contract gives a page 200 rows and the reader enforces it: one frame must not hand
/// thousands of rows to a single merge.
#[tokio::test]
async fn a_page_larger_than_two_hundred_rows_is_a_protocol_error() {
    let rows: Vec<_> = (0..PAGE)
        .map(|index| note(&format!("n{index}"), "text"))
        .collect();
    let payload = serde_json::to_vec(&Message::Page(Page {
        rows,
        cursor: PAGE as i64,
    }))
    .expect("json");
    let (mut left, mut right) = tokio::io::duplex(1 << 20);
    write_raw(&mut left, &payload).await;
    match protocol::read_message(&mut right).await {
        Ok(Message::Page(page)) => assert_eq!(page.rows.len(), PAGE),
        other => panic!("a full page must be accepted, got {other:?}"),
    }

    let rows: Vec<_> = (0..=PAGE)
        .map(|index| note(&format!("n{index}"), "text"))
        .collect();
    let payload = serde_json::to_vec(&Message::Page(Page { rows, cursor: 1 })).expect("json");
    let (mut left, mut right) = tokio::io::duplex(1 << 20);
    write_raw(&mut left, &payload).await;
    match protocol::read_message(&mut right).await {
        Err(protocol::Error::Invalid(what)) => assert!(what.contains("200"), "{what}"),
        other => panic!("expected Invalid, got {other:?}"),
    }
}
