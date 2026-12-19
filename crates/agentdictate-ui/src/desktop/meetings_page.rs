use agentdictate_core::EmailDraft;
use gpui::{ClipboardItem, Context, Entity, SharedString, Window, prelude::*, px, rems};
use gpui_component::{
    Sizable,
    button::ButtonVariants,
    h_flex,
    highlighter::HighlightTheme,
    input::{Input, InputState},
    text::{TextView, TextViewStyle},
    v_flex,
};

use crate::action::action_button;
use crate::{
    MeetingDetailViewModel, MeetingNoteViewModel, MeetingsAnswer, MeetingsViewModel,
    PersonViewModel, Route, ThemeTokens, WorkspaceAction,
};

use super::{SettingsShell, gpui_color, meeting_prep, single_line::single_line_clip};

/// What the Meetings page shows besides the meetings themselves.
pub(super) struct MeetingsPageState {
    pub(super) feedback: Option<String>,
    pub(super) search_input: Option<Entity<InputState>>,
    pub(super) query: String,
    pub(super) plan_input: Option<Entity<InputState>>,
    pub(super) plan_editing: bool,
    pub(super) pending_destructive_action: Option<WorkspaceAction>,
}

/// Saved meetings newest first, or one meeting's notes: summary, follow-up
/// email, the copilot's answers, and the transcript. Scrolling belongs to the
/// shell's route-content container.
pub(super) fn surface(
    meetings: MeetingsViewModel,
    state: MeetingsPageState,
    theme: ThemeTokens,
    window: &mut Window,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    match meetings.selected.clone() {
        Some(detail) => detail_view(
            detail,
            state.feedback,
            state.pending_destructive_action,
            theme,
            window,
            cx,
        ),
        None => {
            let total = meetings.notes.len();
            let found = meetings.search(&state.query);
            let preparable = !state.plan_editing && meetings.plan.is_none();
            let plan = meeting_prep::card(
                meetings.plan.clone(),
                state.plan_editing,
                state.plan_input,
                theme,
                cx,
            );
            let extras = ListExtras {
                plan,
                preparable,
                people: meetings.people(),
                answer: meetings.answer.clone(),
                feedback: state.feedback,
            };
            list_view(
                found,
                total,
                &state.query,
                state.search_input,
                extras,
                theme,
                window,
                cx,
            )
        }
    }
}

impl SettingsShell {
    /// Asks the question in the search box across every saved meeting.
    pub(super) fn ask_meetings(&mut self, cx: &mut Context<Self>) {
        let question = self.routes.meetings_query.trim().to_owned();
        if question.is_empty() {
            self.set_route_feedback_for(
                Route::Meetings,
                "Type a question about your meetings first.".to_owned(),
            );
            cx.notify();
            return;
        }
        self.set_route_feedback_for(Route::Meetings, "Reading your meetings\u{2026}".to_owned());
        self.emit_workspace_action(WorkspaceAction::AskMeetings { question }, cx);
        cx.notify();
    }
}

/// What the list shows besides the meetings: who they were with and the
/// latest answer. What was promised lives where the meeting is sent on to.
struct ListExtras {
    /// The prepared meeting, or the box it is prepared in.
    plan: Option<gpui::Div>,
    /// Nothing is prepared, so the page offers to.
    preparable: bool,
    people: Vec<PersonViewModel>,
    answer: Option<MeetingsAnswer>,
    feedback: Option<String>,
}

/// The widest a meeting's notes are set: a line longer than this is hard to
/// read back along.
const READING_WIDTH: f32 = 820.0;

/// People shown as chips before the rest are left to search.
const MAX_PEOPLE_CHIPS: usize = 10;

