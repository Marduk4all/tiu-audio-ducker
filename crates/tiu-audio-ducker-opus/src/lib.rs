//! Sichere Hülle um `unsafe-libopus` (libopus 1.3.1, nach Rust übersetzt).
//!
//! Kein C-Compiler nötig. Der Encoder arbeitet mit 48 kHz und Blöcken zu
//! 20 ms ([`FRAME`] Frames je Kanal).

use std::ptr::NonNull;
#[allow(clippy::unsafe_removed_from_name)]
use unsafe_libopus as sys;

/// Frames je Kanal und Paket: 20 ms bei 48 kHz.
pub const FRAME: usize = 960;
/// Größtes mögliches Paket (120 ms) in Frames je Kanal.
pub const MAX_FRAME: usize = 5760;
/// Größte Paketgröße eines Opus-Pakets in Bytes.
pub const MAX_PACKET: usize = 1275;

#[derive(Debug, thiserror::Error)]
pub enum OpusError {
    #[error("Opus: {0}")]
    Lib(String),
}

fn check(code: i32) -> Result<i32, OpusError> {
    if code < 0 {
        // SAFETY: `opus_strerror` gibt einen Verweis auf statischen Text zurück.
        let text = sys::opus_strerror(code);
        Err(OpusError::Lib(text.to_string()))
    } else {
        Ok(code)
    }
}

/// Opus-Encoder für Mono oder Stereo bei 48 kHz.
pub struct Encoder {
    state: NonNull<sys::OpusEncoder>,
    channels: usize,
}

impl Encoder {
    pub fn new(channels: usize, bitrate_bps: i32) -> Result<Self, OpusError> {
        let mut error = 0i32;
        // SAFETY: gültige Argumente; `error` zeigt auf eine lebende Variable.
        let raw = unsafe {
            sys::opus_encoder_create(
                48_000,
                channels as i32,
                sys::OPUS_APPLICATION_AUDIO,
                &mut error,
            )
        };
        check(error)?;
        let state = NonNull::new(raw).ok_or_else(|| OpusError::Lib("Speicher".into()))?;
        let mut enc = Encoder { state, channels };
        enc.ctl(sys::OPUS_SET_BITRATE_REQUEST, bitrate_bps)?;
        enc.ctl(sys::OPUS_SET_VBR_REQUEST, 1)?;
        enc.ctl(sys::OPUS_SET_COMPLEXITY_REQUEST, 10)?;
        Ok(enc)
    }

    fn ctl(&mut self, request: i32, value: i32) -> Result<(), OpusError> {
        // SAFETY: `state` ist ein lebender Encoder; Anfrage und Wert passen zusammen.
        let code = unsafe {
            sys::opus_encoder_ctl_impl(self.state.as_ptr(), request, sys::varargs!(value))
        };
        check(code).map(drop)
    }

    /// Vorlauf des Encoders in Frames bei 48 kHz (Pre-Skip der Datei).
    pub fn lookahead(&mut self) -> Result<u32, OpusError> {
        let mut value = 0i32;
        // SAFETY: Die Ausgabe zeigt auf eine lebende Variable.
        let code = unsafe {
            sys::opus_encoder_ctl_impl(
                self.state.as_ptr(),
                sys::OPUS_GET_LOOKAHEAD_REQUEST,
                sys::varargs!(&mut value),
            )
        };
        check(code)?;
        Ok(value as u32)
    }

    /// Kodiert genau [`FRAME`] Frames (verschränkt) in ein Paket.
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, OpusError> {
        assert_eq!(pcm.len(), FRAME * self.channels, "ein Block je Aufruf");
        // SAFETY: `pcm` und `out` sind gültige Puffer der angegebenen Länge.
        let n = unsafe {
            sys::opus_encode_float(
                self.state.as_ptr(),
                pcm.as_ptr(),
                FRAME as i32,
                out.as_mut_ptr(),
                out.len() as i32,
            )
        };
        check(n).map(|n| n as usize)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: `state` stammt aus `opus_encoder_create` und wird nur hier freigegeben.
        unsafe { sys::opus_encoder_destroy(self.state.as_ptr()) }
    }
}

/// Opus-Dekoder, immer mit 48 kHz Ausgabe.
pub struct Decoder {
    state: NonNull<sys::OpusDecoder>,
    channels: usize,
}

impl Decoder {
    pub fn new(channels: usize) -> Result<Self, OpusError> {
        let mut error = 0i32;
        // SAFETY: gültige Argumente; `error` zeigt auf eine lebende Variable.
        let raw = unsafe { sys::opus_decoder_create(48_000, channels as i32, &mut error) };
        check(error)?;
        let state = NonNull::new(raw).ok_or_else(|| OpusError::Lib("Speicher".into()))?;
        Ok(Decoder { state, channels })
    }

    /// Dekodiert ein Paket nach `out` (verschränkt, mindestens
    /// `MAX_FRAME * Kanäle` Werte) und liefert die Frames je Kanal.
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, OpusError> {
        assert!(out.len() >= MAX_FRAME * self.channels);
        // SAFETY: `packet` und `out` sind gültige Puffer; `out` fasst `MAX_FRAME` Frames.
        let n = unsafe {
            sys::opus_decode_float(
                self.state.as_ptr(),
                packet.as_ptr(),
                packet.len() as i32,
                out.as_mut_ptr(),
                MAX_FRAME as i32,
                0,
            )
        };
        check(n).map(|n| n as usize)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: `state` stammt aus `opus_decoder_create` und wird nur hier freigegeben.
        unsafe { sys::opus_decoder_destroy(self.state.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_a_tone() {
        let mut enc = Encoder::new(1, 96_000).unwrap();
        let skip = enc.lookahead().unwrap() as usize;
        let mut dec = Decoder::new(1).unwrap();
        let tone =
            |i: usize| (i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 48_000.0).sin() * 0.5;
        let (mut out, mut buf, mut pkt) = (Vec::new(), vec![0.0; MAX_FRAME], vec![0u8; MAX_PACKET]);
        for f in 0..20 {
            let pcm: Vec<f32> = (0..FRAME).map(|i| tone(f * FRAME + i)).collect();
            let n = enc.encode(&pcm, &mut pkt).unwrap();
            let m = dec.decode(&pkt[..n], &mut buf).unwrap();
            assert_eq!(m, FRAME);
            out.extend_from_slice(&buf[..m]);
        }
        assert_eq!(skip, 312);
        // Nach dem Pre-Skip liegt der Ton wieder auf dem Original.
        let err: f32 = (4000..8000)
            .map(|i| (out[i + skip] - tone(i)).abs())
            .fold(0.0, f32::max);
        assert!(err < 0.1, "{err}");
    }
}
