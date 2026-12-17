//! Live answer cards, researched follow-ups, sources, and one-click rewrites.

use agentdictate_core::{
    AnswerStatus, CopilotAction, FollowUp, RewriteStyle, combined_answer, researched_follow_up,
};
use gpui::{
    ClickEvent, Context, FontWeight, IntoElement, SharedString, Window, div, prelude::*, px, rems,
};
use gpui_component::{
    h_flex,
    highlighter::HighlightTheme,
    text::{TextView, TextViewStyle},
    v_flex,
};

use crate::copilot::{AnswerCardModel, source_host};

use super::CopilotWindow;
use super::style::{
    ACCENT, ACCENT_SOFT, DANGER, DIM, GLASS_RAISED, HAIRLINE, HOVER, MUTED, TEXT, chip, color,
    grounding_mark, icon, pulse,
};

impl CopilotWindow {
    pub(super) fn render_answer(
        &mut self,
        answer: &AnswerCardModel,
        latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = answer.id;
        let active = answer.status.is_active();
        let failed = matches!(answer.status, AnswerStatus::Failed(_));
        let status = answer.status_label();
        let body = answer.body.clone();
        let instant = answer.instant.clone();
        let has_instant = !instant.trim().is_empty();
        // One answer that grows: the instant draft is the line to say, and the
        // researched answer adds to it, corrects it, or confirms it.
        let (hero, follow_up) = if has_instant {
            (instant.clone(), researched_follow_up(&body))
        } else {
            (body.clone(), FollowUp::Pending)
        };
        // A rewrite replaces the line to say, including a correction it was
        // made from.
        let rewritten = answer.shown > 0;
        let (hero, follow_up) = if rewritten {
            let follow_up = match follow_up {
                FollowUp::Correction(_) => FollowUp::Pending,
                other => other,
            };
            (answer.line_to_say(), follow_up)
        } else {
            (hero, follow_up)
        };
        let corrected = matches!(&follow_up, FollowUp::Correction(line) if !line.is_empty());
        let copy_text = if rewritten {
            answer.line_to_say()
        } else {
            combined_answer(&instant, &body)
        };
        // Only a line to say is restyled; what was asked to be read is not.
        let rewrite_row =
            (latest && answer.spoken && (answer.line_ready() || answer.rewriting.is_some()))
                .then(|| self.render_rewrites(answer, cx));
        let spoken = answer.spoken;
        let rewriting_now = rewritten && hero.trim().is_empty();
        let style = TextViewStyle {
            is_dark: true,
            highlight_theme: HighlightTheme::default_dark(),
            ..TextViewStyle::default()
        }
        .paragraph_gap(rems(0.55));
        let header = h_flex()
            .w_full()
            .gap(px(8.))
            .child(
                div()
                    .size(px(22.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color(if answer.automatic {
                        ACCENT_SOFT
                    } else {
                        0xffffff10
                    }))
                    .child(icon(
                        if answer.automatic {
                            "message-question"
                        } else {
                            "sparkles"
                        },
                        12.,
                        ACCENT,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color(if latest { TEXT } else { MUTED }))
                    .child(answer.title.clone()),
            )
            .when(answer.used_screen, |row| {
                row.child(
                    h_flex()
                        .gap(px(4.))
                        .text_size(px(11.))
                        .text_color(color(DIM))
                        .child(icon("monitor", 11., DIM))
                        .child("Screen"),
                )
            })
            .when(active, |row| {
                row.child(
                    div()
                        .id(("copilot-stop", id))
                        .h(px(24.))
                        .px(px(9.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .rounded(px(12.))
                        .text_size(px(11.5))
                        .text_color(color(MUTED))
                        .cursor_pointer()
                        .hover(|style| style.bg(color(HOVER)))
                        .child(icon("square", 10., MUTED))
                        .child("Stop")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::Cancel);
                        })),
                )
            })
            .when(!active && !copy_text.is_empty(), |row| {
                row.child(
                    div()
                        .id(("copilot-copy", id))
                        .size(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|style| style.bg(color(HOVER)))
                        .child(icon("copy", 12., MUTED))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::CopyText(copy_text.clone()));
                        })),
                )
            })
            .when(!latest, |row| {
                row.child(
                    div()
                        .id(("copilot-collapse", id))
                        .size(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|style| style.bg(color(HOVER)))
                        .child(icon("chevron-up", 12., MUTED))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.expanded.remove(&id);
                            cx.notify();
                        })),
                )
            });
        // With a draft on screen, the researched lane's progress reads as
        // checking the draft rather than a wait.
        let status = match (&answer.status, has_instant) {
            (AnswerStatus::Thinking | AnswerStatus::Streaming, true) => {
                Some("Checking the facts".to_owned())
            }
            _ => status,
        };
        let show_status = active && matches!(follow_up, FollowUp::Pending);
        let status_row = status.filter(|_| show_status || failed).map(|label| {
            let dots: Vec<f32> = (0..3)
                .map(|index| 0.3 + 0.7 * pulse(1_100. + f64::from(index) * 180.))
                .collect();
            h_flex()
                .gap(px(8.))
                .text_size(px(12.))
                .text_color(color(if failed { DANGER } else { DIM }))
                .when(active, |row| {
                    row.child(h_flex().gap(px(3.)).children(dots.into_iter().map(|alpha| {
                        div()
                            .size(px(5.))
                            .rounded_full()
                            .bg(color(ACCENT).opacity(alpha))
                    })))
                })
                .when(matches!(answer.status, AnswerStatus::Searching(_)), |row| {
                    row.child(icon("globe", 12., DIM))
                })
                .child(div().flex_1().min_w_0().child(label))
        });
        let markdown = |id: String, text: String, window: &mut Window, cx: &mut Context<Self>| {
            TextView::markdown(SharedString::from(id), text, window, cx)
                .style(style.clone())
                .selectable(true)
        };
        let hero_view = (!hero.trim().is_empty()).then(|| {
            let id = if rewritten {
                format!("copilot-rewrite-text-{id}-{}", answer.shown)
            } else if has_instant {
                format!("copilot-instant-text-{id}")
            } else {
                format!("copilot-answer-text-{id}")
            };
            markdown(id, hero.clone(), window, cx)
        });
        let follow_up_view = match &follow_up {
            FollowUp::Adds(more) if !more.is_empty() => Some(
                v_flex()
                    .debug_selector(|| "copilot-answer-more".to_owned())
                    .w_full()
                    .gap(px(6.))
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(color(HAIRLINE))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(DIM))
                            .child(icon("globe", 10., ACCENT))
                            .child(if answer.sources.is_empty() {
                                "MORE".to_owned()
                            } else {
                                format!(
                                    "MORE \u{00b7} {} SOURCE{}",
                                    answer.sources.len(),
                                    if answer.sources.len() == 1 { "" } else { "S" }
                                )
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(13.5))
                            .line_height(rems(1.45))
                            .text_color(color(TEXT))
                            .child(markdown(
                                format!("copilot-answer-text-{id}"),
                                more.clone(),
                                window,
                                cx,
                            )),
                    )
                    .into_any_element(),
            ),
            FollowUp::Correction(line) if !line.is_empty() => Some(
                v_flex()
                    .debug_selector(|| "copilot-answer-correction".to_owned())
                    .w_full()
                    .gap(px(6.))
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(color(0xf871711a))
                    .border_1()
                    .border_color(color(0xf8717140))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(DANGER))
                            .child(if spoken {
                                "CORRECTION \u{00b7} SAY THIS INSTEAD"
                            } else {
                                "CORRECTION"
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_size(px(15.))
                            .line_height(rems(1.45))
                            .text_color(color(TEXT))
                            .child(markdown(
                                format!("copilot-answer-text-{id}"),
                                line.clone(),
                                window,
                                cx,
                            )),
                    )
                    .into_any_element(),
            ),
            FollowUp::Confirmed => Some(
                h_flex()
                    .debug_selector(|| "copilot-answer-confirmed".to_owned())
                    .gap(px(6.))
                    .text_size(px(11.5))
                    .text_color(color(DIM))
                    .child(icon("check", 12., ACCENT))
                    .child("Checked \u{00b7} nothing to add")
                    .into_any_element(),
            ),
            _ => None,
        };
        let sources = answer.sources.clone();
        // Where the line's facts come from, while the line shown is the
        // draft that reported it.
        let grounding = answer
            .grounding
            .filter(|_| has_instant && !rewritten && !corrected);
        v_flex()
            .id(("copilot-answer", id))
            .w_full()
            .gap(px(10.))
            .p(px(14.))
            .rounded(px(14.))
            .bg(color(if latest { GLASS_RAISED } else { 0xffffff06 }))
            .border_1()
            .border_color(color(if latest { 0xffffff17 } else { HAIRLINE }))
            .child(header)
            .when_some(hero_view, |card, hero_view| {
                card.child(
                    h_flex()
                        .debug_selector(|| "copilot-answer-hero".to_owned())
                        .w_full()
                        .items_start()
                        .gap(px(12.))
                        .child(
                            div()
                                .w(px(3.))
                                .h_full()
                                .min_h(px(20.))
                                .flex_none()
                                .rounded(px(2.))
                                .bg(color(if corrected { DIM } else { ACCENT })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(if has_instant || rewritten { 15.5 } else { 14. }))
                                .line_height(rems(1.45))
                                .text_color(color(if corrected { MUTED } else { TEXT }))
                                .child(hero_view),
                        ),
                )
            })
            .when_some(grounding, |card, grounding| {
                card.child(
                    h_flex()
                        .debug_selector(|| "copilot-answer-grounding".to_owned())
                        .pl(px(15.))
                        .text_size(px(11.))
                        .child(grounding_mark(grounding)),
                )
            })
            .when(rewriting_now, |card| {
                card.child(
                    h_flex()
                        .debug_selector(|| "copilot-rewriting".to_owned())
                        .gap(px(8.))
                        .text_size(px(12.))
                        .text_color(color(DIM))
                        .child(
                            div()
                                .size(px(5.))
                                .rounded_full()
                                .bg(color(ACCENT).opacity(0.3 + 0.7 * pulse(900.))),
                        )
                        .child("Rewriting"),
                )
            })
            .when_some(rewrite_row, |card, row| card.child(row))
            .when_some(status_row, |card, row| card.child(row))
            .when_some(follow_up_view, |card, view| card.child(view))
            .when(!sources.is_empty(), |card| {
                card.child(
                    h_flex().flex_wrap().gap(px(6.)).children(
                        sources
                            .into_iter()
                            .enumerate()
                            .take(6)
                            .map(|(index, source)| {
                                let url = source.url.clone();
                                div()
                                    .id(("copilot-source", id * 100 + index as u64))
                                    .h(px(24.))
                                    .px(px(9.))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .rounded(px(12.))
                                    .bg(color(0xffffff0a))
                                    .text_size(px(11.))
                                    .text_color(color(MUTED))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(color(HOVER)).text_color(color(TEXT)))
                                    .child(icon("globe", 10., DIM))
                                    .child(source_host(&source.url))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                                        this.act(CopilotAction::OpenUrl(url.clone()));
                                    }))
                            }),
                    ),
                )
            })
    }

    /// One-click rewrites of the line to say, and the versions made so far.
    fn render_rewrites(
        &self,
        answer: &AnswerCardModel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = answer.id;
        let busy = answer.rewriting.is_some();
        let versions = answer.versions.len();
        let shown = answer.shown;
        let step = |selector: &'static str, glyph: &'static str, enabled: bool, forward: bool| {
            div()
                .debug_selector(move || selector.to_owned())
                .id(selector)
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .text_size(px(13.))
                .text_color(color(if enabled { MUTED } else { 0xffffff26 }))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .hover(|style| style.bg(color(HOVER)).text_color(color(TEXT)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.step_version(id, forward, cx);
                        }))
                })
                .child(glyph)
        };
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .pl(px(15.))
            .children(
                RewriteStyle::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, style)| {
                        chip(("copilot-rewrite", index), answer.rewriting == Some(style))
                            .debug_selector(move || format!("copilot-rewrite-{index}"))
                            .h(px(24.))
                            .px(px(9.))
                            .text_size(px(11.5))
                            .child(style.label())
                            .when(!busy, |chip| {
                                chip.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.rewrite(id, style, cx);
                                }))
                            })
                    }),
            )
            .when(versions > 0, |row| {
                row.child(
                    h_flex()
                        .ml_auto()
                        .gap(px(2.))
                        .items_center()
                        .child(step(
                            "copilot-version-previous",
                            "\u{2039}",
                            !busy && shown > 0,
                            false,
                        ))
                        .child(
                            div()
                                .debug_selector(|| "copilot-version-label".to_owned())
                                .text_size(px(11.))
                                .text_color(color(DIM))
                                .child(format!("{}/{}", shown + 1, versions + 1)),
                        )
                        .child(step(
                            "copilot-version-next",
                            "\u{203a}",
                            !busy && shown < versions,
                            true,
                        )),
                )
            })
    }
}
