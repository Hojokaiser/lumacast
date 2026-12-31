//! RTP + MPEG-TS demultiplexer for the Wi-Fi Display stream.
//!
//! Used where GStreamer isn't available (Android): RTP packets in, H.264 access units
//! and AAC (ADTS) frames out, ready for a hardware decoder.

use std::collections::{HashMap, HashSet};

const TS_PACKET: usize = 188;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    H264,
    Aac,
    Lpcm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: StreamKind,
    /// Presentation time in microseconds (0 if the source sent none).
    pub pts_us: i64,
    /// H.264 Annex-B access unit, one or more ADTS frames, or an LPCM payload (see [`lpcm_samples`]).
    pub data: Vec<u8>,
}

/// Strips the RTP header (CSRCs, extension, padding); returns the payload.
pub fn rtp_payload(packet: &[u8]) -> Option<&[u8]> {
    if packet.len() < 12 || packet[0] >> 6 != 2 {
        return None;
    }
    let csrc = (packet[0] & 0x0F) as usize;
    let mut start = 12 + 4 * csrc;
    if packet[0] & 0x10 != 0 {
        let ext = packet.get(start..start + 4)?;
        start += 4 + 4 * u16::from_be_bytes([ext[2], ext[3]]) as usize;
    }
    let mut end = packet.len();
    if packet[0] & 0x20 != 0 {
        end = end.checked_sub(*packet.last()? as usize)?;
    }
    packet.get(start..end)
}

/// Wi-Fi Display LPCM (one PES payload: a 4-byte header, then big-endian 16-bit samples)
/// as native interleaved PCM16.
pub fn lpcm_samples(payload: &[u8]) -> Vec<i16> {
    payload.get(4..).unwrap_or_default().chunks_exact(2).map(|b| i16::from_be_bytes([b[0], b[1]])).collect()
}

struct Pes {
    kind: StreamKind,
    pts_us: i64,
    expected: Option<usize>,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct Demuxer {
    pmt_pid: Option<u16>,
    streams: HashMap<u16, StreamKind>,
    pending: HashMap<u16, Pes>,
    /// Streams that pad in the middle of a frame, so padding doesn't mark its end.
    pads_anywhere: HashSet<u16>,
    /// The stream whose frame was just finished by its padding.
    finished: Option<u16>,
}

/// More than this in one frame is a broken stream, not a picture.
const MAX_FRAME: usize = 8 * 1024 * 1024;

/// Whether an adaptation field (`p[4..]` of a TS packet) has padding. Only the last packet of a
/// frame is padded, so the frame can be shown at once instead of when the next one starts: on a
/// still desktop that is not before the next change.
fn is_padded(p: &[u8]) -> bool {
    let len = p[4] as usize;
    if len == 0 {
        return true; // a single byte of padding
    }
    let flags = p[5];
    let mut used = 1;
    if flags & 0x10 != 0 {
        used += 6; // PCR
    }
    if flags & 0x08 != 0 {
        used += 6; // OPCR
    }
    if flags & 0x04 != 0 {
        used += 1; // splice countdown
    }
    for extra in [0x02, 0x01] {
        if flags & extra != 0 {
            used += 1 + p.get(4 + 1 + used).map_or(0, |n| *n as usize);
        }
    }
    len > used
}

impl Demuxer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one RTP packet; returns every completed frame.
    pub fn push_rtp(&mut self, packet: &[u8]) -> Vec<Frame> {
        match rtp_payload(packet) {
            Some(payload) => self.push_ts(payload),
            None => Vec::new(),
        }
    }

    /// Feeds whole 188-byte TS packets.
    pub fn push_ts(&mut self, data: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        for packet in data.chunks_exact(TS_PACKET) {
            self.packet(packet, &mut out);
        }
        out
    }

