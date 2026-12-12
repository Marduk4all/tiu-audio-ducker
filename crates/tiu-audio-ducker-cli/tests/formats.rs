//! Ein Auftrag mit Eingaben und Ausgaben in anderen Formaten als WAV.

use tiu_audio_ducker_cli::job::{Job, OutputKind, find_mix, read_audio, run_job};
use tiu_audio_ducker_codec::{Encoding, encode};
use tiu_audio_ducker_core::AudioBuf;
use tiu_audio_ducker_core::pipeline::Settings;
use tiu_audio_ducker_core::testsignals as ts;
use tiu_audio_ducker_core::wav::WriteOptions;

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "tiu-audio-ducker-formats-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn flac_and_mp3_in_every_output_format_out() {
    let d = dir("e2e");
    let sr = 44_100;
    let mut x = ts::wind(sr, 6.0, -45.0, 1);
    let w = ts::pseudo_speech(sr, 2.0, 140.0, -22.0, 2);
    x[2 * sr as usize..4 * sr as usize].copy_from_slice(&w[..2 * sr as usize]);
    let never = || false;
    let speech = d.join("sprecher.flac");
    encode(
        &AudioBuf::mono(sr, x),
        &speech,
        Encoding::Flac {
            bits: 24,
            dither: false,
        },
        &never,
    )
    .unwrap();
    let music = d.join("musik.mp3");
    let m = AudioBuf::new(
        sr,
        vec![
            ts::pink_noise(sr, 8.0, -16.0, 3),
            ts::pink_noise(sr, 8.0, -16.0, 4),
        ],
    );
    encode(&m, &music, Encoding::Mp3 { kbps: 192 }, &never).unwrap();

    for kind in [
        OutputKind::Wav,
        OutputKind::Flac,
        OutputKind::Mp3(128),
        OutputKind::Opus(96),
    ] {
        let job = Job {
            speech: speech.clone(),
            music: music.clone(),
            offset: None,
            segments: None,
            out: d.join(format!("out-{}", kind.extension())),
        };
        let r = run_job(
            &job,
            &Settings::default(),
            WriteOptions::default(),
            kind,
            false,
        )
        .unwrap();
        let mix = find_mix(&job.out).expect("Mischung");
        assert_eq!(mix.extension().unwrap(), kind.extension());
        assert!(job.out.join("speech.wav").exists());
        assert!(r.segments >= 1, "{kind:?}: Sprache gefunden");
        let back = read_audio(&mix).unwrap();
        assert!(back.duration() > 5.5, "{kind:?}: Dauer {}", back.duration());
        assert_eq!(r.text.contains("verlustbehaftet"), kind.is_lossy());
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn output_kind_parsing() {
    assert_eq!(
        OutputKind::parse("MP3", None).unwrap(),
        OutputKind::Mp3(192)
    );
    assert_eq!(
        OutputKind::parse("opus", Some(64)).unwrap(),
        OutputKind::Opus(64)
    );
    assert!(OutputKind::parse("mp3", Some(100)).is_err());
    assert!(OutputKind::parse("flac", Some(128)).is_err());
    assert!(OutputKind::parse("ogg", None).is_err());
}
