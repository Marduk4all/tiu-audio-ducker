//! Schlanker FLAC-Schreiber (verlustfrei): Blöcke zu 4096 Frames, feste
//! Prädiktoren 0–4, Rice-Kodierung, Stereo-Dekorrelation.
//!
//! Format: RFC 9639.

use crate::{AudioSource, IoError, Result};
use md5::{Digest, Md5};
use std::io::{Seek, SeekFrom, Write};

pub(crate) const BLOCK: usize = 4096;
const MAX_PARTITION_ORDER: u32 = 6;
const MAX_RICE: u32 = 30;

/// Bitstrom, höchstwertiges Bit zuerst.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    /// Die unteren `len` Bits von `v` (`len` ≤ 56).
    fn put(&mut self, v: u64, len: u32) {
        if len == 0 {
            return;
        }
        self.acc = (self.acc << len) | (v & (u64::MAX >> (64 - len)));
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
    }

    fn signed(&mut self, v: i64, len: u32) {
        self.put(v as u64, len);
    }

    fn unary(&mut self, mut zeros: u64) {
        while zeros >= 32 {
            self.put(0, 32);
            zeros -= 32;
        }
        self.put(1, zeros as u32 + 1);
    }

    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
}

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |mut c, &b| {
        c ^= b;
        for _ in 0..8 {
            c = if c & 0x80 != 0 {
                (c << 1) ^ 0x07
            } else {
                c << 1
            };
        }
        c
    })
}

fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |mut c, &b| {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x8005
            } else {
                c << 1
            };
        }
        c
    })
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// Beste Rice-Parameter einer Partition: (Parameter, Bits).
fn rice_parameter(u: &[u64]) -> (u32, u64) {
    let mean = u.iter().sum::<u64>() / u.len().max(1) as u64;
    let guess = 63 - (mean | 1).leading_zeros();
    (guess.saturating_sub(1)..=(guess + 1).min(MAX_RICE))
        .map(|k| {
            let bits = u.iter().map(|v| (v >> k) + 1 + k as u64).sum::<u64>() + 5;
            (k.min(MAX_RICE), bits)
        })
        .min_by_key(|c| c.1)
        .expect("mindestens ein Parameter")
}

enum Kind {
    Constant,
    Verbatim,
    Fixed {
        order: usize,
        partition_order: u32,
        parameters: Vec<u32>,
        residual: Vec<u64>,
    },
}

struct Subframe<'a> {
    samples: &'a [i64],
    bps: u32,
    kind: Kind,
    bits: u64,
}

impl<'a> Subframe<'a> {
    /// Sparsamste Darstellung eines Kanals.
    fn plan(samples: &'a [i64], bps: u32) -> Self {
        let n = samples.len();
        if samples.iter().all(|&s| s == samples[0]) {
            return Subframe {
                samples,
                bps,
                kind: Kind::Constant,
                bits: 8 + bps as u64,
            };
        }
        let mut best = Subframe {
            samples,
            bps,
            kind: Kind::Verbatim,
            bits: 8 + bps as u64 * n as u64,
        };
        let mut diff = samples.to_vec();
        for order in 0..=4usize.min(n - 1) {
            if order > 0 {
                for i in (order..n).rev() {
                    diff[i] -= diff[i - 1];
                }
            }
            let residual: Vec<u64> = diff[order..].iter().map(|&v| zigzag(v)).collect();
            for partition_order in 0..=MAX_PARTITION_ORDER {
                let size = n >> partition_order;
                if !n.is_multiple_of(1 << partition_order) || size <= order {
                    break;
                }
                let mut start = 0;
                let mut bits = 8 + order as u64 * bps as u64 + 6;
                let mut parameters = Vec::with_capacity(1 << partition_order);
                for p in 0..1usize << partition_order {
                    let len = size - if p == 0 { order } else { 0 };
                    let (k, b) = rice_parameter(&residual[start..start + len]);
                    parameters.push(k);
                    bits += b;
                    start += len;
                }
                if bits < best.bits {
                    best.bits = bits;
                    best.kind = Kind::Fixed {
                        order,
                        partition_order,
                        parameters,
                        residual: residual.clone(),
                    };
                }
            }
        }
        best
    }

