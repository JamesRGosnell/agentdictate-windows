//! Live transcript view, speaker chips, and voice-naming editor.

use agentdictate_core::{
    Speaker, SpeakerLabels, TranscriptLine, VoiceNames, format_offset, given_name,
    has_several_voices,
};
use gpui::{AnyElement, ClickEvent, Context, FontWeight, IntoElement, div, prelude::*, px, rems};
use gpui_component::{h_flex, input::Input, v_flex};

use super::CopilotWindow;
use super::style::{ACCENT, DIM, HAIRLINE, ME, MUTED, TEXT, VOICES, chip, color, pulse};

/// A speaker's label in the narrow transcript column: a given name, unless
/// two people share it.
fn short_label(labels: &SpeakerLabels, names: &VoiceNames, line: &TranscriptLine) -> String {
    match labels.name(line) {
        Some(name) => {
            let given = given_name(name);
            let shared = names
                .values()
                .filter(|other| given_name(other).eq_ignore_ascii_case(given))
                .count()
                > 1;
            if shared { name } else { given }.to_owned()
        }
        None => labels.display(line),
    }
}

impl CopilotWindow {
    /// The other side's people, each a chip that opens the name editor.
    fn render_people(
        &self,
        labels: &SpeakerLabels,
        lines: &[TranscriptLine],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let voices = labels.voices(lines);
        if voices.is_empty() {
            return None;
        }
        let several = labels.several_voices();
        let mut row = h_flex()
            .flex_none()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(16.))
            .py(px(10.))
            .border_b_1()
            .border_color(color(HAIRLINE))
            .child(
                div()
                    .mr(px(2.))
                    .text_size(px(11.))
                    .text_color(color(DIM))
                    .child("People"),
            );
        for voice in voices {
            let tint = if several {
                VOICES[usize::from(voice) % VOICES.len()]
            } else {
                ACCENT
            };
            let name = labels.voice_name(voice).map(str::to_owned);
            let editing = self.naming == Some(voice);
            row = row.child(
                chip(("copilot-person", usize::from(voice)), editing)
                    .debug_selector(move || format!("copilot-person-{voice}"))
                    .h(px(24.))
                    .px(px(9.))
                    .child(div().size(px(6.)).rounded_full().bg(color(tint)))
                    .child(
                        div()
                            .text_color(color(TEXT))
                            .child(name.clone().unwrap_or_else(|| labels.voice_label(voice))),
                    )
                    .when(name.is_none(), |chip| {
                        chip.child(div().text_color(color(DIM)).child("Who?"))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.begin_naming(voice, window, cx);
                    })),
            );
        }
        let editor = self.naming.map(|voice| {
            let suggestions = self.model.name_suggestions();
            let named = self.model.speaker_names.contains_key(&voice);
            v_flex()
                .flex_none()
                .w_full()
                .gap(px(8.))
                .px(px(16.))
                .py(px(10.))
                .bg(color(0xffffff06))
                .border_b_1()
                .border_color(color(HAIRLINE))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(color(MUTED))
                                .child(format!("Who is {}?", labels.voice_label(voice))),
                        )
                        .child(
                            div()
                                .debug_selector(|| "copilot-name-input".to_owned())
                                .id("copilot-name-input")
                                .flex_1()
                                .min_w_0()
                                .h(px(30.))
                                .px(px(2.))
                                .flex()
                                .items_center()
                                .rounded(px(8.))
                                .bg(color(0xffffff0a))
                                .border_1()
                                .border_color(color(0xe6a48a80))
                                .text_size(px(13.))
                                .child(
                                    Input::new(&self.name_input)
                                        .appearance(false)
                                        .bordered(false),
                                ),
                        )
                        .child(
                            chip("copilot-name-save", true)
                                .debug_selector(|| "copilot-name-save".to_owned())
                                .child("Save")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let name = this.name_input.read(cx).value().to_string();
                                    this.name_voice(voice, &name, cx);
                                })),
                        )
                        .when(named, |row| {
                            row.child(
                                chip("copilot-name-clear", false)
                                    .debug_selector(|| "copilot-name-clear".to_owned())
                                    .child("Forget")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.name_voice(voice, "", cx);
                                    })),
                            )
                        }),
                )
                .when(!suggestions.is_empty(), |editor| {
                    editor.child(
                        h_flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(color(DIM))
                                    .child("On screen"),
                            )
                            .children(suggestions.into_iter().enumerate().map(|(index, name)| {
                                chip(("copilot-name-suggestion", index), false)
                                    .debug_selector(move || {
                                        format!("copilot-name-suggestion-{index}")
                                    })
                                    .h(px(24.))
                                    .child(name.clone())
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.name_voice(voice, &name, cx);
                                    }))
                            })),
                    )
                })
        });
        Some(
            v_flex()
                .flex_none()
                .w_full()
                .child(row)
                .children(editor)
                .into_any_element(),
        )
    }

    pub(super) fn render_transcript(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lines = self.model.transcript.clone();
        let labels = self.model.speaker_labels();
        let people = self.render_people(&labels, &lines, cx);
        let speaking_them = self.model.speaking_them;
        let speaking_me = self.model.speaking_me;
        let partials: Vec<(Speaker, String)> = [
            (Speaker::Them, self.model.partial_them.clone()),
            (Speaker::Me, self.model.partial_me.clone()),
        ]
        .into_iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .collect();
        let mut content = v_flex().w_full().gap(px(12.)).p(px(16.));
        if lines.is_empty() && partials.is_empty() && self.model.notes.is_empty() {
            content = content.child(
                div()
                    .pt(px(80.))
                    .w_full()
                    .text_center()
                    .text_size(px(13.))
                    .text_color(color(DIM))
                    .child("The transcript appears here as people speak."),
            );
        }
        let several_voices = has_several_voices(&lines);
        // What the user typed to keep sits where it was typed.
        let mut notes = self.model.notes.clone().into_iter().peekable();
        let note_row = |at_ms: u64, text: String| {
            h_flex()
                .debug_selector(|| "copilot-note".to_owned())
                .w_full()
                .items_start()
                .gap(px(10.))
                .child(
                    v_flex()
                        .w(px(64.))
                        .flex_none()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color(MUTED))
                                .child("Note"),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(color(DIM))
                                .child(format_offset(at_ms)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(8.))
                        .bg(color(0xffffff0a))
                        .text_size(px(13.))
                        .line_height(rems(1.4))
                        .child(text),
                )
        };
        for line in lines {
            while let Some((at_ms, text)) = notes.next_if(|(at_ms, _)| *at_ms < line.at_ms) {
                content = content.child(note_row(at_ms, text));
            }
            let translation = self.model.translations.get(&line.id).cloned();
            let tint = match (line.speaker, line.voice) {
                (Speaker::Me, _) => ME,
                (Speaker::Them, Some(voice)) if several_voices => {
                    VOICES[usize::from(voice) % VOICES.len()]
                }
                (Speaker::Them, _) => ACCENT,
            };
            let speaker = div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(tint))
                .truncate()
                .child(short_label(&labels, &self.model.speaker_names, &line));
            // The other side's labels open the name editor.
            let speaker = match labels.voice_of(&line) {
                Some(voice) => speaker
                    .id(("copilot-speaker", line.id))
                    .debug_selector(move || format!("copilot-speaker-{}", line.id))
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.begin_naming(voice, window, cx);
                    }))
                    .into_any_element(),
                None => speaker.into_any_element(),
            };
            content = content.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        v_flex()
                            .w(px(64.))
                            .flex_none()
                            .gap(px(1.))
                            .child(speaker)
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(color(DIM))
                                    .child(format_offset(line.at_ms)),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .line_height(rems(1.4))
                                    .child(line.text.clone()),
                            )
                            .when_some(translation, |column, translation| {
                                column.child(
                                    div()
                                        .debug_selector(|| "copilot-translation".to_owned())
                                        .text_size(px(12.5))
                                        .line_height(rems(1.4))
                                        .text_color(color(ACCENT))
                                        .child(translation),
                                )
                            }),
                    ),
            );
        }
        for (at_ms, text) in notes {
            content = content.child(note_row(at_ms, text));
        }
        // Words still being transcribed, replaced by the final line.
        for (speaker, text) in partials {
            let (label, tint) = match speaker {
                Speaker::Me => ("You", ME),
                Speaker::Them => ("Them", ACCENT),
            };
            content = content.child(
                h_flex()
                    .debug_selector(move || format!("copilot-partial-{speaker:?}").to_lowercase())
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div()
                            .w(px(64.))
                            .flex_none()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(tint).opacity(0.7))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.5))
                            .line_height(rems(1.4))
                            .italic()
                            .text_color(color(DIM))
                            .child(text),
                    ),
            );
        }
        if speaking_them || speaking_me {
            let who = match (speaking_them, speaking_me) {
                (true, true) => "Both speaking",
                (true, false) => "Them speaking",
                _ => "You're speaking",
            };
            content = content.child(
                h_flex()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .text_color(color(DIM))
                    .child(
                        div()
                            .size(px(6.))
                            .rounded_full()
                            .bg(color(ACCENT).opacity(0.3 + 0.7 * pulse(900.))),
                    )
                    .child(who),
            );
        }
        v_flex().size_full().children(people).child(
            div()
                .id("copilot-transcript-body")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.transcript_scroll)
                .child(content),
        )
    }
}
