//! Live assistance panel chrome, alerts, checklist, insights, quick actions, and ask bar.

use std::rc::Rc;

use agentdictate_core::{
    AlertKind, CopilotAction, ListenState, PlannedState, QuickAction, Situation,
};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, MouseButton, MouseDownEvent, Window,
    div, prelude::*, px, rems,
};
use gpui_component::{
    h_flex,
    highlighter::HighlightTheme,
    input::Input,
    text::{TextView, TextViewStyle},
    v_flex,
};

use crate::copilot::{AnswerCardModel, COPILOT_PANEL_GAP};

use super::style::{
    ACCENT, ACCENT_SOFT, BORDER, DANGER, DIM, FitProbe, GLASS, GLASS_RAISED, HAIRLINE, HOVER,
    MUTED, PANEL_RADIUS, SHADOW_MARGIN, TEXT, WARNING, chip, color, fit_probe, icon, icon_button,
    keycaps, section_label, shape_probe, shortcut_text,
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
    fn render_checklist(&self) -> Option<impl IntoElement + use<>> {
        let items = self.model.checklist.clone();
        if items.is_empty() {
            return None;
        }
        let (done, total) = self.model.checklist_progress();
        Some(
            v_flex()
                .debug_selector(|| "copilot-checklist".to_owned())
                .w_full()
                .gap(px(6.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(icon("check", 12., DIM))
                        .child(section_label("Checklist"))
                        .child(
                            div()
                                .ml_auto()
                                .text_size(px(11.))
                                .text_color(color(DIM))
                                .child(format!("{done} of {total}")),
                        ),
                )
                .child(h_flex().flex_wrap().gap_x(px(14.)).gap_y(px(4.)).children(
                    items.into_iter().map(|item| {
                        h_flex()
                            .gap(px(5.))
                            .child(if item.done {
                                icon("check", 12., ACCENT).into_any_element()
                            } else {
                                div()
                                    .size(px(10.))
                                    .mx(px(1.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(color(DIM))
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(color(if item.done { DIM } else { TEXT }))
                                    .when(item.done, |label| label.line_through())
                                    .child(item.label),
                            )
                    }),
                )),
        )
    }

    /// The questions the user prepared: what each has been answered with,
    /// or what is still missing. A question can be put on the bar with a
    /// click, and its mark ticks it by hand.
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
                        .gap(px(6.))
                        .child(icon("message-question", 12., DIM))
                        .child(section_label("Your questions"))
                        .child(
                            div()
                                .ml_auto()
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
        let alert_alone = self.alert_alone && !self.settings_open && self.tab == Tab::Live;
        let body: AnyElement = if alert_alone {
            let fit = fit_probe(&self.live_fit, cx.entity().downgrade(), FitProbe::Content);
            div()
                .relative()
                .w_full()
                .p(px(8.))
                .children(self.render_alert(cx))
                .child(fit)
                .into_any_element()
        } else if self.settings_open {
            self.render_settings(cx).into_any_element()
        } else if self.tab == Tab::Transcript {
            self.render_transcript(cx).into_any_element()
        } else if self.model.ending || self.model.notes_path.is_some() {
            self.render_ending(window, cx).into_any_element()
        } else {
            self.render_live(window, cx).into_any_element()
        };
        let show_footer = !alert_alone
            && !self.settings_open
            && !self.model.ending
            && self.model.notes_path.is_none();
        let panel_height = self.panel_height();
        let fits = self.live_body_shown();
        let fit = Rc::clone(&self.live_fit);
        let view = cx.entity().downgrade();
        div()
            .w_full()
            .px(px(SHADOW_MARGIN))
            .pt(px(COPILOT_PANEL_GAP))
            .child(
                v_flex()
                    .relative()
                    .w_full()
                    .h(px(panel_height))
                    .rounded(px(PANEL_RADIUS))
                    .bg(color(GLASS))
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
                    .when(!alert_alone, |panel| panel.child(self.render_header(cx)))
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
        let settings = &self.model.settings;
        let mut capabilities = Vec::new();
        if settings.web_search {
            capabilities.push(("globe", "Web"));
        }
        if settings.screen_context {
            capabilities.push(("monitor", "Screen"));
        }
        let model_label = format!(
            "{} \u{00b7} {}",
            settings.provider.label(),
            self.model.model_label()
        );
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
                            "Live insights"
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
                    .gap(px(10.))
                    .text_size(px(11.5))
                    .text_color(color(DIM))
                    .when_some(self.model.problem.clone(), |row, problem| {
                        row.child(
                            h_flex()
                                .max_w(px(320.))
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
                                .max_w(px(260.))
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
                    .children(capabilities.into_iter().map(|(name, label)| {
                        h_flex()
                            .gap(px(4.))
                            .child(icon(name, 11., DIM))
                            .child(label)
                    }))
                    .child(
                        div()
                            .max_w(px(220.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(color(MUTED))
                            .child(model_label),
                    ),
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
        if let Some(checklist) = self.render_checklist() {
            content = content.child(checklist);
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
            let suggestions = insights.suggestions.clone();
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
                    }))
                    .when(!suggestions.is_empty(), |section| {
                        section.child(
                            h_flex().flex_wrap().gap(px(6.)).children(
                                suggestions
                                    .into_iter()
                                    .enumerate()
                                    .map(|(index, suggestion)| {
                                        let prompt = suggestion.clone();
                                        chip(("copilot-suggestion", index), false)
                                            .child(icon("sparkles", 11., ACCENT))
                                            .child(suggestion)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, _| {
                                                    this.act(CopilotAction::Ask(prompt.clone()));
                                                },
                                            ))
                                    }),
                            ),
                        )
                    }),
            );
        }
        if !self.model.promises.is_empty() {
            content = content.child(
                v_flex()
                    .debug_selector(|| "copilot-promises".to_owned())
                    .w_full()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(icon("file-text", 12., DIM))
                            .child(section_label("You promised")),
                    )
                    .children(self.model.promises.iter().map(|promise| {
                        h_flex()
                            .items_start()
                            .gap(px(8.))
                            .child(
                                div()
                                    .mt(px(7.))
                                    .size(px(4.))
                                    .rounded_full()
                                    .bg(color(ACCENT)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(13.))
                                    .text_color(color(MUTED))
                                    .child(promise.clone()),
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
        } else if self.model.answers.is_empty() && !has_insights {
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

    /// A dismissible first-run hint that leaves room for the conversation.
    fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .debug_selector(|| "copilot-welcome".to_owned())
            .w_full()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(6.))
            .child(icon("sparkles", 14., ACCENT))
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(color(MUTED))
                    .child("Meeting Copilot"),
            )
            .child(
                icon_button("copilot-welcome-done", "x", MUTED).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.update_settings(|settings| settings.onboarded = true);
                        cx.notify();
                    },
                )),
            )
    }

    fn render_empty_state(&self, _cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcut = shortcut_text(&self.model.shortcuts.assist);
        let headline = match &self.model.listen {
            ListenState::Listening => "Listening to your meeting",
            ListenState::Starting => "Connecting to your audio",
            ListenState::Paused => "Listening is paused",
            ListenState::Unavailable(_) => "Audio is unavailable",
        };
        let detail = match &self.model.listen {
            ListenState::Unavailable(message) => message.clone(),
            _ if !self.model.settings.auto_answer => {
                if shortcut.is_empty() {
                    "Answers come only when you ask. Click Ask AI for help with what's on your screen and in the conversation."
                        .to_owned()
                } else {
                    format!(
                        "Answers come only when you ask. Press {shortcut} or Ask AI for help with what's on your screen and in the conversation."
                    )
                }
            }
            _ => {
                if shortcut.is_empty() {
                    "Questions they ask are answered automatically. Click Ask AI anytime for help with what's on your screen and in the conversation."
                        .to_owned()
                } else {
                    format!(
                        "Questions they ask are answered automatically. Press {shortcut} anytime for help with what's on your screen and in the conversation."
                    )
                }
            }
        };
        v_flex()
            .w_full()
            .items_center()
            .gap(px(10.))
            .pt(px(56.))
            .px(px(40.))
            .child(
                div()
                    .size(px(44.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color(ACCENT_SOFT))
                    .child(icon("sparkles", 20., ACCENT)),
            )
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(headline),
            )
            .child(
                div()
                    .max_w(px(460.))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(color(MUTED))
                    .child(detail),
            )
    }

    fn render_footer(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // Catching up comes second: it is the one most needed in a hurry.
        let actions: Vec<QuickAction> = [
            QuickAction::WhatToSay,
            QuickAction::CatchUp,
            QuickAction::FollowUps,
            QuickAction::Recap,
            QuickAction::FactCheck,
            QuickAction::ExplainScreen,
        ]
        .into_iter()
        .filter(|action| {
            *action != QuickAction::ExplainScreen || self.model.settings.screen_context
        })
        .collect();
        let catch_up_keys = self.model.shortcuts.catch_up.clone();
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
                    .overflow_x_scroll()
                    .gap(px(6.))
                    .children(actions.into_iter().map(|action| {
                        let keys = (action == QuickAction::CatchUp && !catch_up_keys.is_empty())
                            .then(|| catch_up_keys.clone());
                        chip(("copilot-quick", action as usize), false)
                            .debug_selector(move || format!("copilot-quick-{}", action as usize))
                            .child(action.label())
                            .when_some(keys, |chip, keys| chip.child(keycaps(&keys)))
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