    fn write(&self, w: &mut Bits) {
        match &self.kind {
            Kind::Constant => {
                w.put(0b0000_0000, 8);
                w.signed(self.samples[0], self.bps);
            }
            Kind::Verbatim => {
                w.put(0b0000_0010, 8);
                for &s in self.samples {
                    w.signed(s, self.bps);
                }
            }
            Kind::Fixed {
                order,
                partition_order,
                parameters,
                residual,
            } => {
                w.put((0b00_1000 | *order as u64) << 1, 8);
                for &s in &self.samples[..*order] {
                    w.signed(s, self.bps);
                }
                // Rice mit 5-bit-Parametern.
                w.put(0b01, 2);
                w.put(*partition_order as u64, 4);
                let size = self.samples.len() >> partition_order;
                let mut rest = residual.as_slice();
                for (p, &k) in parameters.iter().enumerate() {
                    let (part, tail) = rest.split_at(size - if p == 0 { *order } else { 0 });
                    rest = tail;
                    w.put(k as u64, 5);
                    for &u in part {
                        w.unary(u >> k);
                        w.put(u, k);
                    }
                }
            }
        }
    }
}

/// Samplerate im Framekopf: Code und gegebenenfalls Wert am Kopfende.
fn rate_code(rate: u32) -> (u64, Option<(u64, u32)>) {
    let code = match rate {
        88_200 => 0b0001,
        176_400 => 0b0010,
        192_000 => 0b0011,
        8_000 => 0b0100,
        16_000 => 0b0101,
        22_050 => 0b0110,
        24_000 => 0b0111,
        32_000 => 0b1000,
        44_100 => 0b1001,
        48_000 => 0b1010,
        96_000 => 0b1011,
        r if r % 1000 == 0 && r / 1000 <= 0xFF => return (0b1100, Some((r as u64 / 1000, 8))),
        r if r <= 0xFFFF => return (0b1101, Some((r as u64, 16))),
        r if r % 10 == 0 && r / 10 <= 0xFFFF => return (0b1110, Some((r as u64 / 10, 16))),
        // Nur in STREAMINFO darstellbar.
        _ => 0b0000,
    };
    (code, None)
}

/// Ein Frame samt Kopf und Prüfsummen.
fn frame(channels: &[Vec<i64>], bps: u32, rate: u32, number: u64) -> Vec<u8> {
    let n = channels[0].len();
    let side: Vec<i64>;
    let mid: Vec<i64>;
    let (assignment, subframes) = if channels.len() == 2 {
        let (l, r) = (&channels[0], &channels[1]);
        side = l.iter().zip(r).map(|(a, b)| a - b).collect();
        mid = l.iter().zip(r).map(|(a, b)| (a + b) >> 1).collect();
        let left = Subframe::plan(l, bps);
        let right = Subframe::plan(r, bps);
        let s = Subframe::plan(&side, bps + 1);
        let m = Subframe::plan(&mid, bps);
        let costs = [
            left.bits + right.bits,
            left.bits + s.bits,
            s.bits + right.bits,
            m.bits + s.bits,
        ];
        let best = (0..4).min_by_key(|&i| costs[i]).expect("vier Varianten");
        match best {
            0 => (0b0001, vec![left, right]),
            1 => (0b1000, vec![left, s]),
            2 => (0b1001, vec![s, right]),
            _ => (0b1010, vec![m, s]),
        }
    } else {
        (0b0000, vec![Subframe::plan(&channels[0], bps)])
    };
    let mut w = Bits::default();
    w.put(0xFFF8, 16);
    // Gängige Werte direkt im Kopf; manche Leser (Apple) kommen mit dem
    // Verweis auf STREAMINFO nicht zurecht.
    let block_code = if n == BLOCK { 0b1100 } else { 0b0111 };
    let (rate_code, rate_tail) = rate_code(rate);
    w.put(block_code, 4);
    w.put(rate_code, 4);
    w.put(assignment, 4);
    w.put(if bps == 16 { 0b100 } else { 0b110 }, 3);
    w.put(0, 1);
    // Framenummer in erweitertem UTF-8.
    let mut utf = [0u8; 4];
    if let Some(c) = u32::try_from(number).ok().and_then(char::from_u32) {
        for &b in c.encode_utf8(&mut utf).as_bytes() {
            w.put(b as u64, 8);
        }
    } else {
        // Surrogatbereich und Werte jenseits von Unicode: von Hand.
        let extra = match number {
            0..=0x7FF => 1,
            0x800..=0xFFFF => 2,
            0x1_0000..=0x1F_FFFF => 3,
            0x20_0000..=0x3FF_FFFF => 4,
            _ => 5,
        };
        let lead = (0xFFu64 << (7 - extra)) & 0xFF;
        w.put(lead | (number >> (6 * extra)), 8);
        for i in (0..extra).rev() {
            w.put(0x80 | ((number >> (6 * i)) & 0x3F), 8);
        }
    }
    if block_code == 0b0111 {
        w.put(n as u64 - 1, 16);
    }
    if let Some((value, len)) = rate_tail {
        w.put(value, len);
    }
    let c = crc8(&w.out);
    w.put(c as u64, 8);
    for s in &subframes {
        s.write(&mut w);
    }
    w.align();
    let c = crc16(&w.out);
    w.put(c as u64, 16);
    w.out
}

