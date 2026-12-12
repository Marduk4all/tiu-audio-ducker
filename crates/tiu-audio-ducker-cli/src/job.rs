//! Ein Auftrag (Sprache + Musik → Ausgabeordner) – gemeinsam für Kommandozeile und GUI.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use tiu_audio_ducker_codec::{self as codec, Encoding};
use tiu_audio_ducker_core::AudioBuf;
use tiu_audio_ducker_core::automation::segments;
use tiu_audio_ducker_core::automation::target::levels_to_csv;
use tiu_audio_ducker_core::pipeline::{self, Depth, Output, SegmentSource, Settings};
use tiu_audio_ducker_core::qa::{self, QaLimits, QaReport};
use tiu_audio_ducker_core::wav::{self, SampleFormat, WriteOptions};

/// Dateiendungen, die als Eingabe gelten (Dateidialog, Ziehen ins Fenster).
pub use tiu_audio_ducker_codec::INPUT_EXTENSIONS;

pub type Res<T> = Result<T, String>;

/// Ergebnis eines Auftrags.
#[derive(Clone, Debug)]
pub struct JobResult {
    /// Bericht wie in report.txt (inkl. Prüfung).
    pub text: String,
    pub qa: QaReport,
    pub segments: usize,
    /// Lautheit an den Sprachstellen bzw. des Mixes nach dem Finish.
    pub output_lufs: Option<f64>,
    pub true_peak_dbtp: f64,
    pub limiter_db: f64,
    pub music_bed_db: f64,
}

/// Liest eine Audiodatei in jedem unterstützten Format (WAV/RF64, MP3, M4A/AAC/ALAC,
/// FLAC, OGG Vorbis, Opus, AIFF). Hinweise zur Dekodierung gehen an `warnings`.
pub fn read_audio_warn(path: impl AsRef<Path>, warnings: &mut Vec<String>) -> Res<AudioBuf> {
    let path = path.as_ref();
    let d = codec::read(path, &|| false).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    warnings.extend(d.warnings.iter().map(|w| format!("{name}: {w}")));
    Ok(d.buf)
}

pub fn read_audio(path: impl AsRef<Path>) -> Res<AudioBuf> {
    read_audio_warn(path, &mut Vec::new())
}

/// Dateiformat der Mischung (`mix.<ext>`). Stems und Verläufe bleiben WAV bzw. Text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OutputKind {
    #[default]
    Wav,
    Flac,
    Mp3(u32),
    /// AAC in M4A, braucht ein installiertes ffmpeg.
    M4a(u32),
    Opus(u32),
}

impl OutputKind {
    /// Aus Name (`wav`, `flac`, `mp3`, `m4a`/`aac`, `opus`) und optionaler Bitrate in kbit/s.
    pub fn parse(name: &str, kbps: Option<u32>) -> Res<Self> {
        let name = name.to_ascii_lowercase();
        let kind = match name.as_str() {
            "wav" => Self::Wav,
            "flac" => Self::Flac,
            "mp3" => Self::Mp3(kbps.unwrap_or(192)),
            "m4a" | "aac" => Self::M4a(kbps.unwrap_or(192)),
            "opus" => Self::Opus(kbps.unwrap_or(128)),
            o => {
                return Err(format!(
                    "Ausgabeformat {o:?} – wav, flac, mp3, m4a oder opus"
                ));
            }
        };
        if let (Some(k), Self::Mp3(_)) = (kbps, kind)
            && ![64, 96, 128, 160, 192, 256, 320].contains(&k)
        {
            return Err(format!(
                "MP3-Bitrate {k} kbit/s – 64, 96, 128, 160, 192, 256 oder 320"
            ));
        }
        if let (Some(k), Self::Opus(_) | Self::M4a(_)) = (kbps, kind)
            && !(32..=512).contains(&k)
        {
            return Err(format!("Bitrate {k} kbit/s – 32 bis 512"));
        }
        if matches!(kind, Self::Wav | Self::Flac) && kbps.is_some() {
            return Err("--bitrate gilt nur für mp3, m4a und opus".into());
        }
        Ok(kind)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Mp3(_) => "mp3",
            Self::M4a(_) => "m4a",
            Self::Opus(_) => "opus",
        }
    }

    pub fn is_lossy(self) -> bool {
        matches!(self, Self::Mp3(_) | Self::M4a(_) | Self::Opus(_))
    }

    /// Dateiendungen, unter denen eine Mischung in einem Ergebnisordner liegen kann.
    pub const MIX_EXTENSIONS: [&str; 5] = ["wav", "flac", "mp3", "m4a", "opus"];
}