    fn packet(&mut self, p: &[u8], out: &mut Vec<Frame>) {
        if p[0] != 0x47 || p[1] & 0x80 != 0 {
            return;
        }
        let start = p[1] & 0x40 != 0;
        let pid = u16::from_be_bytes([p[1] & 0x1F, p[2]]);
        let afc = (p[3] >> 4) & 0x3;
        let mut offset = 4;
        if afc & 0x2 != 0 {
            offset += 1 + p[4] as usize;
        }
        if afc & 0x1 == 0 || offset >= TS_PACKET {
            return;
        }
        let payload = &p[offset..];

        if pid == 0 {
            if start {
                self.parse_pat(payload);
            }
        } else if Some(pid) == self.pmt_pid {
            if start {
                self.parse_pmt(payload);
            }
        } else if let Some(kind) = self.streams.get(&pid).copied() {
            let last = afc & 0x2 != 0 && is_padded(p);
            self.pes(pid, kind, start, last, payload, out);
        }
    }

    fn section(payload: &[u8]) -> Option<&[u8]> {
        let pointer = *payload.first()? as usize;
        let section = payload.get(1 + pointer..)?;
        let len = (u16::from_be_bytes([*section.get(1)? & 0x0F, *section.get(2)?]) as usize).min(section.len() - 3);
        // Header (3) .. CRC (4) excluded by callers.
        section.get(..3 + len)
    }

    fn parse_pat(&mut self, payload: &[u8]) {
        let Some(s) = Self::section(payload) else { return };
        if s[0] != 0x00 || s.len() < 12 {
            return;
        }
        for entry in s[8..s.len() - 4].chunks_exact(4) {
            let program = u16::from_be_bytes([entry[0], entry[1]]);
            if program != 0 {
                self.pmt_pid = Some(u16::from_be_bytes([entry[2] & 0x1F, entry[3]]));
                return;
            }
        }
    }

    fn parse_pmt(&mut self, payload: &[u8]) {
        let Some(s) = Self::section(payload) else { return };
        if s[0] != 0x02 || s.len() < 16 {
            return;
        }
        let info_len = u16::from_be_bytes([s[10] & 0x0F, s[11]]) as usize;
        let mut i = 12 + info_len;
        let end = s.len() - 4;
        while i + 5 <= end {
            let stream_type = s[i];
            let pid = u16::from_be_bytes([s[i + 1] & 0x1F, s[i + 2]]);
            let es_len = u16::from_be_bytes([s[i + 3] & 0x0F, s[i + 4]]) as usize;
            let kind = match stream_type {
                0x1B => Some(StreamKind::H264),
                0x0F => Some(StreamKind::Aac),
                0x83 => Some(StreamKind::Lpcm),
                _ => None,
            };
            if let Some(kind) = kind {
                self.streams.insert(pid, kind);
            }
            i += 5 + es_len;
        }
    }

    fn pes(&mut self, pid: u16, kind: StreamKind, start: bool, last: bool, payload: &[u8], out: &mut Vec<Frame>) {
        let last = last && kind == StreamKind::H264 && !self.pads_anywhere.contains(&pid);
        if start {
            if let Some(done) = self.pending.remove(&pid) {
                if !done.data.is_empty() {
                    out.push(Frame { kind: done.kind, pts_us: done.pts_us, data: done.data });
                }
            }
            if payload.len() < 9 || payload[..3] != [0, 0, 1] {
                return;
            }
            let pes_len = u16::from_be_bytes([payload[4], payload[5]]) as usize;
            let header_len = payload[8] as usize;
            let mut pts_us = 0;
            if payload[7] & 0x80 != 0 && payload.len() >= 14 {
                let b = &payload[9..14];
                let pts = ((b[0] as i64 >> 1) & 0x07) << 30
                    | (b[1] as i64) << 22
                    | ((b[2] as i64) >> 1) << 15
                    | (b[3] as i64) << 7
                    | (b[4] as i64) >> 1;
                pts_us = pts * 100 / 9;
            }
            let body_start = (9 + header_len).min(payload.len());
            // PES_packet_length counts bytes after the length field; 0 = unbounded (video).
            let expected = (pes_len > 0).then(|| pes_len.saturating_sub(3 + header_len));
            let mut pes = Pes { kind, pts_us, expected, data: Vec::with_capacity(expected.unwrap_or(64 * 1024)) };
            pes.data.extend_from_slice(&payload[body_start..]);
            self.finish_or_keep(pid, pes, last, out);
        } else if let Some(pes) = self.pending.get_mut(&pid) {
            pes.data.extend_from_slice(payload);
            let done = pes.expected.map_or(last, |n| pes.data.len() >= n);
            if done || pes.data.len() > MAX_FRAME {
                if let Some(pes) = self.pending.remove(&pid) {
                    if done {
                        self.finish_or_keep(pid, pes, last, out);
                    }
                }
            }
        } else if self.finished == Some(pid) {
            // More of a frame that looked finished: this source pads anywhere.
            self.pads_anywhere.insert(pid);
        }
    }