struct StreamInfo {
    rate: u32,
    channels: u16,
    bps: u32,
    min_frame: usize,
    max_frame: usize,
    total: u64,
    md5: [u8; 16],
}

impl StreamInfo {
    /// Dateikennung und einziger Metadatenblock (42 Bytes).
    fn header(&self) -> Vec<u8> {
        let mut w = Bits::default();
        for &b in b"fLaC" {
            w.put(b as u64, 8);
        }
        w.put(0x80, 8);
        w.put(34, 24);
        w.put(BLOCK as u64, 16);
        w.put(BLOCK as u64, 16);
        w.put(self.min_frame as u64, 24);
        w.put(self.max_frame as u64, 24);
        w.put(self.rate as u64, 20);
        w.put(self.channels as u64 - 1, 3);
        w.put(self.bps as u64 - 1, 5);
        w.put(self.total, 36);
        for &b in &self.md5 {
            w.put(b as u64, 8);
        }
        w.out
    }
}

/// Schreibt eine 16- oder 24-bit-Quelle als FLAC.
pub(crate) fn write(
    src: &mut dyn AudioSource,
    out: &mut (impl Write + Seek),
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let spec = src.spec();
    let bps = match spec.bits {
        16 => 16,
        24 => 24,
        other => return Err(IoError::Encode(format!("FLAC aus {other} Bit"))),
    };
    if spec.sample_rate >= 1 << 20 {
        return Err(IoError::Encode(format!("Samplerate {}", spec.sample_rate)));
    }
    let mut info = StreamInfo {
        rate: spec.sample_rate,
        channels: spec.channels,
        bps,
        min_frame: 0,
        max_frame: 0,
        total: 0,
        md5: [0; 16],
    };
    // Platzhalter; Länge, Prüfsumme und Framegrößen stehen erst am Ende fest.
    out.write_all(&info.header())?;
    let scale = (1i64 << (bps - 1)) as f64;
    let mut buf = vec![Vec::new(); spec.channels as usize];
    let mut block = vec![Vec::with_capacity(BLOCK); spec.channels as usize];
    let mut md5 = Md5::new();
    let mut bytes = Vec::new();
    let mut number = 0u64;
    loop {
        if cancelled() {
            return Err(IoError::Cancelled);
        }
        block.iter_mut().for_each(Vec::clear);
        while block[0].len() < BLOCK {
            let n = src.read(&mut buf, BLOCK - block[0].len())?;
            if n == 0 {
                break;
            }
            for (b, c) in block.iter_mut().zip(&buf) {
                b.extend(
                    c[..n]
                        .iter()
                        .map(|&x| (x as f64 * scale).round().clamp(-scale, scale - 1.0) as i64),
                );
            }
        }
        let n = block[0].len();
        if n == 0 {
            break;
        }
        bytes.clear();
        for i in 0..n {
            for c in &block {
                bytes.extend_from_slice(&c[i].to_le_bytes()[..bps as usize / 8]);
            }
        }
        md5.update(&bytes);
        let data = frame(&block, bps, spec.sample_rate, number);
        info.min_frame = if number == 0 {
            data.len()
        } else {
            info.min_frame.min(data.len())
        };
        info.max_frame = info.max_frame.max(data.len());
        info.total += n as u64;
        number += 1;
        out.write_all(&data)?;
    }
    info.md5 = md5.finalize().into();
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&info.header())?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_check_values() {
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
    }
}
