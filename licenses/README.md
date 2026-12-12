# Lizenzen mitgelieferter Fremdbestandteile

## Audioformate (Kommandozeile und Oberfläche, ab Version 0.3.0)

Wie in TIU Audio Leveler sind diese Bibliotheken unverändert fest eingebaut:

| Bestandteil | Zweck | Lizenz | Datei |
|---|---|---|---|
| Symphonia 0.6.1 | MP3, M4A/AAC/ALAC, FLAC, OGG, AIFF lesen | MPL 2.0 | `MPL-2.0.txt` |
| LAME (in `mp3lame-sys` 0.2.0) | MP3 schreiben | LGPL | `LGPL-LAME-COPYING.txt` |
| `mp3lame-encoder` 0.3.0, `mp3lame-sys` 0.2.0 | Rust-Anbindung an LAME | LGPL 3.0 | `mp3lame-rust-LICENSE.txt`, `GPL-3.0.txt` |
| libopus 1.3.1 (als Rust-Übersetzung `unsafe-libopus` 0.2.0) | Opus lesen und schreiben | BSD 3-Clause | `BSD-libopus-LICENSE.txt` |

Wer LAME ändern oder austauschen möchte, kann das Programm aus dem offenen Quellcode
dieses Projekts neu bauen (`cargo build --release`); die Versionen stehen in `Cargo.lock`.
Beschlossen am 2026-12-12: Für die Formate wird die Regel „nur permissive Lizenzen“ bewusst
für MPL-2.0 und LGPL-3.0 gelockert (`deny.toml`).

## Eingebettete Schriften (nur `tiu-audio-ducker-gui`)

Die grafische Oberfläche nutzt egui, das Schriften in das Programm einbettet
(Crate `epaint_default_fonts`):

| Schrift | Lizenz | Datei |
|---|---|---|
| Hack, Noto Emoji | SIL Open Font License 1.1 | `OFL-1.1-Hack-Noto.txt` |
| Ubuntu Light | Ubuntu Font Licence 1.0 | `Ubuntu-font-1.0.txt` |

Die Kommandozeile `tiu-audio-ducker` enthält keine Schriften.