/// Schreibt `buf` als Mischung im gewählten Format; gibt die Zahl begrenzter Samples zurück.
pub fn write_mix(path: &Path, buf: &AudioBuf, kind: OutputKind, wopt: WriteOptions) -> Res<usize> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    match kind {
        OutputKind::Wav => wav::write(path, buf, wopt)
            .map(|r| r.clipped)
            .map_err(|e| err(&e)),
        OutputKind::Flac => {
            // FLAC kennt nur Ganzzahlen: Gleitkomma wird zu 24 Bit.
            let bits = if wopt.format == SampleFormat::Int16 {
                16
            } else {
                24
            };
            let (_, clipped) = wav::quantize(
                buf,
                WriteOptions {
                    format: if bits == 16 {
                        SampleFormat::Int16
                    } else {
                        SampleFormat::Int24
                    },
                    ..wopt
                },
            );
            codec::encode(
                buf,
                path,
                Encoding::Flac {
                    bits,
                    dither: wopt.dither,
                },
                &|| false,
            )
            .map(|()| clipped)
            .map_err(|e| err(&e))
        }
        lossy => {
            let to = match lossy {
                OutputKind::Mp3(kbps) => Encoding::Mp3 { kbps },
                OutputKind::M4a(kbps) => Encoding::M4a { kbps },
                OutputKind::Opus(kbps) => Encoding::Opus { kbps },
                OutputKind::Wav | OutputKind::Flac => unreachable!("oben behandelt"),
            };
            let clipped = buf
                .channels
                .iter()
                .flatten()
                .filter(|v| v.abs() > 1.0)
                .count();
            codec::encode(buf, path, to, &|| false)
                .map(|()| clipped)
                .map_err(|e| err(&e))
        }
    }
}

/// Findet `mix.<ext>` in einem Ergebnisordner (WAV zuerst).
pub fn find_mix(dir: &Path) -> Option<PathBuf> {
    OutputKind::MIX_EXTENSIONS
        .iter()
        .map(|e| dir.join(format!("mix.{e}")))
        .find(|f| f.exists())
}

pub fn write_text(dir: &Path, name: &str, text: &str) -> Res<()> {
    std::fs::write(dir.join(name), text).map_err(|e| format!("{name}: {e}"))
}

pub fn lufs(v: Option<f64>) -> String {
    v.map_or("–".into(), |l| format!("{l:.1} LUFS"))
}

/// Ein Auftrag: Sprache + Musik (+ Offset, Segmente) → Ausgabeordner.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub speech: PathBuf,
    pub music: PathBuf,
    pub offset: Option<f64>,
    pub segments: Option<PathBuf>,
    pub out: PathBuf,
}

pub fn qa_limits(s: &Settings) -> QaLimits {
    QaLimits {
        target_lufs: s.finish.target_lufs.filter(|_| s.normalize_on_speech),
        ceiling_dbtp: s.finish.limiter.map_or(0.0, |l| l.ceiling_dbtp),
        gap_lu: match s.depth {
            Depth::Target(t) => Some(t.gap_lu),
            Depth::Fixed(_) => None,
        },
        ..Default::default()
    }
}

/// Führt einen Auftrag aus, schreibt alle Dateien und gibt Bericht + QA-Ergebnis zurück.
pub fn run_job(
    job: &Job,
    base: &Settings,
    wopt: WriteOptions,
    kind: OutputKind,
    debug: bool,
) -> Res<JobResult> {
    let mut s = *base;
    if let Some(o) = job.offset {
        s.offset = o;
    }
    let mut warnings = Vec::new();
    let speech = read_audio_warn(&job.speech, &mut warnings)?;
    let music = read_audio_warn(&job.music, &mut warnings)?;
    let source = match &job.segments {
        None => SegmentSource::Auto,
        Some(f) => {
            SegmentSource::Given(segments::read(f).map_err(|e| format!("{}: {e}", f.display()))?)
        }
    };
    let r = pipeline::run(&speech, &music, source, &s).map_err(|e| e.to_string())?;
    // Ordner erst anlegen, wenn die Eingaben gelesen und verarbeitet sind
    // (bei defekten Dateien bleibt kein leerer Ordner zurück).
    std::fs::create_dir_all(&job.out).map_err(|e| format!("{}: {e}", job.out.display()))?;
    let out = job.out.as_path();

    let w = |name: &str, b: &AudioBuf, o: WriteOptions| -> Res<usize> {
        wav::write(out.join(name), b, o)
            .map(|r| r.clipped)
            .map_err(|e| format!("{name}: {e}"))
    };
    let mix_name = format!("mix.{}", kind.extension());
    let clipped = write_mix(&out.join(&mix_name), &r.mix, kind, wopt)?;
    // Stems vor dem Limiter können über 0 dBFS liegen → immer 32 Bit Float.
    let stem = WriteOptions {
        format: SampleFormat::Float32,
        dither: false,
        ..wopt
    };
    w("speech.wav", &r.speech, stem)?;
    w("music_ducked.wav", &r.music_ducked, stem)?;
    write_text(out, "segments.csv", &segments::to_csv(&r.segments))?;
    write_text(
        out,
        "segments_audacity.txt",
        &segments::to_audacity(&r.segments),
    )?;
    write_text(out, "automation.csv", &r.music_gain.to_csv(0.01))?;
    if let Some(g) = &r.speech_gain {
        write_text(out, "speech_gate.csv", &g.to_csv(0.01))?;
    }
    if !r.levels.is_empty() {
        write_text(out, "levels.csv", &levels_to_csv(&r.levels))?;
    }
    if debug {
        write_text(out, "analysis.csv", &analysis_csv(&r, s.offset))?;
    }
    let q = qa::check(
        &r.mix,
        Some(&r.speech),
        Some(&r.music_ducked),
        Some(&r.music_gain),
        &r.segments,
        &qa_limits(&s),
    );
    let mut rep = report(
        &r,
        &s,
        &job.speech.display().to_string(),
        &job.music.display().to_string(),
        clipped,
    );
    if !warnings.is_empty() {
        let _ = write!(rep, "\nHinweise zu den Eingaben:\n");
        for w in &warnings {
            let _ = writeln!(rep, "  {w}");
        }
    }
    if kind.is_lossy() {
        let _ = writeln!(
            rep,
            "\nHinweis: {} ist verlustbehaftet; für die Weiterverarbeitung die WAV-Stems nutzen. \
             Beim Kodieren kann der True Peak leicht steigen (Decke −1 dBTP oder tiefer empfohlen).",
            mix_name
        );
    }
    let _ = write!(rep, "\nPrüfung:\n{}", q.to_text());
    write_text(out, "report.txt", &rep)?;
    Ok(JobResult {
        text: rep,
        segments: r.segments.len(),
        output_lufs: r.finish.output_lufs,
        true_peak_dbtp: r.finish.output_true_peak_dbtp,
        limiter_db: r.finish.limiter_max_reduction_db,
        music_bed_db: r.music_bed_db,
        qa: q,
    })
}

