//! Binary WebSocket frames: a 16-byte request id, then a chunk of a body or stream. A frame
//! is at most [`MAX_FRAME`] bytes, id included; larger bodies are split.

use rand::RngCore as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use thiserror::Error;

/// Largest binary frame, id included.
pub const MAX_FRAME: usize = 256 * 1024;
/// Bytes of the request id at the start of every binary frame.
pub const ID_LEN: usize = 16;
/// Largest chunk in one frame.
pub const MAX_CHUNK: usize = MAX_FRAME - ID_LEN;
/// Largest request body, as the gateway's `MAX_BODY`.
pub const MAX_BODY: usize = 32 * 1024 * 1024;
/// Flow control of response streams: a sender may have this many bytes of one request in
/// flight before the receiver acknowledges them (`ack`). A full window pauses that request,
/// never the socket.
pub const WINDOW: u64 = 1024 * 1024;
/// What each binary frame costs against the window on top of its data, so a stream of tiny
/// frames is bounded in count as well as in bytes.
pub const FRAME_COST: u64 = 256;

/// The window cost of a frame carrying `len` bytes of data.
pub fn cost(len: usize) -> u64 {
    len as u64 + FRAME_COST
}

/// A request id: 16 random bytes; 32 lowercase hex characters in JSON.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub [u8; ID_LEN]);

impl RequestId {
    pub fn random() -> RequestId {
        let mut b = [0u8; ID_LEN];
        rand::rngs::OsRng.fill_bytes(&mut b);
        RequestId(b)
    }

    pub fn parse(text: &str) -> Option<RequestId> {
        let bytes = crate::unhex(text)?;
        Some(RequestId(bytes.try_into().ok()?))
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crate::hex(&self.0))
    }
}

impl fmt::Debug for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RequestId({self})")
    }
}

impl Serialize for RequestId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for RequestId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<RequestId, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        RequestId::parse(&text)
            .ok_or_else(|| serde::de::Error::custom("request id must be 32 lowercase hex digits"))
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("frame shorter than its request id")]
    Short,
    #[error("frame carries no data")]
    Empty,
    #[error("frame of {0} bytes is over the {MAX_FRAME}-byte limit")]
    TooLarge(usize),
    #[error("body of {0} bytes is over the limit")]
    BodyTooLarge(usize),
    #[error("frame for another request")]
    WrongRequest,
    #[error("more body than announced")]
    Overflow,
}

/// One frame: the id, then the chunk. The chunk must be 1 to [`MAX_CHUNK`] bytes.
pub fn encode(id: RequestId, chunk: &[u8]) -> Result<Vec<u8>, FrameError> {
    if chunk.is_empty() {
        return Err(FrameError::Empty);
    }
    if chunk.len() > MAX_CHUNK {
        return Err(FrameError::TooLarge(chunk.len() + ID_LEN));
    }
    let mut out = Vec::with_capacity(ID_LEN + chunk.len());
    out.extend_from_slice(&id.0);
    out.extend_from_slice(chunk);
    Ok(out)
}

/// The id and chunk of a received frame. Refuses frames over the limit and empty ones.
pub fn decode(frame: &[u8]) -> Result<(RequestId, &[u8]), FrameError> {
    if frame.len() > MAX_FRAME {
        return Err(FrameError::TooLarge(frame.len()));
    }
    if frame.len() < ID_LEN {
        return Err(FrameError::Short);
    }
    if frame.len() == ID_LEN {
        return Err(FrameError::Empty);
    }
    let mut id = [0u8; ID_LEN];
    id.copy_from_slice(&frame[..ID_LEN]);
    Ok((RequestId(id), &frame[ID_LEN..]))
}

/// A body as frames, in order. An empty body is no frames (its `body_len` is 0).
pub fn split(id: RequestId, body: &[u8]) -> Vec<Vec<u8>> {
    frames(id, body).collect()
}

/// Encode one chunk at a time, so a backpressured socket need not buffer the entire body twice.
pub fn frames(id: RequestId, body: &[u8]) -> impl ExactSizeIterator<Item = Vec<u8>> + '_ {
    body.chunks(MAX_CHUNK)
        .map(move |c| encode(id, c).expect("chunk within limits"))
}

/// Collects one request's body from its frames, up to the length its control message gave.
#[derive(Debug)]
pub struct BodyAssembler {
    id: RequestId,
    expected: usize,
    buf: Vec<u8>,
}

impl BodyAssembler {
    /// Refuses a length over [`MAX_BODY`] before anything is buffered.
    pub fn new(id: RequestId, body_len: u64) -> Result<BodyAssembler, FrameError> {
        let expected = usize::try_from(body_len).ok().filter(|n| *n <= MAX_BODY);
        let expected = expected.ok_or(FrameError::BodyTooLarge(
            body_len.min(usize::MAX as u64) as usize
        ))?;
        // Reserve only what one frame brings: the length is the sender's word, not a promise.
        Ok(BodyAssembler {
            id,
            expected,
            buf: Vec::with_capacity(expected.min(MAX_CHUNK)),
        })
    }

    pub fn id(&self) -> RequestId {
        self.id
    }

    pub fn is_complete(&self) -> bool {
        self.buf.len() == self.expected
    }

    /// Adds a received frame. Returns the body once it is complete.
    pub fn push(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, FrameError> {
        let (id, chunk) = decode(frame)?;
        if id != self.id {
            return Err(FrameError::WrongRequest);
        }
        if self.buf.len() + chunk.len() > self.expected {
            return Err(FrameError::Overflow);
        }
        self.buf.extend_from_slice(chunk);
        Ok(self.is_complete().then(|| std::mem::take(&mut self.buf)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_text_is_lowercase_hex() {
        let id = RequestId([0xab; 16]);
        assert_eq!(id.to_string(), "ab".repeat(16));
        assert_eq!(RequestId::parse(&id.to_string()), Some(id));
        assert_eq!(RequestId::parse(&"AB".repeat(16)), None);
        assert_eq!(RequestId::parse("ab"), None);
        assert_eq!(serde_json::to_string(&id).unwrap(), format!("\"{id}\""));
        assert!(serde_json::from_str::<RequestId>("\"xyz\"").is_err());
    }
}