    fn finish_or_keep(&mut self, pid: u16, mut pes: Pes, last: bool, out: &mut Vec<Frame>) {
        if self.finished == Some(pid) {
            self.finished = None;
        }
        match pes.expected {
            Some(n) if pes.data.len() >= n => {
                pes.data.truncate(n);
                out.push(Frame { kind: pes.kind, pts_us: pes.pts_us, data: pes.data });
            }
            None if last => {
                self.finished = Some(pid);
                out.push(Frame { kind: pes.kind, pts_us: pes.pts_us, data: pes.data });
            }
            _ => {
                self.pending.insert(pid, pes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lpcm_skips_its_header_and_is_big_endian() {
        assert_eq!(lpcm_samples(&[0xA0, 6, 0, 0x11, 0x01, 0x02, 0xFF, 0xFE]), vec![0x0102, -2]);
        assert!(lpcm_samples(&[0xA0, 6]).is_empty());
    }

    fn ts(pid: u16, start: bool, payload: &[u8]) -> Vec<u8> {
        // Pads with an adaptation field so every packet is exactly 188 bytes.
        let mut p = vec![0x47, ((start as u8) << 6) | (pid >> 8) as u8, pid as u8];
        let room = TS_PACKET - 4;
        assert!(payload.len() <= room);
        if payload.len() == room {
            p.push(0x10);
        } else {
            p.push(0x30);
            let af_len = room - payload.len() - 1;
            p.push(af_len as u8);
            if af_len > 0 {
                p.push(0);
                p.extend(std::iter::repeat(0xFF).take(af_len - 1));
            }
        }
        p.extend_from_slice(payload);
        assert_eq!(p.len(), TS_PACKET);
        p
    }

    fn section(table: u8, body: &[u8]) -> Vec<u8> {
        let len = body.len() + 5 + 4; // after length: 5 header bytes + body + CRC
        let mut s = vec![0, table, 0xB0 | (len >> 8) as u8, len as u8, 0, 1, 0xC1, 0, 0];
        s.extend_from_slice(body);
        s.extend_from_slice(&[0, 0, 0, 0]);
        s
    }

    fn pes(stream_id: u8, pts: i64, body: &[u8], bounded: bool) -> Vec<u8> {
        let header = [
            0x21 | (((pts >> 30) & 0x07) << 1) as u8,
            (pts >> 22) as u8,
            (((pts >> 15) & 0x7F) << 1) as u8 | 1,
            (pts >> 7) as u8,
            ((pts & 0x7F) << 1) as u8 | 1,
        ];
        let len = if bounded { 3 + header.len() + body.len() } else { 0 };
        let mut p = vec![0, 0, 1, stream_id, (len >> 8) as u8, len as u8, 0x80, 0x80, header.len() as u8];
        p.extend_from_slice(&header);
        p.extend_from_slice(body);
        p
    }

    fn rtp(payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80, 33, 0, 1, 0, 0, 0, 0, 1, 2, 3, 4];
        p.extend_from_slice(payload);
        p
    }

    #[test]
    fn rtp_header_with_csrc_and_padding() {
        let mut p = vec![0xA1, 33, 0, 1, 0, 0, 0, 0, 1, 2, 3, 4, 9, 9, 9, 9];
        p.extend_from_slice(&[1, 2, 3, 0, 0, 2]);
        assert_eq!(rtp_payload(&p), Some(&[1, 2, 3, 0][..]));
        assert_eq!(rtp_payload(&[0x40; 12]), None);
    }

    #[test]
    fn demuxes_video_and_audio() {
        let pat = section(0x00, &[0, 1, 0xE1, 0x00]); // program 1 -> PMT PID 0x100
        let pmt = section(0x02, &[0xF0, 0x00, 0xF0, 0x00, 0x1B, 0xF0, 0x11, 0xF0, 0x00, 0x0F, 0xF1, 0x00, 0xF0, 0x00]);
        let video: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let video_pes = pes(0xE0, 90_000, &video, false);
        let audio_pes = pes(0xC0, 45_000, &[0xFF, 0xF1, 1, 2, 3], true);

        let mut stream = Vec::new();
        stream.extend(ts(0, true, &pat));
        stream.extend(ts(0x100, true, &pmt));
        stream.extend(ts(0x1011, true, &video_pes[..184]));
        stream.extend(ts(0x1011, false, &video_pes[184..]));
        stream.extend(ts(0x1100, true, &audio_pes));
        // A frame that fills its packets exactly ends when the next one starts.
        let full = pes(0xE0, 93_000, &[7; 170], false);
        assert_eq!(full.len(), 184);
        stream.extend(ts(0x1011, true, &full));
        stream.extend(ts(0x1011, true, &pes(0xE0, 96_000, &[0, 0, 0, 1], false)));

        let mut d = Demuxer::new();
        let mut frames = Vec::new();
        for chunk in stream.chunks(TS_PACKET * 7) {
            frames.extend(d.push_rtp(&rtp(chunk)));
        }
        assert_eq!(frames.len(), 4);
        // Complete with its last packet, before anything else arrives.
        assert_eq!(frames[0], Frame { kind: StreamKind::H264, pts_us: 1_000_000, data: video });
        assert_eq!(frames[1], Frame { kind: StreamKind::Aac, pts_us: 500_000, data: vec![0xFF, 0xF1, 1, 2, 3] });
        assert_eq!(frames[2].data, [7; 170]);
        assert_eq!(frames[3].data, [0, 0, 0, 1]);
    }

    #[test]
    fn padding_is_told_from_a_clock_reference() {
        let field = |len: u8, flags: u8| [&[0x47, 0, 0, 0x30, len, flags][..], &[0; 182]].concat();
        assert!(!is_padded(&field(7, 0x10)), "just a PCR");
        assert!(is_padded(&field(9, 0x10)));
        assert!(!is_padded(&field(1, 0x40)), "just flags");
        assert!(is_padded(&field(2, 0)) && is_padded(&field(0, 0)));
    }

    #[test]
    fn a_source_that_pads_in_the_middle_is_noticed() {
        let mut d = Demuxer::new();
        d.streams.insert(0x1011, StreamKind::H264);
        let frame = |d: &mut Demuxer, pts| {
            let whole = pes(0xE0, pts, &[5; 60], false);
            let mut out = d.push_ts(&ts(0x1011, true, &whole[..40]));
            out.extend(d.push_ts(&ts(0x1011, false, &whole[40..])));
            out
        };
        assert_eq!(frame(&mut d, 0)[0].data.len(), 26, "the first frame is cut");
        assert!(frame(&mut d, 1).is_empty());
        assert_eq!(frame(&mut d, 2)[0].data, [5; 60], "from then on they are whole");
    }
}
