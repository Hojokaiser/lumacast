//! Minimal RTSP/1.0 message model and incremental decoder (enough for WFD).

use std::borrow::Cow;
use thiserror::Error;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartLine {
    Request { method: String, uri: String },
    Response { code: u16, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub start: StartLine,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Message {
    pub fn request(method: &str, uri: &str) -> Self {
        Self {
            start: StartLine::Request { method: method.to_owned(), uri: uri.to_owned() },
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn response(code: u16, reason: &str) -> Self {
        Self {
            start: StartLine::Response { code, reason: reason.to_owned() },
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn ok() -> Self {
        Self::response(200, "OK")
    }

    pub fn method(&self) -> Option<&str> {
        match &self.start {
            StartLine::Request { method, .. } => Some(method),
            StartLine::Response { .. } => None,
        }
    }

    pub fn uri(&self) -> Option<&str> {
        match &self.start {
            StartLine::Request { uri, .. } => Some(uri),
            StartLine::Response { .. } => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match &self.start {
            StartLine::Response { code, .. } => Some(*code),
            StartLine::Request { .. } => None,
        }
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Sets a header, replacing an existing one with the same name.
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        let value = value.into();
        match self.headers.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            Some(slot) => slot.1 = value,
            None => self.headers.push((name.to_owned(), value)),
        }
        self
    }

    pub fn with_body(self, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        let mut msg = self.with_header("Content-Type", content_type);
        msg.body = body.into();
        msg
    }

    pub fn cseq(&self) -> Option<u32> {
        self.header("CSeq")?.trim().parse().ok()
    }

    pub fn body_text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    /// Serializes the message. `Content-Length` is always derived from the body.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut head = match &self.start {
            StartLine::Request { method, uri } => format!("{method} {uri} RTSP/1.0\r\n"),
            StartLine::Response { code, reason } => format!("RTSP/1.0 {code} {reason}\r\n"),
        };
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case("Content-Length") {
                continue;
            }
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
        if !self.body.is_empty() {
            head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("malformed RTSP message: {0}")]
    Malformed(&'static str),
    #[error("RTSP message exceeds size limit")]
    TooLarge,
}

/// Incremental decoder: push bytes as they arrive, pull complete messages.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn next_message(&mut self) -> Result<Option<Message>, ParseError> {
        let noise = self.buf.iter().take_while(|b| matches!(b, b'\r' | b'\n')).count();
        if noise > 0 {
            self.buf.drain(..noise);
        }

        let Some(head_end) = find(&self.buf, b"\r\n\r\n") else {
            if self.buf.len() > MAX_HEADER_BYTES {
                return Err(ParseError::TooLarge);
            }
            return Ok(None);
        };

        let head = std::str::from_utf8(&self.buf[..head_end])
            .map_err(|_| ParseError::Malformed("header is not UTF-8"))?;
        let mut lines = head.split("\r\n");
        let start = parse_start_line(lines.next().unwrap_or_default())?;
        let mut headers = Vec::new();
        for line in lines {
            let (k, v) = line.split_once(':').ok_or(ParseError::Malformed("header line without ':'"))?;
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }

        let content_length = match headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Content-Length")) {
            Some((_, v)) => v.parse::<usize>().map_err(|_| ParseError::Malformed("bad Content-Length"))?,
            None => 0,
        };
        if content_length > MAX_BODY_BYTES {
            return Err(ParseError::TooLarge);
        }

        let total = head_end + 4 + content_length;
        if self.buf.len() < total {
            return Ok(None);
        }
        let body = self.buf[head_end + 4..total].to_vec();
        self.buf.drain(..total);
        Ok(Some(Message { start, headers, body }))
    }
}

fn parse_start_line(line: &str) -> Result<StartLine, ParseError> {
    if let Some(rest) = line.strip_prefix("RTSP/") {
        let mut parts = rest.splitn(3, ' ');
        let _version = parts.next();
        let code = parts
            .next()
            .and_then(|c| c.parse().ok())
            .ok_or(ParseError::Malformed("bad status code"))?;
        let reason = parts.next().unwrap_or_default().to_owned();
        return Ok(StartLine::Response { code, reason });
    }

    let mut parts = line.split(' ').filter(|p| !p.is_empty());
    let method = parts.next().ok_or(ParseError::Malformed("missing method"))?;
    let uri = parts.next().ok_or(ParseError::Malformed("missing request URI"))?;
    let version = parts.next().ok_or(ParseError::Malformed("missing RTSP version"))?;
    if !version.starts_with("RTSP/") {
        return Err(ParseError::Malformed("not an RTSP request"));
    }
    Ok(StartLine::Request { method: method.to_owned(), uri: uri.to_owned() })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_request_with_body() {
        let msg = Message::request("SET_PARAMETER", "rtsp://localhost/wfd1.0")
            .with_header("CSeq", "4")
            .with_body("text/parameters", "wfd_trigger_method: SETUP\r\n");
        let bytes = msg.to_bytes();
        let mut dec = Decoder::new();
        dec.push(&bytes);
        let parsed = dec.next_message().unwrap().unwrap();
        assert_eq!(parsed.method(), Some("SET_PARAMETER"));
        assert_eq!(parsed.cseq(), Some(4));
        assert_eq!(parsed.body_text(), "wfd_trigger_method: SETUP\r\n");
        assert!(dec.next_message().unwrap().is_none());
    }

    #[test]
    fn decodes_split_and_pipelined_messages() {
        let a = Message::ok().with_header("CSeq", "1").to_bytes();
        let b = Message::request("OPTIONS", "*").with_header("CSeq", "2").to_bytes();
        let mut all = a.clone();
        all.extend_from_slice(&b);

        let mut dec = Decoder::new();
        dec.push(&all[..5]);
        assert!(dec.next_message().unwrap().is_none());
        dec.push(&all[5..]);
        assert_eq!(dec.next_message().unwrap().unwrap().status(), Some(200));
        assert_eq!(dec.next_message().unwrap().unwrap().method(), Some("OPTIONS"));
    }

    #[test]
    fn waits_for_full_body() {
        let mut dec = Decoder::new();
        dec.push(b"RTSP/1.0 200 OK\r\nCSeq: 3\r\nContent-Length: 4\r\n\r\nab");
        assert!(dec.next_message().unwrap().is_none());
        dec.push(b"cd");
        assert_eq!(dec.next_message().unwrap().unwrap().body, b"abcd");
    }

    #[test]
    fn rejects_garbage() {
        let mut dec = Decoder::new();
        dec.push(b"HELLO\r\n\r\n");
        assert!(dec.next_message().is_err());
    }
}
