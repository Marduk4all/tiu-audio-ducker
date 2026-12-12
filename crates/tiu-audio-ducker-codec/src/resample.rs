//! Abtastratenwandlung mit gefenstertem Sinc (Kaiser), rational und ohne
//! Latenz: Ausgabe-Sample `j` liegt genau auf der Zeit `j / Zielrate`.
//!
//! Gebraucht für Opus (immer 48 kHz). Arbeitet blockweise mit konstantem
//! Speicher und liefert dasselbe Ergebnis, egal wie die Eingabe zerlegt wird.

/// Kernbreite: Taps je Seite.
const HALF: usize = 32;
const KAISER_BETA: f64 = 9.0;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0f64, 1.0f64);
    for k in 1..60 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
        if term < 1e-14 * sum {
            break;
        }
    }
    sum
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

pub struct Resampler {
    /// Ausgabe-Samples je `step` Eingabe-Samples.
    up: u64,
    step: u64,
    /// `table[phase][k]` gehört zu Eingabe-Sample `i0 - HALF + 1 + k`.
    table: Vec<f32>,
    channels: usize,
    /// Nächstes Ausgabe-Sample.
    next_out: u64,
    /// Eingabe-Samples, die bereits ganz verarbeitet und verworfen sind.
    base: u64,
    history: Vec<Vec<f32>>,
    /// Anzahl der bisher gelieferten Eingabe-Samples.
    fed: u64,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        let g = gcd(from as u64, to as u64);
        let (up, step) = (to as u64 / g, from as u64 / g);
        // Grenzfrequenz relativ zur Eingabe-Nyquist; beim Herunterrechnen an
        // der Ziel-Nyquist, mit etwas Abstand für den Übergangsbereich.
        let cutoff = (to as f64 / from as f64).min(1.0) * 0.97;
        let taps = 2 * HALF;
        let mut table = vec![0.0f32; up as usize * taps];
        let norm = bessel_i0(KAISER_BETA);
        for phase in 0..up as usize {
            let frac = phase as f64 / up as f64;
            let mut sum = 0.0;
            let row = &mut table[phase * taps..(phase + 1) * taps];
            for (k, slot) in row.iter_mut().enumerate() {
                // Abstand des Eingabe-Samples zum Ausgabezeitpunkt.
                let t = frac - (k as f64 - (HALF as f64 - 1.0));
                let x = std::f64::consts::PI * cutoff * t;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { x.sin() / x };
                let r = t / HALF as f64;
                let window = if r.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / norm
                };
                let v = cutoff * sinc * window;
                sum += v;
                *slot = v as f32;
            }
            // Gleichanteil exakt 1.
            row.iter_mut().for_each(|v| *v /= sum as f32);
        }
        Resampler {
            up,
            step,
            table,
            channels,
            next_out: 0,
            base: 0,
            history: vec![Vec::new(); channels],
            fed: 0,
        }
    }

    /// Anzahl der Ausgabe-Frames für `input` Eingabe-Frames insgesamt.
    pub fn output_len(&self, input: u64) -> u64 {
        (input * self.up).div_ceil(self.step)
    }

    /// Hängt Eingabe an und hängt alle fertigen Ausgabe-Frames an `out`.
    /// `last`: Es kommt nichts mehr; der Rest wird mit Stille gefüllt.
    pub fn process(&mut self, input: &[Vec<f32>], frames: usize, last: bool, out: &mut [Vec<f32>]) {
        for (h, c) in self.history.iter_mut().zip(input) {
            h.extend_from_slice(&c[..frames]);
        }
        self.fed += frames as u64;
        let total_out = self.output_len(self.fed);
        let taps = 2 * HALF;
        loop {
            let pos = self.next_out * self.step;
            let i0 = pos / self.up;
            let phase = (pos % self.up) as usize;
            // Benötigt: i0 - HALF + 1 ..= i0 + HALF.
            let need_end = i0 + HALF as u64 + 1;
            if need_end > self.fed && !last {
                break;
            }
            if last && self.next_out >= total_out {
                break;
            }
            let row = &self.table[phase * taps..(phase + 1) * taps];
            for c in 0..self.channels {
                let mut acc = 0.0f32;
                for (k, &w) in row.iter().enumerate() {
                    let idx = i0 as i64 - (HALF as i64 - 1) + k as i64;
                    if idx >= self.base as i64 && (idx as u64) < self.fed {
                        acc += w * self.history[c][(idx as u64 - self.base) as usize];
                    }
                }
                out[c].push(acc);
            }
            self.next_out += 1;
        }
        // Verwerfen, was kein künftiges Sample mehr braucht.
        let keep_from = (self.next_out * self.step / self.up).saturating_sub(HALF as u64);
        if keep_from > self.base {
            let drop = (keep_from - self.base) as usize;
            for h in &mut self.history {
                h.drain(..drop.min(h.len()));
            }
            self.base = keep_from;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(from: u32, to: u32, x: &[f32], chunk: usize) -> Vec<f32> {
        let mut r = Resampler::new(from, to, 1);
        let mut out = vec![Vec::new()];
        let mut i = 0;
        while i < x.len() {
            let n = chunk.min(x.len() - i);
            r.process(&[x[i..i + n].to_vec()], n, false, &mut out);
            i += n;
        }
        r.process(&[Vec::new()], 0, true, &mut out);
        out.remove(0)
    }

    fn tone(rate: u32, hz: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (i as f64 * 2.0 * std::f64::consts::PI * hz / rate as f64).sin() as f32 * 0.5)
            .collect()
    }

    #[test]
    fn length_and_alignment() {
        for (from, to) in [
            (44_100, 48_000),
            (96_000, 48_000),
            (32_000, 48_000),
            (48_000, 48_000),
            (22_050, 48_000),
        ] {
            let x = tone(from, 1000.0, from as usize * 2);
            let y = run(from, to, &x, 4096);
            let expected = Resampler::new(from, to, 1).output_len(x.len() as u64) as usize;
            assert_eq!(y.len(), expected, "{from}");
            // Mitte: Ausgabe stimmt mit dem Ton auf Zielrate überein (keine Verzögerung).
            let reference = tone(to, 1000.0, y.len());
            let err = (2000..y.len() - 2000)
                .map(|i| (y[i] - reference[i]).abs())
                .fold(0.0f32, f32::max);
            assert!(err < 1e-3, "{from}->{to}: {err}");
        }
    }

    #[test]
    fn independent_of_block_size() {
        let x = tone(44_100, 440.0, 30_000);
        assert_eq!(run(44_100, 48_000, &x, 997), run(44_100, 48_000, &x, 8192));
    }

    #[test]
    fn removes_frequencies_above_the_target() {
        // 30 kHz bei 96 kHz Eingabe liegt über 24 kHz Ziel-Nyquist.
        let x = tone(96_000, 30_000.0, 96_000);
        let y = run(96_000, 48_000, &x, 4096);
        let peak = y[2000..y.len() - 2000]
            .iter()
            .fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak < 0.01, "{peak}");
    }
}
