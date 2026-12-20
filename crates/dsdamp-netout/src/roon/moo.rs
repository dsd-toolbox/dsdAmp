//! MOO/1 message framing used by the Roon extension API over WebSockets.
//!
//! Each message is:
//! ```text
//! MOO/1 <VERB> <NAME>\n
//! Header-Name: Header-Value\n
//! ...\n
//! <body bytes (optional, length given by Content-Length)>
//! ```
//! Everything received from the peer is untrusted, strictly size-limited and never panics.

use crate::error::{Error, Result};
use serde_json::Value;

/// Largest MOO body accepted.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
/// Largest MOO header block accepted.
pub const MAX_HEAD: usize = 16 * 1024;
/// Maximum number of headers accepted in one MOO message.
const MAX_HEADERS: usize = 64;

/// MOO/1 message verb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    /// `REQUEST`
    Request,
    /// `CONTINUE`
    Continue,
    /// `COMPLETE`
    Complete,
}

impl Verb {
    fn as_str(self) -> &'static str {
        match self {
            Verb::Request => "REQUEST",
            Verb::Continue => "CONTINUE",
            Verb::Complete => "COMPLETE",
        }
    }

    fn parse(s: &str) -> Result<Verb> {
        match s {
            "REQUEST" => Ok(Verb::Request),
            "CONTINUE" => Ok(Verb::Continue),
            "COMPLETE" => Ok(Verb::Complete),
            _ => Err(Error::Protocol(format!("unknown MOO verb: {s}"))),
        }
    }
}

/// One parsed or outgoing MOO/1 message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MooMessage {
    /// `REQUEST`, `CONTINUE`, or `COMPLETE`.
    pub verb: Verb,
    /// Request service/method name, or response status name (`Success`, `Registered`, etc.).
    pub name: String,
    /// Request correlation identifier (`Request-Id`).
    pub request_id: u64,
    /// Content type (e.g. `application/json`), when a body is present.
    pub content_type: Option<String>,
    /// Additional headers preserved verbatim (lowercased name).
    pub headers: Vec<(String, String)>,
    /// Raw payload bytes.
    pub body: Vec<u8>,
}

impl MooMessage {
    /// Builds a `REQUEST` with an optional JSON body.
    pub fn request(request_id: u64, name: impl Into<String>, body: Option<&Value>) -> Result<MooMessage> {
        MooMessage::with_json(Verb::Request, request_id, name, body)
    }

    /// Builds a `CONTINUE` message with an optional JSON body.
    pub fn continue_msg(
        request_id: u64,
        name: impl Into<String>,
        body: Option<&Value>,
    ) -> Result<MooMessage> {
        MooMessage::with_json(Verb::Continue, request_id, name, body)
    }

    /// Builds a `COMPLETE` message with an optional JSON body.
    pub fn complete(request_id: u64, name: impl Into<String>, body: Option<&Value>) -> Result<MooMessage> {
        MooMessage::with_json(Verb::Complete, request_id, name, body)
    }

    fn with_json(
        verb: Verb,
        request_id: u64,
        name: impl Into<String>,
        body: Option<&Value>,
    ) -> Result<MooMessage> {
        let (content_type, body) = match body {
            Some(v) => (
                Some("application/json".to_owned()),
                serde_json::to_vec(v).map_err(|e| Error::Protocol(format!("JSON encode: {e}")))?,
            ),
            None => (None, Vec::new()),
        };
        Ok(MooMessage { verb, name: name.into(), request_id, content_type, headers: Vec::new(), body })
    }

    /// Parses the body as JSON if non-empty.
    pub fn json(&self) -> Result<Option<Value>> {
        if self.body.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&self.body)
            .map(Some)
            .map_err(|e| Error::Protocol(format!("bad MOO JSON body: {e}")))
    }

    /// Serializes this message to wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.body.len() > MAX_BODY {
            return Err(Error::Protocol("MOO body too large".to_owned()));
        }
        let mut head =
            format!("MOO/1 {} {}\nRequest-Id: {}\n", self.verb.as_str(), self.name, self.request_id);
        for (k, v) in &self.headers {
            head.push_str(&format!("{k}: {v}\n"));
        }
        if !self.body.is_empty() {
            let ct = self.content_type.as_deref().unwrap_or("application/json");
            head.push_str(&format!("Content-Type: {ct}\nContent-Length: {}\n", self.body.len()));
        }
        head.push('\n');
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        Ok(out)
    }
}

