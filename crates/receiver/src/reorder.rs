//! Puts RTP packets back in order before the MPEG-TS demuxer sees them.
//!
//! Wi-Fi sometimes delivers packets out of order. A packet that arrives early waits until the
//! gap before it is filled, but never longer than the latency setting: then the gap is skipped
//! (the decoder hides the loss). This is LumaCast's jitter buffer; "lower = less lag, higher =
//! smoother on bad Wi-Fi".

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// More waiting packets than this means the stream restarted or a burst was lost: start over.
const MAX_HELD: usize = 4096;

pub struct Reorder {
    wait: Duration,
    next: Option<u16>,
    /// Keyed by distance from `next`, so the map is in playing order.
    held: BTreeMap<u16, (Instant, Vec<u8>)>,
}

fn sequence(packet: &[u8]) -> Option<u16> {
    (packet.len() >= 12 && packet[0] >> 6 == 2).then(|| u16::from_be_bytes([packet[2], packet[3]]))
}

impl Reorder {
    pub fn new(wait: Duration) -> Self {
        Self { wait, next: None, held: BTreeMap::new() }
    }

    /// Takes one packet; returns the packets that can be played now, in order.
    pub fn push(&mut self, packet: &[u8], now: Instant) -> Vec<Vec<u8>> {
        let Some(seq) = sequence(packet) else { return Vec::new() };
        let next = *self.next.get_or_insert(seq);
        let ahead = seq.wrapping_sub(next);
        if ahead > u16::MAX / 2 {
            // Behind `next`: a duplicate or a packet we already gave up on. A big jump back
            // means the source restarted its numbering.
            if u16::MAX - ahead > 1000 {
                self.reset(seq);
                return self.push(packet, now);
            }
            return Vec::new();
        }
        if self.held.len() >= MAX_HELD {
            self.reset(seq);
            return self.push(packet, now);
        }
        self.held.entry(ahead).or_insert_with(|| (now, packet.to_vec()));
        self.release(now)
    }

    /// Called when nothing arrived for a while, so a gap doesn't hold packets forever.
    pub fn poll(&mut self, now: Instant) -> Vec<Vec<u8>> {
        self.release(now)
    }

    fn reset(&mut self, seq: u16) {
        self.held.clear();
        self.next = Some(seq);
    }

    fn release(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let Some((&ahead, (arrived, _))) = self.held.first_key_value() else { break };
            // The next packet is here, or the gap before it has waited long enough.
            if ahead != 0 && now.duration_since(*arrived) < self.wait {
                break;
            }
            let (_, (_, packet)) = self.held.pop_first().expect("checked above");
            out.push(packet);
            let step = ahead.wrapping_add(1);
            self.next = self.next.map(|n| n.wrapping_add(step));
            self.held = std::mem::take(&mut self.held).into_iter().map(|(k, v)| (k.wrapping_sub(step), v)).collect();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtp(seq: u16) -> Vec<u8> {
        let mut p = vec![0x80, 33, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, seq as u8];
        p[2..4].copy_from_slice(&seq.to_be_bytes());
        p
    }

    fn seqs(packets: &[Vec<u8>]) -> Vec<u16> {
        packets.iter().map(|p| u16::from_be_bytes([p[2], p[3]])).collect()
    }

    #[test]
    fn out_of_order_packets_come_out_in_order() {
        let mut r = Reorder::new(Duration::from_millis(80));
        let t = Instant::now();
        assert_eq!(seqs(&r.push(&rtp(10), t)), [10]);
        assert!(r.push(&rtp(12), t).is_empty());
        assert_eq!(seqs(&r.push(&rtp(11), t)), [11, 12]);
        assert!(r.push(&rtp(11), t).is_empty(), "duplicates are dropped");
    }

    #[test]
    fn a_gap_is_skipped_after_the_wait() {
        let mut r = Reorder::new(Duration::from_millis(80));
        let t = Instant::now();
        r.push(&rtp(65535), t);
        assert!(r.push(&rtp(1), t).is_empty());
        assert!(r.poll(t + Duration::from_millis(40)).is_empty());
        assert_eq!(seqs(&r.poll(t + Duration::from_millis(90))), [1]);
        assert_eq!(seqs(&r.push(&rtp(2), t)), [2]);
    }

    #[test]
    fn a_restart_is_followed() {
        let mut r = Reorder::new(Duration::from_millis(80));
        let t = Instant::now();
        r.push(&rtp(30000), t);
        assert_eq!(seqs(&r.push(&rtp(5), t)), [5]);
    }
}
