//! Schreiben und wieder Lesen: FLAC verlustfrei, MP3/Opus mit passender Länge und Pegel.

use std::path::PathBuf;
use tiu_audio_ducker_codec::{Encoding, encode, read};
use tiu_audio_ducker_core::AudioBuf;
use tiu_audio_ducker_core::testsignals as ts;
use tiu_audio_ducker_core::wav::{self, SampleFormat, WriteOptions};

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("tiu-audio-ducker-codec-tests");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{}-{name}", std::process::id()))
}

fn never() -> bool {
    false
}

fn signal(sr: u32) -> AudioBuf {
    AudioBuf::new(
        sr,
        vec![
            ts::sine(sr, 1.0, 440.0, -12.0),
            ts::pink_noise(sr, 1.0, -24.0, 5),
        ],
    )
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

#[test]
fn flac_is_lossless_at_24_bit() {
    let a = signal(44_100);
    let f = tmp("a.flac");
    encode(
        &a,
        &f,
        Encoding::Flac {
            bits: 24,
            dither: false,
        },
        &never,
    )
    .unwrap();
    let d = read(&f, &never).unwrap();
    assert_eq!(d.codec.as_deref(), Some("FLAC"));
    assert_eq!(d.buf.sr, 44_100);
    assert_eq!(d.buf.frames(), a.frames());
    let (q, _) = wav::quantize(
        &a,
        WriteOptions {
            format: SampleFormat::Int24,
            ..WriteOptions::default()
        },
    );
    assert_eq!(d.buf.channels, q.channels, "FLAC muss bitgleich sein");
}

#[test]
fn flac_16_bit_with_dither_stays_close() {
    let a = signal(48_000);
    let f = tmp("b.flac");
    encode(
        &a,
        &f,
        Encoding::Flac {
            bits: 16,
            dither: true,
        },
        &never,
    )
    .unwrap();
    let d = read(&f, &never).unwrap();
    let err = a.channels[0]
        .iter()
        .zip(&d.buf.channels[0])
        .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
    assert!(err < 3.0 / 32768.0, "Abweichung {err}");
}

#[test]
fn mp3_has_right_length_and_level() {
    let a = signal(44_100);
    let f = tmp("c.mp3");
    encode(&a, &f, Encoding::Mp3 { kbps: 192 }, &never).unwrap();
    let d = read(&f, &never).unwrap();
    assert_eq!(d.codec.as_deref(), Some("MP3"));
    assert_eq!(d.buf.num_channels(), 2);
    let diff = d.buf.frames() as i64 - a.frames() as i64;
    assert!(diff.abs() < 2_500, "Längenunterschied {diff}");
    let r = rms(&d.buf.channels[0]) / rms(&a.channels[0]);
    assert!((0.9..1.1).contains(&r), "Pegelverhältnis {r}");
}

#[test]
fn opus_has_exact_length_and_level() {
    // 44,1 kHz: Opus rechnet auf 48 kHz um, die Dauer bleibt gleich.
    let a = signal(44_100);
    let f = tmp("d.opus");
    encode(&a, &f, Encoding::Opus { kbps: 128 }, &never).unwrap();
    let d = read(&f, &never).unwrap();
    assert_eq!(d.codec.as_deref(), Some("OPUS"));
    assert_eq!(d.buf.sr, 48_000);
    let secs = d.buf.frames() as f64 / 48_000.0;
    assert!((secs - 1.0).abs() < 0.002, "Dauer {secs}");
    let r = rms(&d.buf.channels[0]) / rms(&a.channels[0]);
    assert!((0.9..1.1).contains(&r), "Pegelverhältnis {r}");
}

#[test]
fn wav_goes_through_own_reader() {
    let a = signal(44_100);
    let f = tmp("e.wav");
    wav::write(&f, &a, WriteOptions::default()).unwrap();
    let d = read(&f, &never).unwrap();
    assert_eq!(d.codec, None);
    assert_eq!(d.buf.frames(), a.frames());
}

#[test]
fn garbage_is_rejected() {
    let f = tmp("f.mp3");
    std::fs::write(&f, vec![7u8; 5000]).unwrap();
    assert!(read(&f, &never).is_err());
}

#[test]
fn cancel_stops_encoding() {
    let a = signal(44_100);
    let r = encode(&a, &tmp("g.opus"), Encoding::Opus { kbps: 96 }, &|| true);
    assert!(matches!(r, Err(tiu_audio_ducker_codec::IoError::Cancelled)));
}
