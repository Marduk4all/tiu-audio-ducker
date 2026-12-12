//! Weitere Audioformate für TIU Audio Ducker (Herkunft: TIU Audio Leveler).
//!
//! Lesen: MP3, M4A/AAC/ALAC, FLAC, OGG Vorbis, Opus, AIFF (und WAV über den
//! eigenen Leser des Kerns). Schreiben: WAV (Kern), FLAC, MP3 und Opus
//! eingebaut; AAC (M4A) über ein installiertes `ffmpeg`.
//!
//! Der Ducker hält alle Audiodaten im Speicher; Ein- und Ausgabe arbeiten
//! daher direkt mit [`AudioBuf`].

mod decode;
mod encode;
mod flac;
mod mp4;
mod opus;
mod resample;

pub use encode::{Encoding, encode, ffmpeg_available, ffmpeg_path};

use std::path::Path;
use tiu_audio_ducker_core::AudioBuf;
use tiu_audio_ducker_core::wav::{self, WavError};

/// Dateiendungen, die als Eingabe gelten.
pub const INPUT_EXTENSIONS: [&str; 12] = [
    "wav", "wave", "mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "opus", "aif", "aiff",
];

#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("E/A-Fehler: {0}")]
    Io(#[from] std::io::Error),
    #[error("unbekanntes Audioformat")]
    NotAudio,
    #[error("abgebrochen")]
    Cancelled,
    #[error("Kodieren fehlgeschlagen: {0}")]
    Encode(String),
    #[error("nicht unterstütztes Format: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Wav(WavError),
}

pub type Result<T> = std::result::Result<T, IoError>;

/// Ergebnis des Lesens einer Datei.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub buf: AudioBuf,
    /// Kurzname des Quellformats, z. B. `"MP3"`; `None` bei WAV.
    pub codec: Option<String>,
    /// Auffälligkeiten beim Dekodieren (z. B. fehlender Encoder-Vorlauf).
    pub warnings: Vec<String>,
}

/// Liest eine Audiodatei in jedem unterstützten Format; WAV zuerst über den
/// eigenen Leser, alles andere über den Dekoder (Format wird am Inhalt erkannt).
pub fn read(path: impl AsRef<Path>, cancelled: &dyn Fn() -> bool) -> Result<Decoded> {
    let path = path.as_ref();
    match wav::read(path) {
        Ok((buf, _)) => Ok(Decoded {
            buf,
            codec: None,
            warnings: Vec::new(),
        }),
        // Kein WAV oder ein WAV-Codec, den der eigene Leser nicht kennt.
        Err(WavError::Format(_) | WavError::Unsupported(_)) => decode::decode(path, cancelled),
        Err(e) => Err(IoError::Wav(e)),
    }
}

/// Blockweise lesbare Audioquelle über einem Puffer (für die Kodierer).
pub(crate) trait AudioSource {
    fn spec(&self) -> AudioSpec;
    fn total_frames(&self) -> u64;
    /// Liest bis zu `max_frames` Frames planar nach `out`; 0 am Ende.
    fn read(&mut self, out: &mut [Vec<f32>], max_frames: usize) -> Result<usize>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioSpec {
    pub sample_rate: u32,
    pub channels: u16,
    /// Bittiefe der (quantisierten) Quelle; 32 = Gleitkomma.
    pub bits: u16,
}

pub(crate) struct MemSource<'a> {
    buf: &'a AudioBuf,
    bits: u16,
    pos: usize,
}

impl<'a> MemSource<'a> {
    pub fn new(buf: &'a AudioBuf, bits: u16) -> Self {
        MemSource { buf, bits, pos: 0 }
    }
}

impl AudioSource for MemSource<'_> {
    fn spec(&self) -> AudioSpec {
        AudioSpec {
            sample_rate: self.buf.sr,
            channels: self.buf.num_channels() as u16,
            bits: self.bits,
        }
    }

    fn total_frames(&self) -> u64 {
        self.buf.frames() as u64
    }

    fn read(&mut self, out: &mut [Vec<f32>], max_frames: usize) -> Result<usize> {
        let n = max_frames.min(self.buf.frames() - self.pos);
        for (o, c) in out.iter_mut().zip(&self.buf.channels) {
            o.clear();
            o.extend_from_slice(&c[self.pos..self.pos + n]);
        }
        self.pos += n;
        Ok(n)
    }
}
