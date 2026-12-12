#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Tear properties for the MCP surface: no line of input can panic the server or produce
//! more than one valid JSON answer, a request with an id always answers that id, and a
//! random sequence of tool calls leaves the store exactly as a small model says it should.

mod mcp_support;

use std::collections::BTreeMap;

use dulynoted::mcp::{Level, PROTOCOL_VERSION, handle_line};
use mcp_support::{Memory, meta};
use serde_json::{Map, Value, json};
use tear_pbt::prelude::*;

/// The level that offers every tool.
const ALL: Level = Level::All;

/// The fixed clock every property runs on.
const NOW: i64 = mcp_support::NOW;

/// Feeds one line and asserts the answer is at most one valid JSON-RPC message.
fn answer(line: &str) -> Option<Value> {
    let mut backend = Memory::new();
    let out = handle_line(line, &mut backend, ALL, NOW)?;
    assert!(!out.contains('\n'), "two lines in one answer: {out:?}");
    let value: Value = serde_json::from_str(&out)
        .unwrap_or_else(|error| panic!("not one JSON message ({error}): {out:?}"));
    assert_eq!(value["jsonrpc"], "2.0", "not JSON-RPC 2.0: {out}");
    assert!(
        value.get("result").is_some() != value.get("error").is_some(),
        "exactly one of result and error: {out}"
    );
    Some(value)
}

