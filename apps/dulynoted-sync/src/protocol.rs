//! Frames on the wire: one length-prefixed JSON message per frame.
//!
//! Why a 4-byte big-endian length in front of JSON: both transports this runs on (a QUIC
//! stream, and a `tokio::io::duplex` pipe in the tests) are plain byte streams with no
//! message boundaries, and a length prefix is the smallest framing the writer and the reader
//! can implement in ten lines each. JSON was chosen over a binary codec because a captured
//! session stays readable with `jq`, and the rows are small (a few hundred bytes each).
//!
//! Every message shape is `deny_unknown_fields`: both machines are built from the same
//! commit and there is no version field, so a frame that does not fit exactly is a bug or a
//! stranger and is refused instead of half-understood. The 4 MiB cap bounds what one buffered
//! frame can cost a daemon that accepts connections.
use dulynoted_store::Note;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest frame this side will read or write, in bytes of JSON payload.
pub const MAX_FRAME: usize = 4 << 20;

/// Rows per page. 200 keeps a page around 10-100 KiB of JSON, well under the frame cap, and
/// a 5k-note first sync at 25 round trips. The receiver refuses a page with more: one frame
/// could otherwise hand thousands of rows to a single merge.
pub const PAGE: usize = 200;

/// Dialer -> acceptor: who I am and how much of your history I have already read.
///
/// `node` is the store's node name, carried for logs only: the peer's identity is its
/// EndpointId, never the name it claims (names are not unique and are not authenticated).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hello {
    pub node: String,
    pub after: i64,
}

/// One page of rows, in local rev order. `cursor` is the rev of the last row in the
/// page: the receiver stores it only after the page has committed, so an interrupted session
/// resumes exactly after it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page {
    pub rows: Vec<Note>,
    pub cursor: i64,
}

/// End of one direction. `cursor` is how far the sender has now sent; `after` is
/// present only on the acceptor's first `Done` and says how much of the dialer's
/// history the acceptor has merged (where the dialer should push from). The acceptor's
/// closing `Done` carries no `after`: it is the ack that gives the dialer the
/// acceptor's head rev after the merge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Done {
    pub done: bool,
    pub cursor: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<i64>,
}

/// One framed message.
///
/// Serde's internal tagging would need a discriminator field the protocol does not carry,
/// and `#[serde(flatten)]` cannot be combined with `deny_unknown_fields`; the
/// three shapes are structurally distinct, so an untagged enum round-trips them and still
/// rejects any unknown key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Message {
    Hello(Hello),
    Page(Page),
    Done(Done),
}

/// Why a frame could not be produced or consumed.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    TooLarge(usize),
    Invalid(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(error) => write!(f, "stream: {error}"),
            Error::Json(error) => write!(f, "frame: {error}"),
            Error::TooLarge(len) => write!(f, "frame too large: {len} bytes (max {MAX_FRAME})"),
            Error::Invalid(what) => write!(f, "invalid frame: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(error) => Some(error),
            Error::Json(error) => Some(error),
            Error::TooLarge(_) | Error::Invalid(_) => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::Io(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::Json(error)
    }
}

/// Write one frame: the payload length, then the payload, then a flush.
///
/// The flush matters on a QUIC send stream only to surface a closed stream early (it queues
/// nothing); on the test pipes it hands the bytes over.
pub async fn write_message<W>(writer: &mut W, message: &Message) -> Result<(), Error>
where
    W: AsyncWrite + Unpin,
{
    let payload = serde_json::to_vec(message)?;
    if payload.len() > MAX_FRAME {
        return Err(Error::TooLarge(payload.len()));
    }
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read one frame. An oversize length is refused before any payload is buffered, and a
/// `Done` that does not say `done` is refused rather than treated as the end of a
/// direction.
pub async fn read_message<R>(reader: &mut R) -> Result<Message, Error>
where
    R: AsyncRead + Unpin,
{
    let mut length = [0u8; 4];
    reader.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_FRAME {
        return Err(Error::TooLarge(length));
    }
    let mut payload = vec![0u8; length];
    reader.read_exact(&mut payload).await?;
    let message: Message = serde_json::from_slice(&payload)?;
    match &message {
        Message::Done(done) if !done.done => return Err(Error::Invalid("done is false")),
        Message::Page(page) if page.rows.len() > PAGE => {
            return Err(Error::Invalid("a page carries more than 200 rows"));
        }
        _ => {}
    }
    Ok(message)
}
