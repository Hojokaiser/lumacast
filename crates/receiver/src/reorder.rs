//! Puts RTP packets back in order before the MPEG-TS demuxer sees them.
//!
//! Wi-Fi sometimes delivers packets out of order. A packet that arrives early waits until the
//! gap before it is filled, but never longer than the latency setting: then the gap is skipped
//! (the decoder hides the loss). This is LumaCast's jitter buffer; "lower = less lag, higher =
//! smoother on bad Wi-Fi".

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// A jump further ahead than this means the stream restarted or a long burst was lost: start over.
const MAX_AHEAD: u16 = 4096;

pub struct Reorder {
    wait: Duration,
    next: Option<u16>,
    /// Place 0 is the packet `next`. Never ends with an empty place.
    held: VecDeque<Option<(Instant, Vec<u8>)>>,
    lost: bool,
}

fn sequence(packet: &[u8]) -> Option<u16> {
    (packet.len() >= 12 && packet[0] >> 6 == 2).then(|| u16::from_be_bytes([packet[2], packet[3]]))
}

impl Reorder {
    pub fn new(wait: Duration) -> Self {
        Self { wait, next: None, held: VecDeque::new(), lost: false }
    }

    /// Takes one packet; hands the packets that can be played now to `play`, in order.
    pub fn push(&mut self, packet: &[u8], now: Instant, mut play: impl FnMut(&[u8])) {
        let Some(seq) = sequence(packet) else { return };
        let next = *self.next.get_or_insert(seq);
        let mut ahead = seq.wrapping_sub(next);
        if ahead > u16::MAX / 2 && u16::MAX - ahead <= 1000 {
            // A duplicate, or a packet we already gave up on.
            return;
        }
        if ahead >= MAX_AHEAD {
            // The source restarted its numbering, or a lot is missing.
            self.lost = true;
            self.held.clear();
            self.next = Some(seq);
            ahead = 0;
        }
        if ahead == 0 {
            // The usual case: the packet everyone waits for. No copy needed.
            play(packet);
            self.held.pop_front();
            self.next = Some(seq.wrapping_add(1));
        } else {
            let place = usize::from(ahead);
            if self.held.len() <= place {
                self.held.resize_with(place + 1, || None);
            }
            self.held[place].get_or_insert_with(|| (now, packet.to_vec()));
        }
        self.poll(now, play);
    }

    /// Plays what is ready. Also called when nothing arrived for a while, so a gap doesn't hold
    /// packets forever.
    pub fn poll(&mut self, now: Instant, mut play: impl FnMut(&[u8])) {
        while let Some(first) = self.held.iter().position(Option::is_some) {
            if first > 0 {
                // A gap: wait for it, but not longer than the latency setting.
                let waited = self.held[first].as_ref().map_or(Duration::ZERO, |(arrived, _)| now.duration_since(*arrived));
                if waited < self.wait {
                    return;
                }
                self.lost = true;
                self.held.drain(..first);
            }
            if let Some(Some((_, packet))) = self.held.pop_front() {
                play(&packet);
            }
            self.next = self.next.map(|n| n.wrapping_add(first as u16 + 1));
        }
        self.held.clear();
    }

    /// Whether packets were given up on since the last call.
    pub fn take_lost(&mut self) -> bool {
        std::mem::take(&mut self.lost)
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

    fn push(r: &mut Reorder, seq: u16, now: Instant) -> Vec<u16> {
        let mut out = Vec::new();
        r.push(&rtp(seq), now, |p| out.push(u16::from_be_bytes([p[2], p[3]])));
        out
    }

    fn poll(r: &mut Reorder, now: Instant) -> Vec<u16> {
        let mut out = Vec::new();
        r.poll(now, |p| out.push(u16::from_be_bytes([p[2], p[3]])));
        out
    }

    #[test]
    fn out_of_order_packets_come_out_in_order() {
        let mut r = Reorder::new(Duration::from_millis(80));
        let t = Instant::now();
        assert_eq!(push(&mut r, 10, t), [10]);
        assert!(push(&mut r, 12, t).is_empty());
        assert_eq!(push(&mut r, 11, t), [11, 12]);
        assert!(push(&mut r, 11, t).is_empty(), "duplicates are dropped");
        assert!(push(&mut r, 14, t).is_empty());
        assert!(push(&mut r, 16, t).is_empty());
        assert!(push(&mut r, 14, t).is_empty(), "waiting duplicates too");
        assert_eq!(push(&mut r, 13, t), [13, 14]);
        assert_eq!(push(&mut r, 15, t), [15, 16]);
        assert!(!r.take_lost());
    }

    #[test]
    fn a_gap_is_skipped_after_the_wait() {
        let mut r = Reorder::new(Duration::from_millis(80));
        let t = Instant::now();
        push(&mut r, 65535, t);
        assert!(push(&mut r, 1, t).is_empty());
        assert!(poll(&mut r, t + Duration::from_millis(40)).is_empty());
        assert!(!r.take_lost());
        assert_eq!(poll(&mut r, t + Duration::from_millis(90)), [1]);
        assert!(r.take_lost());
        assert!(!r.take_lost(), "told once");
        assert_eq!(push(&mut r, 2, t), [2]);
    }

    #[test]
    fn a_restart_is_followed() {
        let mut r = Reorder::new(Duration::from_millis(80));
        let t = Instant::now();
        push(&mut r, 30000, t);
        assert_eq!(push(&mut r, 5, t), [5]);
        assert_eq!(push(&mut r, 20000, t), [20000]);
        assert_eq!(push(&mut r, 20001, t), [20001]);
    }
}