#[allow(clippy::too_many_arguments)]
fn list_view(
    notes: Vec<MeetingNoteViewModel>,
    total: usize,
    query: &str,
    search_input: Option<Entity<InputState>>,
    extras: ListExtras,
    theme: ThemeTokens,
    window: &mut Window,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    let ListExtras {
        plan,
        preparable,
        people,
        answer,
        feedback,
    } = extras;
    let section = |title: &'static str| {
        gpui::div()
            .pt_2()
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(gpui_color(theme.text_muted))
            .child(title)
    };
    let people_input = search_input.clone();
    let people_row =
        (!people.is_empty()).then(|| {
            v_flex()
                .debug_selector(|| "meetings-people".to_owned())
                .w_full()
                .gap_2()
                .child(section("PEOPLE"))
                .child(
                    h_flex().flex_wrap().gap_2().children(
                        people.into_iter().take(MAX_PEOPLE_CHIPS).enumerate().map(
                            |(index, person)| {
                                let name = person.name.clone();
                                let input = people_input.clone();
                                let label = format!(
                                    "{} \u{00b7} {}",
                                    person.name,
                                    if person.meetings == 1 {
                                        "1 meeting".to_owned()
                                    } else {
                                        format!("{} meetings", person.meetings)
                                    }
                                );
                                action_button(("meetings-person", index))
                                    .debug_selector(move || format!("meetings-person-{index}"))
                                    .small()
                                    .label(label)
                                    .on_click(cx.listener(move |shell, _, window, cx| {
                                        // A person's page is the list filtered
                                        // to the meetings with them.
                                        shell.routes.meetings_query = name.clone();
                                        if let Some(input) = &input {
                                            input.update(cx, |input, cx| {
                                                input.set_value(name.clone(), window, cx);
                                            });
                                        }
                                        cx.notify();
                                    }))
                            },
                        ),
                    ),
                )
        });
    let answer_card = answer.map(|answer| {
        let style = TextViewStyle {
            is_dark: true,
            highlight_theme: HighlightTheme::default_dark(),
            ..TextViewStyle::default()
        }
        .paragraph_gap(rems(0.6));
        let copy = answer.answer.clone();
        v_flex()
            .debug_selector(|| "meetings-answer".to_owned())
            .w_full()
            .gap_2()
            .p_4()
            .rounded_lg()
            .bg(gpui_color(theme.surface))
            .border_1()
            .border_color(gpui_color(theme.border))
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        gpui::div()
                            .min_w_0()
                            .flex_1()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(answer.question),
                    )
                    .child(
                        action_button("meetings-answer-copy")
                            .debug_selector(|| "meetings-answer-copy".to_owned())
                            .small()
                            .label("Copy")
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                shell.set_route_feedback_for(
                                    Route::Meetings,
                                    "Copied the answer.".to_owned(),
                                );
                                cx.notify();
                            })),
                    ),
            )
            .child(
                gpui::div()
                    .w_full()
                    .text_sm()
                    .line_height(rems(1.5))
                    .text_color(gpui_color(theme.text))
                    .child(
                        TextView::markdown("meetings-answer-text", answer.answer, window, cx)
                            .style(style)
                            .selectable(true),
                    ),
            )
    });
    let searching = !query.trim().is_empty();
    let count = match (searching, notes.len(), total) {
        (true, 1, _) => "1 matching meeting".to_owned(),
        (true, found, _) => format!("{found} matching meetings"),
        (false, _, 1) => "1 saved meeting".to_owned(),
        (false, _, count) => format!("{count} saved meetings"),
    };
    let no_matches = searching && notes.is_empty();
    let query = query.trim().to_owned();
    let open_folder = WorkspaceAction::OpenMeetingsFolder;
    let open_folder_selector = open_folder.selector();
    v_flex()
        .debug_selector(|| "meetings-page".to_owned())
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .h(px(48.))
                .justify_between()
                .gap_4()
                .border_b_1()
                .border_color(gpui_color(theme.border))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(
                            gpui::div()
                                .size_2()
                                .flex_none()
                                .rounded_full()
                                .bg(gpui_color(crate::Color::rgb(251, 191, 36))),
                        )
                        .child(
                            gpui::div()
                                .flex_none()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child("Meetings"),
                        )
                        .child(
                            single_line_clip("meetings-count", count)
                                .text_xs()
                                .text_color(gpui_color(theme.text_muted)),
                        ),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .gap_2()
                        .when(preparable, |row| {
                            row.child(meeting_prep::prepare_button(cx))
                        })
                        .child(
                            action_button(SharedString::from(open_folder_selector.clone()))
                                .debug_selector(move || open_folder_selector)
                                .small()
                                .label("Open folder")
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    shell.emit_workspace_action(open_folder.clone(), cx);
                                    cx.notify();
                                })),
                        ),
                ),
        )
        .when_some(plan, |page, plan| page.child(plan))
        .when(total > 0, |page| {
            page.when_some(search_input, |page, input| {
                page.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(
                            gpui::div()
                                .debug_selector(|| "meetings-search-input".to_owned())
                                .min_w_0()
                                .flex_1()
                                .child(Input::new(&input).small().w_full()),
                        )
                        .child(
                            action_button("meetings-ask")
                                .debug_selector(|| "meetings-ask".to_owned())
                                .small()
                                .label("Ask")
                                .on_click(cx.listener(|shell, _, _, cx| shell.ask_meetings(cx))),
                        ),
                )
            })
        })
        .when_some(feedback, |page, feedback| {
            page.child(
                gpui::div()
                    .debug_selector(|| "meetings-feedback".to_owned())
                    .text_xs()
                    .text_color(gpui_color(theme.text_muted))
                    .child(feedback),
            )
        })
        .when_some(answer_card, |page, card| page.child(card))
        .when(!searching, |page| {
            page.when_some(people_row, |page, row| page.child(row))
        })
        .when(no_matches, |page| {
            page.child(
                gpui::div()
                    .debug_selector(|| "meetings-no-matches".to_owned())
                    .py_6()
                    .text_sm()
                    .text_color(gpui_color(theme.text_muted))
                    .child(format!(
                        "No meetings mention \u{201c}{query}\u{201d}. Search covers titles, people, summaries, and transcripts."
                    )),
            )
        })
        .when(total == 0, |page| {
            page.child(
                gpui::div()
                    .debug_selector(|| "meetings-empty".to_owned())
                    .py_6()
                    .text_sm()
                    .text_color(gpui_color(theme.text_muted))
                    .child(
                        "No meetings yet. Start Meeting Copilot during a call; when you end the \
session, its summary, follow-up email, and transcript appear here.",
                    ),
            )
        })
        .children(notes.into_iter().map(|note| meeting_row(note, theme, cx)))
}

