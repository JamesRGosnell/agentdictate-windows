//! Floating top bar: session controls, live prompter strip, and notes-ready bar.

use std::time::{Duration, Instant};

use agentdictate_core::{
    AnswerStatus, CopilotAction, CopilotHint, Grounding, HintKind, ListenState,
};
use gpui::{
    Animation, AnimationExt, AnyElement, ClickEvent, Context, Div, FontWeight, HighlightStyle,
    IntoElement, StyledText, Window, WindowControlArea, div, ease_out_quint, prelude::*, px,
};
use gpui_component::{h_flex, v_flex};

use crate::copilot::{AnswerCardModel, COPILOT_BAR_HEIGHT, COPILOT_TOP_MARGIN, COPILOT_WIDTH};

use super::style::{
    ACCENT, ACCENT_SOFT, BORDER, DANGER, DIM, GLASS, MORPH, MUTED, PILL_HEIGHT, PROMPTER_HEIGHT,
    PROMPTER_RADIUS, SHADOW_MARGIN, TEXT, WARNING, bar_button, color, divider, grounding_mark,
    icon, icon_button, keycaps, pulse, shape_probe,
};
use super::{CopilotWindow, Tab};

/// A few words for the bar about a lasting problem; the panel shows the
/// full message.
fn problem_label(problem: &str) -> &'static str {
    let lower = problem.to_lowercase();
    if lower.contains("limit") {
        "Transcription limit reached"
    } else if lower.contains("hear the other side") {
        "Can't hear them"
    } else if lower.contains("insights") {
        "Insights failing"
    } else {
        "Not transcribing"
    }
}

