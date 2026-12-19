//! In-call settings sheet: answer mode, meeting goal, type, language, and knowledge folder.

use agentdictate_core::{CopilotAction, CopilotMode, KnowledgeSummary, LANGUAGES};
use gpui::{
    ClickEvent, Context, Entity, FontWeight, IntoElement, MouseButton, MouseDownEvent, div,
    prelude::*, px,
};
use gpui_component::{
    h_flex,
    input::{Input, InputState},
    v_flex,
};

use super::CopilotWindow;
use super::style::{
    ACCENT, ACCENT_SOFT, DIM, HAIRLINE, HOVER, MUTED, TEXT, chip, color, icon, section_label,
    shortcut_text,
};

/// How much the copilot knows beyond the conversation.
fn knowledge_status(knowledge: &KnowledgeSummary) -> String {
    let plural =
        |count: usize, word: &str| format!("{count} {word}{}", if count == 1 { "" } else { "s" });
    if knowledge.documents == 0 && knowledge.meetings == 0 {
        return "Add pricing, product docs, case studies, or your resume to the knowledge \
folder as Word, Markdown, or text files. Answers about you and your business come from them first."
            .to_owned();
    }
    let mut parts = Vec::new();
    if knowledge.documents > 0 {
        parts.push(plural(knowledge.documents, "document"));
    }
    if knowledge.meetings > 0 {
        parts.push(plural(knowledge.meetings, "past meeting"));
    }
    parts.push(plural(knowledge.words, "word"));
    format!(
        "{}. Answers about you and your business come from these first.",
        parts.join(" \u{00b7} ")
    )
}