pub(super) fn meeting_row(
    note: MeetingNoteViewModel,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> impl IntoElement + use<> {
    let action = WorkspaceAction::OpenMeeting {
        id: note.id.clone(),
    };
    let selector = action.selector();
    let metadata = note.when();
    let overview = match (note.with.trim(), note.overview.trim()) {
        ("", overview) => overview.to_owned(),
        (with, "") => format!("With {with}"),
        (with, overview) => format!("With {with} \u{00b7} {overview}"),
    };
    v_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .w_full()
        .min_w_0()
        .gap_1()
        .px_2()
        .py_3()
        .rounded_md()
        .border_b_1()
        .border_color(gpui_color(theme.border))
        .cursor_pointer()
        .hover(|style| style.bg(gpui_color(theme.surface_hovered)))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .gap_4()
                .child(
                    single_line_clip(format!("meetings-title-{}", note.id), note.title)
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM),
                )
                .child(
                    gpui::div()
                        .flex_none()
                        .text_xs()
                        .text_color(gpui_color(theme.text_muted))
                        .child(metadata),
                ),
        )
        .when(!overview.is_empty(), |row| {
            row.child(
                single_line_clip(format!("meetings-overview-{}", note.id), overview)
                    .text_xs()
                    .text_color(gpui_color(theme.text_muted)),
            )
        })
        .on_click(cx.listener(move |shell, _, _, cx| {
            // A meeting opens at its top, on the Meetings page.
            shell
                .routes
                .entry(Route::Meetings)
                .scroll
                .set_offset(gpui::point(px(0.), px(0.)));
            shell.emit_workspace_action(action.clone(), cx);
            if shell.model.active_route != Route::Meetings {
                shell.select_route(Route::Meetings, false, cx);
            }
            cx.notify();
        }))
}