#[test]
fn handle_line_answers_at_most_one_valid_line() {
    property(gens::string(), |_cx, line| {
        let _ = answer(&line);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn arbitrary_bytes_never_panic_the_server() {
    property(gens::vec(gens::u8_range(0..=255), 0..=64), |_cx, bytes| {
        // A line of input is text, so invalid UTF-8 reaches the parser lossily converted.
        let line = String::from_utf8_lossy(&bytes).into_owned();
        let _ = answer(&line);
    })
    .failure_dir("none")
    .check();
}

/// An arbitrary JSON value, nested at most two deep.
fn value_gen() -> Gen<Value> {
    gens::recursive(
        gens::one_of([
            gens::constant(Value::Null),
            gens::bool().map(Value::Bool),
            gens::i64_range(-1_000..=1_000).map(Value::from),
            gens::string().max_len(12).map(Value::String),
        ]),
        |inner: Gen<Value>| -> Gen<Value> {
            gens::one_of([
                gens::vec(inner.clone(), 0..=3).map(Value::Array),
                gens::vec(
                    gens::tuple((gens::string().max_len(8), inner.clone())),
                    0..=3,
                )
                .map(|pairs| Value::Object(pairs.into_iter().collect())),
            ])
        },
    )
    .max_depth(2)
}

/// Its `_meta` block with the given revision in it.
fn meta_naming(revision: &str) -> Value {
    json!({"io.modelcontextprotocol/protocolVersion": revision})
}

/// A request-shaped message: sometimes valid, sometimes missing or spoiling a part,
/// including the `_meta` revision a stateless client must carry.
fn request_gen() -> Gen<Value> {
    gens::tuple((
        gens::option(gens::one_of([
            gens::i64_range(0..=10).map(Value::from),
            gens::string().max_len(8).map(Value::String),
            gens::constant(Value::Null),
        ])),
        gens::option(gens::constant_from(["2.0", "1.0", ""])),
        gens::constant_from([
            "ping",
            "tools/list",
            "initialize",
            "tools/call",
            "server/discover",
            "notifications/initialized",
            "nope",
        ]),
        value_gen(),
        gens::option(gens::constant_from([
            PROTOCOL_VERSION,
            "2025-11-25",
            "2025-06-18",
            "",
        ])),
    ))
    .map(|(id, version, method, params, revision)| {
        let mut object = Map::new();
        if let Some(version) = version {
            object.insert("jsonrpc".to_owned(), Value::from(version));
        }
        if let Some(id) = id {
            object.insert("id".to_owned(), id);
        }
        object.insert("method".to_owned(), Value::from(method));
        let params = match (params, revision) {
            (Value::Object(mut fields), Some(revision)) => {
                fields.insert("_meta".to_owned(), meta_naming(revision));
                Value::Object(fields)
            }
            (params, _) => params,
        };
        object.insert("params".to_owned(), params);
        Value::Object(object)
    })
}

#[test]
fn arbitrary_messages_get_a_consistent_answer() {
    property(
        gens::one_of([value_gen(), request_gen()]),
        |_cx, message| {
            let text = serde_json::to_string(&message).unwrap();
            let Some(answer) = answer(&text) else {
                return;
            };
            if let Value::Object(object) = &message
                && object.contains_key("id")
                && object.get("method").and_then(Value::as_str).is_some()
            {
                assert_eq!(
                    answer.get("id"),
                    object.get("id"),
                    "the answer must echo the request id: {answer}"
                );
            }
        },
    )
    .failure_dir("none")
    .check();
}

/// Valid request lines cut at an arbitrary character, as a broken pipe or a truncated write
/// would deliver them.
fn truncated_gen() -> Gen<String> {
    const VALID: [&str; 4] = [
        r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
        r#"{"jsonrpc":"2.0","id":"7","method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"notes_list","arguments":{"status":"all"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"2026-07-28"}}"#,
    ];
    gens::tuple((gens::constant_from(VALID), gens::u8_range(0..=200))).map(|(line, cut)| match line
        .char_indices()
        .nth(usize::from(cut))
    {
        Some((index, _)) => line[..index].to_owned(),
        None => line.to_owned(),
    })
}

#[test]
fn truncated_requests_never_panic_the_server() {
    property(truncated_gen(), |_cx, line| {
        let _ = answer(&line);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn a_wrong_revision_never_runs_a_tool() {
    let methods = gens::constant_from([
        "tools/call",
        "tools/list",
        "server/discover",
        "ping",
        "nope",
    ]);
    property(
        gens::tuple((
            gens::string()
                .max_len(12)
                .filter(|revision| revision != PROTOCOL_VERSION),
            methods,
            value_gen(),
        )),
        |_cx, (revision, method, arguments)| {
            let params = if method == "tools/call" {
                json!({"name": "notes_add", "arguments": arguments, "_meta": meta_naming(&revision)})
            } else {
                json!({"_meta": meta_naming(&revision)})
            };
            let message = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
            let mut backend = Memory::new();
            let out = handle_line(&serde_json::to_string(&message).unwrap(), &mut backend, ALL, NOW)
                .expect("the request is answered");
            let answer: Value = serde_json::from_str(&out).unwrap();
            assert!(answer.get("result").is_none(), "{revision:?}: {out}");
            assert_eq!(answer["error"]["code"], -32022, "{revision:?}: {out}");
            assert_eq!(
                backend.store.head_rev().unwrap(),
                0,
                "a refused revision wrote"
            );
        },
    )
    .failure_dir("none")
    .check();
}

/// What the model says one note is.
#[derive(Clone, Debug, Default)]
struct ModelNote {
    text: String,
    deleted: bool,
    /// The first outcome a mark recorded; never overwritten.
    outcome: Option<String>,
}

/// One operation of the generated sequence.
#[derive(Clone, Debug)]
enum Op {
    Add { id: Option<String>, text: String },
    Edit { id: String, text: String },
    Delete { id: String },
    Handle { id: String, outcome: String },
    Unhandle { id: String },
}

fn id_gen() -> Gen<String> {
    gens::constant_from(["n1", "n2", "n3", "n4"]).map(str::to_owned)
}

fn text_gen() -> Gen<String> {
    gens::constant_from(["a", "bb", "cé", "two words"]).map(str::to_owned)
}

fn op_gen() -> Gen<Op> {
    let outcome = gens::constant_from(["done", "sent the reply"]).map(str::to_owned);
    gens::tuple((
        gens::u8_range(0..=4),
        id_gen(),
        text_gen(),
        outcome,
        // An add may name an id or take a generated one.
        gens::option(gens::constant_from(["n1", "n4"]).map(str::to_owned)),
    ))
    .map(|(kind, id, text, outcome, given)| match kind {
        0 => Op::Add { id: given, text },
        1 => Op::Edit { id, text },
        2 => Op::Delete { id },
        3 => Op::Handle { id, outcome },
        _ => Op::Unhandle { id },
    })
}

/// Runs one tool call at `now_ms` and returns the whole answer.
fn call_at(backend: &mut Memory, name: &str, arguments: Value, now_ms: i64) -> Value {
    let message = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments, "_meta": meta()},
    });
    let out = handle_line(
        &serde_json::to_string(&message).unwrap(),
        backend,
        ALL,
        now_ms,
    )
    .expect("a call is answered");
    serde_json::from_str(&out).expect("the answer is one JSON message")
}

/// The tools/call outcome: a structured value, a refusal sentence, or a rejection.
#[derive(Debug)]
enum Answer {
    Done(Value),
    Refused(String),
    Rejected(i64, String),
}

fn answer_of(answer: &Value) -> Answer {
    if let Some(error) = answer.get("error") {
        return Answer::Rejected(
            error["code"].as_i64().unwrap_or_default(),
            error["message"].as_str().unwrap_or_default().to_owned(),
        );
    }
    let result = &answer["result"];
    if result["isError"] == true {
        Answer::Refused(result["content"][0]["text"].as_str().unwrap().to_owned())
    } else {
        Answer::Done(result["structuredContent"].clone())
    }
}

/// No generated call may be a protocol error: the arguments are always well formed.
fn assert_not_rejected(answer: &Answer) {
    if let Answer::Rejected(code, message) = answer {
        assert_eq!(*code, -32602, "an unexpected rejection: {message}");
        panic!("a well formed call was rejected: {message}");
    }
}

/// Applies one operation through the tool surface, asserting each answer against the model
/// and updating it.
fn run(backend: &mut Memory, model: &mut BTreeMap<String, ModelNote>, op: &Op, now_ms: i64) {
    match op {
        Op::Add { id, text } => {
            let mut arguments = json!({"text": text});
            if let Some(id) = id {
                arguments["id"] = json!(id);
            }
            let answer = answer_of(&call_at(backend, "notes_add", arguments, now_ms));
            assert_not_rejected(&answer);
            let Answer::Done(done) = answer else {
                panic!("an add with {id:?} {text:?} failed: not a structured answer");
            };
            let stored = done["id"].as_str().unwrap().to_owned();
            let kind = done["result"].as_str().unwrap();
            match (id, model.get(&stored).cloned()) {
                (Some(_), Some(note)) if !note.deleted && note.text == *text => {
                    assert_eq!(kind, "unchanged", "{stored} {text:?}");
                    model.insert(stored, note);
                }
                (Some(_), Some(mut note)) => {
                    assert_eq!(kind, "edited", "{stored} {text:?}");
                    note.text = text.clone();
                    note.deleted = false;
                    model.insert(stored, note);
                }
                (Some(_), None) | (None, None) => {
                    assert_eq!(kind, "created", "{stored} {text:?}");
                    let note = ModelNote {
                        text: text.clone(),
                        deleted: false,
                        outcome: None,
                    };
                    assert!(
                        model.insert(stored.clone(), note).is_none(),
                        "a generated id {stored} was already in the model"
                    );
                }
                (None, Some(_)) => panic!("a generated id {stored} collided with a stored note"),
            }
        }
        Op::Edit { id, text } => {
            let answer = answer_of(&call_at(
                backend,
                "notes_edit",
                json!({"id": id, "text": text}),
                now_ms,
            ));
            assert_not_rejected(&answer);
            match (answer, model.get(id).cloned()) {
                (Answer::Done(done), Some(mut note)) if !note.deleted => {
                    let kind = done["result"].as_str().unwrap();
                    let expected = if note.text == *text {
                        "unchanged"
                    } else {
                        "edited"
                    };
                    assert_eq!(kind, expected, "{id} {text:?}");
                    note.text = text.clone();
                    model.insert(id.clone(), note);
                }
                (Answer::Refused(sentence), None) => assert_eq!(sentence, "No such note.", "{id}"),
                (Answer::Refused(sentence), Some(note)) => {
                    assert!(note.deleted, "{id} was live");
                    assert_eq!(sentence, "No such note.", "{id}");
                }
                (other, _) => panic!("an edit of {id} {text:?} was not handled: {other:?}"),
            }
        }
        Op::Delete { id } => {
            let answer = answer_of(&call_at(backend, "notes_delete", json!({"id": id}), now_ms));
            assert_not_rejected(&answer);
            match (answer, model.get(id).cloned()) {
                (Answer::Done(done), Some(mut note)) => {
                    let kind = done["result"].as_str().unwrap();
                    let expected = if note.deleted { "unchanged" } else { "deleted" };
                    assert_eq!(kind, expected, "{id}");
                    note.deleted = true;
                    note.text = String::new();
                    model.insert(id.clone(), note);
                }
                (Answer::Refused(sentence), None) => assert_eq!(sentence, "No such note.", "{id}"),
                (other, _) => panic!("a delete of {id} was not handled: {other:?}"),
            }
        }
        Op::Handle { id, outcome } => {
            let answer = answer_of(&call_at(
                backend,
                "notes_mark_handled",
                json!({"id": id, "outcome": outcome}),
                now_ms,
            ));
            assert_not_rejected(&answer);
            match (answer, model.get(id).cloned()) {
                (Answer::Done(done), Some(mut note)) if !note.deleted => {
                    let expected = note.outcome.is_none();
                    assert_eq!(done["changed"], json!(expected), "{id}");
                    assert_eq!(done["handled"], json!(true), "{id}");
                    if expected {
                        note.outcome = Some(outcome.clone());
                    }
                    model.insert(id.clone(), note);
                }
                (Answer::Refused(sentence), None) => assert_eq!(sentence, "No such note.", "{id}"),
                (Answer::Refused(sentence), Some(note)) => {
                    assert!(note.deleted, "{id} was live");
                    assert_eq!(sentence, "No such note.", "{id}");
                }
                (other, _) => panic!("a mark of {id} was not handled: {other:?}"),
            }
        }
        Op::Unhandle { id } => {
            let answer = answer_of(&call_at(
                backend,
                "notes_unhandle",
                json!({"id": id}),
                now_ms,
            ));
            assert_not_rejected(&answer);
            match (answer, model.get(id).cloned()) {
                (Answer::Done(done), Some(mut note)) if !note.deleted => {
                    let expected = note.outcome.is_some();
                    assert_eq!(done["changed"], json!(expected), "{id}");
                    assert_eq!(done["handled"], json!(false), "{id}");
                    note.outcome = None;
                    model.insert(id.clone(), note);
                }
                (Answer::Refused(sentence), None) => assert_eq!(sentence, "No such note.", "{id}"),
                (Answer::Refused(sentence), Some(note)) => {
                    assert!(note.deleted, "{id} was live");
                    assert_eq!(sentence, "No such note.", "{id}");
                }
                (other, _) => panic!("an unhandle of {id} was not handled: {other:?}"),
            }
        }
    }
}

/// Reads the whole store back and asserts it equals the model.
fn check(backend: &Memory, model: &BTreeMap<String, ModelNote>) {
    let (rows, _) = backend
        .store
        .changes_since(0, 10_000)
        .expect("the feed reads");
    assert_eq!(
        rows.len(),
        model.len(),
        "the store holds {} rows, the model {}",
        rows.len(),
        model.len()
    );
    for row in &rows {
        let note = &row.note;
        let Some(expected) = model.get(&note.id) else {
            panic!("the store holds {} which the model does not", note.id);
        };
        assert_eq!(note.deleted, expected.deleted, "{} deleted", note.id);
        assert_eq!(note.text, expected.text, "{} text", note.id);
        assert_eq!(
            note.handled_outcome, expected.outcome,
            "{} handled outcome",
            note.id
        );
        assert_eq!(
            note.handled_ms.is_some(),
            expected.outcome.is_some(),
            "{} handled",
            note.id
        );
        assert_eq!(note.origin, "mcp", "{} origin", note.id);
    }
}

#[test]
fn tool_sequences_keep_the_store_equal_to_a_small_model() {
    property(gens::vec(op_gen(), 0..=12), |_cx, ops| {
        let mut backend = Memory::new();
        let mut model: BTreeMap<String, ModelNote> = BTreeMap::new();
        for (index, op) in ops.iter().enumerate() {
            let now_ms = NOW + index as i64 * 1_000;
            run(&mut backend, &mut model, op, now_ms);
            check(&backend, &model);
        }
    })
    .failure_dir("none")
    .check();
}
