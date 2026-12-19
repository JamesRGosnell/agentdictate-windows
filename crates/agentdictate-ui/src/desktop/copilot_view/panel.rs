//! Live assistance panel chrome, alerts, insights, quick actions, and ask bar.

use std::rc::Rc;

use agentdictate_core::{
    AlertKind, CopilotAction, HintKind, ListenState, PlannedState, QuickAction, Situation,
    format_offset,
};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, HighlightStyle, IntoElement, MouseButton,
    MouseDownEvent, StyledText, Window, div, prelude::*, px, rems,
};
use gpui_component::{
    h_flex,
    highlighter::HighlightTheme,
    input::Input,
    text::{TextView, TextViewStyle},
    v_flex,
};

use crate::copilot::{AnswerCardModel, COPILOT_PANEL_GAP, COPILOT_PANEL_WIDTH};

use super::style::{
    ACCENT, ACCENT_SOFT, BORDER, DANGER, DIM, FitProbe, GLASS_RAISED, HAIRLINE, HOVER, MUTED,
    PANEL_GLASS, PANEL_RADIUS, SHADOW_MARGIN, TEXT, WARNING, chip, color, fit_probe, icon,
    icon_button, keycaps, section_label, shape_probe, shortcut_text,
};
use super::{CopilotWindow, Tab};

/// What the panel says the copilot is listening to, and whether that has
/// paused automatic answers.
fn situation_label(situation: Situation, auto_answer: bool) -> Option<&'static str> {
    match (situation, auto_answer) {
        (Situation::Unclear, _) => None,
        (Situation::Conversation, _) => Some("Conversation"),
        (Situation::Presentation, true) => Some("Presentation \u{00b7} automatic answers paused"),
        (Situation::Presentation, false) => Some("Presentation"),
        (Situation::Media, true) => Some("Video or podcast \u{00b7} automatic answers paused"),
        (Situation::Media, false) => Some("Video or podcast"),
    }
}

/// How many of the hints so far the panel lists.
const HINTS_SHOWN: usize = 5;

/// Whether an answer already covers the question insights detected. Insights
/// reword the question to stand alone, so the texts rarely match exactly.
fn covers_question(title: &str, question: &str) -> bool {
    title.eq_ignore_ascii_case(question)
        || agentdictate_core::utterance_similarity(title, question) >= 0.4
}

