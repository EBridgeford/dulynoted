//! The `/api/*` wire shapes and the store work they cause, as plain synchronous functions over
//! `&mut Store` so every rule can be tested without a socket or a runtime.
use dulynoted_store::{Delete, Error, Note, Put, SetHandled, Store};

/// The most operations one sync request may carry.
pub const MAX_OPS: usize = 100;
/// The most changes one sync answer may carry.
pub const PAGE: usize = 200;

/// `POST /api/pair`. The code is the only field; anything else is a shape error.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairRequest {
    pub code: String,
}

/// `POST /api/logout` carries nothing; any field is a shape error.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogoutRequest {}

/// `POST /api/sync`.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SyncRequest {
    /// The store id the page last saw; `None` on a page that has never synced.
    #[serde(default)]
    pub store: Option<String>,
    /// Only changes after this local rev. Negative is a shape error.
    pub after: i64,
    #[serde(default)]
    pub ops: Vec<Op>,
}

/// One operation as it arrives. Which fields are allowed depends on `op`, so the whole document is
/// read into one shape and validated after: an unknown field is still refused by
/// `deny_unknown_fields`.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Op {
    pub op: String,
    pub id: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub created_ms: Option<i64>,
    #[serde(default)]
    pub outcome: Option<String>,
}

/// An operation that passed every shape check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidOp {
    Put {
        id: String,
        text: String,
        /// The client's creation time, display metadata only.
        created_ms: i64,
    },
    Delete {
        id: String,
    },
    Handle {
        id: String,
        outcome: Option<String>,
    },
    Unhandle {
        id: String,
    },
}

impl ValidOp {
    pub fn id(&self) -> &str {
        match self {
            ValidOp::Put { id, .. }
            | ValidOp::Delete { id }
            | ValidOp::Handle { id, .. }
            | ValidOp::Unhandle { id } => id,
        }
    }
}

/// The request does not match the wire shape: the caller answers 400 and applies nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;

impl SyncRequest {
    /// Every check the whole document must pass before anything is applied, so a request with one
    /// bad operation applies nothing. A missing or extra field for an operation's kind is invalid.
    pub fn validate(&self) -> Result<Vec<ValidOp>, Invalid> {
        if self.after < 0 || self.ops.len() > MAX_OPS {
            return Err(Invalid);
        }
        self.ops.iter().map(Op::validate).collect()
    }
}

impl Op {
    fn validate(&self) -> Result<ValidOp, Invalid> {
        if !dulynoted_store::valid_id(&self.id) {
            return Err(Invalid);
        }
        match self.op.as_str() {
            "put" => {
                let text = self.text.as_ref().ok_or(Invalid)?;
                check_text(text)?;
                let created_ms = self.created_ms.ok_or(Invalid)?;
                if created_ms < 0 {
                    return Err(Invalid);
                }
                if self.outcome.is_some() {
                    return Err(Invalid);
                }
                Ok(ValidOp::Put {
                    id: self.id.clone(),
                    text: text.clone(),
                    created_ms,
                })
            }
            "delete" => {
                only_id(self)?;
                Ok(ValidOp::Delete {
                    id: self.id.clone(),
                })
            }
            "handle" => {
                if self.text.is_some() || self.created_ms.is_some() {
                    return Err(Invalid);
                }
                if let Some(outcome) = &self.outcome
                    && outcome.trim().len() > dulynoted_store::MAX_OUTCOME
                {
                    return Err(Invalid);
                }
                Ok(ValidOp::Handle {
                    id: self.id.clone(),
                    outcome: self.outcome.clone(),
                })
            }
            "unhandle" => {
                only_id(self)?;
                Ok(ValidOp::Unhandle {
                    id: self.id.clone(),
                })
            }
            _ => Err(Invalid),
        }
    }
}

fn only_id(op: &Op) -> Result<(), Invalid> {
    if op.text.is_some() || op.created_ms.is_some() || op.outcome.is_some() {
        return Err(Invalid);
    }
    Ok(())
}

/// The store's own rule: a note text is 1 to 65536 bytes and not only whitespace.
fn check_text(text: &str) -> Result<(), Invalid> {
    if text.is_empty() || text.len() > dulynoted_store::MAX_TEXT || text.trim().is_empty() {
        return Err(Invalid);
    }
    Ok(())
}

/// One `{"id":..,"result":..}` entry, in request order.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct OpResult {
    pub id: String,
    pub result: &'static str,
}

/// One note as the page sees it: the store row plus the local rev that produced it.
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteView {
    pub id: String,
    pub text: String,
    pub created_ms: i64,
    pub edited_ms: i64,
    pub deleted: bool,
    pub origin: String,
    pub handled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handled_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handled_outcome: Option<String>,
    pub rev: i64,
}

impl NoteView {
    fn new(note: Note, rev: i64) -> Self {
        Self {
            id: note.id,
            created_ms: note.created_ms,
            text: note.text,
            edited_ms: note.edited_ms,
            deleted: note.deleted,
            origin: note.origin,
            handled: note.handled_ms.is_some(),
            handled_ms: note.handled_ms,
            handled_outcome: note.handled_outcome,
            rev,
        }
    }
}

