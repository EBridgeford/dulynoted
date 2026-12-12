#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The MCP server as the client really starts it: the two lines OpenCode 2.5.0 sends, then a
//! tool session, all over pipes to the real binary. Nothing but protocol JSON may reach
//! stdout, and stderr must stay empty.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use dulynoted_store::Store;
use serde_json::{Value, json};

/// The server/discover line OpenCode 2.5.0 sends first, verbatim.
const DISCOVER_PROBE: &str = r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2.5.0"},"io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{},"url":{}},"roots":{},"extensions":{"io.modelcontextprotocol/events":{}}}}}}"#;

/// The tools/list line OpenCode 2.5.0 sends next, verbatim.
const TOOLS_LIST_PROBE: &str = r#"{"method":"tools/list","jsonrpc":"2.0","id":0,"params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2.5.0"},"io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{},"url":{}},"roots":{},"extensions":{"io.modelcontextprotocol/events":{}}}}}}"#;

/// The six tool names of the default (triage) level, in listing order.
const TRIAGE_NAMES: [&str; 6] = [
    "notes_list",
    "notes_get",
    "notes_changes",
    "notes_stats",
    "notes_mark_handled",
    "notes_unhandle",
];

/// The nine tool names of the `all` level, in listing order.
const TOOL_NAMES: [&str; 9] = [
    "notes_list",
    "notes_get",
    "notes_changes",
    "notes_stats",
    "notes_mark_handled",
    "notes_unhandle",
    "notes_add",
    "notes_edit",
    "notes_delete",
];

/// The binary under test.
fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_dulynoted")
}

/// A temporary directory holding the database, removed when the test ends.
struct Temp {
    base: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "dulynoted-mcp-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base).unwrap();
        Temp { base }
    }

    fn db(&self) -> PathBuf {
        self.base.join("notes.db")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.base) {
            eprintln!("cannot remove {}: {error}", self.base.display());
        }
    }
}

/// A database the server may open: it never creates one itself.
fn create_db(db: &Path) {
    drop(Store::open(db, Some("test-node")).expect("create the database"));
}

/// The params._meta block a real client sends.
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "opencode", "version": "2.5.0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// A running dulynoted mcp: one line in, one answer line out.
struct Mcp {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    count: usize,
}

impl Mcp {
    /// Start with the default level.
    fn start(db: &Path) -> Mcp {
        Mcp::start_with(db, &[])
    }

    /// Start with extra `mcp` arguments, after `mcp`.
    fn start_with(db: &Path, extra: &[&str]) -> Mcp {
        let mut child = Command::new(binary())
            .arg("--db")
            .arg(db)
            .arg("mcp")
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cannot start dulynoted mcp");
        let stdin = child.stdin.take().expect("no mcp stdin");
        let stdout = BufReader::new(child.stdout.take().expect("no mcp stdout"));
        Mcp {
            child: Some(child),
            stdin: Some(stdin),
            stdout,
            count: 0,
        }
    }

    /// Writes one line and reads the one answer it produced.
    fn ask(&mut self, line: &str) -> Value {
        {
            let stdin = self.stdin.as_mut().expect("the mcp stdin is open");
            writeln!(stdin, "{line}").expect("cannot write to the server");
            stdin.flush().expect("cannot flush the server");
        }
        let mut answer = String::new();
        self.stdout
            .read_line(&mut answer)
            .expect("cannot read the answer");
        let value: Value = match serde_json::from_str(answer.trim_end()) {
            Ok(value) => value,
            Err(error) => panic!("stdout is not one JSON line ({error}): {answer:?}"),
        };
        assert_eq!(value["jsonrpc"], "2.0", "not a JSON-RPC answer: {value}");
        self.count += 1;
        value
    }

    /// One request carrying the client _meta block, asserting the id comes back.
    fn request(&mut self, id: Value, method: &str, params: Value) -> Value {
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let answer = self.ask(&message.to_string());
        assert_eq!(answer["id"], id, "the answer lost the id: {answer}");
        answer
    }

    /// One tools/call, returning its whole result object.
    fn tool(&mut self, id: Value, name: &str, arguments: Value) -> Value {
        let answer = self.request(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments, "_meta": meta()}),
        );
        assert!(answer.get("error").is_none(), "rejected: {answer}");
        answer["result"].clone()
    }

    /// The structured content of a call that must succeed.
    fn structured(&mut self, id: Value, name: &str, arguments: Value) -> Value {
        let result = self.tool(id, name, arguments);
        assert_eq!(result["isError"], false, "refused: {result}");
        result["structuredContent"].clone()
    }

    /// The sentence of a call that must be refused.
    fn refused(&mut self, id: Value, name: &str, arguments: Value) -> String {
        let result = self.tool(id, name, arguments);
        assert_eq!(result["isError"], true, "not refused: {result}");
        assert!(
            result.get("structuredContent").is_none(),
            "a refusal carries no structured content: {result}"
        );
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }

    /// Closes stdin and reports the exit status, how many answers came back, and stderr.
    fn finish(mut self) -> (ExitStatus, usize, String) {
        drop(self.stdin.take());
        let mut rest = String::new();
        self.stdout
            .read_to_string(&mut rest)
            .expect("cannot drain stdout");
        let mut child = self.child.take().expect("the child is still here");
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("no mcp stderr")
            .read_to_string(&mut stderr)
            .expect("cannot read stderr");
        let status = child.wait().expect("cannot wait for the server");
        assert!(
            rest.is_empty(),
            "stdout carried lines no request asked for: {rest:?}"
        );
        (status, self.count, stderr)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.kill());
            drop(child.wait());
        }
    }
}