impl CopilotWindow {
    /// Something that needs the user's eye now: their name was said, or
    /// their documents contradict what they said.
    fn render_alert(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let alert = self.model.alert.clone()?;
        let mention = alert.kind == AlertKind::Mention;
        let tint = if mention { DANGER } else { WARNING };
        let question = alert.text.clone();
        Some(
            v_flex()
                .debug_selector(|| "copilot-alert".to_owned())
                .w_full()
                .gap(px(8.))
                .p(px(12.))
                .rounded(px(12.))
                .bg(color(tint).opacity(0.12))
                .border_1()
                .border_color(color(tint).opacity(0.4))
                .child(
                    h_flex().gap(px(6.)).child(icon("alert", 13., tint)).child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(tint))
                            .child(if mention {
                                "THEY SAID YOUR NAME"
                            } else {
                                "CHECK WHAT YOU SAID"
                            }),
                    ),
                )
                .child(
                    div()
                        .text_size(px(14.5))
                        .line_height(rems(1.4))
                        .child(alert.text.clone()),
                )
                .when(!alert.context.trim().is_empty(), |card| {
                    card.child(
                        v_flex()
                            .gap(px(3.))
                            .child(section_label("Just before"))
                            .children(alert.context.lines().map(|line| {
                                div()
                                    .text_size(px(12.))
                                    .text_color(color(MUTED))
                                    .child(line.to_owned())
                            })),
                    )
                })
                .child(
                    h_flex()
                        .gap(px(6.))
                        .when(mention, |row| {
                            row.child(
                                chip("copilot-alert-answer", true)
                                    .debug_selector(|| "copilot-alert-answer".to_owned())
                                    .child(icon("sparkles", 11., ACCENT))
                                    .child("What should I say?")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.close_alert();
                                        this.act(CopilotAction::AnswerQuestion(question.clone()));
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            chip("copilot-alert-dismiss", false)
                                .debug_selector(|| "copilot-alert-dismiss".to_owned())
                                .child("Dismiss")
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.close_alert();
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    /// The meeting's checklist, ticking itself as things are covered.
    fn render_plan(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let plan = self.model.plan.as_ref()?;
        let (done, total) = plan.progress();
        let rows = plan.questions.iter().enumerate().map(|(index, question)| {
            let answered = question.state == PlannedState::Answered;
            let partial = question.state == PlannedState::Partial;
            let detail = match question.state {
                PlannedState::Answered => question.learned.clone(),
                PlannedState::Partial if !question.missing.is_empty() => {
                    format!("Still unclear: {}", question.missing)
                }
                PlannedState::Partial => question.learned.clone(),
                PlannedState::Open => question.ask.clone(),
            };
            h_flex()
                .w_full()
                .items_start()
                .gap(px(4.))
                .child(
                    div()
                        .id(("copilot-plan-tick", index))
                        .debug_selector(move || format!("copilot-plan-tick-{index}"))
                        .size(px(24.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|style| style.bg(color(HOVER)))
                        .child(if answered {
                            icon("check", 13., ACCENT).into_any_element()
                        } else {
                            div()
                                .size(px(11.))
                                .rounded_full()
                                .border_1()
                                .border_color(color(if partial { WARNING } else { DIM }))
                                .when(partial, |mark| mark.bg(color(WARNING).opacity(0.35)))
                                .into_any_element()
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::TickPlanned {
                                index,
                                done: !answered,
                            });
                        })),
                )
                .child(
                    v_flex()
                        .id(("copilot-plan-ask", index))
                        .debug_selector(move || format!("copilot-plan-ask-{index}"))
                        .flex_1()
                        .min_w_0()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(color(HOVER)))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(color(if answered { MUTED } else { TEXT }))
                                .child(question.label.clone()),
                        )
                        .when(!detail.is_empty(), |row| {
                            row.child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(rems(1.3))
                                    .text_color(color(if partial { WARNING } else { DIM }))
                                    .child(detail),
                            )
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::AskPlanned(index));
                        })),
                )
        });
        Some(
            v_flex()
                .debug_selector(|| "copilot-plan".to_owned())
                .w_full()
                .gap(px(6.))
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap(px(6.))
                                .child(icon("message-question", 12., DIM))
                                .child(section_label("Your questions")),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(color(DIM))
                                .child(format!("{done} of {total} answered")),
                        ),
                )
                .when_some(self.model.plan_next.clone(), |section, line| {
                    section.child(
                        v_flex()
                            .debug_selector(|| "copilot-plan-next".to_owned())
                            .w_full()
                            .gap(px(2.))
                            .p(px(10.))
                            .rounded(px(10.))
                            .bg(color(ACCENT_SOFT))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color(ACCENT))
                                    .child("ASK NEXT"),
                            )
                            .child(div().text_size(px(14.)).line_height(rems(1.4)).child(line)),
                    )
                })
                .children(rows.collect::<Vec<_>>()),
        )
    }

    pub(super) fn render_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        // After the meeting, the transcript stays one tab away from the wrap-up.
        let body: AnyElement = if self.settings_open {
            self.render_settings(cx).into_any_element()
        } else if self.tab == Tab::Transcript {
            self.render_transcript(cx).into_any_element()
        } else if self.model.ending || self.model.notes_path.is_some() {
            self.render_ending(window, cx).into_any_element()
        } else {
            self.render_live(window, cx).into_any_element()
        };
        let show_footer =
            !self.settings_open && !self.model.ending && self.model.notes_path.is_none();
        let panel_height = self.panel_height();
        let fits = self.live_body_shown();
        let fit = Rc::clone(&self.live_fit);
        let view = cx.entity().downgrade();
        // The panel sits under the bar, narrower than the window, and lets
        // the meeting show through it.
        h_flex()
            .w_full()
            .justify_center()
            .px(px(SHADOW_MARGIN))
            .pt(px(COPILOT_PANEL_GAP))
            .child(
                v_flex()
                    .relative()
                    .w(px(COPILOT_PANEL_WIDTH))
                    .h(px(panel_height))
                    .rounded(px(PANEL_RADIUS))
                    .bg(color(PANEL_GLASS))
                    .border_1()
                    .border_color(color(BORDER))
                    .overflow_hidden()
                    .shadow(vec![gpui::BoxShadow {
                        color: gpui::rgba(0x00000073).into(),
                        offset: gpui::point(px(0.), px(8.)),
                        blur_radius: px(16.),
                        spread_radius: px(0.),
                    }])
                    .child(shape_probe(&self.shape, &self.host, true))
                    .child(self.render_header(cx))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .when(fits, |body| {
                                body.child(fit_probe(
                                    &fit,
                                    view,
                                    FitProbe::Viewport { panel_height },
                                ))
                            })
                            .child(body),
                    )
                    .when(show_footer, |panel| panel.child(self.render_footer(cx))),
            )
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = self.tab;
        let settings_open = self.settings_open;
        let ended = self.model.ending || self.model.notes_path.is_some();
        let paused = self.model.listen == ListenState::Paused;
        let tab_button = |id: &'static str, label: &'static str, active: bool| {
            div()
                .debug_selector(move || id.to_owned())
                .id(id)
                .h(px(28.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(14.))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(active, |button| {
                    button.bg(color(0xffffff14)).text_color(color(TEXT))
                })
                .when(!active, |button| {
                    button
                        .text_color(color(DIM))
                        .hover(|style| style.text_color(color(TEXT)))
                })
                .child(label)
        };
        let title = if self.settings_open {
            h_flex()
                .gap(px(8.))
                .child(icon("sliders", 14., ACCENT))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Copilot settings"),
                )
                .into_any_element()
        } else {
            h_flex()
                .gap(px(4.))
                .child(
                    tab_button(
                        "copilot-tab-live",
                        if self.model.notes_path.is_some() {
                            "Wrap-up"
                        } else {
                            "Live"
                        },
                        tab == Tab::Live,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.tab = Tab::Live;
                        cx.notify();
                    })),
                )
                .child(
                    tab_button(
                        "copilot-tab-transcript",
                        "Transcript",
                        tab == Tab::Transcript,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.tab = Tab::Transcript;
                        this.transcript_scroll.scroll_to_bottom();
                        cx.notify();
                    })),
                )
                .into_any_element()
        };
        h_flex()
            .h(px(46.))
            .flex_none()
            .px(px(12.))
            .justify_between()
            .border_b_1()
            .border_color(color(HAIRLINE))
            .child(title)
            .child(
                h_flex()
                    .gap(px(4.))
                    .text_size(px(11.5))
                    .text_color(color(DIM))
                    .when_some(self.model.problem.clone(), |row, problem| {
                        row.child(
                            h_flex()
                                .max_w(px(200.))
                                .gap(px(5.))
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(10.))
                                .bg(color(0xfbbf241f))
                                .text_color(color(WARNING))
                                .child(icon("alert", 11., WARNING))
                                .child(div().overflow_hidden().whitespace_nowrap().child(problem)),
                        )
                    })
                    .when_some(self.model.notice.clone(), |row, notice| {
                        row.child(
                            div()
                                .max_w(px(200.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .px(px(8.))
                                .py(px(2.))
                                .rounded(px(10.))
                                .bg(color(0xffffff0d))
                                .text_color(color(MUTED))
                                .child(notice),
                        )
                    })
                    // Pausing and settings live with what is read, not on
                    // the bar: neither is for the middle of a sentence.
                    .when(!ended && !settings_open, |row| {
                        row.child(
                            icon_button(
                                "copilot-pause",
                                if paused { "play" } else { "pause" },
                                if paused { ACCENT } else { MUTED },
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, _| {
                                    this.act(CopilotAction::ToggleListening);
                                },
                            )),
                        )
                    })
                    .when(!ended, |row| {
                        row.child(
                            icon_button(
                                "copilot-settings",
                                if settings_open { "x" } else { "sliders" },
                                if settings_open { TEXT } else { MUTED },
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.settings_open = !this.settings_open;
                                    if this.settings_open {
                                        this.load_text_settings(window, cx);
                                    } else {
                                        this.stop_typing(true, cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
    }

    fn render_live(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let answers = self.model.answers.clone();
        let latest = answers.last().cloned();
        let earlier: Vec<AnswerCardModel> = answers.iter().rev().skip(1).cloned().collect();
        let insights = self.model.insights.clone();
        let has_insights = !insights.topic.is_empty() || !insights.summary.is_empty();
        let mut content = v_flex()
            .relative()
            .w_full()
            .gap(px(14.))
            .p(px(14.))
            .child(fit_probe(
                &self.live_fit,
                cx.entity().downgrade(),
                FitProbe::Content,
            ));
        if let Some(alert) = self.render_alert(cx) {
            content = content.child(alert);
        }
        if let Some(answer) = latest {
            content = content.child(self.render_answer(&answer, true, window, cx));
        }
        if let Some(plan) = self.render_plan(cx) {
            content = content.child(plan);
        }
        if let Some(hints) = self.render_hints() {
            content = content.child(hints);
        }
        if let Some(brief) = self
            .model
            .brief
            .clone()
            .filter(|_| !self.brief_closed && self.model.answers.is_empty())
        {
            let style = TextViewStyle {
                is_dark: true,
                highlight_theme: HighlightTheme::default_dark(),
                ..TextViewStyle::default()
            }
            .paragraph_gap(rems(0.4));
            content = content.child(
                v_flex()
                    .debug_selector(|| "copilot-brief".to_owned())
                    .w_full()
                    .gap(px(6.))
                    .p(px(12.))
                    .rounded(px(12.))
                    .bg(color(GLASS_RAISED))
                    .border_1()
                    .border_color(color(HAIRLINE))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(icon("book", 12., ACCENT))
                            .child(section_label("Before you start"))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("copilot-brief-close")
                                    .debug_selector(|| "copilot-brief-close".to_owned())
                                    .size(px(22.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .hover(|style| style.bg(color(HOVER)))
                                    .child(icon("x", 11., MUTED))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.brief_closed = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(13.))
                            .line_height(rems(1.4))
                            .text_color(color(MUTED))
                            .child(
                                TextView::markdown("copilot-brief-text", brief, window, cx)
                                    .style(style)
                                    .selectable(true),
                            ),
                    ),
            );
        }
        if let Some(question) = insights.question.clone()
            && !self
                .model
                .answers
                .iter()
                .any(|answer| covers_question(&answer.title, &question))
        {
            content = content.child(
                h_flex()
                    .debug_selector(|| "copilot-detected-question".to_owned())
                    .id("copilot-detected-question")
                    .w_full()
                    .gap(px(10.))
                    .p(px(12.))
                    .rounded(px(12.))
                    .bg(color(ACCENT_SOFT))
                    .border_1()
                    .border_color(color(0xe6a48a40))
                    .cursor_pointer()
                    .hover(|style| style.bg(color(0xe6a48a38)))
                    .child(icon("message-question", 16., ACCENT))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(color(ACCENT))
                                    .child("QUESTION DETECTED \u{00b7} CLICK TO ANSWER"),
                            )
                            .child(div().text_size(px(13.)).child(question.clone())),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                        this.act(CopilotAction::AnswerQuestion(question.clone()));
                    })),
            );
        }
        if has_insights {
            let situation = situation_label(insights.situation, self.model.settings.auto_answer);
            content = content.child(
                v_flex()
                    .debug_selector(|| "copilot-insights".to_owned())
                    .w_full()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(6.))
                            .child(icon("activity", 12., DIM))
                            .child(section_label("Live insights"))
                            .when_some(situation, |row, label| {
                                row.child(
                                    div()
                                        .debug_selector(|| "copilot-situation".to_owned())
                                        .ml_auto()
                                        .text_size(px(11.))
                                        .text_color(color(DIM))
                                        .child(label),
                                )
                            }),
                    )
                    .when(!insights.topic.is_empty(), |section| {
                        section.child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(insights.topic.clone()),
                        )
                    })
                    .children(insights.summary.iter().map(|item| {
                        h_flex()
                            .items_start()
                            .gap(px(8.))
                            .child(div().mt(px(7.)).size(px(4.)).rounded_full().bg(color(DIM)))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(13.))
                                    .text_color(color(MUTED))
                                    .child(item.clone()),
                            )
                    })),
            );
        }
        if !self.model.settings.onboarded
            && self.model.answers.is_empty()
            && self.model.plan.is_none()
            && !has_insights
        {
            content = content.child(self.render_welcome(cx));
        } else if self.model.answers.is_empty() && !has_insights && self.model.hints.is_empty() {
            content = content.child(self.render_empty_state(cx));
        }
        if !earlier.is_empty() {
            content = content.child(section_label("Earlier"));
            for answer in earlier {
                if self.expanded.contains(&answer.id) {
                    content = content.child(self.render_answer(&answer, false, window, cx));
                } else {
                    let id = answer.id;
                    let source = if answer.body.trim().is_empty() {
                        &answer.instant
                    } else {
                        &answer.body
                    };
                    let preview: String = source
                        .lines()
                        .map(|line| line.trim_start_matches(['#', '-', '*', ' ', '>']))
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or_default()
                        .chars()
                        .filter(|character| !matches!(character, '*' | '_' | '`'))
                        .take(120)
                        .collect();
                    content = content.child(
                        v_flex()
                            .id(("copilot-earlier", id))
                            .w_full()
                            .gap(px(2.))
                            .px(px(12.))
                            .py(px(9.))
                            .rounded(px(10.))
                            .bg(color(0xffffff06))
                            .cursor_pointer()
                            .hover(|style| style.bg(color(0xffffff0d)))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(answer.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(color(DIM))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(preview),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.expanded.insert(id);
                                cx.notify();
                            })),
                    );
                }
            }
        }
        div()
            .debug_selector(|| "copilot-live-body".to_owned())
            .id("copilot-live-body")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.body_scroll)
            .child(content)
    }

    /// The hints the bar has shown, newest first, for one that was missed.
    fn render_hints(&self) -> Option<impl IntoElement + use<>> {
        if self.model.hints.is_empty() {
            return None;
        }
        let rows = self
            .model
            .hints
            .iter()
            .rev()
            .take(HINTS_SHOWN)
            .map(|(at_ms, hint)| {
                let glyph = match hint.kind {
                    HintKind::Term => "book",
                    HintKind::Fact => "file-text",
                    HintKind::Point => "sparkles",
                    HintKind::Alert => "alert",
                };
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(8.))
                    .child(div().mt(px(3.)).child(icon(glyph, 12., ACCENT)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(rems(1.4))
                            .text_color(color(MUTED))
                            .child(if hint.label.is_empty() {
                                StyledText::new(hint.text.clone())
                            } else {
                                // The term stands out from what it means.
                                let label = hint.label.len();
                                StyledText::new(format!("{}  {}", hint.label, hint.text))
                                    .with_highlights([(
                                        0..label,
                                        HighlightStyle {
                                            color: Some(color(TEXT)),
                                            font_weight: Some(FontWeight::SEMIBOLD),
                                            ..HighlightStyle::default()
                                        },
                                    )])
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .mt(px(2.))
                            .text_size(px(11.))
                            .text_color(color(DIM))
                            .child(format_offset(*at_ms)),
                    )
            })
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .debug_selector(|| "copilot-hints".to_owned())
                .w_full()
                .gap(px(7.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(icon("sparkles", 12., DIM))
                        .child(section_label("Hints so far")),
                )
                .children(rows),
        )
    }

    /// What the copilot does, told once: the bar is small and says little,
    /// so a first meeting needs to know what to expect of it.
    fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcuts = &self.model.shortcuts;
        let row = |lead: AnyElement, text: &'static str| {
            h_flex()
                .w_full()
                .items_start()
                .gap(px(10.))
                .child(h_flex().w(px(54.)).h(px(18.)).flex_none().child(lead))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .line_height(rems(1.4))
                        .text_color(color(MUTED))
                        .child(text),
                )
        };
        v_flex()
            .debug_selector(|| "copilot-welcome".to_owned())
            .w_full()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(12.))
            .bg(color(GLASS_RAISED))
            .border_1()
            .border_color(color(HAIRLINE))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("It stays out of your way"),
                    )
                    .child(
                        chip("copilot-welcome-done", true)
                            .debug_selector(|| "copilot-welcome-done".to_owned())
                            .h(px(24.))
                            .child("Got it")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.update_settings(|settings| settings.onboarded = true);
                                cx.notify();
                            })),
                    ),
            )
            .child(row(
                icon("sparkles", 14., ACCENT).into_any_element(),
                "When a glance would help, the bar shows one line: a term explained, a fact from your documents, or the point to make.",
            ))
            .when(!shortcuts.assist.is_empty(), |card| {
                card.child(row(
                    keycaps(&shortcuts.assist).into_any_element(),
                    "Writes a line to say and follows your voice through it.",
                ))
            })
            .when(!shortcuts.toggle.is_empty(), |card| {
                card.child(row(
                    keycaps(&shortcuts.toggle).into_any_element(),
                    if self.model.settings.hide_from_screen_share {
                        "Hides it. Nobody you share your screen with sees it either way."
                    } else {
                        "Hides it."
                    },
                ))
            })
    }

    /// Nothing to read yet: one line on what is happening and how to get
    /// something, so the panel stays as small as what it says.
    fn render_empty_state(&self, _cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcut = shortcut_text(&self.model.shortcuts.assist);
        let (glyph, tint, headline) = match &self.model.listen {
            ListenState::Listening => ("activity", ACCENT, "Listening to your meeting"),
            ListenState::Starting => ("activity", MUTED, "Connecting to your audio"),
            ListenState::Paused => ("pause", MUTED, "Listening is paused"),
            ListenState::Unavailable(_) => ("mic", DANGER, "Audio is unavailable"),
        };
        let ask = if shortcut.is_empty() {
            "Ask below for anything else.".to_owned()
        } else {
            format!("Press {shortcut} for a line to say, or ask below.")
        };
        let detail = match &self.model.listen {
            ListenState::Unavailable(message) => message.clone(),
            _ if self.model.settings.hints => {
                format!("A hint shows on the bar when a glance would help. {ask}")
            }
            _ if self.model.settings.auto_answer => {
                format!("Questions they ask are answered by themselves. {ask}")
            }
            _ => ask,
        };
        h_flex()
            .debug_selector(|| "copilot-empty".to_owned())
            .w_full()
            .items_start()
            .gap(px(10.))
            .px(px(4.))
            .py(px(4.))
            .child(
                div()
                    .size(px(28.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color(tint).opacity(0.14))
                    .child(icon(glyph, 14., tint)),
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
                            .child(headline),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .line_height(rems(1.4))
                            .text_color(color(MUTED))
                            .child(detail),
                    ),
            )
    }

    fn render_footer(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // One row of things to read, in a few words each so the answer above
        // keeps the room. Catching up comes first: it is the one most needed
        // in a hurry. The line to say is asked for on the bar, not here.
        let actions: Vec<(QuickAction, &str)> = [
            (QuickAction::CatchUp, "Catch me up"),
            (QuickAction::Recap, "Recap"),
            (QuickAction::FactCheck, "Fact-check"),
            (QuickAction::FollowUps, "Follow-ups"),
            (QuickAction::ExplainScreen, "My screen"),
        ]
        .into_iter()
        .filter(|(action, _)| {
            *action != QuickAction::ExplainScreen || self.model.settings.screen_context
        })
        .collect();
        let typing = self.typing;
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(10.))
            .px(px(12.))
            .pt(px(10.))
            .pb(px(12.))
            .border_t_1()
            .border_color(color(HAIRLINE))
            .child(
                h_flex()
                    .id("copilot-quick-row")
                    .w_full()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(actions.into_iter().map(|(action, label)| {
                        chip(("copilot-quick", action as usize), false)
                            .debug_selector(move || format!("copilot-quick-{}", action as usize))
                            .child(label)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                                this.act(CopilotAction::Quick(action));
                            }))
                    })),
            )
            .child(
                h_flex()
                    .debug_selector(|| "copilot-ask".to_owned())
                    .id("copilot-ask")
                    .w_full()
                    .h(px(42.))
                    .pl(px(14.))
                    .pr(px(6.))
                    .gap(px(8.))
                    .rounded(px(21.))
                    .bg(color(0xffffff0a))
                    .border_1()
                    .border_color(color(if typing { 0xe6a48a80 } else { HAIRLINE }))
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            this.start_typing(window, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.5))
                            .child(Input::new(&self.ask).appearance(false).bordered(false)),
                    )
                    .when(!typing && !self.model.shortcuts.ask.is_empty(), |row| {
                        row.child(keycaps(&self.model.shortcuts.ask))
                    })
                    .child(
                        div()
                            .debug_selector(|| "copilot-send".to_owned())
                            .id("copilot-send")
                            .size(px(30.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(color(ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(color(0xf0b8a0ff)))
                            .child(icon("arrow-up", 15., 0x1a1110ff))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                let question = this.ask.read(cx).value().trim().to_owned();
                                if question.is_empty() {
                                    this.act(CopilotAction::Assist);
                                } else {
                                    this.ask
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    this.act(CopilotAction::Ask(question));
                                }
                                this.tab = Tab::Live;
                                this.stop_typing(true, cx);
                                cx.notify();
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::covers_question;

    #[test]
    fn a_reworded_question_is_covered_by_its_answer() {
        assert!(covers_question(
            "James, how long do you keep deleted records around?",
            "How long do you keep deleted records?"
        ));
        assert!(!covers_question(
            "What does pricing look like for forty seats?",
            "Do you support single sign-on?"
        ));
    }
}