fn detail_view(
    detail: MeetingDetailViewModel,
    feedback: Option<String>,
    pending_destructive_action: Option<WorkspaceAction>,
    theme: ThemeTokens,
    window: &mut Window,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    let style = TextViewStyle {
        is_dark: true,
        highlight_theme: HighlightTheme::default_dark(),
        ..TextViewStyle::default()
    }
    .paragraph_gap(rems(0.6));
    let markdown =
        |id: &str, text: String, window: &mut Window, cx: &mut Context<SettingsShell>| {
            // List items take their color from the container, not the window.
            gpui::div()
                .w_full()
                .text_sm()
                .line_height(rems(1.6))
                .text_color(gpui_color(theme.text))
                .child(
                    TextView::markdown(SharedString::from(id.to_owned()), text, window, cx)
                        .style(style.clone())
                        .selectable(true),
                )
        };
    let section = |title: &'static str| {
        gpui::div()
            .w_full()
            .mt_2()
            .pt_4()
            .border_t_1()
            .border_color(gpui_color(theme.border))
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(gpui_color(theme.text_muted))
            .child(title)
    };
    let back = WorkspaceAction::CloseMeeting;
    let back_selector = back.selector();
    let open_file = WorkspaceAction::OpenMeetingFile {
        id: detail.id.clone(),
    };
    let open_file_selector = open_file.selector();
    let draft_email = WorkspaceAction::DraftMeetingEmail {
        id: detail.id.clone(),
    };
    let draft_email_selector = draft_email.selector();
    let write_email = WorkspaceAction::WriteMeetingEmail {
        id: detail.id.clone(),
    };
    let write_email_selector = write_email.selector();
    let send = WorkspaceAction::SendMeetingToLeadlord {
        id: detail.id.clone(),
    };
    let send_pending = pending_destructive_action.as_ref() == Some(&send);
    let send_selector = if send_pending {
        format!("confirm-{}", send.selector())
    } else {
        send.selector()
    };
    let delete = WorkspaceAction::DeleteMeeting {
        id: detail.id.clone(),
    };
    let delete_pending = pending_destructive_action.as_ref() == Some(&delete);
    let delete_selector = if delete_pending {
        format!("confirm-{}", delete.selector())
    } else {
        delete.selector()
    };
    let metadata = match (detail.when(), detail.with.trim()) {
        (when, "") => when,
        (when, with) if when.is_empty() => format!("With {with}"),
        (when, with) => format!("{when} \u{00b7} With {with}"),
    };
    let follow_up = detail.follow_up.clone();
    let draft = follow_up
        .as_deref()
        .map(|email| EmailDraft::from_follow_up(email, &detail.title));
    let export = detail.export_markdown();
    let sections = detail.summary_sections();
    let rows = detail.transcript_rows();
    // The page reads as a document: what is done with the whole meeting is
    // quiet in the corner, what is done next stands under the title, and what
    // is done with the email sits on the email.
    let mut page = v_flex()
        .debug_selector(|| "meetings-detail".to_owned())
        .w_full()
        .max_w(px(READING_WIDTH))
        .gap_4()
        .child(
            h_flex()
                .w_full()
                .gap_1()
                .child(
                    action_button(SharedString::from(back_selector.clone()))
                        .debug_selector(move || back_selector)
                        .small()
                        .ghost()
                        .label("\u{2039} All meetings")
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.emit_workspace_action(back.clone(), cx);
                            cx.notify();
                        })),
                )
                .child(gpui::div().flex_1())
                .child(
                    action_button("meetings-copy-notes")
                        .debug_selector(|| "meetings-copy-notes".to_owned())
                        .small()
                        .ghost()
                        .label("Copy notes")
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(export.clone()));
                            shell.set_route_feedback_for(
                                Route::Meetings,
                                "Copied the notes without the transcript. Paste them into a document, your CRM, or a chat."
                                    .to_owned(),
                            );
                            cx.notify();
                        })),
                )
                .child(
                    action_button(SharedString::from(open_file_selector.clone()))
                        .debug_selector(move || open_file_selector)
                        .small()
                        .ghost()
                        .label("Open file")
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.emit_workspace_action(open_file.clone(), cx);
                            cx.notify();
                        })),
                )
                .child(
                    action_button(SharedString::from(delete_selector.clone()))
                        .debug_selector(move || delete_selector)
                        .small()
                        .map(|button| {
                            if delete_pending {
                                button.danger().label("Confirm delete")
                            } else {
                                button.ghost().label("Delete")
                            }
                        })
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.request_destructive_action(delete.clone(), cx);
                            cx.notify();
                        })),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    gpui::div()
                        .debug_selector(|| "meetings-detail-title".to_owned())
                        .text_size(px(22.))
                        .line_height(rems(1.3))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(detail.title.clone()),
                )
                .child(
                    gpui::div()
                        .text_sm()
                        .text_color(gpui_color(theme.text_muted))
                        .child(metadata),
                ),
        );
    let can_send = detail.can_send_to_leadlord();
    let can_write = detail.can_write_email();
    if detail.summary_pending {
        // The meeting has just ended. What can be read is here already; the
        // rest arrives on this page by itself.
        page = page.child(
            h_flex()
                .debug_selector(|| "meetings-summary-pending".to_owned())
                .w_full()
                .gap_3()
                .p_3()
                .rounded_lg()
                .bg(gpui_color(theme.surface))
                .border_1()
                .border_color(gpui_color(theme.border))
                .child(
                    gpui::div()
                        .size_2()
                        .flex_none()
                        .rounded_full()
                        .bg(gpui_color(theme.accent)),
                )
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            gpui::div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child("Writing the summary and follow-up email\u{2026}"),
                        )
                        .child(
                            gpui::div()
                                .text_xs()
                                .text_color(gpui_color(theme.text_muted))
                                .child(if detail.leadlord_ready {
                                    "They appear here in about a minute, with Send to Leadlord. The transcript is below."
                                } else {
                                    "They appear here in about a minute. The transcript is below."
                                }),
                        ),
                ),
        );
    }
    if can_send || can_write {
        page = page.child(
            h_flex()
                .w_full()
                .gap_2()
                .when(can_send, |row| {
                    row.child(
                        action_button(SharedString::from(send_selector.clone()))
                            .debug_selector(move || send_selector)
                            .primary()
                            .label(if send_pending {
                                "Confirm: send to Leadlord"
                            } else {
                                "Send to Leadlord"
                            })
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                shell.request_destructive_action(send.clone(), cx);
                                cx.notify();
                            })),
                    )
                })
                .when(can_write, |row| {
                    row.child(
                        action_button(SharedString::from(write_email_selector.clone()))
                            .debug_selector(move || write_email_selector)
                            .label("Write follow-up email")
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                shell.emit_workspace_action_while(
                                    write_email.clone(),
                                    "Writing the follow-up email\u{2026}".to_owned(),
                                    "Email written. Read it below, then click Draft email to open it in your mail app."
                                        .to_owned(),
                                    cx,
                                );
                                cx.notify();
                            })),
                    )
                }),
        );
    }
    if let Some(feedback) = feedback {
        page = page.child(
            gpui::div()
                .debug_selector(|| "meetings-feedback".to_owned())
                .text_sm()
                .text_color(gpui_color(theme.accent))
                .child(feedback),
        );
    }
    if !sections.is_empty() {
        let mut summary = v_flex()
            .debug_selector(|| "meetings-summary".to_owned())
            .w_full()
            .gap_1();
        for (index, part) in sections.into_iter().enumerate() {
            if let Some(heading) = part.heading {
                summary = summary.child(
                    gpui::div()
                        .pt_3()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(gpui_color(theme.text))
                        .child(heading),
                );
            }
            if !part.body.is_empty() {
                summary = summary.child(markdown(
                    &format!("meetings-summary-{index}"),
                    part.body,
                    window,
                    cx,
                ));
            }
        }
        page = page.child(summary);
    }
    if !detail.my_notes.is_empty() {
        page = page.child(section("YOUR NOTES")).child(
            markdown("meetings-my-notes", detail.my_notes, window, cx)
                .debug_selector(|| "meetings-my-notes".to_owned()),
        );
    }
    if let Some(email) = follow_up {
        let copy = email.clone();
        page = page.child(
            v_flex()
                .debug_selector(|| "meetings-follow-up".to_owned())
                .w_full()
                .gap_3()
                .p_4()
                .rounded_lg()
                .bg(gpui_color(theme.surface))
                .border_1()
                .border_color(gpui_color(theme.border))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            gpui::div()
                                .flex_1()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(gpui_color(theme.text_muted))
                                .child("FOLLOW-UP EMAIL"),
                        )
                        .child(
                            action_button("meetings-copy-follow-up")
                                .debug_selector(|| "meetings-copy-follow-up".to_owned())
                                .small()
                                .ghost()
                                .label("Copy")
                                .on_click(cx.listener(move |shell, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                    shell.set_route_feedback_for(
                                        Route::Meetings,
                                        "Copied. Paste it into your email.".to_owned(),
                                    );
                                    cx.notify();
                                })),
                        )
                        .when_some(draft, |row, draft| {
                            row.child(
                                action_button(SharedString::from(draft_email_selector.clone()))
                                    .debug_selector(move || draft_email_selector)
                                    .small()
                                    .label("Open in mail app")
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        // Mail apps cut long links: such an email
                                        // waits on the clipboard to be pasted in.
                                        let complete = draft.mailto().1;
                                        if !complete {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                draft.body.clone(),
                                            ));
                                        }
                                        shell.emit_workspace_action_then(
                                            draft_email.clone(),
                                            if complete {
                                                "Opened a draft in your mail app. Nothing is sent until you send it."
                                                    .to_owned()
                                            } else {
                                                "Opened a draft in your mail app; paste the email from your clipboard."
                                                    .to_owned()
                                            },
                                            cx,
                                        );
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .child(markdown("meetings-follow-up-text", email, window, cx)),
        );
    }
    if !detail.answers.is_empty() {
        page = page.child(section("FROM THE COPILOT")).child(markdown(
            "meetings-answers",
            detail.answers,
            window,
            cx,
        ));
    }
    page = page.child(section("TRANSCRIPT"));
    if rows.is_empty() {
        return page.child(
            markdown("meetings-transcript", detail.transcript, window, cx)
                .debug_selector(|| "meetings-transcript".to_owned()),
        );
    }
    // Who spoke and when stand apart from what was said, so a line can be
    // found by scanning the names.
    page.child(
        v_flex()
            .debug_selector(|| "meetings-transcript".to_owned())
            .w_full()
            .gap_3()
            .children(rows.into_iter().map(|row| {
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .w(px(132.))
                            .flex_none()
                            .child(
                                gpui::div()
                                    .text_xs()
                                    .line_height(rems(1.5))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(gpui_color(if row.mine {
                                        theme.info
                                    } else {
                                        theme.accent
                                    }))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(row.speaker),
                            )
                            .child(
                                gpui::div()
                                    .text_xs()
                                    .text_color(gpui_color(theme.text_muted))
                                    .child(row.time),
                            ),
                    )
                    .child(
                        gpui::div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .line_height(rems(1.5))
                            .text_color(gpui_color(theme.text))
                            .child(row.text),
                    )
            })),
    )
}