impl CopilotWindow {
    fn render_controls(&mut self, cx: &mut Context<Self>) -> Div {
        let shortcuts = self.model.shortcuts.clone();
        let listening = self.model.listen == ListenState::Listening;
        let levels: Vec<f32> = self
            .model
            .levels_me
            .iter()
            .zip(&self.model.levels_them)
            .map(|(me, them)| me.max(*them))
            .collect();
        let problem = self.model.problem.clone();
        let listen_content: AnyElement =
            match &self.model.listen {
                ListenState::Listening if problem.is_some() => h_flex()
                    .debug_selector(|| "copilot-problem".to_owned())
                    .gap(px(7.))
                    .child(icon("alert", 13., WARNING))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(WARNING))
                            .child(problem_label(problem.as_deref().unwrap_or_default())),
                    )
                    .into_any_element(),
                ListenState::Listening => h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(8.))
                            .rounded_full()
                            .bg(color(ACCENT).opacity(0.45 + 0.55 * pulse(1_400.)))
                            .shadow(vec![gpui::BoxShadow {
                                color: color(ACCENT).opacity(0.5),
                                offset: gpui::point(px(0.), px(0.)),
                                blur_radius: px(6.),
                                spread_radius: px(0.),
                            }]),
                    )
                    .child(h_flex().h(px(14.)).gap(px(2.)).items_center().children(
                        levels.iter().map(|level| {
                            div()
                                .w(px(2.))
                                .h(px(3. + 11. * level))
                                .rounded_full()
                                .bg(color(ACCENT).opacity(0.35 + 0.65 * level))
                        }),
                    ))
                    .child(
                        div()
                            .min_w(px(32.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color(TEXT))
                            .child(self.elapsed_label()),
                    )
                    .into_any_element(),
                ListenState::Starting => h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .size(px(8.))
                            .rounded_full()
                            .bg(color(ACCENT).opacity(0.3 + 0.7 * pulse(700.))),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(color(MUTED))
                            .child("Starting"),
                    )
                    .into_any_element(),
                ListenState::Paused => h_flex()
                    .gap(px(7.))
                    .child(icon("play", 12., ACCENT))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(color(TEXT))
                            .child("Resume"),
                    )
                    .into_any_element(),
                ListenState::Unavailable(_) => h_flex()
                    .gap(px(7.))
                    .child(icon("mic", 13., DANGER))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(color(DANGER))
                            .child("Audio off"),
                    )
                    .into_any_element(),
            };
        let panel_open = self.panel_open;
        let questions = self.model.plan.as_ref().map(|plan| plan.progress());
        let left = self.model.questions_left();
        // When answers come only on request, Ask AI is tinted as the way to
        // get one.
        let on_demand = !self.model.settings.auto_answer;
        h_flex()
            .flex_none()
            .px(px(4.))
            .gap(px(1.))
            .items_center()
            .child(
                div()
                    .id("copilot-grip")
                    .size(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_move()
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(gpui::linear_gradient(
                                135.,
                                gpui::linear_color_stop(color(0xf3c4a9ff), 0.),
                                gpui::linear_color_stop(color(0xd9826aff), 1.),
                            ))
                            .child(icon("sparkles", 12., 0x1a1110ff)),
                    ),
            )
            .child(
                bar_button("copilot-listen")
                    .when(listening, |button| button.bg(color(0xffffff0a)))
                    .child(listen_content)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                        this.act(CopilotAction::ToggleListening);
                    })),
            )
            .when_some(questions, |controls, (done, total)| {
                controls.child(
                    bar_button("copilot-plan-progress")
                        .debug_selector(|| "copilot-plan-progress".to_owned())
                        .child(icon(
                            "check",
                            12.,
                            if done == total { ACCENT } else { MUTED },
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(color(MUTED))
                                .child(format!("{done}/{total}")),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.open_panel();
                            cx.notify();
                        })),
                )
            })
            .child(divider())
            .child(
                bar_button("copilot-assist")
                    .when(on_demand, |button| button.bg(color(ACCENT_SOFT)))
                    .child(icon("sparkles", 13., ACCENT))
                    .child(
                        div()
                            .when(on_demand, |label| {
                                label.debug_selector(|| "copilot-assist-on-demand".to_owned())
                            })
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Ask AI"),
                    )
                    .when(!shortcuts.assist.is_empty(), |button| {
                        button.child(keycaps(&shortcuts.assist))
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.act(CopilotAction::Assist);
                        cx.notify();
                    })),
            )
            .child(
                bar_button("copilot-hide")
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(color(MUTED))
                            .child("Hide"),
                    )
                    .when(!shortcuts.toggle.is_empty(), |button| {
                        button.child(keycaps(&shortcuts.toggle))
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.set_visible(false, cx);
                        cx.notify();
                    })),
            )
            .child(divider())
            .child(
                icon_button(
                    "copilot-panel",
                    if panel_open {
                        "chevron-up"
                    } else {
                        "chevron-down"
                    },
                    MUTED,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.panel_open = !this.panel_open;
                    if !this.panel_open {
                        this.close_alert();
                        this.stop_typing(true, cx);
                    }
                    cx.notify();
                })),
            )
            .child(
                icon_button(
                    "copilot-settings",
                    "sliders",
                    if self.settings_open { ACCENT } else { MUTED },
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.settings_open = !this.settings_open;
                    this.panel_open = true;
                    if this.settings_open {
                        this.load_text_settings(window, cx);
                    } else {
                        this.stop_typing(true, cx);
                    }
                    cx.notify();
                })),
            )
            .child(if self.end_armed_at.is_some() {
                // A second click within END_CONFIRM ends the meeting, so a
                // stray click on the X never throws a meeting away.
                bar_button("copilot-end")
                    .text_size(px(12.))
                    .text_color(color(DANGER))
                    .bg(color(0xf8717122))
                    .child(icon("x", 12., DANGER))
                    .child(match left {
                        0 => "End meeting?".to_owned(),
                        1 => "1 question open. End?".to_owned(),
                        left => format!("{left} questions open. End?"),
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.end_armed_at = None;
                        this.act(CopilotAction::End);
                        this.stop_typing(true, cx);
                        // The bar goes at once; notes finish out of sight and
                        // land on the Meetings page.
                        this.set_visible(false, cx);
                        cx.notify();
                    }))
            } else {
                icon_button("copilot-end", "x", MUTED).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.end_armed_at = Some(Instant::now());
                        cx.notify();
                    },
                ))
            })
    }

    /// The bar: its controls or, while there is one, the line to say.
    pub(super) fn render_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let prompting = self.prompting.is_some();
        let hint = self
            .model
            .hint
            .clone()
            .filter(|_| !prompting && self.hint_shown.is_some());
        let hinting = hint.is_some();
        let content = if prompting {
            self.render_prompter(cx).into_any_element()
        } else if let Some(hint) = hint {
            self.render_hint(hint, cx).into_any_element()
        } else {
            self.render_controls(cx).into_any_element()
        };
        let full_width = COPILOT_WIDTH - 2.0 * SHADOW_MARGIN;
        // Between the controls, which take the width they need, and the line.
        let size = match self.morph {
            Some(morph) => {
                window.request_animation_frame();
                let at = morph.elapsed().as_secs_f32() / MORPH.as_secs_f32();
                let at = ease_out_quint()(at.min(1.0));
                let at = if prompting { at } else { 1.0 - at };
                Some((
                    self.controls_width + (full_width - self.controls_width) * at,
                    PILL_HEIGHT + (PROMPTER_HEIGHT - PILL_HEIGHT) * at,
                ))
            }
            None => prompting.then_some((full_width, PROMPTER_HEIGHT)),
        };
        let height = size.map_or(PILL_HEIGHT, |(_, height)| height);
        let bar = h_flex()
            .debug_selector(|| "copilot-bar".to_owned())
            .id("copilot-bar")
            .relative()
            .h(px(height))
            .when_some(size, |bar, (width, _)| bar.w(px(width)).overflow_hidden())
            // A hint is as wide as its words, and never wider than the window.
            .when(hinting && size.is_none(), |bar| {
                bar.max_w(px(full_width)).overflow_hidden()
            })
            .items_center()
            .justify_center()
            .rounded(px(PROMPTER_RADIUS.min(height / 2.0)))
            // Empty parts of the bar move the window; buttons occlude it.
            .window_control_area(WindowControlArea::Drag)
            .bg(color(GLASS))
            .border_1()
            .border_color(color(BORDER))
            .shadow(vec![gpui::BoxShadow {
                color: gpui::rgba(0x00000066).into(),
                offset: gpui::point(px(0.), px(6.)),
                blur_radius: px(14.),
                spread_radius: px(0.),
            }])
            .child(content)
            .child(shape_probe(&self.shape, &self.host, false));
        h_flex()
            .w_full()
            .min_h(px(COPILOT_BAR_HEIGHT))
            .pt(px(COPILOT_TOP_MARGIN))
            .items_start()
            .justify_center()
            .child(bar)
    }

    /// One short line the bar shows by itself: what a term means, a fact,
    /// the point to make, or an alert. It is read at a glance and leaves on
    /// its own; the shortcut asks for the line to say behind it.
    fn render_hint(
        &mut self,
        hint: CopilotHint,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (glyph, tint) = match hint.kind {
            HintKind::Term => ("book", ACCENT),
            HintKind::Fact => ("file-text", ACCENT),
            HintKind::Point => ("sparkles", ACCENT),
            HintKind::Alert => ("alert", WARNING),
        };
        // What a term means needs no line to say behind it.
        let keys = (hint.kind != HintKind::Term)
            .then(|| self.model.shortcuts.assist.clone())
            .filter(|keys| !keys.is_empty());
        let source = hint.grounding.map(|grounding| match grounding {
            Grounding::Mine => ("check", ACCENT),
            Grounding::General => ("globe", DIM),
        });
        h_flex()
            .debug_selector(|| "copilot-hint".to_owned())
            .h_full()
            .min_w_0()
            .pl(px(12.))
            .pr(px(4.))
            .gap(px(8.))
            .items_center()
            .child(icon(glyph, 13., tint))
            .when(!hint.label.is_empty(), |row| {
                row.child(
                    div()
                        .debug_selector(|| "copilot-hint-label".to_owned())
                        .flex_none()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color(tint))
                        .child(hint.label.clone()),
                )
            })
            .child(
                div()
                    .debug_selector(|| "copilot-hint-text".to_owned())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child(hint.text.clone()),
            )
            .when_some(source, |row, (glyph, tint)| {
                row.child(
                    div()
                        .debug_selector(|| "copilot-hint-source".to_owned())
                        .flex_none()
                        .child(icon(glyph, 11., tint)),
                )
            })
            .when_some(keys, |row, keys| {
                row.child(
                    bar_button("copilot-hint-say")
                        .h(px(26.))
                        .child(keycaps(&keys))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.act(CopilotAction::Assist);
                            cx.notify();
                        })),
                )
            })
            .child(
                icon_button("copilot-hint-dismiss", "x", MUTED)
                    .size(px(26.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.clear_hint();
                        cx.notify();
                    })),
            )
    }

    /// The bar while a finished meeting's notes are written.
    pub(super) fn render_writing_pill(&mut self) -> impl IntoElement + use<> {
        let pill = h_flex()
            .debug_selector(|| "copilot-writing-notes".to_owned())
            .id("copilot-writing-notes")
            .relative()
            .h(px(PILL_HEIGHT))
            .px(px(14.))
            .gap(px(8.))
            .items_center()
            .rounded(px(PILL_HEIGHT / 2.0))
            .window_control_area(WindowControlArea::Drag)
            .bg(color(GLASS))
            .border_1()
            .border_color(color(BORDER))
            .child(
                div()
                    .size(px(8.))
                    .rounded_full()
                    .bg(color(ACCENT).opacity(0.3 + 0.7 * pulse(900.))),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Writing your notes\u{2026}"),
            )
            .child(shape_probe(&self.shape, &self.host, false));
        h_flex()
            .w_full()
            .h(px(COPILOT_BAR_HEIGHT))
            .pt(px(COPILOT_TOP_MARGIN))
            .justify_center()
            .child(pill)
    }

    /// The bar once a finished meeting's notes are saved: one click from
    /// the wrap-up or the follow-up email, and it leaves on its own.
    pub(super) fn render_notes_ready(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let topic = self.model.insights.topic.trim().to_owned();
        let has_email = self.model.follow_up.is_some();
        let pill = h_flex()
            .debug_selector(|| "copilot-notes-ready".to_owned())
            .id("copilot-notes-ready")
            .relative()
            .h(px(PILL_HEIGHT))
            .pl(px(12.))
            .pr(px(4.))
            .gap(px(8.))
            .items_center()
            .rounded(px(PILL_HEIGHT / 2.0))
            .window_control_area(WindowControlArea::Drag)
            .bg(color(GLASS))
            .border_1()
            .border_color(color(BORDER))
            .child(icon("check", 14., ACCENT))
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Notes ready"),
            )
            .when(!topic.is_empty(), |pill| {
                pill.child(
                    div()
                        .max_w(px(220.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(12.))
                        .text_color(color(MUTED))
                        .child(topic),
                )
            })
            .child(divider())
            .child(
                bar_button("copilot-notes-ready-open")
                    .child(icon("file-text", 12., ACCENT))
                    .child(div().text_size(px(12.5)).child("Wrap-up"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.act(CopilotAction::KeepOpen);
                        this.panel_open = true;
                        this.tab = Tab::Live;
                        cx.notify();
                    })),
            )
            .when(has_email, |pill| {
                pill.child(
                    bar_button("copilot-notes-ready-email")
                        .child(icon("mail", 12., ACCENT))
                        .child(div().text_size(px(12.5)).child("Draft email"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::DraftEmail);
                        })),
                )
            })
            .child(
                icon_button("copilot-notes-ready-close", "x", MUTED).on_click(cx.listener(
                    |this, _: &ClickEvent, _, _| {
                        this.act(CopilotAction::End);
                    },
                )),
            )
            .child(shape_probe(&self.shape, &self.host, false));
        h_flex()
            .w_full()
            .h(px(COPILOT_BAR_HEIGHT))
            .pt(px(COPILOT_TOP_MARGIN))
            .justify_center()
            .child(pill)
    }

    /// The bar while there is a line to say: the phrase being said, fading as
    /// the user says it, and the one after it.
    fn render_prompter(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let answer = self.model.latest_answer();
        let cue = self
            .prompting
            .as_ref()
            .and_then(|prompting| prompting.prompter.cue());
        let failure = answer.and_then(|answer| match &answer.status {
            AnswerStatus::Failed(message) => Some(message.clone()),
            _ => None,
        });
        let corrected = answer.is_some_and(AnswerCardModel::is_corrected);
        let grounding = answer.and_then(|answer| answer.grounding);
        let planned = answer
            .filter(|answer| answer.planned)
            .map(|answer| answer.title.clone());
        let phrase = cue.as_ref().map_or(0, |cue| cue.index);
        let text = match cue {
            Some(cue) => {
                let said = HighlightStyle {
                    color: Some(color(DIM)),
                    ..HighlightStyle::default()
                };
                v_flex()
                    .child(
                        div()
                            .debug_selector(|| "copilot-phrase".to_owned())
                            .text_size(px(19.))
                            .line_height(px(28.))
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .child(
                                StyledText::new(cue.phrase).with_highlights([(0..cue.said, said)]),
                            ),
                    )
                    .child(
                        div()
                            .h(px(22.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(14.))
                            .line_height(px(22.))
                            .text_color(color(MUTED))
                            .child(cue.next),
                    )
            }
            None => v_flex().child(
                div()
                    .text_size(px(14.))
                    .text_color(color(if failure.is_some() { WARNING } else { MUTED }))
                    .child(failure.unwrap_or_else(|| "Writing your line\u{2026}".into())),
            ),
        };
        h_flex()
            .debug_selector(|| "copilot-prompter".to_owned())
            .size_full()
            .pl(px(14.))
            .pr(px(8.))
            .gap(px(10.))
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(text.with_animation(
                        ("copilot-phrase", phrase),
                        Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                        |text, at| text.opacity(0.3 + 0.7 * at).mt(px(8. * (1. - at))),
                    )),
            )
            .child(
                v_flex()
                    .flex_none()
                    .items_end()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .child(
                                bar_button("copilot-more")
                                    .h(px(26.))
                                    .when(!self.model.shortcuts.assist.is_empty(), |button| {
                                        button.child(keycaps(&self.model.shortcuts.assist))
                                    })
                                    .child(icon("chevron-down", 13., MUTED))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.panel_open = true;
                                        this.tab = Tab::Live;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                icon_button("copilot-dismiss", "x", MUTED)
                                    .size(px(26.))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.stop_prompting(cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex().h(px(16.)).pr(px(8.)).text_size(px(11.)).map(
                            |mark| match grounding {
                                _ if corrected => {
                                    mark.text_color(color(WARNING)).child("Corrected")
                                }
                                Some(grounding) => mark.child(grounding_mark(grounding)),
                                None => mark.when_some(planned, |mark, planned| {
                                    mark.debug_selector(|| "copilot-planned-mark".to_owned())
                                        .text_color(color(ACCENT))
                                        .child(planned)
                                }),
                            },
                        ),
                    ),
            )
    }
}