/// Finds the end of the header block (`\n\n` or `\r\n\r\n`).
/// Returns `(head_end_exclusive, body_start)`.
fn split_head_body(buf: &[u8]) -> Option<(usize, usize)> {
    let limit = buf.len().min(MAX_HEAD);
    let slice = &buf[..limit];
    for (i, w) in slice.windows(2).enumerate() {
        if w == b"\n\n" {
            return Some((i, i + 2));
        }
        if w == b"\r\n" && slice.get(i + 2..i + 4) == Some(b"\r\n") {
            return Some((i, i + 4));
        }
    }
    None
}

/// Parses one MOO/1 message from a WebSocket message payload. Never panics.
pub fn parse(bytes: &[u8]) -> Result<MooMessage> {
    let Some((head_end, body_start)) = split_head_body(bytes) else {
        return Err(Error::Protocol("missing or oversized MOO header terminator".to_owned()));
    };
    let head = std::str::from_utf8(&bytes[..head_end])
        .map_err(|_| Error::Protocol("non-UTF-8 MOO header".to_owned()))?;
    let mut lines = head.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let first = lines.next().ok_or_else(|| Error::Protocol("empty MOO message".to_owned()))?;
    let mut parts = first.splitn(3, ' ');
    let (Some(proto), Some(verb_s), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(Error::Protocol("bad MOO start line".to_owned()));
    };
    if proto != "MOO/1" || name.is_empty() {
        return Err(Error::Protocol("unsupported MOO protocol line".to_owned()));
    }
    let verb = Verb::parse(verb_s)?;
    let mut request_id: Option<u64> = None;
    let mut content_length: Option<usize> = None;
    let mut content_type: Option<String> = None;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if headers.len() >= MAX_HEADERS {
            return Err(Error::Protocol("too many MOO headers".to_owned()));
        }
        let (k, v) =
            line.split_once(':').ok_or_else(|| Error::Protocol("MOO header without colon".to_owned()))?;
        let kl = k.trim().to_ascii_lowercase();
        let vt = v.trim();
        match kl.as_str() {
            "request-id" => {
                request_id =
                    Some(vt.parse::<u64>().map_err(|_| Error::Protocol("bad MOO Request-Id".to_owned()))?);
            }
            "content-length" => {
                let len: usize =
                    vt.parse().map_err(|_| Error::Protocol("bad MOO Content-Length".to_owned()))?;
                if len > MAX_BODY {
                    return Err(Error::Protocol("MOO body too large".to_owned()));
                }
                content_length = Some(len);
            }
            "content-type" => {
                content_type = Some(vt.to_owned());
            }
            _ => {
                headers.push((kl, vt.to_owned()));
            }
        }
    }
    let request_id = request_id.ok_or_else(|| Error::Protocol("missing MOO Request-Id header".to_owned()))?;
    let rest = &bytes[body_start..];
    let body = match content_length {
        Some(len) => rest
            .get(..len)
            .ok_or_else(|| Error::Protocol("MOO body shorter than Content-Length".to_owned()))?
            .to_vec(),
        None if rest.is_empty() => Vec::new(),
        None => return Err(Error::Protocol("unexpected MOO body without Content-Length".to_owned())),
    };
    Ok(MooMessage { verb, name: name.to_owned(), request_id, content_type, headers, body })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_request_and_continue() {
        let m = MooMessage::request(42, "com.roonlabs.registry:1/info", None).unwrap();
        let raw = m.encode().unwrap();
        assert_eq!(raw, b"MOO/1 REQUEST com.roonlabs.registry:1/info\nRequest-Id: 42\n\n");
        let parsed = parse(&raw).unwrap();
        assert_eq!(parsed, m);
        assert!(parsed.json().unwrap().is_none());

        let body = json!({"core_id": "abc", "token": "xyz"});
        let m = MooMessage::continue_msg(2, "Registered", Some(&body)).unwrap();
        let raw = m.encode().unwrap();
        let parsed = parse(&raw).unwrap();
        assert_eq!(parsed.verb, Verb::Continue);
        assert_eq!(parsed.name, "Registered");
        assert_eq!(parsed.request_id, 2);
        assert_eq!(parsed.json().unwrap(), Some(body));
    }

    #[test]
    fn parses_crlf_and_rejects_bad_messages() {
        let raw = b"MOO/1 COMPLETE Success\r\nRequest-Id: 1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        let m = parse(raw).unwrap();
        assert_eq!(m.verb, Verb::Complete);
        assert_eq!(m.body, b"{}");
        assert!(parse(b"").is_err());
        assert!(parse(b"HTTP/1.1 200 OK\n\n").is_err());
        assert!(parse(b"MOO/1 REQUEST foo\n\n").is_err());
        assert!(parse(b"MOO/1 REQUEST foo\nRequest-Id: 1\nContent-Length: 9\n\nshort").is_err());
        assert!(parse(b"MOO/1 REQUEST foo\nRequest-Id: 1\n\nextra").is_err());
    }
}
