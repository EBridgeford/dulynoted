//! Shared plumbing for the MCP tests: an in-memory backend, request builders, and the
//! helpers that turn one message into the single answer line the server must produce.

#![allow(dead_code)]

use dulynoted::mcp::{Backend, Level, PROTOCOL_VERSION, handle_line};
use dulynoted_store::{Put, Store};
use serde_json::{Value, json};

/// The fixed clock the tests hand the server: 2025-12-12T10:00:00Z.
pub const NOW: i64 = 1_765_533_600_000;

/// One minute, so seeded notes order by their creation time.
pub const MINUTE: i64 = 60_000;

/// An in-memory store behind the tool surface, so nothing touches a file.
pub struct Memory {
    pub store: Store,
}

impl Memory {
    pub fn new() -> Memory {
        Memory {
            store: Store::open_in_memory("test-node").expect("an in-memory store opens"),
        }
    }
}

impl Backend for Memory {
    fn with_store(
        &mut self,
        call: &mut dyn FnMut(&mut Store) -> Result<Value, String>,
    ) -> Result<Value, String> {
        call(&mut self.store)
    }
}

/// Stores one note straight through the store, as another process would.
pub fn seed(backend: &mut Memory, id: &str, text: &str, created_ms: i64) -> Put {
    backend
        .store
        .put(id, text, created_ms, "cli", created_ms)
        .expect("the store takes the note")
}

/// The `params._meta` block a real client sends: the one revision, its identity and its
/// capabilities.
pub fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientInfo": {"name": "opencode", "version": "2.5.0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// The `_meta` block naming an arbitrary revision, for the refusal tests.
pub fn meta_naming(revision: &str) -> Value {
    json!({"io.modelcontextprotocol/protocolVersion": revision})
}

/// `params` with the client `_meta` block added, when it is an object.
pub fn with_meta(params: Value) -> Value {
    match params {
        Value::Object(mut fields) => {
            fields.insert("_meta".to_owned(), meta());
            Value::Object(fields)
        }
        other => other,
    }
}

/// One request message carrying the client `_meta` block.
pub fn request(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": with_meta(params)})
}

/// Feeds one message and parses its single answer, if it has one.
pub fn answer_of(backend: &mut Memory, level: Level, message: Value) -> Option<Value> {
    answer_line(
        backend,
        level,
        &serde_json::to_string(&message).expect("the message serialises"),
    )
}

/// Feeds one raw line and parses its single answer, asserting it is one valid JSON message.
pub fn answer_line(backend: &mut Memory, level: Level, line: &str) -> Option<Value> {
    let out = handle_line(line, backend, level, NOW)?;
    assert!(!out.contains('\n'), "an answer embeds a newline: {out:?}");
    let value: Value = serde_json::from_str(&out)
        .unwrap_or_else(|error| panic!("the answer is not one JSON message ({error}): {out:?}"));
    assert_eq!(value["jsonrpc"], "2.0", "not a JSON-RPC answer: {out}");
    Some(value)
}

/// One request that must be answered.
pub fn ask(backend: &mut Memory, level: Level, id: Value, method: &str, params: Value) -> Value {
    answer_of(backend, level, request(id, method, params)).expect("a request is always answered")
}

/// The result of a request that must succeed.
pub fn result(backend: &mut Memory, level: Level, method: &str, params: Value) -> Value {
    let answer = ask(backend, level, json!(1), method, params);
    assert!(answer.get("error").is_none(), "unexpected error: {answer}");
    answer["result"].clone()
}

/// Calls one tool and returns its whole answer.
pub fn call(backend: &mut Memory, level: Level, name: &str, arguments: Value) -> Value {
    ask(
        backend,
        level,
        json!(7),
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    )
}

/// The structured content of a tool call that must succeed.
pub fn tool(backend: &mut Memory, level: Level, name: &str, arguments: Value) -> Value {
    let answer = call(backend, level, name, arguments);
    assert!(answer.get("error").is_none(), "unexpected error: {answer}");
    let result = &answer["result"];
    assert_eq!(result["isError"], false, "the call was refused: {result}");
    result["structuredContent"].clone()
}

/// The sentence of a tool call that must be refused with `isError: true` and no structured
/// content.
pub fn refusal(backend: &mut Memory, level: Level, name: &str, arguments: Value) -> String {
    let answer = call(backend, level, name, arguments);
    assert!(answer.get("error").is_none(), "unexpected error: {answer}");
    let result = &answer["result"];
    assert_eq!(
        result["isError"], true,
        "the call was not refused: {result}"
    );
    assert!(
        result.get("structuredContent").is_none(),
        "a refusal carries no structured content: {result}"
    );
    result["content"][0]["text"]
        .as_str()
        .expect("a refusal is one text block")
        .to_owned()
}

/// The code and message of a tool call that must be rejected as a protocol error.
pub fn rejection(
    backend: &mut Memory,
    level: Level,
    name: &str,
    arguments: Value,
) -> (i64, String) {
    let answer = call(backend, level, name, arguments);
    assert!(
        answer.get("result").is_none(),
        "unexpected result: {answer}"
    );
    (
        answer["error"]["code"].as_i64().expect("an error code"),
        answer["error"]["message"]
            .as_str()
            .expect("an error message")
            .to_owned(),
    )
}