/// Why a sync did not produce an answer. The store being full is its own status, so the page is
/// told to make room instead of retrying a request that can never succeed.
#[derive(Debug)]
pub enum SyncFailure {
    Full,
    Store(Error),
}

impl From<Error> for SyncFailure {
    fn from(error: Error) -> Self {
        match error {
            Error::Full => SyncFailure::Full,
            other => SyncFailure::Store(other),
        }
    }
}

/// The body of a successful sync.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReply {
    pub store: String,
    pub device: String,
    pub reset: bool,
    pub results: Vec<OpResult>,
    pub changes: Vec<NoteView>,
    pub cursor: i64,
    pub more: bool,
}

/// Apply validated operations in order, then read the change feed after the requested cursor.
///
/// `after` is reset to zero (`reset` true) when the page's store id is not this one, or when it
/// claims a rev this store has never reached: the page then drops its cached notes.
pub fn apply_sync(
    store: &mut Store,
    device: &str,
    request: &SyncRequest,
    ops: &[ValidOp],
    now_ms: i64,
) -> Result<SyncReply, SyncFailure> {
    // A batch that could cross the store's row cap is refused whole before the first operation
    // runs, so the page never sees half a batch applied. Every put is counted, including one
    // that would edit an existing row: that over-counts by at most the batch size and can only
    // refuse near the cap, never allow a batch past it.
    let creating = ops
        .iter()
        .filter(|op| matches!(op, ValidOp::Put { .. }))
        .count();
    if creating > 0 {
        let stats = store.stats()?;
        let held = usize::try_from(stats.total + stats.deleted).unwrap_or(usize::MAX);
        if held.saturating_add(creating) > dulynoted_store::MAX_NOTES {
            return Err(SyncFailure::Full);
        }
    }

    let head = store.head_rev()?;
    let mut after = request.after;
    let mut reset = false;
    if let Some(claimed) = &request.store
        && claimed != store.store_id()
    {
        reset = true;
        after = 0;
    }
    if after > head {
        reset = true;
        after = 0;
    }

    let mut results = Vec::with_capacity(ops.len());
    for op in ops {
        let (id, result) = match op {
            ValidOp::Put {
                id,
                text,
                created_ms,
            } => (
                id,
                // A note written offline at 09:00 and sent at 10:00 keeps 09:00 for display.
                // Ordering and conflict resolution still use only the server's stamps, so a
                // client clock ahead of ours is pulled back to now.
                match store.put(
                    id,
                    text,
                    (*created_ms).clamp(0, now_ms.max(0)),
                    device,
                    now_ms,
                )? {
                    Put::Created => "created",
                    Put::Edited => "edited",
                    Put::Unchanged => "unchanged",
                },
            ),
            ValidOp::Delete { id } => (
                id,
                match store.delete(id, device, now_ms)? {
                    Delete::Deleted => "deleted",
                    Delete::NotFound => "notFound",
                    Delete::Unchanged => "unchanged",
                },
            ),
            ValidOp::Handle { id, outcome } => (
                id,
                // Handling without an outcome still means handled.
                match store.set_handled(id, Some(outcome.as_deref().unwrap_or("")), now_ms)? {
                    SetHandled::Changed => "changed",
                    SetHandled::Unchanged => "unchanged",
                    SetHandled::NotFound => "notFound",
                },
            ),
            ValidOp::Unhandle { id } => (
                id,
                match store.set_handled(id, None, now_ms)? {
                    SetHandled::Changed => "changed",
                    SetHandled::Unchanged => "unchanged",
                    SetHandled::NotFound => "notFound",
                },
            ),
        };
        results.push(OpResult {
            id: id.clone(),
            result,
        });
    }

    let (rows, cursor) = store.changes_since(after, PAGE)?;
    let head = store.head_rev()?;
    let more = rows.len() == PAGE && head > cursor;
    let changes = rows
        .into_iter()
        .map(|changed| NoteView::new(changed.note, changed.rev))
        .collect();
    Ok(SyncReply {
        store: store.store_id().to_owned(),
        device: device.to_owned(),
        reset,
        results,
        changes,
        cursor,
        more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(json: &str) -> SyncRequest {
        serde_json::from_str(json).expect("the shape")
    }

    #[test]
    fn a_valid_document_validates_to_operations() {
        let request = request(
            r#"{"store":null,"after":0,"ops":[
                {"op":"put","id":"n1","text":"hello","createdMs":1},
                {"op":"delete","id":"n1"},
                {"op":"handle","id":"n1"},
                {"op":"handle","id":"n1","outcome":"done"},
                {"op":"unhandle","id":"n1"}]}"#,
        );
        let ops = request.validate().expect("valid");
        assert_eq!(ops.len(), 5);
        assert_eq!(
            ops[0],
            ValidOp::Put {
                id: "n1".to_owned(),
                text: "hello".to_owned(),
                created_ms: 1,
            }
        );
    }

    #[test]
    fn shape_errors_are_rejected() {
        // unknown field
        assert!(serde_json::from_str::<SyncRequest>(r#"{"after":0,"ops":[],"extra":1}"#).is_err());
        // negative after
        assert!(request(r#"{"after":-1,"ops":[]}"#).validate().is_err());
        // too many operations
        let ops = (0..=MAX_OPS)
            .map(|index| format!(r#"{{"op":"delete","id":"n{index}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            request(&format!(r#"{{"after":0,"ops":[{ops}]}}"#))
                .validate()
                .is_err()
        );
        // bad id
        assert!(
            request(r#"{"after":0,"ops":[{"op":"delete","id":"no spaces"}]}"#)
                .validate()
                .is_err()
        );
        // put without text or createdMs, or with a createdMs before the epoch
        assert!(
            request(r#"{"after":0,"ops":[{"op":"put","id":"n1","createdMs":1}]}"#)
                .validate()
                .is_err()
        );
        assert!(
            request(r#"{"after":0,"ops":[{"op":"put","id":"n1","text":"x","createdMs":-1}]}"#)
                .validate()
                .is_err()
        );
        assert!(
            request(r#"{"after":0,"ops":[{"op":"put","id":"n1","text":"x"}]}"#)
                .validate()
                .is_err()
        );
        // whitespace-only and oversized text
        assert!(
            request(r#"{"after":0,"ops":[{"op":"put","id":"n1","text":"  ","createdMs":1}]}"#)
                .validate()
                .is_err()
        );
        let big = "x".repeat(dulynoted_store::MAX_TEXT + 1);
        assert!(
            request(&format!(
                r#"{{"after":0,"ops":[{{"op":"put","id":"n1","text":"{big}","createdMs":1}}]}}"#
            ))
            .validate()
            .is_err()
        );
        // an operation carrying a field its kind does not have
        assert!(
            request(r#"{"after":0,"ops":[{"op":"delete","id":"n1","text":"x"}]}"#)
                .validate()
                .is_err()
        );
        assert!(
            request(r#"{"after":0,"ops":[{"op":"unhandle","id":"n1","outcome":"x"}]}"#)
                .validate()
                .is_err()
        );
        assert!(
            request(r#"{"after":0,"ops":[{"op":"handle","id":"n1","text":"x"}]}"#)
                .validate()
                .is_err()
        );
        // unknown operation
        assert!(
            request(r#"{"after":0,"ops":[{"op":"rename","id":"n1"}]}"#)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn outcomes_are_limited_after_trimming() {
        let outcome = format!("\"{}\"", "x".repeat(dulynoted_store::MAX_OUTCOME + 1));
        let json =
            format!(r#"{{"after":0,"ops":[{{"op":"handle","id":"n1","outcome":{outcome}}}]}}"#);
        assert!(request(&json).validate().is_err());
    }

    #[test]
    fn apply_sync_maps_store_outcomes() {
        let mut store = Store::open_in_memory("node").expect("store");
        let request = request(
            r#"{"after":0,"ops":[
                {"op":"put","id":"n1","text":"hello","createdMs":1},
                {"op":"put","id":"n1","text":"hello","createdMs":1},
                {"op":"put","id":"n1","text":"again","createdMs":1},
                {"op":"handle","id":"n1","outcome":"done"},
                {"op":"handle","id":"n1","outcome":"done"},
                {"op":"unhandle","id":"n1"},
                {"op":"unhandle","id":"n1"},
                {"op":"delete","id":"n1"},
                {"op":"delete","id":"n1"},
                {"op":"delete","id":"n0"}]}"#,
        );
        let ops = request.validate().expect("valid");
        let reply = apply_sync(&mut store, "phone", &request, &ops, 1_000).expect("sync");
        let results: Vec<&str> = reply.results.iter().map(|result| result.result).collect();
        assert_eq!(
            results,
            [
                "created",
                "unchanged",
                "edited",
                "changed",
                "unchanged",
                "changed",
                "unchanged",
                "deleted",
                "unchanged",
                "notFound"
            ]
        );
        assert!(!reply.reset);
        assert_eq!(reply.device, "phone");
        assert_eq!(reply.store, store.store_id());
        assert_eq!(reply.cursor, store.head_rev().expect("rev"));
        assert!(!reply.more);
        assert_eq!(reply.changes.len(), 1);
        assert!(reply.changes[0].deleted);
        assert_eq!(reply.changes[0].origin, "phone");
    }

    #[test]
    fn a_store_mismatch_or_a_future_cursor_resets() {
        let mut store = Store::open_in_memory("node").expect("store");
        let mut request = request(r#"{"store":"0000000000000000","after":0,"ops":[]}"#);
        let reply = apply_sync(&mut store, "phone", &request, &[], 1_000).expect("sync");
        assert!(reply.reset);
        request.store = Some(store.store_id().to_owned());
        request.after = 0;
        let reply = apply_sync(&mut store, "phone", &request, &[], 1_000).expect("sync");
        assert!(!reply.reset);
        request.after = 5;
        let reply = apply_sync(&mut store, "phone", &request, &[], 1_000).expect("sync");
        assert!(reply.reset);
    }
}
