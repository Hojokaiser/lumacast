//! Miracast over Infrastructure (MS-MICE).
//!
//! With MICE the Windows source streams over the normal LAN instead of a Wi-Fi
//! Direct link, so the receiver stays connected to the user's Wi-Fi.
//!
//! Flow:
//! 1. The sink advertises itself (Wi-Fi P2P device info plus DNS-SD `_display._tcp`).
//! 2. The source connects to the sink on TCP 7250 and sends `SOURCE_READY`.
//! 3. The sink opens the WFD RTSP connection to the source's IP and RTSP port.
//! 4. `STOP_PROJECTION` (or closing the socket) ends the session.
//!
//! Values follow [MS-MICE] v20240423 section 2.2: big-endian; `Size` covers the
//! entire message; TLV = type(1) length(2) value.
//!
//! Security: this receiver advertises no stream encryption or PIN support, so a
//! conforming source starts directly with SOURCE_READY. SESSION_REQUEST,
//! SECURITY_HANDSHAKE and PIN messages are "unexpected" for us (3.1.5.8).

pub mod discovery;

use thiserror::Error;

pub const MICE_PORT: u16 = 7250;
pub const DEFAULT_SOURCE_RTSP_PORT: u16 = 7236;
pub const PROTOCOL_VERSION: u8 = 1;
const HEADER_LEN: usize = 4;
const TLV_HEADER_LEN: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    SourceReady,
    StopProjection,
    SecurityHandshake,
    SessionRequest,
    PinChallenge,
    PinResponse,
    Unknown(u8),
}

impl From<u8> for Command {
    fn from(v: u8) -> Self {
        match v {
            1 => Self::SourceReady,
            2 => Self::StopProjection,
            3 => Self::SecurityHandshake,
            4 => Self::SessionRequest,
            5 => Self::PinChallenge,
            6 => Self::PinResponse,
            other => Self::Unknown(other),
        }
    }
}

impl From<Command> for u8 {
    fn from(c: Command) -> u8 {
        match c {
            Command::SourceReady => 1,
            Command::StopProjection => 2,
            Command::SecurityHandshake => 3,
            Command::SessionRequest => 4,
            Command::PinChallenge => 5,
            Command::PinResponse => 6,
            Command::Unknown(v) => v,
        }
    }
}

/// TLV type codes.
pub mod tlv {
    pub const FRIENDLY_NAME: u8 = 0x00;
    pub const RTSP_PORT: u8 = 0x02;
    pub const SOURCE_ID: u8 = 0x03;
    pub const SECURITY_TOKEN: u8 = 0x04;
    pub const SECURITY_OPTIONS: u8 = 0x05;
    pub const PIN_CHALLENGE: u8 = 0x06;
    pub const PIN_RESPONSE_REASON: u8 = 0x07;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tlv {
    pub ty: u8,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub version: u8,
    pub command: Command,
    pub tlvs: Vec<Tlv>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    #[error("MICE frame too short ({0} bytes)")]
    TooShort(usize),
    #[error("MICE TLV overruns the frame")]
    TlvOverrun,
    #[error("MICE message too large to encode")]
    TooLarge,
}

impl Message {
    pub fn new(command: Command) -> Self {
        Self { version: PROTOCOL_VERSION, command, tlvs: Vec::new() }
    }

    pub fn with_tlv(mut self, ty: u8, value: impl Into<Vec<u8>>) -> Self {
        self.tlvs.push(Tlv { ty, value: value.into() });
        self
    }

    pub fn tlv(&self, ty: u8) -> Option<&[u8]> {
        self.tlvs.iter().find(|t| t.ty == ty).map(|t| t.value.as_slice())
    }

