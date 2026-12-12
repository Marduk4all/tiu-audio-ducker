//! Barrierefreiheit wie bei TIU Audio Leveler: Jedes Bedienelement hat einen Namen für
//! Screenreader (AccessKit). egui_kittest prüft das bei jedem Schritt und bricht sonst ab.
//! Geprüft wird in beiden Sprachen, mit allen Gruppen und Feineinstellungen aufgeklappt.

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use tiu_audio_ducker_gui::app::App;
use tiu_audio_ducker_gui::i18n::Lang;

fn harness(lang: Lang) -> Harness<'static, App> {
    Harness::builder()
        .with_size(egui::vec2(760.0, 3000.0))
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            cc.egui_ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ));
            let mut app = App::new_default(cc);
            app.lang = lang;
            app
        })
}

#[test]
fn every_control_has_an_accessible_name() {
    for lang in [Lang::En, Lang::De] {
        let mut h = harness(lang);
        h.run_steps(2);
        // Alle Gruppen stehen unter „Verarbeitungsstufen“ (wie im Leveler).
        h.get_by_label(lang.t("Verarbeitungsstufen", "Processing stages"))
            .click();
        h.run_steps(2);
        let groups = [
            ("Ducking", "Ducking"),
            ("Pausen", "Pauses"),
            ("Musik", "Music"),
            ("Sprach-Gate", "Speech gate"),
            ("Spracherkennung", "Speech detection"),
            ("Lautheit und Limiter", "Loudness and limiter"),
            ("Ausgabe", "Output"),
        ];
        // Stichproben: Regler aus Grund- und Feineinstellungen
        let samples = [
            lang.t("Abstand Sprache über Musik", "Speech above music"),
            lang.t("Schließzeit", "Release"),
            lang.t("Empfindlichkeit", "Threshold"),
            lang.t("Lautheitsziel", "Loudness target"),
            lang.t("Pausen überbrücken bis", "Bridge pauses up to"),
            lang.t("Mindestpegel", "Minimum level"),
        ];
        let fine = lang.t("Feineinstellungen", "Fine tuning");
        let mut seen = std::collections::HashSet::new();
        let mut previous: Option<Vec<&str>> = None;
        for (de, en) in groups {
            let label = lang.t(de, en);
            // „Musik“ gibt es auch als Beschriftung im Eingabebereich: die Gruppe ist die letzte.
            let node = h
                .query_all_by_label(label)
                .last()
                .unwrap_or_else(|| panic!("Gruppe {label} fehlt"));
            node.click();
            h.run_steps(2);
            loop {
                let closed = h
                    .query_all_by_label(fine)
                    .find(|n| n.accesskit_node().data().is_expanded() == Some(false));
                let Some(node) = closed else { break };
                node.click();
                h.run_steps(2);
            }
            h.run_steps(2);
            let visible: Vec<&str> = samples
                .iter()
                .copied()
                .filter(|l| h.query_all_by_label(l).next().is_some())
                .collect();
            // Ziehharmonika: Regler der vorigen Gruppe sind jetzt weggeklappt.
            if let Some(prev) = &previous {
                assert!(
                    prev.iter().all(|l| !visible.contains(l)) || prev.is_empty(),
                    "{lang:?}: {de} öffnet, aber die vorige Gruppe blieb offen"
                );
            }
            seen.extend(visible.iter().copied());
            previous = Some(visible);
        }
        for label in samples {
            assert!(seen.contains(label), "{lang:?}: {label} nicht sichtbar");
        }
    }
}
