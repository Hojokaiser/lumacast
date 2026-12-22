//! AAC-LC sound, decoded in Rust by Symphonia's AAC decoder (MPL-2.0), which only does the
//! Low Complexity profile. The patents on AAC-LC have expired; HE-AAC (SBR/PS) and later AAC
//! profiles are not decoded and never offered to senders.
//!
//! Miracast sends AAC in MPEG-TS as ADTS frames. Each frame is checked to be AAC-LC, at most two
//! channels, and decoded to interleaved 16-bit samples.

use anyhow::{anyhow, bail, Result};
use symphonia_codec_aac::AacDecoder;
use symphonia_core::audio::{Channels, SampleBuffer};
use symphonia_core::codecs::{CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_AAC};
use symphonia_core::formats::Packet;

const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// One ADTS frame's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adts {
    /// MPEG-4 audio object type (2 = AAC-LC).
    pub object_type: u8,
    pub rate_index: u8,
    pub channels: u8,
    pub header_len: usize,
    pub frame_len: usize,
}

pub fn parse_adts(data: &[u8]) -> Option<Adts> {
    if data.len() < 7 || data[0] != 0xFF || data[1] & 0xF6 != 0xF0 {
        return None;
    }
    let protection_absent = data[1] & 1 == 1;
    let frame_len = (usize::from(data[3] & 3) << 11) | (usize::from(data[4]) << 3) | usize::from(data[5] >> 5);
    Some(Adts {
        object_type: (data[2] >> 6) + 1,
        rate_index: (data[2] >> 2) & 0xF,
        channels: ((data[2] & 1) << 2) | (data[3] >> 6),
        header_len: if protection_absent { 7 } else { 9 },
        frame_len,
    })
}

pub struct AacLc {
    decoder: Option<(Adts, AacDecoder)>,
    samples: Option<SampleBuffer<i16>>,
}

impl Default for AacLc {
    fn default() -> Self {
        Self::new()
    }
}

impl AacLc {
    pub fn new() -> Self {
        Self { decoder: None, samples: None }
    }

    /// Decodes every ADTS frame in `data` (one PES payload). Returns the sample rate, the
    /// channel count and interleaved 16-bit samples.
    pub fn decode(&mut self, mut data: &[u8]) -> Result<(u32, u16, Vec<i16>)> {
        let mut out = Vec::new();
        let mut format = (48_000, 2);
        while let Some(h) = parse_adts(data) {
            if h.frame_len < h.header_len || h.frame_len > data.len() {
                break;
            }
            if h.object_type != 2 {
                bail!("only AAC-LC is supported (the sender used AAC object type {})", h.object_type);
            }
            if !(1..=2).contains(&h.channels) {
                bail!("unsupported AAC channel configuration {}", h.channels);
            }
            let rate = *RATES.get(usize::from(h.rate_index)).ok_or_else(|| anyhow!("bad AAC sample rate"))?;
            let same = matches!(&self.decoder, Some((old, _)) if old.rate_index == h.rate_index && old.channels == h.channels);
            if !same {
                let asc = (u16::from(h.object_type) << 11) | (u16::from(h.rate_index) << 7) | (u16::from(h.channels) << 3);
                let mut params = CodecParameters::new();
                params
                    .for_codec(CODEC_TYPE_AAC)
                    .with_sample_rate(rate)
                    .with_channels(if h.channels == 1 { Channels::FRONT_LEFT } else { Channels::FRONT_LEFT | Channels::FRONT_RIGHT })
                    .with_extra_data(asc.to_be_bytes().to_vec().into_boxed_slice());
                let dec = AacDecoder::try_new(&params, &DecoderOptions::default()).map_err(|e| anyhow!("AAC-LC decoder: {e}"))?;
                self.decoder = Some((h, dec));
                self.samples = None;
            }
            let (_, dec) = self.decoder.as_mut().expect("set above");
            let packet = Packet::new_from_slice(0, 0, 1024, &data[h.header_len..h.frame_len]);
            match dec.decode(&packet) {
                Ok(audio) => {
                    let spec = *audio.spec();
                    let buf = self.samples.get_or_insert_with(|| SampleBuffer::new(audio.capacity() as u64, spec));
                    if buf.capacity() < audio.capacity() * spec.channels.count() {
                        *buf = SampleBuffer::new(audio.capacity() as u64, spec);
                    }
                    buf.copy_interleaved_ref(audio);
                    out.extend_from_slice(buf.samples());
                    format = (spec.rate, spec.channels.count() as u16);
                }
                // A damaged frame (lost packets): skip it.
                Err(_) => {}
            }
            data = &data[h.frame_len..];
        }
        Ok((format.0, format.1, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adts_header_fields() {
        // AAC-LC, 48 kHz (index 3), stereo, 371-byte frame, no CRC.
        let h = parse_adts(&[0xFF, 0xF1, 0x4C, 0x80, 0x2E, 0x7F, 0xFC]).unwrap();
        assert_eq!(h, Adts { object_type: 2, rate_index: 3, channels: 2, header_len: 7, frame_len: 371 });
    }

    /// LUMACAST_ADTS=<file.aac> cargo test -p lumacast-receiver -- --ignored decodes_real_adts
    #[test]
    #[ignore = "needs an ADTS file"]
    fn decodes_real_adts() {
        let data = std::fs::read(std::env::var("LUMACAST_ADTS").unwrap()).unwrap();
        let (rate, channels, samples) = AacLc::new().decode(&data).unwrap();
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
        eprintln!("rate {rate} channels {channels} samples {} peak {peak}", samples.len());
        assert_eq!((rate, channels), (48_000, 2));
        assert!(samples.len() > 48_000 * 2 * 3 && peak > 1000);
    }

    #[test]
    fn he_aac_is_refused() {
        // Object type 5 can't be signalled in ADTS; profile 3 (object type 4, LTP) stands in.
        let mut frame = vec![0xFF, 0xF1, 0xCC, 0x80, 0x01, 0x1F, 0xFC];
        frame.extend_from_slice(&[0; 1]);
        assert!(AacLc::new().decode(&frame).is_err());
    }
}
