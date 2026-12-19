//! Floating top bar: session controls, live prompter strip, and notes-ready bar.

use std::time::{Duration, Instant};

use agentdictate_core::{AnswerStatus, CopilotAction, CopilotHint, HintKind, ListenState};
use gpui::{
    Animation, AnimationExt, AnyElement, ClickEvent, Context, Div, FontWeight, HighlightStyle,
    IntoElement, Stateful, StyledText, Window, WindowControlArea, div, ease_out_quint, prelude::*,
    px, relative,
};
use gpui_component::{h_flex, v_flex};

use crate::copilot::{AnswerCardModel, COPILOT_BAR_HEIGHT, COPILOT_TOP_MARGIN, COPILOT_WIDTH};

use super::style::{
    ACCENT, ACCENT_SOFT, BORDER, CAPTION_GAP, CAPTION_GLASS, CAPTION_HEIGHT, DANGER, DIM, GLASS,
    ME, MORPH, MUTED, PILL_HEIGHT, PROMPTER_HEIGHT, PROMPTER_RADIUS, SHADOW_MARGIN, TEXT, WARNING,
    bar_button, caption_probe, color, divider, grounding_mark, icon, icon_button, keycaps, pulse,
    shape_probe,
};
use super::{CopilotWindow, Tab};

/// A control on the bar at rest, named under the bar while the mouse is on
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarControl {
    Listen,
    Plan,
    Assist,
    Panel,
    Hide,
    End,
}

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
        let listening = self.model.listen == ListenState::Listening;
        // The meter says whose voice it hears: theirs in the accent, the
        // user's in the blue the transcript gives them. Seeing their color
        // move is how the user knows the other side is being heard.
        let levels: Vec<(f32, u32)> = self
            .model
            .levels_me
            .iter()
            .zip(&self.model.levels_them)
            .map(|(me, them)| {
                if me > them {
                    (*me, ME)
                } else {
                    (*them, ACCENT)
                }
            })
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
                        levels.iter().map(|(level, tint)| {
                            div()
                                .w(px(2.))
                                .h(px(3. + 11. * level))
                                .rounded_full()
                                .bg(color(*tint).opacity(0.35 + 0.65 * level))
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
        // When answers come only on request, the line to say is tinted as
        // the way to get one.
        let on_demand = !self.model.settings.auto_answer;
        // The orb is the copilot: clicking it asks for the line to say.
        let assist = div()
            .debug_selector(|| "copilot-assist".to_owned())
            .id("copilot-assist")
            .occlude()
            .size(px(30.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .hover(|style| style.bg(color(ACCENT_SOFT)))
            .when(on_demand, |button| {
                button.child(
                    div()
                        .debug_selector(|| "copilot-assist-on-demand".to_owned())
                        .size(px(0.)),
                )
            })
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
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                // Once a control is used, its name has done its job.
                this.caption = None;
                this.act(CopilotAction::Assist);
                cx.notify();
            }));
        // While it listens, the status is where the bar is held to move it:
        // a click there must never stop the listening by accident. Pausing
        // is in the panel. Once it is not listening, the status is the
        // button that starts it again.
        let listen = if listening || self.model.listen == ListenState::Starting {
            div()
                .debug_selector(|| "copilot-listen".to_owned())
                .id("copilot-listen")
                .h(px(30.))
                .px(px(8.))
                .flex()
                .flex_none()
                .items_center()
                .rounded(px(15.))
                .cursor_move()
                .window_control_area(WindowControlArea::Drag)
                .when(listening, |status| status.bg(color(0xffffff0a)))
                .child(listen_content)
        } else {
            bar_button("copilot-listen")
                .bg(color(ACCENT_SOFT))
                .child(listen_content)
                .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                    this.act(CopilotAction::ToggleListening);
                }))
        };
        let plan = questions.map(|(done, total)| {
            let button = bar_button("copilot-plan-progress")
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
                    this.caption = None;
                    this.open_panel();
                    cx.notify();
                }));
            self.captioned(button, BarControl::Plan, cx)
        });
        // The bar at rest is what is happening and four things to do, each
        // an icon: its name and shortcut show under the bar while the mouse
        // is on it, so nothing is spelled out for the whole meeting.
        let panel = icon_button(
            "copilot-panel",
            if panel_open {
                "chevron-up"
            } else {
                "chevron-down"
            },
            if panel_open { TEXT } else { MUTED },
        )
        .when(panel_open, |button| button.bg(color(0xffffff14)))
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.caption = None;
            this.panel_open = !this.panel_open;
            if !this.panel_open {
                this.settings_open = false;
                this.close_alert();
                this.stop_typing(true, cx);
            }
            cx.notify();
        }));
        let hide = icon_button("copilot-hide", "eye-off", MUTED).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                this.caption = None;
                this.set_visible(false, cx);
                cx.notify();
            },
        ));
        let end = if self.end_armed_at.is_some() {
            // A second click within END_CONFIRM ends the meeting, so a
            // stray click never throws a meeting away.
            bar_button("copilot-end")
                .text_size(px(12.))
                .text_color(color(DANGER))
                .bg(color(0xf8717122))
                .child(icon("square", 10., DANGER))
                .child(match left {
                    0 => "End meeting?".to_owned(),
                    1 => "1 question open. End?".to_owned(),
                    left => format!("{left} questions open. End?"),
                })
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.end_meeting(cx);
                    cx.notify();
                }))
        } else {
            icon_button("copilot-end", "square", MUTED).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.end_armed_at = Some(Instant::now());
                    this.caption = None;
                    cx.notify();
                },
            ))
        };
        h_flex()
            .flex_none()
            .px(px(4.))
            .gap(px(1.))
            .items_center()
            .child(self.captioned(assist, BarControl::Assist, cx))
            .child(self.captioned(listen, BarControl::Listen, cx))
            .children(plan)
            .child(divider())
            .child(self.captioned(panel, BarControl::Panel, cx))
            .child(self.captioned(hide, BarControl::Hide, cx))
            .child(self.captioned(end, BarControl::End, cx))
    }

    /// Shows what a bar control does while the mouse is on it.
    fn captioned(
        &self,
        control: Stateful<Div>,
        what: BarControl,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        control.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.caption = Some(what);
            } else if this.caption == Some(what) {
                this.caption = None;
            }
            cx.notify();
        }))
    }

    /// The name and shortcut of the bar control under the mouse.
    fn caption_text(&self, what: BarControl) -> (String, Vec<String>) {
        let shortcuts = &self.model.shortcuts;
        match what {
            BarControl::Listen => (
                match &self.model.listen {
                    ListenState::Listening if self.model.problem.is_some() => {
                        self.model.problem.clone().unwrap_or_default()
                    }
                    ListenState::Listening => "Hearing them and you. Drag to move".into(),
                    ListenState::Starting => "Connecting to your audio".into(),
                    ListenState::Paused => "Paused. Click to listen again".into(),
                    ListenState::Unavailable(message) => message.clone(),
                },
                Vec::new(),
            ),
            BarControl::Plan => ("Your prepared questions".into(), Vec::new()),
            BarControl::Assist => ("Line to say".into(), shortcuts.assist.clone()),
            BarControl::Panel if self.panel_open => ("Close".into(), Vec::new()),
            BarControl::Panel => ("Ask, transcript, settings".into(), shortcuts.ask.clone()),
            BarControl::Hide => ("Hide".into(), shortcuts.toggle.clone()),
            BarControl::End if self.end_armed_at.is_some() => {
                ("Click again to end and write the notes".into(), Vec::new())
            }
            BarControl::End => ("End meeting".into(), Vec::new()),
        }
    }

    /// A small label under the bar for the control the mouse is on. It sits
    /// in the bar's own shadow margin, so the window does not grow for it.
    pub(super) fn render_caption(&mut self) -> Option<impl IntoElement + use<>> {
        let what = self.caption?;
        let (label, keys) = self.caption_text(what);
        let chip = h_flex()
            .debug_selector(|| "copilot-caption".to_owned())
            .relative()
            .h(px(CAPTION_HEIGHT))
            .max_w(px(COPILOT_WIDTH - 2.0 * SHADOW_MARGIN))
            .px(px(8.))
            .gap(px(6.))
            .items_center()
            .rounded(px(CAPTION_HEIGHT / 2.0))
            .bg(color(CAPTION_GLASS))
            .border_1()
            .border_color(color(BORDER))
            .text_size(px(11.))
            .text_color(color(MUTED))
            .child(div().overflow_hidden().whitespace_nowrap().child(label))
            .when(!keys.is_empty(), |chip| chip.child(keycaps(&keys)))
            .child(caption_probe(&self.shape, &self.host));
        Some(
            h_flex()
                .absolute()
                .top(px(COPILOT_TOP_MARGIN + PILL_HEIGHT + CAPTION_GAP))
                .left_0()
                .right_0()
                .justify_center()
                .child(chip),
        )
    }

    /// Ends the meeting. The bar goes straight to saying the notes are
    /// being written, without leaving the screen first.
    fn end_meeting(&mut self, cx: &mut Context<Self>) {
        self.end_armed_at = None;
        self.caption = None;
        self.act(CopilotAction::End);
        self.stop_typing(true, cx);
        self.panel_open = false;
        self.settings_open = false;
        self.prompting = None;
        self.morph = None;
        self.clear_hint();
        self.model.ending = true;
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
        // Only the controls have names to show; a line or a hint says what
        // it is.
        let caption = (!prompting && !hinting && self.morph.is_none())
            .then(|| self.render_caption())
            .flatten();
        h_flex()
            .relative()
            .w_full()
            .min_h(px(COPILOT_BAR_HEIGHT))
            .pt(px(COPILOT_TOP_MARGIN))
            .items_start()
            .justify_center()
            .child(bar)
            .children(caption.map(gpui::deferred))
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
        let source = hint.grounding;
        let left = self.hint_time_left();
        h_flex()
            .debug_selector(|| "copilot-hint".to_owned())
            .id("copilot-hint")
            .relative()
            .h_full()
            .min_w_0()
            .pl(px(12.))
            .pr(px(4.))
            .gap(px(8.))
            .items_center()
            // Reading it keeps it: the hint stays while the mouse is on it.
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hold_hint(*hovered);
                cx.notify();
            }))
            // How long it has left, along the bar's lower edge between its
            // round ends.
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(px(PILL_HEIGHT / 2.0))
                    .right(px(PILL_HEIGHT / 2.0))
                    .h(px(2.))
                    .child(
                        div()
                            .debug_selector(|| "copilot-hint-time".to_owned())
                            .h_full()
                            .w(relative(left))
                            .rounded_full()
                            .bg(color(tint).opacity(0.55)),
                    ),
            )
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
            // Where a fact comes from is what makes it safe to say, so it
            // is said in words.
            .when_some(source, |row, grounding| {
                row.child(
                    div()
                        .debug_selector(|| "copilot-hint-source".to_owned())
                        .flex_none()
                        .text_size(px(11.))
                        .child(grounding_mark(grounding)),
                )
            })
            .when_some(keys, |row, keys| {
                row.child(
                    bar_button("copilot-hint-say")
                        .h(px(26.))
                        .bg(color(0xffffff0a))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(color(MUTED))
                                .child("Say it"),
                        )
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
    pub(super) fn render_writing_pill(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let pill = h_flex()
            .debug_selector(|| "copilot-writing-notes".to_owned())
            .id("copilot-writing-notes")
            .relative()
            .h(px(PILL_HEIGHT))
            .pl(px(14.))
            .pr(px(4.))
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
                    .child("Saving your meeting\u{2026}"),
            )
            // Putting it away loses nothing: the notes still open.
            .child(
                icon_button("copilot-writing-hide", "x", MUTED)
                    .size(px(26.))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.set_visible(false, cx);
                        cx.notify();
                    })),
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
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(color(MUTED))
                                            .child("More"),
                                    )
                                    .when(!self.model.shortcuts.assist.is_empty(), |button| {
                                        button.child(keycaps(&self.model.shortcuts.assist))
                                    })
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