pub fn report(r: &Output, s: &Settings, speech: &str, music: &str, clipped: usize) -> String {
    let mut t = String::new();
    let _ = writeln!(t, "Sprache: {speech}\nMusik:   {music}");
    let total: f64 = r.segments.iter().map(|x| x.duration()).sum();
    let _ = writeln!(
        t,
        "Segmente: {} ({:.1} s Sprache){}",
        r.segments.len(),
        total,
        r.detection.as_ref().map_or(String::new(), |d| format!(
            ", automatisch, {} leise verworfen",
            d.dropped_quiet
        ))
    );
    let _ = writeln!(
        t,
        "Vorher: Sprache {}, Musik {}",
        lufs(r.speech_lufs),
        lufs(r.music_lufs)
    );
    if let Some(l) = s.music_level_lu {
        let _ = writeln!(t, "Musik-Grundpegel {l:+.0} LU → {:+.1} dB", r.music_bed_db);
    }
    match s.depth {
        Depth::Target(tg) => {
            let d: Vec<f64> = r.levels.iter().map(|l| l.depth_db).collect();
            if d.is_empty() {
                let _ = writeln!(t, "Ducking: Abstand {} LU, keine Segmente", tg.gap_lu);
            } else {
                let _ = writeln!(
                    t,
                    "Ducking: Abstand {} LU, Absenkung {:.1}–{:.1} dB",
                    tg.gap_lu,
                    d.iter().copied().fold(f64::INFINITY, f64::min),
                    d.iter().copied().fold(0.0, f64::max)
                );
            }
        }
        Depth::Fixed(db) => {
            let _ = writeln!(t, "Ducking: fest {db:.1} dB");
        }
    }
    match s.gate {
        Some(g) => {
            let _ = writeln!(
                t,
                "Sprach-Gate: −{:.0} dB in Pausen, Schließen {:.1} s",
                g.depth_db, g.close
            );
        }
        None => {
            let _ = writeln!(t, "Sprach-Gate: aus");
        }
    }
    let f = &r.finish;
    let _ = writeln!(
        t,
        "Finish: Ziel {} ({}), Gain {:+.1} dB, Limiter max. {:.1} dB",
        lufs(s.finish.target_lufs),
        if f.measured_on_speech {
            "an den Sprachstellen"
        } else {
            "ganzer Mix"
        },
        f.gain_db,
        f.limiter_max_reduction_db
    );
    let _ = writeln!(
        t,
        "Ergebnis: {}, True Peak {:.1} dBTP, Dauer {:.1} s{}",
        lufs(f.output_lufs),
        f.output_true_peak_dbtp,
        r.mix.duration(),
        if clipped > 0 {
            format!(", {clipped} Samples übersteuert")
        } else {
            String::new()
        }
    );
    t
}

/// 10-ms-Raster: VAD-Wahrscheinlichkeit (Musik-Zeitachse), Gain der Musik, Gain der Sprache.
pub fn analysis_csv(r: &Output, offset: f64) -> String {
    let mut s = String::from("time_s,vad_prob,music_gain_db,speech_gain_db\n");
    let n = (r.music_gain.duration() / 0.01).floor() as usize;
    for k in 0..=n {
        let t = k as f64 * 0.01;
        let prob = r.detection.as_ref().and_then(|d| {
            let i = (t - offset) / d.frame_s;
            (i >= 0.0)
                .then(|| d.probs.get(i as usize).copied())
                .flatten()
        });
        let _ = writeln!(
            s,
            "{t:.2},{},{:.3},{:.3}",
            prob.map_or(String::new(), |p| format!("{p:.3}")),
            r.music_gain.gain_db_at(t),
            r.speech_gain.as_ref().map_or(0.0, |g| g.gain_db_at(t))
        );
    }
    s
}