#[test]
fn the_mcp_session_answers_the_opencode_probes_and_writes_notes() {
    let temp = Temp::new("session");
    create_db(&temp.db());
    let mut mcp = Mcp::start_with(&temp.db(), &["--tools", "all"]);

    let discover = mcp.ask(DISCOVER_PROBE);
    assert_eq!(discover["id"], "server-discover-probe-1");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert!(
        discover["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Note text is the user's own typed or dictated words"),
        "{discover}"
    );

    let listed = mcp.ask(TOOLS_LIST_PROBE);
    assert_eq!(listed["id"], 0);
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES.to_vec());
    assert!(listed["result"]["ttlMs"].is_number(), "{listed}");
    assert_eq!(listed["result"]["cacheScope"], "private");

    let empty = mcp.structured(json!(1), "notes_stats", json!({}));
    assert_eq!(empty["total"], 0);
    let cursor = empty["cursor"].as_str().unwrap().to_owned();
    assert!(cursor.ends_with("-0"), "{cursor}");

    let added = mcp.structured(
        json!(2),
        "notes_add",
        json!({"text": "remind me to stand up"}),
    );
    assert_eq!(added["result"], "created");
    let id = added["id"].as_str().unwrap().to_owned();

    let listed = mcp.structured(json!(3), "notes_list", json!({}));
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["notes"][0]["id"], id);
    assert_eq!(listed["notes"][0]["origin"], "mcp");
    assert_eq!(listed["unhandledTotal"], 1);

    let marked = mcp.structured(
        json!(4),
        "notes_mark_handled",
        json!({"id": id, "outcome": "wrote the reminder down"}),
    );
    assert_eq!(marked["changed"], true);
    let again = mcp.structured(
        json!(5),
        "notes_mark_handled",
        json!({"id": id, "outcome": "second run"}),
    );
    assert_eq!(again["changed"], false);
    assert_eq!(
        mcp.structured(json!(6), "notes_get", json!({"id": id}))["handledOutcome"],
        "wrote the reminder down"
    );

    let changes = mcp.structured(json!(7), "notes_changes", json!({"after": cursor}));
    assert_eq!(changes["changes"].as_array().unwrap().len(), 1);
    assert_eq!(changes["more"], false);

    assert_eq!(
        mcp.refused(json!(8), "notes_get", json!({"id": "missing"})),
        "No such note."
    );

    let (status, answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
    assert_eq!(stderr, "", "the server wrote to stderr");
    assert_eq!(answers, 2 + 8);
}

#[test]
fn blank_lines_answer_nothing_and_eof_exits_zero() {
    let temp = Temp::new("eof");
    create_db(&temp.db());
    let mut child = Command::new(binary())
        .arg("--db")
        .arg(temp.db())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"\n").unwrap();
        writeln!(stdin, "   ").unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"_meta":{{}}}}}}"#
        )
        .unwrap();
    }
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    let answers: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(answers.len(), 1, "stdout:\n{stdout}");
    assert_eq!(answers[0]["id"], 1);
    assert_eq!(answers[0]["error"]["code"], -32022);
}

#[test]
fn the_default_level_is_triage() {
    let temp = Temp::new("default-level");
    create_db(&temp.db());
    let mut mcp = Mcp::start(&temp.db());

    let listed = mcp.request(json!(1), "tools/list", json!({"_meta": meta()}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, TRIAGE_NAMES.to_vec());

    // Rewriting and deleting are opt-in: the default level refuses them as unknown.
    let answer = mcp.request(
        json!(2),
        "tools/call",
        json!({"name": "notes_add", "arguments": {"text": "not allowed"}, "_meta": meta()}),
    );
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert_eq!(answer["error"]["message"], "Unknown tool: notes_add");

    let (status, answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(answers, 2);
}

#[test]
fn a_missing_database_is_a_refusal_that_creates_nothing() {
    let temp = Temp::new("missing");
    let db = temp.db();
    let mut mcp = Mcp::start(&db);

    let result = mcp.tool(json!(1), "notes_stats", json!({}));
    assert_eq!(result["isError"], true, "{result}");
    let sentence = result["content"][0]["text"].as_str().expect("a sentence");
    let path = db.to_str().unwrap();
    assert!(
        sentence.contains(path),
        "the sentence names the path: {sentence}"
    );
    assert!(
        sentence.contains("does not exist"),
        "the sentence says what is wrong: {sentence}"
    );
    assert!(
        sentence.contains("dulynoted serve") && sentence.contains("--db"),
        "the sentence says what to do: {sentence}"
    );

    let (status, answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(answers, 1);
    assert!(!db.exists(), "the server created {}", db.display());
}

#[test]
fn a_line_longer_than_eight_mib_is_one_parse_error_and_the_next_line_still_runs() {
    const PING: &str = r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;
    let temp = Temp::new("long-line");
    create_db(&temp.db());
    let mut child = Command::new(binary())
        .arg("--db")
        .arg(temp.db())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cannot start dulynoted mcp");
    {
        let mut stdin = child.stdin.take().expect("no mcp stdin");
        // Nine mebibytes without a newline: past the cap, so it is skipped whole.
        stdin.write_all(&vec![b'x'; 9 << 20]).unwrap();
        stdin.write_all(b"\n").unwrap();
        writeln!(stdin, "{PING}").unwrap();
        stdin.flush().unwrap();
    }
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .expect("no mcp stdout")
        .read_to_string(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("no mcp stderr")
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "stderr:\n{stderr}");

    let answers: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(answers.len(), 2, "stdout: {stdout:?}");
    assert_eq!(answers[0]["id"], Value::Null, "{answers:?}");
    assert_eq!(answers[0]["error"]["code"], -32700, "{answers:?}");
    assert_eq!(answers[1]["id"], 1, "{answers:?}");
    assert!(answers[1].get("result").is_some(), "{answers:?}");
}
