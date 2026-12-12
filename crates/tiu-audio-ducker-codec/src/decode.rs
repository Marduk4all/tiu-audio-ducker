//! Andere Formate als WAV lesen (MP3, M4A/AAC/ALAC, FLAC, OGG Vorbis, Opus, AIFF).
//!
//! Die Datei wird vollständig in einen [`AudioBuf`] dekodiert (der Ducker hält
//! ohnehin alles im Speicher). Opus dekodiert der eingebaute Opus-Dekoder;
//! symphonia liefert dafür die Pakete. Herkunft: TIU Audio Leveler.

use crate::mp4;
use crate::{Decoded, IoError, Result};
use std::fs::File;
use std::path::Path;
use std::process::Child;
use std::sync::OnceLock;
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::{Hint, Probe, ProbeOptions};
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use tiu_audio_ducker_core::AudioBuf;
use tiu_audio_ducker_opus::{Decoder as OpusDecoder, MAX_FRAME};

fn unsupported(e: impl std::fmt::Display) -> IoError {
    IoError::Unsupported(e.to_string())
}

/// Wie `symphonia::default::get_probe()`, nur mit großem Suchlimit: Der
/// Standard (1 MB) lehnt Dateien ab, deren Metadatenblock (z. B. ein
/// 7-MB-Cover in einer MP3 oder WAV) vor dem Ton liegt.
fn probe() -> &'static Probe {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    PROBE.get_or_init(|| {
        let mut probe = Probe::new_with_options(&ProbeOptions {
            max_probe_depth: 512 * 1024 * 1024,
            ..ProbeOptions::default()
        });
        symphonia::default::register_enabled_formats(&mut probe);
        probe
    })
}

/// Dekodiert `path` vollständig. `cancelled` wird laufend abgefragt.
pub(crate) fn decode(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Decoded> {
    let mss = MediaSourceStream::new(Box::new(File::open(path)?), Default::default());
    let mut hint = Hint::new();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    hint.with_extension(ext);
    let mut format = probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|_| IoError::NotAudio)?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| unsupported("keine Tonspur gefunden"))?;
    let track_id = track.id;
    let track_delay = track.delay;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| unsupported("Tonspur ohne Codec-Angaben"))?
        .clone();
    let mut decoder = if params.codec == CODEC_ID_OPUS {
        let channels = params.channels.as_ref().map_or(0, |c| c.count());
        if !(1..=2).contains(&channels) {
            return Err(unsupported(format!(
                "Opus mit {channels} Kanälen (nur Mono und Stereo)"
            )));
        }
        Packets::Opus(
            OpusDecoder::new(channels).map_err(unsupported)?,
            channels,
            track_delay.unwrap_or(0) as usize,
        )
    } else {
        Packets::Symphonia(
            symphonia::default::get_codecs()
                .make_audio_decoder(&params, &AudioDecoderOptions::default())
                .map_err(unsupported)?,
        )
    };
    let codec = match &decoder {
        Packets::Symphonia(d) => d.codec_info().short_name.to_string(),
        Packets::Opus(..) => "opus".to_string(),
    };
    let mut warnings: Vec<String> = Vec::new();
    let mut damaged = 0u64;
    let timing = mp4::timing(path);
    let edit = match timing {
        Some(mp4::Timing::Edit(e)) => Some(e),
        _ => None,
    };
    let container = format.format_info().short_name;
    let gapless = track_delay.is_some();
    // Noch zu verwerfende bzw. höchstens zu schreibende Frames (Schnittliste).
    let (mut skip, mut left) = (0u64, u64::MAX);
    let mut interleaved: Vec<f32> = Vec::new();
    // Rate und Kanäle stehen fest, sobald das erste Paket dekodiert ist.
    let mut out: Option<(u32, Vec<Vec<f32>>)> = None;
    loop {
        if cancelled() {
            return Err(IoError::Cancelled);
        }
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(unsupported(e)),
        };
        if packet.track_id != track_id {
            continue;
        }
        let (frames, rate, channels) = match decoder.decode(&packet, &mut interleaved) {
            Ok(d) => d,
            Err(Error::DecodeError(_)) => {
                damaged += 1;
                continue;
            }
            Err(e) => return Err(unsupported(e)),
        };
        if frames == 0 {
            continue;
        }
        let planar = match out.as_mut() {
            Some((sr, planar)) if *sr == rate && planar.len() == channels => planar,
            Some(_) => {
                return Err(unsupported(
                    "Samplerate oder Kanalzahl wechselt in der Datei",
                ));
            }
            None => {
                if !(1..=2).contains(&channels) {
                    return Err(unsupported(format!(
                        "{channels} Kanäle (nur Mono und Stereo)"
                    )));
                }
                if !(8_000..=384_000).contains(&rate) {
                    return Err(unsupported(format!("Samplerate {rate} Hz")));
                }
                let (_, planar) = out.insert((rate, vec![Vec::new(); channels]));
                if let Some(e) = edit {
                    skip = (e.start_s * rate as f64).round() as u64;
                    if e.duration_s > 0.0 {
                        left = (e.duration_s * rate as f64).round() as u64;
                    }
                    // Verzögerter Toneinsatz bleibt als Stille erhalten.
                    let zeros = delay_frames(e.delay_s, rate) as usize;
                    for p in planar.iter_mut() {
                        p.resize(zeros, 0.0);
                    }
                    warnings.extend(delay_warning(e.delay_s));
                }
                planar
            }
        };
        let from = skip.min(frames as u64) as usize;
        skip -= from as u64;
        let count = ((frames - from) as u64).min(left) as usize;
        left -= count as u64;
        if count == 0 {
            continue;
        }
        for (c, p) in planar.iter_mut().enumerate() {
            p.extend(
                interleaved
                    .iter()
                    .skip(from * channels + c)
                    .step_by(channels)
                    .take(count),
            );
        }
    }
    let (rate, planar) = out.ok_or_else(|| unsupported("keine dekodierbaren Audiodaten"))?;
    warnings.extend(timing_warning(&codec, container, timing, gapless, rate));
    if damaged > 0 {
        warnings.push(format!(
            "{damaged} defekte Datenpakete beim Dekodieren übersprungen"
        ));
    }
    Ok(Decoded {
        buf: AudioBuf::new(rate, planar),
        codec: Some(if codec.starts_with("pcm") {
            "PCM".into()
        } else {
            codec.to_uppercase()
        }),
        warnings,
    })
}

