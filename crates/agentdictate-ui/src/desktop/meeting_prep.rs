//! Preparing the next meeting: the user pastes their questions, and the
//! page shows what the copilot will follow and how far it got.

use agentdictate_core::{MeetingPlan, PlannedState};
use gpui::{Context, Entity, Window, prelude::*};
use gpui_component::{
    Sizable, h_flex,
    input::{Input, InputState},
    v_flex,
};

use crate::action::action_button;
use crate::{Route, ThemeTokens, WorkspaceAction};

use super::{SettingsShell, gpui_color};

impl SettingsShell {
    /// Opens the preparation box, with the text of the plan being changed.
    fn edit_meeting_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self
            .model
            .workspace
            .meetings
            .plan
            .as_ref()
            .map(|plan| plan.source.clone())
            .unwrap_or_default();
        if let Some(input) = &self.routes.plan_input {
            input.update(cx, |input, cx| {
                input.set_value(source, window, cx);
                input.focus(window, cx);
            });
        }
        self.routes.plan_editing = true;
        self.clear_route_feedback_for(Route::Meetings);
        cx.notify();
    }

    fn prepare_meeting(&mut self, cx: &mut Context<Self>) {
        let text = self
            .routes
            .plan_input
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if text.is_empty() {
            self.set_route_feedback_for(Route::Meetings, "Paste your questions first.");
        } else {
            self.emit_workspace_action_while(
                WorkspaceAction::PrepareMeeting { text },
                "Reading your questions\u{2026}".to_owned(),
                "Ready. Start the copilot in the meeting and it will follow these.".to_owned(),
                cx,
            );
        }
        cx.notify();
    }
}

/// The button that opens the preparation box, for the page's heading.
pub(super) fn prepare_button(cx: &mut Context<SettingsShell>) -> impl IntoElement + use<> {
    action_button("meeting-plan-new")
        .debug_selector(|| "meeting-plan-new".to_owned())
        .small()
        .label("Prepare for a meeting")
        .on_click(cx.listener(|shell, _, window, cx| shell.edit_meeting_plan(window, cx)))
}

/// The preparation box while it is open, else the plan made from it.
pub(super) fn card(
    plan: Option<MeetingPlan>,
    editing: bool,
    input: Option<Entity<InputState>>,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> Option<gpui::Div> {
    let frame = || {
        v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded_lg()
            .bg(gpui_color(theme.surface))
            .border_1()
            .border_color(gpui_color(theme.border))
    };
    let muted = |text: String| {
        gpui::div()
            .text_xs()
            .text_color(gpui_color(theme.text_muted))
            .child(text)
    };
    if editing {
        let input = input?;
        return Some(
            frame()
                .debug_selector(|| "meeting-plan-editor".to_owned())
                .child(
                    gpui::div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child("Prepare for a meeting"),
                )
                .child(muted(
                    "Paste your questions, and anything about who it is with and what you need to \
decide. The copilot tracks which are answered, and shows you the next one, or a follow-up, when there is a pause."
                        .to_owned(),
                ))
                .child(Input::new(&input).small().w_full())
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            action_button("meeting-plan-cancel")
                                .debug_selector(|| "meeting-plan-cancel".to_owned())
                                .small()
                                .label("Cancel")
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    shell.routes.plan_editing = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            action_button("meeting-plan-save")
                                .debug_selector(|| "meeting-plan-save".to_owned())
                                .small()
                                .label("Prepare")
                                .on_click(cx.listener(|shell, _, _, cx| shell.prepare_meeting(cx))),
                        ),
                ),
        );
    }
    let plan = plan?;
    let (done, total) = plan.progress();
    let status = if plan.used_at.is_some() {
        format!("{} \u{00b7} {done} of {total} answered", plan.kind.label())
    } else {
        format!(
            "{} \u{00b7} {total} question{} ready",
            plan.kind.label(),
            if total == 1 { "" } else { "s" }
        )
    };
    let rows = plan.questions.iter().enumerate().map(|(index, question)| {
        let detail = match question.state {
            PlannedState::Answered if question.learned.is_empty() => "Answered".to_owned(),
            PlannedState::Answered => question.learned.clone(),
            PlannedState::Partial => format!("Still unclear: {}", question.missing),
            PlannedState::Open if question.needs.is_empty() => question.ask.clone(),
            PlannedState::Open => format!("Clear once you know: {}", question.needs.join("; ")),
        };
        h_flex()
            .debug_selector(move || format!("meeting-plan-question-{index}"))
            .w_full()
            .items_start()
            .gap_3()
            .child(
                gpui::div()
                    .flex_none()
                    .text_sm()
                    .text_color(gpui_color(theme.text_muted))
                    .child(if question.state == PlannedState::Answered {
                        "\u{2713}".to_owned()
                    } else {
                        format!("{}.", index + 1)
                    }),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(gpui::div().text_sm().child(question.label.clone()))
                    .child(muted(detail)),
            )
    });
    Some(
        frame()
            .debug_selector(|| "meeting-plan".to_owned())
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                gpui::div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(plan.title.clone()),
                            )
                            .child(muted(status)),
                    )
                    .child(
                        action_button("meeting-plan-edit")
                            .debug_selector(|| "meeting-plan-edit".to_owned())
                            .small()
                            .label("Edit")
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.edit_meeting_plan(window, cx);
                            })),
                    )
                    .child(
                        action_button("meeting-plan-clear")
                            .debug_selector(|| "meeting-plan-clear".to_owned())
                            .small()
                            .label("Clear")
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.emit_workspace_action(WorkspaceAction::ClearMeetingPlan, cx);
                                cx.notify();
                            })),
                    ),
            )
            .children(rows.collect::<Vec<_>>()),
    )
}