    /// The source's display name.
    ///
    /// [MS-MICE] 2.2.7.1 says UTF-16 (max 520 bytes) without naming the byte order, and
    /// 2.2 makes big-endian the default. We accept either order (detected from which
    /// byte of each pair is zero for ASCII text) and fall back to UTF-8.
    pub fn friendly_name(&self) -> Option<String> {
        let raw = self.tlv(tlv::FRIENDLY_NAME)?;
        let even = raw.len() >= 2 && raw.len() % 2 == 0;
        let zeros_high = raw.iter().step_by(2).filter(|b| **b == 0).count();
        let zeros_low = raw.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
        let name = if even && (zeros_high > 0 || zeros_low > 0) {
            let big_endian = zeros_high >= zeros_low;
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| if big_endian { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
                .collect();
            // GNOME Network Displays puts a byte order mark in front.
            String::from_utf16_lossy(&units).trim_start_matches('\u{feff}').to_owned()
        } else {
            String::from_utf8_lossy(raw).into_owned()
        };
        Some(name.trim_end_matches('\0').to_owned())
    }

    pub fn rtsp_port(&self) -> Option<u16> {
        match self.tlv(tlv::RTSP_PORT)? {
            [hi, lo] => Some(u16::from_be_bytes([*hi, *lo])),
            _ => None,
        }
    }

    pub fn source_id(&self) -> Option<&[u8]> {
        self.tlv(tlv::SOURCE_ID)
    }

    /// STOP_PROJECTION sent by the sink for a graceful disconnect (3.1.4).
    pub fn stop_projection(friendly_name: &str, source_id: Option<&[u8]>) -> Self {
        let name: Vec<u8> = friendly_name
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .take(520)
            .collect();
        let mut msg = Self::new(Command::StopProjection).with_tlv(tlv::FRIENDLY_NAME, name);
        if let Some(id) = source_id {
            msg = msg.with_tlv(tlv::SOURCE_ID, id.to_vec());
        }
        msg
    }

    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        for t in &self.tlvs {
            let len = u16::try_from(t.value.len()).map_err(|_| Error::TooLarge)?;
            body.push(t.ty);
            body.extend_from_slice(&len.to_be_bytes());
            body.extend_from_slice(&t.value);
        }
        let size = u16::try_from(HEADER_LEN + body.len()).map_err(|_| Error::TooLarge)?;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.push(self.version);
        out.push(self.command.into());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decodes one complete frame (header included).
    pub fn decode(frame: &[u8]) -> Result<Self, Error> {
        if frame.len() < HEADER_LEN {
            return Err(Error::TooShort(frame.len()));
        }
        let mut tlvs = Vec::new();
        let mut rest = &frame[HEADER_LEN..];
        while !rest.is_empty() {
            if rest.len() < TLV_HEADER_LEN {
                return Err(Error::TlvOverrun);
            }
            let ty = rest[0];
            let len = u16::from_be_bytes([rest[1], rest[2]]) as usize;
            let end = TLV_HEADER_LEN + len;
            if rest.len() < end {
                return Err(Error::TlvOverrun);
            }
            tlvs.push(Tlv { ty, value: rest[TLV_HEADER_LEN..end].to_vec() });
            rest = &rest[end..];
        }
        Ok(Self { version: frame[2], command: frame[3].into(), tlvs })
    }
}

/// Splits a TCP byte stream into MICE messages.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn next_message(&mut self) -> Result<Option<Message>, Error> {
        if self.buf.len() < 2 {
            return Ok(None);
        }
        let size = u16::from_be_bytes([self.buf[0], self.buf[1]]) as usize;
        if size < HEADER_LEN {
            return Err(Error::TooShort(size));
        }
        if self.buf.len() < size {
            return Ok(None);
        }
        let frame: Vec<u8> = self.buf.drain(..size).collect();
        Message::decode(&frame).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16le(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn roundtrip_source_ready() {
        let msg = Message::new(Command::SourceReady)
            .with_tlv(tlv::FRIENDLY_NAME, utf16le("DESKTOP-42"))
            .with_tlv(tlv::RTSP_PORT, 7236u16.to_be_bytes())
            .with_tlv(tlv::SOURCE_ID, [0xAB; 16]);
        let bytes = msg.encode().unwrap();
        assert_eq!(u16::from_be_bytes([bytes[0], bytes[1]]) as usize, bytes.len());

        let mut dec = Decoder::default();
        dec.push(&bytes[..7]);
        assert!(dec.next_message().unwrap().is_none());
        dec.push(&bytes[7..]);
        let parsed = dec.next_message().unwrap().unwrap();
        assert_eq!(parsed.command, Command::SourceReady);
        assert_eq!(parsed.friendly_name().as_deref(), Some("DESKTOP-42"));
        assert_eq!(parsed.rtsp_port(), Some(7236));
        assert_eq!(parsed.source_id().map(<[u8]>::len), Some(16));
    }

    #[test]
    fn utf16_big_endian_friendly_name() {
        let be: Vec<u8> = "Surface".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let msg = Message::new(Command::SourceReady).with_tlv(tlv::FRIENDLY_NAME, be);
        assert_eq!(msg.friendly_name().as_deref(), Some("Surface"));
    }

    #[test]
    fn utf8_friendly_name_fallback() {
        let msg = Message::new(Command::SourceReady).with_tlv(tlv::FRIENDLY_NAME, b"Laptop".to_vec());
        assert_eq!(msg.friendly_name().as_deref(), Some("Laptop"));
    }

    #[test]
    fn rejects_overrunning_tlv() {
        let frame = [0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x10, 0x41];
        assert_eq!(Message::decode(&frame), Err(Error::TlvOverrun));
    }

    #[test]
    fn stop_projection_without_tlvs() {
        let bytes = Message::new(Command::StopProjection).encode().unwrap();
        assert_eq!(bytes, [0x00, 0x04, 0x01, 0x02]);
    }
}