impl CopilotWindow {
    /// The in-call sheet: only what a call may need changed on the spot.
    /// Everything else is in the main window's Settings, one click away.
    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let settings = self.model.settings.clone();
        let text_area = |id: &'static str, input: &Entity<InputState>, cx: &mut Context<Self>| {
            div()
                .debug_selector(move || id.to_owned())
                .id(id)
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(10.))
                .bg(color(0xffffff08))
                .border_1()
                .border_color(color(HAIRLINE))
                .text_size(px(13.))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| this.start_settings_typing(cx)),
                )
                .child(Input::new(input).appearance(false).bordered(false))
        };
        let hint =
            |text: &'static str| div().text_size(px(11.5)).text_color(color(DIM)).child(text);
        let spoken = settings.language.trim().to_lowercase();
        // The choice that changes the copilot most, first and on its own.
        let ask_keys = shortcut_text(&self.model.shortcuts.assist);
        let answer_mode = |id: &'static str,
                           title: &'static str,
                           detail: String,
                           automatic: bool,
                           cx: &mut Context<Self>| {
            let selected = settings.auto_answer == automatic;
            h_flex()
                .debug_selector(move || id.to_owned())
                .id(id)
                .min_w(px(200.))
                .flex_1()
                .items_start()
                .gap(px(10.))
                .p(px(12.))
                .rounded(px(12.))
                .border_1()
                .cursor_pointer()
                .when(selected, |card| {
                    card.bg(color(ACCENT_SOFT)).border_color(color(ACCENT))
                })
                .when(!selected, |card| {
                    card.bg(color(0xffffff08))
                        .border_color(color(HAIRLINE))
                        .hover(|style| style.bg(color(HOVER)))
                })
                .child(
                    div()
                        .mt(px(1.))
                        .size(px(16.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_2()
                        .border_color(color(if selected { ACCENT } else { DIM }))
                        .when(selected, |mark| {
                            mark.child(
                                div()
                                    .debug_selector(move || format!("{id}-selected"))
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(color(ACCENT)),
                            )
                        }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color(TEXT))
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(color(MUTED))
                                .child(detail),
                        ),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.update_settings(|settings| settings.auto_answer = automatic);
                    cx.notify();
                }))
        };
        let content = v_flex()
            .w_full()
            .gap(px(16.))
            .p(px(16.))
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(section_label("When to write a line to say"))
                    .child(
                        // A plain row stretches both cards to one height.
                        div()
                            .flex()
                            .w_full()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(answer_mode(
                                "copilot-answer-mode-auto",
                                "Automatically",
                                "A line to say appears by itself when the other side asks you something."
                                    .to_owned(),
                                true,
                                cx,
                            ))
                            .child(answer_mode(
                                "copilot-answer-mode-ask",
                                "When I ask",
                                if ask_keys.is_empty() {
                                    "Only when you click the orb on the bar. Hints still show by themselves."
                                        .to_owned()
                                } else {
                                    format!(
                                        "Only when you press {ask_keys}. Hints still show by themselves."
                                    )
                                },
                                false,
                                cx,
                            )),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(section_label("Goal for this meeting"))
                    .child(text_area("copilot-goal", &self.goal, cx))
                    .child(hint(
                        "Lines to say steer toward the parts not covered yet. Cleared when the meeting ends.",
                    ))
                    .child(
                        h_flex().child(
                            chip("copilot-save-settings", true)
                                .debug_selector(|| "copilot-save-settings".to_owned())
                                .child("Save goal")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.save_text_settings(cx);
                                    this.stop_typing(true, cx);
                                    cx.notify();
                                })),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(section_label("Meeting type"))
                    .child(h_flex().flex_wrap().gap(px(6.)).children(CopilotMode::ALL.into_iter().map(
                        |mode| {
                            chip(("copilot-mode", mode as usize), mode == settings.mode)
                                .debug_selector(move || format!("copilot-mode-{}", mode as usize))
                                .child(mode.label())
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.update_settings(|settings| settings.mode = mode);
                                    cx.notify();
                                }))
                        },
                    ))),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(section_label("Spoken language"))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(px(6.))
                            .child(
                                chip("copilot-language-auto", spoken.is_empty())
                                    .debug_selector(|| "copilot-language-auto".to_owned())
                                    .child("Automatic")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.update_settings(|settings| settings.language.clear());
                                        cx.notify();
                                    })),
                            )
                            .children(LANGUAGES.into_iter().enumerate().map(|(index, (code, name))| {
                                chip(("copilot-language", index), spoken == code)
                                    .debug_selector(move || format!("copilot-language-{code}"))
                                    .child(name)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.update_settings(|settings| {
                                            settings.language = code.to_owned();
                                        });
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(hint(
                        "Automatic suits most calls. Pick one when names or accents are misheard; it applies from the next meeting.",
                    )),
            )
            .child(
                v_flex()
                    .gap(px(8.))
                    .child(section_label("Your documents"))
                    .child(
                        div()
                            .debug_selector(|| "copilot-knowledge-status".to_owned())
                            .text_size(px(12.))
                            .text_color(color(MUTED))
                            .child(knowledge_status(&self.model.knowledge)),
                    )
                    .when(!self.model.knowledge.unreadable.is_empty(), |column| {
                        column.child(
                            div()
                                .debug_selector(|| "copilot-knowledge-unreadable".to_owned())
                                .text_size(px(11.5))
                                .text_color(color(ACCENT))
                                .child(format!(
                                    "Can't read yet: {}. Save them as Word (.docx), Markdown, or text.",
                                    self.model.knowledge.unreadable.join(", ")
                                )),
                        )
                    })
                    .child(
                        h_flex().child(
                            chip("copilot-open-knowledge", true)
                                .debug_selector(|| "copilot-open-knowledge".to_owned())
                                .child(icon("folder", 12., ACCENT))
                                .child("Open knowledge folder")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                                    this.act(CopilotAction::OpenKnowledgeFolder);
                                })),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        h_flex().child(
                            chip("copilot-more-settings", false)
                                .debug_selector(|| "copilot-more-settings".to_owned())
                                .child(icon("sliders", 12., MUTED))
                                .child("More settings")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                                    this.act(CopilotAction::OpenUrl(
                                        crate::COPILOT_SETTINGS_LINK.to_owned(),
                                    ));
                                })),
                        ),
                    )
                    .child(hint(
                        "The answer engine, models, audio, privacy, and connections are in AgentDictate's Settings, under Meeting Copilot.",
                    )),
            );
        div()
            .debug_selector(|| "copilot-settings-body".to_owned())
            .id("copilot-settings-body")
            .size_full()
            .overflow_y_scroll()
            .child(content)
    }
}
