//! Opus-Ausgabe: eingebauter Encoder in einer Ogg-Datei (RFC 7845).
//!
//! Opus arbeitet mit 48 kHz; andere Eingaben werden vorher umgerechnet. Der
//! Pre-Skip entspricht dem Vorlauf des Encoders, und die Granulposition der
//! letzten Seite schneidet das Ende ab. So ist die dekodierte Datei genau so
//! lang wie die Eingabe und liegt zeitlich auf ihr.

use crate::resample::Resampler;
use crate::{AudioSource, IoError, Result};
use std::io::Write;
use tiu_audio_ducker_opus::{Encoder, FRAME, MAX_PACKET};

/// Fest, damit gleiche Eingaben bitgleiche Dateien ergeben.
const SERIAL: u32 = 0x5449_5541;
/// Soviele Pakete (je 20 ms) kommen höchstens auf eine Seite.
const PACKETS_PER_PAGE: usize = 50;

fn failed(e: impl std::fmt::Display) -> IoError {
    IoError::Encode(e.to_string())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

struct Pages<W: Write> {
    out: W,
    sequence: u32,
}

impl<W: Write> Pages<W> {
    fn page(&mut self, flags: u8, granule: i64, packets: &[&[u8]]) -> Result<()> {
        let mut segments = Vec::new();
        for p in packets {
            segments.extend(std::iter::repeat_n(255u8, p.len() / 255));
            segments.push((p.len() % 255) as u8);
        }
        assert!(segments.len() <= 255, "zu viele Segmente");
        let mut page = Vec::with_capacity(
            27 + segments.len() + packets.iter().map(|p| p.len()).sum::<usize>(),
        );
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&SERIAL.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(segments.len() as u8);
        page.extend_from_slice(&segments);
        for p in packets {
            page.extend_from_slice(p);
        }
        let crc = crc32(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        self.out.write_all(&page)?;
        self.sequence += 1;
        Ok(())
    }
}

/// Liest `src` bis zum Ende und schreibt sie als Ogg Opus.
pub(crate) fn write(
    src: &mut dyn AudioSource,
    out: impl Write,
    kbps: u32,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let spec = src.spec();
    let channels = spec.channels as usize;
    if !(1..=2).contains(&channels) {
        return Err(failed(format!("Opus mit {channels} Kanälen")));
    }
    let mut enc = Encoder::new(channels, kbps as i32 * 1000).map_err(failed)?;
    let pre_skip = enc.lookahead().map_err(failed)?;
    let mut resampler =
        (spec.sample_rate != 48_000).then(|| Resampler::new(spec.sample_rate, 48_000, channels));
    let total = src.total_frames();
    let length = resampler.as_ref().map_or(total, |r| r.output_len(total));
    // So viele Frames müssen kodiert sein, damit nach Pre-Skip alles da ist.
    let target = (length + pre_skip as u64).div_ceil(FRAME as u64) * FRAME as u64;
    let end_granule = (length + pre_skip as u64) as i64;

    let mut pages = Pages { out, sequence: 0 };
    let mut head = Vec::from(*b"OpusHead");
    head.push(1);
    head.push(channels as u8);
    head.extend_from_slice(&(pre_skip as u16).to_le_bytes());
    head.extend_from_slice(&spec.sample_rate.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    pages.page(0x02, 0, &[&head])?;
    let mut tags = Vec::from(*b"OpusTags");
    let vendor = b"TIU Audio Ducker";
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    pages.page(0x00, 0, &[&tags])?;

    let mut input = vec![Vec::new(); channels];
    let mut ready: Vec<Vec<f32>> = vec![Vec::new(); channels];
    let mut block = vec![0.0f32; FRAME * channels];
    let mut packet = vec![0u8; MAX_PACKET];
    let mut queued: Vec<Vec<u8>> = Vec::new();
    let mut encoded = 0u64;
    let mut eof = false;
    while encoded < target {
        if cancelled() {
            return Err(IoError::Cancelled);
        }
        // Genug Frames für ein Paket sammeln.
        while ready[0].len() < FRAME && !eof {
            let n = src.read(&mut input, 4096)?;
            match resampler.as_mut() {
                Some(r) => r.process(&input, n, n == 0, &mut ready),
                None => {
                    for (r, c) in ready.iter_mut().zip(&input) {
                        r.extend_from_slice(&c[..n]);
                    }
                }
            }
            eof = n == 0;
        }
        // Am Ende mit Stille auffüllen.
        for r in &mut ready {
            if r.len() < FRAME {
                r.resize(FRAME, 0.0);
            }
        }
        for i in 0..FRAME {
            for (c, r) in ready.iter().enumerate() {
                block[i * channels + c] = r[i];
            }
        }
        ready.iter_mut().for_each(|r| {
            r.drain(..FRAME);
        });
        let n = enc.encode(&block, &mut packet).map_err(failed)?;
        encoded += FRAME as u64;
        queued.push(packet[..n].to_vec());
        let last = encoded >= target;
        if queued.len() == PACKETS_PER_PAGE || last {
            let refs: Vec<&[u8]> = queued.iter().map(Vec::as_slice).collect();
            let granule = if last { end_granule } else { encoded as i64 };
            pages.page(if last { 0x04 } else { 0x00 }, granule, &refs)?;
            queued.clear();
        }
    }
    pages.out.flush()?;
    Ok(())
}
