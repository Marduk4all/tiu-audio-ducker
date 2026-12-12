//! Zeitbezug der Tonspur in MP4/M4A: Schnittliste (`edts`/`elst`) und
//! Apples `iTunSMPB`.
//!
//! AAC-Encoder stellen dem Signal einen Vorlauf voran und füllen das Ende auf.
//! Diese Angaben sagen, welcher Ausschnitt gilt und ob der Ton verzögert
//! einsetzt; ohne sie wäre die Ausgabe gegenüber einem Video versetzt. Der
//! Dekoder wertet sie nicht aus.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Größere `moov`-Boxen werden nicht gelesen.
const MAX_MOOV: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Edit {
    /// Stille vor dem Ton in Sekunden (leerer Eintrag der Schnittliste).
    pub delay_s: f64,
    /// Beginn des gültigen Ausschnitts in Sekunden.
    pub start_s: f64,
    /// Länge in Sekunden; 0 = bis zum Ende.
    pub duration_s: f64,
}

/// Unterboxen eines Box-Inhalts als (Typ, Inhalt).
fn boxes(mut d: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(d.get(..4)?.try_into().ok()?) as usize;
        let size = if size == 0 { d.len() } else { size };
        if size < 8 || size > d.len() {
            return None;
        }
        let item = (&d[4..8], &d[8..size]);
        d = &d[size..];
        Some(item)
    })
}

fn child<'a>(d: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    boxes(d).find(|b| b.0 == name).map(|b| b.1)
}

fn be(d: &[u8], at: usize, len: usize) -> Option<u64> {
    Some(
        d.get(at..at + len)?
            .iter()
            .fold(0u64, |v, &b| v << 8 | b as u64),
    )
}

/// Zeitbasis aus `mvhd` oder `mdhd` (beide gleich aufgebaut).
fn timescale(d: &[u8]) -> Option<u64> {
    let at = if *d.first()? == 1 { 20 } else { 12 };
    be(d, at, 4).filter(|t| *t > 0)
}

/// Was die Datei über den Zeitbezug des Tons sagt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Timing {
    Edit(Edit),
    /// Mehrere Ausschnitte; wird nicht ausgewertet.
    Cuts,
    /// Keine Angabe zum Vorlauf des Encoders.
    Unknown,
}

fn parse_moov(moov: &[u8]) -> Option<Timing> {
    let movie = timescale(child(moov, b"mvhd")?)?;
    let trak = boxes(moov)
        .filter(|b| b.0 == b"trak")
        .map(|b| b.1)
        .find(|t| {
            child(t, b"mdia")
                .and_then(|m| child(m, b"hdlr"))
                .and_then(|h| h.get(8..12))
                == Some(b"soun")
        })?;
    let media = timescale(child(child(trak, b"mdia")?, b"mdhd")?)?;
    let elst = child(trak, b"edts").and_then(|e| child(e, b"elst"));
    Some(match elst.and_then(|e| edit_list(e, movie, media)) {
        Some(t) => t,
        None => itunes_gapless(moov, media).map_or(Timing::Unknown, Timing::Edit),
    })
}

fn edit_list(elst: &[u8], movie: u64, media: u64) -> Option<Timing> {
    let wide = *elst.first()? == 1;
    let (field, entry) = if wide { (8, 20) } else { (4, 12) };
    // Medienzeit −1: leerer Eintrag, der Ton setzt entsprechend später ein.
    let empty = if wide { u64::MAX } else { u32::MAX as u64 };
    let mut delay = 0u64;
    let mut used = None;
    for i in 0..be(elst, 4, 4)?.min(16) as usize {
        let at = 8 + i * entry;
        let duration = be(elst, at, field)?;
        let time = be(elst, at + field, field)?;
        if time == empty {
            if used.is_none() {
                delay = delay.saturating_add(duration);
            }
        } else if used.replace((duration, time)).is_some() {
            return Some(Timing::Cuts);
        }
    }
    let (duration, time) = used?;
    Some(Timing::Edit(Edit {
        delay_s: delay as f64 / movie as f64,
        start_s: time as f64 / media as f64,
        duration_s: duration as f64 / movie as f64,
    }))
}

/// `iTunSMPB` (Apple-Encoder ohne Schnittliste): Hexzahlen für Vorlauf,
/// Auffüllung und gültige Länge in Samples der Tonspur.
fn itunes_gapless(moov: &[u8], media: u64) -> Option<Edit> {
    // `meta` beginnt mit Version und Flags.
    let ilst = child(child(child(moov, b"udta")?, b"meta")?.get(4..)?, b"ilst")?;
    let text = boxes(ilst)
        .filter(|b| b.0 == b"----")
        .find(|b| child(b.1, b"name").and_then(|n| n.get(4..)) == Some(b"iTunSMPB"))
        .and_then(|b| child(b.1, b"data")?.get(8..))?;
    let mut fields = std::str::from_utf8(text)
        .ok()?
        .split_whitespace()
        .map(|f| u64::from_str_radix(f, 16).ok())
        .skip(1);
    let priming = fields.next()??;
    let _padding = fields.next()??;
    let length = fields.next()??;
    (length > 0).then_some(Edit {
        delay_s: 0.0,
        start_s: priming as f64 / media as f64,
        duration_s: length as f64 / media as f64,
    })
}

/// `None`, wenn die Datei kein lesbares MP4 ist.
pub(crate) fn timing(path: &Path) -> Option<Timing> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut pos = 0u64;
    let mut first = true;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut head = [0u8; 8];
        f.read_exact(&mut head).ok()?;
        if first && &head[4..] != b"ftyp" {
            return None;
        }
        first = false;
        let mut size = u32::from_be_bytes(head[..4].try_into().ok()?) as u64;
        let mut header = 8;
        if size == 1 {
            let mut wide = [0u8; 8];
            f.read_exact(&mut wide).ok()?;
            size = u64::from_be_bytes(wide);
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header || size > len - pos {
            return None;
        }
        if &head[4..] == b"moov" {
            if size > MAX_MOOV {
                return None;
            }
            let mut moov = vec![0; (size - header) as usize];
            f.read_exact(&mut moov).ok()?;
            return parse_moov(&moov);
        }
        pos += size;
    }
    None
}
