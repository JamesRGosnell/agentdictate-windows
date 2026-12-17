//! Post-meeting wrap-up summary, follow-up email card, and notes-writing state.

use agentdictate_core::CopilotAction;
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, IntoElement, Window, div, prelude::*, px, rems,
};
use gpui_component::{
    h_flex,
    highlighter::HighlightTheme,
    text::{TextView, TextViewStyle},
    v_flex,
};

use super::CopilotWindow;
use super::style::{
    ACCENT, ACCENT_SOFT, GLASS_RAISED, HAIRLINE, MUTED, chip, color, icon, section_label,
};

impl CopilotWindow {
    pub(super) fn render_ending(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.model.notes_path.is_some() {
            return self.render_wrap_up(window, cx).into_any_element();
        }
        self.render_writing_notes().into_any_element()
    }

    /// The end of a session: the summary, the follow-up email ready to copy,
    /// and the notes one click away.
    fn render_wrap_up(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let style = TextViewStyle {
            is_dark: true,
            highlight_theme: HighlightTheme::default_dark(),
            ..TextViewStyle::default()
        }
        .paragraph_gap(rems(0.55));
        let topic = self.model.insights.topic.trim().to_owned();
        let summary = self.model.wrap_up.clone();
        let follow_up = self.model.follow_up.clone();
        let mut content = v_flex().w_full().gap(px(16.)).p(px(18.)).child(
            h_flex()
                .gap(px(12.))
                .child(
                    div()
                        .size(px(36.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(color(ACCENT_SOFT))
                        .child(icon("check", 18., ACCENT)),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Meeting wrapped up"),
                        )
                        .child(div().text_size(px(12.)).text_color(color(MUTED)).child(
                            if topic.is_empty() {
                                "Notes saved with the full transcript".to_owned()
                            } else {
                                topic
                            },
                        )),
                ),
        );
        if let Some(summary) = summary {
            content = content.child(
                div()
                    .debug_selector(|| "copilot-wrap-up-summary".to_owned())
                    .w_full()
                    .text_size(px(13.5))
                    .line_height(rems(1.45))
                    .child(
                        TextView::markdown("copilot-wrap-up-summary", summary, window, cx)
                            .style(style.clone())
                            .selectable(true),
                    ),
            );
        }
        if let Some(email) = follow_up.clone() {
            content = content.child(
                v_flex()
                    .debug_selector(|| "copilot-follow-up".to_owned())
                    .w_full()
                    .gap(px(8.))
                    .p(px(14.))
                    .rounded(px(12.))
                    .bg(color(GLASS_RAISED))
                    .border_1()
                    .border_color(color(HAIRLINE))
                    .child(section_label("Follow-up email"))
                    .child(
                        div()
                            .w_full()
                            .text_size(px(13.5))
                            .line_height(rems(1.45))
                            .child(
                                TextView::markdown("copilot-follow-up-text", email, window, cx)
                                    .style(style)
                                    .selectable(true),
                            ),
                    ),
            );
        }
        let footer = h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .gap(px(8.))
            .px(px(16.))
            .py(px(12.))
            .border_t_1()
            .border_color(color(HAIRLINE))
            .when_some(follow_up, |row, email| {
                row.child(
                    chip("copilot-draft-email", true)
                        .debug_selector(|| "copilot-draft-email".to_owned())
                        .child(icon("mail", 12., ACCENT))
                        .child("Draft email")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::DraftEmail);
                        })),
                )
                .child(
                    chip("copilot-copy-follow-up", false)
                        .debug_selector(|| "copilot-copy-follow-up".to_owned())
                        .child(icon("copy", 12., MUTED))
                        .child("Copy email")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::CopyText(email.clone()));
                        })),
                )
            })
            .when(self.model.settings.has_leadlord(), |row| {
                let confirm = self.confirm_leadlord;
                row.child(
                    chip("copilot-send-leadlord", confirm)
                        .debug_selector(|| "copilot-send-leadlord".to_owned())
                        .child(if confirm {
                            "Confirm send"
                        } else {
                            "Send to Leadlord"
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            // It shares the whole conversation, so one stray
                            // click is not enough.
                            if this.confirm_leadlord {
                                this.act(CopilotAction::SendToLeadlord);
                            }
                            this.confirm_leadlord = !this.confirm_leadlord;
                            cx.notify();
                        })),
                )
            })
            .child(
                chip("copilot-open-notes", false)
                    .debug_selector(|| "copilot-open-notes".to_owned())
                    .child(icon("file-text", 12., MUTED))
                    .child("Open notes")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                        this.act(CopilotAction::OpenNotes);
                    })),
            )
            // The row has no room for both; the Meetings page opens the folder.
            .when(!self.model.settings.has_leadlord(), |row| {
                row.child(
                    chip("copilot-open-notes-folder", false)
                        .child(icon("folder", 12., MUTED))
                        .child("Notes folder")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                            this.act(CopilotAction::OpenNotesFolder);
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                chip("copilot-done", true)
                    .debug_selector(|| "copilot-done".to_owned())
                    .child("Done")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.act(CopilotAction::End);
                        cx.notify();
                    })),
            );
        v_flex()
            .debug_selector(|| "copilot-wrap-up".to_owned())
            .size_full()
            .child(
                div()
                    .id("copilot-wrap-up-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(content),
            )
            .child(footer)
    }

    fn render_writing_notes(&self) -> impl IntoElement + use<> {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .px(px(40.))
            .child(
                div()
                    .size(px(48.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(color(ACCENT_SOFT))
                    .child(icon("file-text", 22., ACCENT)),
            )
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Writing your meeting notes\u{2026}"),
            )
            .child(
                div()
                    .max_w(px(520.))
                    .text_center()
                    .text_size(px(12.5))
                    .text_color(color(MUTED))
                    .child(
                        "Summarizing key points, decisions, action items, and a follow-up email.",
                    ),
            )
    }
}