/// Dekoder für die Pakete einer Datei: symphonia oder der eingebaute für Opus.
enum Packets {
    Symphonia(Box<dyn AudioDecoder>),
    /// Dekoder, Kanäle und noch zu verwerfender Pre-Skip in Frames.
    Opus(OpusDecoder, usize, usize),
}

impl Packets {
    /// Dekodiert ein Paket nach `out` (verschränkt) und liefert
    /// (Frames, Samplerate, Kanäle). Bei Opus sind Anfang und Ende schon
    /// gemäß Pre-Skip und Granulposition beschnitten.
    fn decode(
        &mut self,
        packet: &Packet,
        out: &mut Vec<f32>,
    ) -> std::result::Result<(usize, u32, usize), Error> {
        match self {
            Packets::Symphonia(d) => {
                let audio = d.decode(packet)?;
                out.resize(audio.samples_interleaved(), 0.0);
                audio.copy_to_slice_interleaved(&mut out[..]);
                Ok((audio.frames(), audio.spec().rate(), audio.num_planes()))
            }
            Packets::Opus(d, channels, skip_left) => {
                let mut buf = vec![0.0f32; MAX_FRAME * *channels];
                let n = d
                    .decode(&packet.data, &mut buf)
                    .map_err(|_| Error::DecodeError("defektes Opus-Paket"))?;
                let channels = *channels;
                // Pre-Skip der Datei, gegebenenfalls schon als Beschnitt des Pakets.
                let want = (packet.trim_start.get() as usize).max(*skip_left);
                let start = want.min(n);
                *skip_left = want - start;
                let end = n - (packet.trim_end.get() as usize).min(n - start);
                out.clear();
                out.extend_from_slice(&buf[start * channels..end * channels]);
                Ok((end - start, 48_000, channels))
            }
        }
    }
}

/// Längere Verzögerungen gelten als Fehler in der Datei.
const MAX_DELAY_S: f64 = 3600.0;

fn delay_frames(delay_s: f64, rate: u32) -> u64 {
    if delay_s > MAX_DELAY_S {
        0
    } else {
        (delay_s * rate as f64).round() as u64
    }
}

fn delay_warning(delay_s: f64) -> Option<String> {
    (delay_s > MAX_DELAY_S).then(|| {
        format!(
            "Toneinsatz laut Datei erst nach {delay_s:.0} s; nicht übernommen, Zeitbezug prüfen"
        )
    })
}

/// Warnt, wenn sich der Zeitbezug zum Original nicht sicher herstellen lässt.
fn timing_warning(
    codec: &str,
    container: &str,
    timing: Option<mp4::Timing>,
    mp3_gapless: bool,
    rate: u32,
) -> Vec<String> {
    let ms = |samples: u32| samples as f64 * 1000.0 / rate as f64;
    let mut out = Vec::new();
    if timing == Some(mp4::Timing::Cuts) {
        out.push(
            "Schnittliste mit mehreren Ausschnitten wird nicht ausgewertet; \
             Bild-Ton-Versatz prüfen"
                .to_string(),
        );
    }
    if codec == "mp3" && !mp3_gapless {
        out.push(format!(
            "MP3 ohne Angabe des Encoder-Vorlaufs: Der Ton kann später liegen als im \
             Original (typisch {:.0} ms). Für Bild-Ton-Synchronität WAV verwenden",
            ms(1105)
        ));
    }
    if codec == "aac" && (container == "aac" || timing == Some(mp4::Timing::Unknown)) {
        out.push(format!(
            "AAC ohne Angabe des Encoder-Vorlaufs: Der Ton kann später liegen als im \
             Original (typisch {:.0}–{:.0} ms). Für Bild-Ton-Synchronität M4A oder WAV verwenden",
            ms(1024),
            ms(2112)
        ));
    }
    if codec == "aac" && rate <= 24_000 {
        out.push(
            "Vermutlich HE-AAC: Der eingebaute Dekoder liefert nur den Grundanteil ohne Höhen"
                .to_string(),
        );
    }
    out
}

/// Wartet auf `ffmpeg` (AAC-Ausgabe) und beendet es bei Abbruch.
pub(crate) fn wait(
    mut child: Child,
    cancelled: &dyn Fn() -> bool,
    error: impl FnOnce() -> IoError,
) -> Result<()> {
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(error())
            };
        }
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(IoError::Cancelled);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
