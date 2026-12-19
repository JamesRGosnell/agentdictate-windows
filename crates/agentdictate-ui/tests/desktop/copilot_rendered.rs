#![cfg(feature = "test-support")]

//! Headless meeting copilot interaction contracts.

use super::support::DesktopHarness;

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
};

use agentdictate_core::{
    AlertKind, AnswerStatus, ChecklistItem, CopilotAction, CopilotAlert, CopilotEvent, CopilotHint,
    CopilotInsights, CopilotMode, CopilotSettings, Grounding, HintKind, KnowledgeSummary,
    ListenState, MeetingPlan, PlannedQuestion, PlannedState, QuickAction, RewriteStyle, Situation,
    Speaker, TranscriptLine,
};
use agentdictate_ui::{
    COPILOT_SETTINGS_LINK, CopilotShape, CopilotViewModel, CopilotWindow, CopilotWindowHost,
    test_support,
};
use gpui::{
    Bounds, Entity, Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent, TestAppContext,
    VisualTestContext, WindowBounds, WindowOptions, point, prelude::*, px, size,
};
use gpui_component::Root;

struct RecordingHost {
    calls: Rc<RefCell<Vec<String>>>,
    shapes: Rc<RefCell<Vec<Vec<CopilotShape>>>>,
}

impl CopilotWindowHost for RecordingHost {
    fn resize(&self, width: f32, height: f32) {
        self.calls
            .borrow_mut()
            .push(format!("resize {width}x{height}"));
    }
    fn set_visible(&self, visible: bool) {
        self.calls.borrow_mut().push(format!("visible {visible}"));
    }
    fn begin_typing(&self) {
        self.calls.borrow_mut().push("begin typing".into());
    }
    fn end_typing(&self, restore_focus: bool) {
        self.calls
            .borrow_mut()
            .push(format!("end typing {restore_focus}"));
    }
    fn set_capture_excluded(&self, excluded: bool) {
        self.calls
            .borrow_mut()
            .push(format!("capture excluded {excluded}"));
    }
    fn set_shape(&self, shapes: &[CopilotShape]) {
        self.shapes.borrow_mut().push(shapes.to_vec());
    }
}

struct Harness {
    view: Entity<CopilotWindow>,
    actions: Arc<Mutex<Vec<CopilotAction>>>,
    host: Rc<RefCell<Vec<String>>>,
    shapes: Rc<RefCell<Vec<Vec<CopilotShape>>>>,
    cx: &'static mut VisualTestContext,
}

impl DesktopHarness for Harness {
    fn visual_context(&mut self) -> &mut VisualTestContext {
        self.cx
    }
}

impl Harness {
    /// A copilot whose user has already dismissed the first-run welcome.
    fn open(cx: &mut TestAppContext) -> Self {
        Self::open_with(
            cx,
            CopilotSettings {
                onboarded: true,
                ..CopilotSettings::default()
            },
        )
    }

    fn open_with(cx: &mut TestAppContext, settings: CopilotSettings) -> Self {
        test_support::initialize_copilot(cx);
        let actions = Arc::new(Mutex::new(Vec::new()));
        let host = Rc::new(RefCell::new(Vec::new()));
        let sink_actions = Arc::clone(&actions);
        let host_calls = Rc::clone(&host);
        let shapes = Rc::new(RefCell::new(Vec::new()));
        let host_shapes = Rc::clone(&shapes);
        let slot = Rc::new(RefCell::new(None));
        let view_slot = Rc::clone(&slot);
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(720.), px(640.)),
                    ))),
                    ..Default::default()
                },
                move |window, cx| {
                    let mut model = CopilotViewModel::new(settings, 0);
                    model.listen = ListenState::Listening;
                    let view = cx.new(|cx| {
                        CopilotWindow::new(
                            model,
                            Arc::new(move |action| sink_actions.lock().unwrap().push(action)),
                            Rc::new(RecordingHost {
                                calls: host_calls,
                                shapes: host_shapes,
                            }),
                            window,
                            cx,
                        )
                    });
                    *view_slot.borrow_mut() = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                },
            )
            .expect("headless copilot window opens")
        });
        let cx = VisualTestContext::from_window(*window, cx).into_mut();
        cx.run_until_parked();
        let view = slot.borrow_mut().take().expect("copilot view");
        Self {
            view,
            actions,
            host,
            shapes,
            cx,
        }
    }

    fn send(&mut self, event: CopilotEvent) {
        self.view
            .update_in(self.cx, |view, window, cx| view.apply(event, window, cx));
        self.cx.run_until_parked();
    }

    /// Scrolls the settings sheet until `selector` is centered.
    fn reveal_setting(&mut self, selector: &'static str) {
        let viewport = self.bounds("copilot-settings-body");
        let control = self.bounds(selector);
        self.cx
            .simulate_mouse_move(viewport.center(), None::<MouseButton>, Modifiers::none());
        self.cx.simulate_event(ScrollWheelEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), viewport.center().y - control.center().y)),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    /// Waits out the bar's opening, which moves its buttons.
    fn let_the_bar_settle(&mut self) {
        std::thread::sleep(std::time::Duration::from_millis(200));
        self.cx.update(|window, _| window.refresh());
        self.cx.run_until_parked();
    }

    /// The phrase on the bar, while there is a line to say.
    fn prompted(&mut self) -> Option<String> {
        self.view.read_with(self.cx, |view, _| view.prompted())
    }

    /// The hint on the bar, if one is showing.
    fn hinted(&mut self) -> Option<CopilotHint> {
        self.view.read_with(self.cx, |view, _| view.hinted())
    }

    fn actions(&self) -> Vec<CopilotAction> {
        self.actions.lock().unwrap().clone()
    }

    fn host_calls(&self) -> Vec<String> {
        self.host.borrow().clone()
    }

    fn last_shape(&self) -> Vec<CopilotShape> {
        self.shapes.borrow().last().cloned().unwrap_or_default()
    }
}

#[gpui::test]
fn only_the_bar_and_panel_are_painted_over_other_windows(cx: &mut TestAppContext) {
    let harness = Harness::open(cx);
    // GPUI Component's Root fills the window with the theme background; the
    // copilot window is transparent around its rounded bar and panel.
    harness.cx.update(|_, cx| {
        assert_eq!(gpui_component::Theme::global(cx).background.a, 0.0);
    });
}

#[gpui::test]
fn the_session_starts_as_the_bar_alone(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    assert!(harness.has("copilot-assist"));
    assert!(!harness.has("copilot-ask"));
    assert_eq!(harness.host_calls(), vec!["resize 720x78"]);
}

#[gpui::test]
fn clicks_beside_the_bar_and_panel_pass_through(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    // The bar alone is clickable, and it is compact.
    let bar = harness.bounds("copilot-bar");
    let shape = harness.last_shape();
    assert_eq!(shape.len(), 1);
    assert_eq!(shape[0].x, f32::from(bar.origin.x));
    assert_eq!(shape[0].width, f32::from(bar.size.width));
    assert_eq!(shape[0].height, 38.0);
    assert!(shape[0].width < 600.0, "bar is {} wide", shape[0].width);
    // Opening the panel adds it to the clickable shape; closing removes it.
    harness.click("copilot-panel");
    assert_eq!(harness.last_shape().len(), 2);
    harness.click("copilot-panel");
    assert_eq!(harness.last_shape().len(), 1);
}

#[gpui::test]
fn the_bar_at_rest_names_a_control_only_while_the_mouse_is_on_it(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    // The bar spells nothing out: it is the orb, the status, and icons.
    for control in [
        "copilot-assist",
        "copilot-listen",
        "copilot-panel",
        "copilot-hide",
        "copilot-end",
    ] {
        assert!(harness.has(control), "{control}");
    }
    assert!(!harness.has("copilot-caption"));
    let bar = harness.bounds("copilot-bar");
    assert!(
        f32::from(bar.size.width) < 360.0,
        "bar is {:?} wide",
        bar.size.width
    );
    // The name and shortcut show under the bar, inside the window's shape,
    // without the window growing for them.
    let hide = harness.bounds("copilot-hide").center();
    harness
        .cx
        .simulate_mouse_move(hide, None::<MouseButton>, Modifiers::none());
    harness.cx.run_until_parked();
    assert!(harness.has("copilot-caption"));
    let caption = harness.bounds("copilot-caption");
    assert!(caption.top() >= bar.bottom());
    assert!(
        f32::from(caption.bottom()) <= 78.0,
        "{:?}",
        caption.bottom()
    );
    assert_eq!(harness.last_shape().len(), 2);
    assert_eq!(harness.host_calls(), vec!["resize 720x78"]);
    // It leaves with the mouse.
    harness.cx.simulate_mouse_move(
        point(px(4.), px(70.)),
        None::<MouseButton>,
        Modifiers::none(),
    );
    harness.cx.run_until_parked();
    assert!(!harness.has("copilot-caption"));
    assert_eq!(harness.last_shape().len(), 1);
}

#[gpui::test]
fn listening_is_never_paused_from_the_bar_by_accident(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    // The status is where the bar is held; a click on it does nothing.
    harness.click("copilot-listen");
    assert!(harness.actions().is_empty());
    // Pausing is in the panel.
    harness.click("copilot-panel");
    harness.click("copilot-pause");
    assert_eq!(harness.actions(), vec![CopilotAction::ToggleListening]);
    // Once paused, the bar is the way back.
    harness.send(CopilotEvent::Listen(ListenState::Paused));
    harness.click("copilot-panel");
    harness.click("copilot-listen");
    assert_eq!(
        harness.actions(),
        vec![
            CopilotAction::ToggleListening,
            CopilotAction::ToggleListening
        ]
    );
}

#[gpui::test]
fn ask_ai_asks_for_a_line_and_the_bar_opens_everything_behind_it(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-assist");
    assert_eq!(harness.actions(), vec![CopilotAction::Assist]);
    harness.send(CopilotEvent::AnswerStarted {
        id: 1,
        title: "What should I say?".into(),
        used_screen: true,
        model: "gpt-6-sol".into(),
        automatic: false,
        spoken: true,
    });
    write_line(&mut harness, 1);
    assert!(!harness.has("copilot-ask"));
    harness.click("copilot-more");
    assert!(harness.has("copilot-ask"));
    assert_eq!(last_resize_height(&harness), FULL_HEIGHT);
}

#[gpui::test]
fn quick_actions_and_detected_questions_reach_the_engine(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Pricing".into(),
        summary: vec!["Discussing seats".into()],
        question: Some("What is the annual price?".into()),
        suggestions: Vec::new(),
        situation: Situation::Unclear,
        ..CopilotInsights::default()
    }));
    assert!(!harness.has("copilot-situation"));
    harness.click("copilot-panel");
    harness.click(&*Box::leak(
        format!("copilot-quick-{}", QuickAction::Recap as usize).into_boxed_str(),
    ));
    harness.click("copilot-detected-question");
    assert_eq!(
        harness.actions(),
        vec![
            CopilotAction::Quick(QuickAction::Recap),
            CopilotAction::AnswerQuestion("What is the annual price?".into()),
        ]
    );
}

#[gpui::test]
fn the_panel_says_when_a_recording_pauses_automatic_answers(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Scaling a service business".into(),
        summary: vec!["Two hosts discuss pricing".into()],
        situation: Situation::Media,
        ..CopilotInsights::default()
    }));
    assert!(harness.has("copilot-situation"));
}

#[gpui::test]
fn ending_shows_a_wrap_up_with_the_follow_up_ready_to_copy(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Ending);
    // Nothing opens over the screen while the notes are written, or once
    // they are ready: a small bar says so, and the wrap-up is one click away.
    assert!(harness.has("copilot-writing-notes"));
    assert_eq!(harness.last_shape().len(), 1);
    harness.send(CopilotEvent::NotesSaved {
        path: "C:/notes/2026-10-13 0900 Pilot.md".into(),
        summary: Some("Agreed on a **30-day pilot**.".into()),
        follow_up: Some("Hi Sam,\n\nThanks for today.".into()),
        quiet: false,
    });
    assert!(harness.has("copilot-notes-ready"));
    assert_eq!(harness.last_shape().len(), 1);
    harness.click("copilot-notes-ready-open");
    assert!(harness.has("copilot-wrap-up"));
    assert!(harness.has("copilot-wrap-up-summary"));
    assert!(harness.has("copilot-follow-up"));
    harness.click("copilot-copy-follow-up");
    harness.click("copilot-open-notes");
    harness.click("copilot-done");
    assert_eq!(
        harness.actions(),
        vec![
            CopilotAction::KeepOpen,
            CopilotAction::CopyText("Hi Sam,\n\nThanks for today.".into()),
            CopilotAction::OpenNotes,
            CopilotAction::End,
        ]
    );
}

#[gpui::test]
fn the_wrap_up_drafts_the_follow_up_email(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Ending);
    harness.send(CopilotEvent::NotesSaved {
        path: "C:/notes/meeting.md".into(),
        summary: Some("Agreed on a pilot.".into()),
        follow_up: Some("Subject: Pilot\n\nHi Sam,".into()),
        quiet: false,
    });
    harness.click("copilot-notes-ready-open");
    harness.click("copilot-draft-email");
    harness.click("copilot-copy-follow-up");
    assert_eq!(
        harness.actions(),
        vec![
            CopilotAction::KeepOpen,
            CopilotAction::DraftEmail,
            CopilotAction::CopyText("Subject: Pilot\n\nHi Sam,".into()),
        ]
    );
}

#[gpui::test]
fn the_wrap_up_sends_the_meeting_to_leadlord_on_a_second_click(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Ending);
    harness.send(CopilotEvent::NotesSaved {
        path: "C:/notes/meeting.md".into(),
        summary: Some("Agreed on a pilot.".into()),
        follow_up: Some("Subject: Pilot\n\nHi Sam,".into()),
        quiet: false,
    });
    harness.click("copilot-notes-ready-open");
    assert!(!harness.has("copilot-send-leadlord"), "not set up");
    harness.send(CopilotEvent::Settings(Box::new(CopilotSettings {
        leadlord_brain_cli: "C:/leadlord/index.ts".into(),
        ..CopilotSettings::default()
    })));
    harness.click("copilot-send-leadlord");
    assert_eq!(
        harness.actions(),
        vec![CopilotAction::KeepOpen],
        "one click only asks"
    );
    harness.click("copilot-send-leadlord");
    // Every button still fits beside it.
    harness.click("copilot-done");
    assert_eq!(
        harness.actions(),
        vec![
            CopilotAction::KeepOpen,
            CopilotAction::SendToLeadlord,
            CopilotAction::End
        ]
    );
}

#[gpui::test]
fn settings_show_the_knowledge_and_what_cannot_be_read(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.click("copilot-settings");
    assert!(!harness.has("copilot-knowledge-unreadable"));
    harness.send(CopilotEvent::Knowledge(KnowledgeSummary {
        documents: 2,
        meetings: 5,
        words: 4_200,
        unreadable: vec!["deck.pdf".into()],
    }));
    assert!(harness.has("copilot-knowledge-status"));
    assert!(harness.has("copilot-knowledge-unreadable"));
    harness.reveal_setting("copilot-open-knowledge");
    harness.click("copilot-open-knowledge");
    assert_eq!(harness.actions(), vec![CopilotAction::OpenKnowledgeFolder]);
}

#[gpui::test]
fn an_empty_copilot_leaves_context_setup_in_settings(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    assert!(harness.has("copilot-live-body"));
    assert!(!harness.has("copilot-teach"));
}

#[gpui::test]
fn a_copilot_that_knows_the_user_does_not_ask_to_be_taught(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Knowledge(KnowledgeSummary {
        documents: 1,
        ..KnowledgeSummary::default()
    }));
    harness.click("copilot-panel");
    assert!(harness.has("copilot-live-body"));
    assert!(!harness.has("copilot-teach"));
}

fn started(id: u64, spoken: bool, automatic: bool) -> CopilotEvent {
    CopilotEvent::AnswerStarted {
        id,
        title: "What should I say?".into(),
        used_screen: false,
        model: "claude-sonnet-5-5".into(),
        automatic,
        spoken,
    }
}

fn write_line(harness: &mut Harness, id: u64) {
    harness.send(CopilotEvent::InstantDelta {
        id,
        text: "It's **$49 a seat** on the growth plan, and the first month is free.\n[from: mine]"
            .into(),
    });
    harness.send(CopilotEvent::InstantFinished { id });
    harness.let_the_bar_settle();
}

fn ask_for_a_line(harness: &mut Harness, id: u64) {
    harness.send(started(id, true, false));
    write_line(harness, id);
}

/// Streams an answer with an instant draft and a researched follow-up into
/// the open panel.
fn stream_answer(harness: &mut Harness, researched: &str) {
    harness.click("copilot-panel");
    harness.send(CopilotEvent::AnswerStarted {
        id: 7,
        title: "What does it cost?".into(),
        used_screen: false,
        model: "gpt-6-sol".into(),
        automatic: true,
        spoken: true,
    });
    harness.send(CopilotEvent::InstantDelta {
        id: 7,
        text: "\u{201c}It's $49 per seat on the growth plan.\u{201d}".into(),
    });
    harness.send(CopilotEvent::InstantFinished { id: 7 });
    harness.send(CopilotEvent::AnswerDelta {
        id: 7,
        text: researched.into(),
    });
    harness.send(CopilotEvent::AnswerStatus {
        id: 7,
        status: AnswerStatus::Done,
    });
}

#[gpui::test]
fn the_researched_answer_adds_to_the_line_to_say(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    stream_answer(&mut harness, "- Annual billing saves 20%");
    assert!(harness.has("copilot-answer-hero"));
    assert!(harness.has("copilot-answer-more"));
    assert!(!harness.has("copilot-answer-correction"));
}

#[gpui::test]
fn a_wrong_draft_is_corrected_in_place(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    stream_answer(
        &mut harness,
        "**Correction:** It's $59 per seat since October.",
    );
    assert!(harness.has("copilot-answer-hero"));
    assert!(harness.has("copilot-answer-correction"));
    assert!(!harness.has("copilot-answer-more"));
}

#[gpui::test]
fn a_complete_draft_is_marked_as_checked(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    stream_answer(&mut harness, "Nothing to add.");
    assert!(harness.has("copilot-answer-confirmed"));
    assert!(!harness.has("copilot-answer-more"));
}

#[gpui::test]
fn the_line_to_say_is_rewritten_in_one_click_and_versions_compared(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    stream_answer(&mut harness, "Nothing to add.");
    harness.click("copilot-rewrite-0");
    assert_eq!(
        harness.actions(),
        vec![CopilotAction::Rewrite {
            id: 7,
            style: RewriteStyle::Shorter,
            text: "\u{201c}It's $49 per seat on the growth plan.\u{201d}".into(),
        }]
    );
    assert!(harness.has("copilot-rewriting"));
    harness.send(CopilotEvent::RewriteDelta {
        id: 7,
        text: "$49 a seat.".into(),
    });
    harness.send(CopilotEvent::RewriteFinished { id: 7, error: None });
    assert!(harness.has("copilot-version-label"));

    // Earlier versions stay one click away, and the engine keeps the choice.
    harness.click("copilot-version-previous");
    harness.click("copilot-version-next");
    assert_eq!(
        harness.actions()[1..],
        [
            CopilotAction::KeepVersion { id: 7, text: None },
            CopilotAction::KeepVersion {
                id: 7,
                text: Some("$49 a seat.".into()),
            },
        ]
    );
    // A rewrite of the rewrite starts from what is shown.
    harness.click("copilot-rewrite-1");
    assert_eq!(
        harness.actions()[3],
        CopilotAction::Rewrite {
            id: 7,
            style: RewriteStyle::Casual,
            text: "$49 a seat.".into(),
        }
    );
    harness.send(CopilotEvent::RewriteFinished {
        id: 7,
        error: Some("Rewrite stopped".into()),
    });
    // A failed rewrite leaves the earlier line in place, ready again.
    harness.click("copilot-rewrite-2");
    assert!(matches!(
        &harness.actions()[4],
        CopilotAction::Rewrite { style: RewriteStyle::Specific, text, .. } if text == "$49 a seat."
    ));
}

#[gpui::test]
fn the_first_run_hint_is_dismissible_without_context_setup(cx: &mut TestAppContext) {
    let mut harness = Harness::open_with(cx, CopilotSettings::default());
    harness.click("copilot-panel");
    assert!(harness.has("copilot-welcome"));
    // It says what to expect in a few lines, and the panel is no taller
    // than that takes.
    let height = last_resize_height(&harness);
    assert!(height > 200.0 && height <= FULL_HEIGHT, "{height}");
    assert!(!harness.has("copilot-welcome-knowledge"));
    assert!(!harness.has("copilot-welcome-about"));
    harness.click("copilot-welcome-done");
    let actions = harness.actions();
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        &actions[0],
        CopilotAction::UpdateSettings(settings) if settings.onboarded
    ));
}

#[gpui::test]
fn live_content_takes_the_place_of_the_first_run_hint(cx: &mut TestAppContext) {
    let mut harness = Harness::open_with(cx, CopilotSettings::default());
    harness.click("copilot-panel");
    assert!(harness.has("copilot-welcome"));
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Trial options".into(),
        ..CopilotInsights::default()
    }));
    let height = last_resize_height(&harness);
    assert!(height < FULL_HEIGHT, "{height}");
    // The panel resizes over several frames, and headless debug bounds can
    // outlive the frame that drew them, so check what replaced the welcome.
    assert!(harness.has("copilot-insights"));
}

/// The window height with the live panel at its full size.
const FULL_HEIGHT: f32 = 464.0;

fn last_resize_height(harness: &Harness) -> f32 {
    harness
        .host_calls()
        .iter()
        .rev()
        .find_map(|call| call.strip_prefix("resize 720x"))
        .and_then(|height| height.parse().ok())
        .expect("the window was resized")
}

#[gpui::test]
fn the_live_panel_fits_its_content_up_to_full_height(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Designing effective agent loops".into(),
        summary: vec!["Agent loops need fast, accurate feedback.".into()],
        ..CopilotInsights::default()
    }));
    let brief = last_resize_height(&harness);
    assert!(brief < FULL_HEIGHT - 40.0, "{brief}");
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Designing effective agent loops".into(),
        summary: (0..40)
            .map(|index| format!("Point {index} about the loop."))
            .collect(),
        ..CopilotInsights::default()
    }));
    assert_eq!(last_resize_height(&harness), FULL_HEIGHT);
}

#[gpui::test]
fn an_answer_takes_the_full_panel_from_its_first_word(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Pricing".into(),
        ..CopilotInsights::default()
    }));
    assert!(last_resize_height(&harness) < FULL_HEIGHT);
    harness.send(CopilotEvent::AnswerStarted {
        id: 1,
        title: "What does it cost?".into(),
        used_screen: false,
        model: "gpt-6-luna".into(),
        automatic: true,
        spoken: true,
    });
    assert_eq!(last_resize_height(&harness), FULL_HEIGHT);
}

fn them(id: u64, voice: u8, text: &str, at_ms: u64) -> TranscriptLine {
    TranscriptLine {
        id,
        speaker: Speaker::Them,
        text: text.into(),
        at_ms,
        voice: Some(voice),
    }
}

#[gpui::test]
fn the_other_sides_people_are_named_by_click_or_from_the_screen(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Transcript(them(
        1,
        0,
        "Thanks for joining.",
        0,
    )));
    harness.send(CopilotEvent::Transcript(them(
        2,
        1,
        "Glad to be here.",
        2_000,
    )));
    harness.send(CopilotEvent::Speakers {
        names: [(0, "Sam Lee".to_owned())].into(),
        seen: vec!["Sam Lee".into(), "Joey Tran".into()],
    });
    harness
        .view
        .update(harness.cx, |view, cx| view.show_transcript(cx));
    harness.cx.run_until_parked();
    assert!(harness.has("copilot-person-0") && harness.has("copilot-person-1"));

    // Clicking Them B's line offers the names on screen nobody has yet.
    harness.click("copilot-speaker-2");
    assert!(
        harness
            .host_calls()
            .iter()
            .any(|call| call == "begin typing")
    );
    harness.click("copilot-name-suggestion-0");
    assert_eq!(
        harness.actions(),
        vec![CopilotAction::NameSpeaker {
            voice: 1,
            name: "Joey Tran".into(),
        }]
    );

    // A name can be forgotten and typed instead.
    harness.click("copilot-person-0");
    harness.click("copilot-name-clear");
    harness.click("copilot-person-0");
    harness.cx.simulate_input("Samuel");
    harness.cx.simulate_keystrokes("enter");
    harness.cx.run_until_parked();
    assert_eq!(
        harness.actions()[1..],
        [
            CopilotAction::NameSpeaker {
                voice: 0,
                name: String::new(),
            },
            CopilotAction::NameSpeaker {
                voice: 0,
                name: "Samuel".into(),
            },
        ]
    );
    assert!(
        harness
            .host_calls()
            .iter()
            .any(|call| call == "end typing true")
    );
}

#[gpui::test]
fn typing_a_question_activates_the_window_and_returns_focus(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::FocusAsk);
    assert!(
        harness
            .host_calls()
            .iter()
            .any(|call| call == "begin typing")
    );
    harness.cx.simulate_input("Who founded Anthropic?");
    harness.cx.simulate_keystrokes("enter");
    harness.cx.run_until_parked();
    assert_eq!(
        harness.actions(),
        vec![CopilotAction::Ask("Who founded Anthropic?".into())]
    );
    assert!(
        harness
            .host_calls()
            .iter()
            .any(|call| call == "end typing true")
    );
}

#[gpui::test]
fn hide_and_the_toggle_shortcut_change_window_visibility(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-hide");
    harness.send(CopilotEvent::ToggleVisibility);
    let calls = harness.host_calls();
    assert!(calls.iter().any(|call| call == "visible false"));
    assert!(calls.iter().any(|call| call == "visible true"));
}

#[gpui::test]
fn the_sheet_offers_six_things_and_links_to_settings(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.click("copilot-settings");
    for selector in [
        "copilot-answer-mode-auto",
        "copilot-goal",
        "copilot-mode-0",
        "copilot-language-auto",
        "copilot-open-knowledge",
        "copilot-more-settings",
    ] {
        assert!(harness.has(selector), "{selector}");
    }
    // The rest lives in the main window's Settings and was never drawn here.
    for selector in [
        "copilot-provider-0",
        "copilot-web",
        "copilot-hidden",
        "copilot-brain-0",
        "copilot-translate-off",
        "copilot-profile",
        "copilot-user-name",
        "copilot-webhook",
        "copilot-rewrite-engine-0",
    ] {
        assert!(!harness.has(selector), "{selector}");
    }
    harness.click("copilot-mode-1");
    assert!(matches!(
        harness.actions().last(),
        Some(CopilotAction::UpdateSettings(settings)) if settings.mode == CopilotMode::ALL[1]
    ));
    harness.click("copilot-goal");
    harness.cx.simulate_input("Book a pilot");
    harness.cx.run_until_parked();
    harness.click("copilot-save-settings");
    assert!(matches!(
        harness.actions().last(),
        Some(CopilotAction::UpdateSettings(settings)) if settings.meeting_goal == "Book a pilot"
    ));
    harness.reveal_setting("copilot-more-settings");
    harness.click("copilot-more-settings");
    assert_eq!(
        harness.actions().last(),
        Some(&CopilotAction::OpenUrl(COPILOT_SETTINGS_LINK.to_owned()))
    );
}

#[gpui::test]
fn the_sheet_chooses_when_to_answer_and_the_bar_shows_on_demand(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    assert!(!harness.has("copilot-assist-on-demand"));
    harness.click("copilot-panel");
    harness.click("copilot-settings");
    // The choice leads the sheet, ahead of the meeting goal.
    assert!(harness.bounds("copilot-answer-mode-ask").top() < harness.bounds("copilot-goal").top());
    assert!(harness.has("copilot-answer-mode-auto-selected"));
    harness.click("copilot-answer-mode-ask");
    assert!(matches!(
        harness.actions().last(),
        Some(CopilotAction::UpdateSettings(settings)) if !settings.auto_answer
    ));
    assert!(harness.has("copilot-answer-mode-ask-selected"));
    // The orb on the bar is marked as the way to get a line.
    assert!(harness.has("copilot-assist-on-demand"));
    harness.click("copilot-answer-mode-auto");
    assert!(matches!(
        harness.actions().last(),
        Some(CopilotAction::UpdateSettings(settings)) if settings.auto_answer
    ));
}

#[gpui::test]
fn a_transcription_problem_shows_on_the_bar(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    assert!(!harness.has("copilot-problem"));
    harness.send(CopilotEvent::Problem(Some(
        "ChatGPT transcription limit reached. Try again later.".into(),
    )));
    assert!(harness.has("copilot-problem"));
}

#[gpui::test]
fn ending_the_session_takes_a_confirming_second_click(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-end");
    assert!(harness.actions().is_empty());
    harness.click("copilot-end");
    assert_eq!(harness.actions(), vec![CopilotAction::End]);
    // The bar says at once that the meeting is being saved, rather than
    // leaving the user to wonder whether the click took.
    assert!(harness.has("copilot-writing-notes"));
    assert!(
        !harness
            .host_calls()
            .iter()
            .any(|call| call == "visible false")
    );
    // It leaves once the meeting is open on the Meetings page.
    harness.send(CopilotEvent::NotesOpened);
    assert_eq!(harness.host_calls().last().unwrap(), "visible false");
}

#[gpui::test]
fn turning_off_screen_share_hiding_updates_the_host(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    // The switch is in the main window's Settings; the copilot hears of it
    // as new settings.
    harness.send(CopilotEvent::Settings(Box::new(CopilotSettings {
        onboarded: true,
        hide_from_screen_share: false,
        ..CopilotSettings::default()
    })));
    assert!(
        harness
            .host_calls()
            .iter()
            .any(|call| call == "capture excluded false")
    );
}

#[gpui::test]
fn words_heard_so_far_show_until_the_final_line_replaces_them(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness
        .view
        .update(harness.cx, |view, cx| view.show_transcript(cx));
    harness.send(CopilotEvent::PartialTranscript {
        speaker: Speaker::Them,
        text: "So what does pricing look".into(),
    });
    assert!(harness.has("copilot-partial-them"));
    assert!(!harness.has("copilot-partial-me"));
    harness.send(CopilotEvent::Transcript(them(
        1,
        0,
        "So what does pricing look like?",
        0,
    )));
    assert!(!harness.has("copilot-partial-them"));
}

#[gpui::test]
fn a_meeting_ended_by_hand_says_its_notes_are_ready_on_the_bar_alone(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::NotesSaved {
        path: "C:/notes/meeting.md".into(),
        summary: Some("Agreed on a pilot.".into()),
        follow_up: Some("Subject: Pilot\n\nHi Sam,".into()),
        quiet: true,
    });
    assert!(harness.has("copilot-notes-ready"));
    assert!(!harness.has("copilot-wrap-up"), "nothing covers the screen");
    harness.click("copilot-notes-ready-email");
    harness.click("copilot-notes-ready-open");
    // Headless debug bounds can outlive their frame, so check what
    // replaced the bar instead of its absence.
    assert!(harness.has("copilot-wrap-up"));
    assert!(harness.has("copilot-bar"));
    assert_eq!(
        harness.actions(),
        vec![CopilotAction::DraftEmail, CopilotAction::KeepOpen]
    );
}

fn hear(harness: &mut Harness, speaker: Speaker, text: &str) {
    harness.send(CopilotEvent::PartialTranscript {
        speaker,
        text: text.into(),
    });
}

#[gpui::test]
fn a_line_to_say_goes_on_the_bar_and_follows_the_users_words(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    ask_for_a_line(&mut harness, 7);
    assert!(harness.has("copilot-prompter"));
    assert!(!harness.has("copilot-ask"), "the panel stays closed");
    // Two lines of text, and clicks beside them pass through.
    assert_eq!(last_resize_height(&harness), 108.0);
    let first = harness.prompted();
    assert_eq!(
        first.as_deref(),
        Some("It's $49 a seat on the growth plan,")
    );
    hear(
        &mut harness,
        Speaker::Me,
        "It's $49 a seat on the growth plan",
    );
    assert_eq!(
        harness.prompted().as_deref(),
        Some("and the first month is free.")
    );
}

#[gpui::test]
fn pressing_the_shortcut_again_shows_everything_until_they_say_more(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::AssistPressed);
    assert_eq!(harness.actions(), vec![CopilotAction::Assist]);
    harness.send(started(7, true, false));
    harness.send(CopilotEvent::AssistPressed);
    assert!(!harness.has("copilot-ask"), "nothing is written yet");
    write_line(&mut harness, 7);
    after_a_moment();
    harness.send(CopilotEvent::AssistPressed);
    assert!(harness.has("copilot-ask"));
    assert!(harness.has("copilot-answer-grounding"));
    assert_eq!(harness.actions().len(), 1, "nothing new was asked");

    // From the panel, the shortcut asks for a line, which closes the panel.
    harness.send(CopilotEvent::AssistPressed);
    ask_for_a_line(&mut harness, 8);
    assert_eq!(harness.actions().len(), 2);
    assert_eq!(last_resize_height(&harness), 108.0);

    // Once they have said more, the line on the bar is out of date.
    after_a_moment();
    hear(
        &mut harness,
        Speaker::Them,
        "And what happens if we need to leave early?",
    );
    harness.send(CopilotEvent::AssistPressed);
    assert_eq!(harness.actions().len(), 3);
}

/// Long enough that a press is about the line showing.
fn after_a_moment() {
    std::thread::sleep(std::time::Duration::from_millis(850));
}

#[gpui::test]
fn the_shortcut_asks_again_after_a_failure(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(started(7, true, false));
    harness.send(CopilotEvent::AnswerStatus {
        id: 7,
        status: AnswerStatus::Failed("No connection".into()),
    });
    after_a_moment();
    harness.send(CopilotEvent::AssistPressed);
    assert_eq!(harness.actions(), vec![CopilotAction::Assist]);
}

#[gpui::test]
fn the_bar_closes_to_its_controls_width(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    let controls = harness.last_shape()[0].width;
    ask_for_a_line(&mut harness, 7);
    assert_eq!(harness.last_shape()[0].width, 692.0);
    harness.click("copilot-dismiss");
    std::thread::sleep(std::time::Duration::from_millis(120));
    harness.cx.update(|window, _| window.refresh());
    harness.cx.run_until_parked();
    let closing = harness.last_shape()[0].width;
    assert!(closing < controls + 40.0, "{closing} toward {controls}");
}

#[gpui::test]
fn answers_to_read_open_the_panel(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    ask_for_a_line(&mut harness, 7);
    harness.send(started(8, false, false));
    assert!(harness.has("copilot-ask"));
    assert_eq!(last_resize_height(&harness), FULL_HEIGHT);
}

#[gpui::test]
fn an_answer_with_no_line_written_to_be_said_opens_the_panel_only_when_asked_for(
    cx: &mut TestAppContext,
) {
    let mut harness = Harness::open(cx);
    harness.send(started(7, true, false));
    assert!(!harness.has("copilot-ask"));
    harness.send(CopilotEvent::AnswerDelta {
        id: 7,
        text: "| Plan | Price |".into(),
    });
    assert!(harness.has("copilot-ask"));

    // One nobody asked for never opens the panel.
    let mut harness = Harness::open(cx);
    harness.send(started(8, true, true));
    harness.send(CopilotEvent::AnswerDelta {
        id: 8,
        text: "| Plan | Price |".into(),
    });
    assert_eq!(harness.last_shape().len(), 1);
    assert_eq!(harness.prompted(), None);
}

#[gpui::test]
fn a_line_with_no_quick_draft_is_the_answers_opening_paragraph(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(started(7, true, false));
    harness.send(CopilotEvent::AnswerDelta {
        id: 7,
        text: "It's forty-nine a seat.\n\n- Growth plan\n- First month free".into(),
    });
    harness.let_the_bar_settle();
    assert_eq!(
        harness.prompted().as_deref(),
        Some("It's forty-nine a seat.")
    );
    assert_eq!(harness.last_shape().len(), 1, "the panel stays closed");
}

#[gpui::test]
fn a_newer_answer_replaces_the_line_only_once_it_has_one(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    ask_for_a_line(&mut harness, 7);
    harness.send(started(8, true, true));
    assert_eq!(
        harness.prompted().as_deref(),
        Some("It's $49 a seat on the growth plan,")
    );
    harness.send(CopilotEvent::InstantDelta {
        id: 8,
        text: "Yes, you can leave any time.".into(),
    });
    assert_eq!(
        harness.prompted().as_deref(),
        Some("Yes, you can leave any time.")
    );
}

#[gpui::test]
fn a_correction_comes_back_for_a_line_already_said(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    ask_for_a_line(&mut harness, 7);
    harness.click("copilot-dismiss");
    assert!(harness.prompted().is_none());
    harness.send(CopilotEvent::AnswerDelta {
        id: 7,
        text: "Correction: It's $59 a seat since October.".into(),
    });
    assert!(harness.prompted().is_none(), "not word by word");
    harness.send(CopilotEvent::AnswerStatus {
        id: 7,
        status: AnswerStatus::Done,
    });
    assert_eq!(
        harness.prompted().as_deref(),
        Some("It's $59 a seat since October.")
    );
}

#[gpui::test]
fn an_automatic_answer_joins_the_panel_the_user_is_reading(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(started(7, true, true));
    assert!(harness.has("copilot-ask"));
    assert!(harness.prompted().is_none());
}

#[gpui::test]
fn insights_wait_in_the_panel_without_opening_it(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Pricing".into(),
        ..CopilotInsights::default()
    }));
    assert!(!harness.has("copilot-insights"));
    harness.click("copilot-panel");
    assert!(harness.has("copilot-insights"));
}

#[gpui::test]
fn an_alert_waits_for_the_line_and_then_shows_on_the_bar(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    ask_for_a_line(&mut harness, 7);
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Contradiction,
        text: "You said $39; your pricing sheet says $49.".into(),
        context: String::new(),
    }));
    assert_eq!(harness.hinted(), None, "the user is mid-sentence");
    harness.click("copilot-dismiss");
    harness.let_the_bar_settle();
    let hint = harness.hinted().expect("the alert takes the free bar");
    assert_eq!(hint.kind, HintKind::Alert);
    assert_eq!(hint.label, "Check what you said");
    assert_eq!(hint.text, "You said $39; your pricing sheet says $49.");
    assert!(harness.has("copilot-hint"));
    assert_eq!(harness.last_shape().len(), 1, "the panel stays closed");
    harness.click("copilot-hint-dismiss");
    assert_eq!(harness.hinted(), None);

    // Asking for a line answers the alert showing, which does not come back.
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Mention,
        text: "James, what do you think?".into(),
        context: String::new(),
    }));
    assert_eq!(
        harness.hinted().map(|hint| hint.label).as_deref(),
        Some("They said your name")
    );
    ask_for_a_line(&mut harness, 8);
    harness.click("copilot-dismiss");
    harness.let_the_bar_settle();
    assert_eq!(harness.hinted(), None);
    assert_eq!(harness.last_shape().len(), 1);
}

#[gpui::test]
fn the_end_of_the_meeting_takes_an_alert_off_the_bar(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Mention,
        text: "James, what do you think?".into(),
        context: String::new(),
    }));
    assert!(harness.hinted().is_some());
    harness.send(CopilotEvent::Ending);
    assert_eq!(harness.hinted(), None);
    assert!(harness.has("copilot-writing-notes"));
    assert_eq!(harness.last_shape().len(), 1);
}

#[gpui::test]
fn an_alert_keeps_the_bar_when_a_hint_arrives(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Mention,
        text: "James, what do you think?".into(),
        context: String::new(),
    }));
    harness.send(hint(HintKind::Term, "SLA", "the uptime they guarantee"));
    assert_eq!(
        harness.hinted().map(|hint| hint.kind),
        Some(HintKind::Alert)
    );
    // Once the alert is put away, hints show again.
    harness.click("copilot-hint-dismiss");
    harness.send(hint(HintKind::Term, "SLA", "the uptime they guarantee"));
    assert_eq!(harness.hinted().map(|hint| hint.kind), Some(HintKind::Term));
}

#[gpui::test]
fn hearing_your_name_raises_an_alert_you_can_answer_from(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Mention,
        text: "James, can you speak to the renewal numbers?".into(),
        context: "Them: Churn went up two points.".into(),
    }));
    // On the bar it is one line, and the shortcut's button asks what to say.
    assert!(harness.has("copilot-hint"));
    assert_eq!(harness.last_shape().len(), 1);
    harness.click("copilot-hint-say");
    assert_eq!(harness.actions(), vec![CopilotAction::Assist]);

    // A panel the user has open shows an alert in full, with what was said
    // just before and its own way to answer.
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Mention,
        text: "James, can you speak to the renewal numbers?".into(),
        context: "Them: Churn went up two points.".into(),
    }));
    assert_eq!(harness.hinted(), None);
    assert!(harness.has("copilot-alert"));
    harness.click("copilot-alert-answer");
    assert_eq!(
        harness.actions(),
        vec![CopilotAction::AnswerQuestion(
            "James, can you speak to the renewal numbers?".into()
        )]
    );
    // A contradiction has nothing to answer, only to dismiss.
    harness.send(CopilotEvent::Alert(CopilotAlert {
        kind: AlertKind::Contradiction,
        text: "You said $39; your pricing sheet says $49.".into(),
        context: String::new(),
    }));
    assert!(harness.has("copilot-alert"));
    harness.click("copilot-alert-dismiss");
    assert_eq!(harness.actions().len(), 1, "dismissing asks for nothing");
}

fn hint(kind: HintKind, label: &str, text: &str) -> CopilotEvent {
    CopilotEvent::Hint(CopilotHint {
        kind,
        label: label.into(),
        text: text.into(),
        grounding: (kind == HintKind::Fact).then_some(Grounding::Mine),
    })
}

#[gpui::test]
fn a_hint_shows_its_time_left_and_can_be_read_again_in_the_panel(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(hint(
        HintKind::Term,
        "SLA",
        "the uptime they guarantee, with penalties",
    ));
    // It leaves by itself, and shows how long it has.
    assert!(harness.has("copilot-hint-time"));
    // Reading it holds it: the mouse on the hint keeps it there.
    let on_hint = harness.bounds("copilot-hint-text").center();
    harness
        .cx
        .simulate_mouse_move(on_hint, None::<MouseButton>, Modifiers::none());
    harness.cx.run_until_parked();
    assert!(harness.hinted().is_some());
    harness.click("copilot-hint-dismiss");
    assert_eq!(harness.hinted(), None);
    // One that was missed is still in the panel, with the ones before it.
    harness.send(hint(
        HintKind::Term,
        "SSO",
        "one company login for every app",
    ));
    harness.click("copilot-hint-dismiss");
    harness.click("copilot-panel");
    assert!(harness.has("copilot-hints"));
    assert!(!harness.has("copilot-empty"));
}

#[gpui::test]
fn a_hint_is_one_line_on_the_bar_that_never_opens_the_panel(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(hint(
        HintKind::Term,
        "SLA",
        "the uptime they guarantee, with penalties",
    ));
    assert!(harness.has("copilot-hint"));
    assert!(harness.has("copilot-hint-label"));
    assert!(harness.has("copilot-hint-text"));
    // The bar stays a pill: no taller than its controls, and nothing under it.
    let shape = harness.last_shape();
    assert_eq!(shape.len(), 1);
    assert_eq!(shape[0].height, 38.0);
    assert_eq!(harness.host_calls().last().unwrap(), "resize 720x78");
    assert!(harness.actions().is_empty());
    harness.click("copilot-hint-dismiss");
    assert_eq!(harness.hinted(), None);
    assert!(harness.has("copilot-assist"));

    // A fact carries a mark for where it comes from, and a newer hint
    // replaces the one showing.
    harness.send(hint(HintKind::Fact, "", "Growth plan is $49 per seat"));
    assert!(harness.has("copilot-hint-source"));
    harness.send(hint(HintKind::Point, "", "Cheaper under 20 staff"));
    assert_eq!(
        harness.hinted().map(|hint| hint.text).as_deref(),
        Some("Cheaper under 20 staff")
    );
}

#[gpui::test]
fn the_shortcut_turns_a_point_into_the_line_to_say(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(hint(HintKind::Point, "", "Cheaper under 20 staff"));
    harness.click("copilot-hint-say");
    assert_eq!(harness.actions(), vec![CopilotAction::Assist]);
    ask_for_a_line(&mut harness, 3);
    // The line takes the bar; the point it came from is gone.
    assert_eq!(harness.hinted(), None);
    assert_eq!(
        harness.prompted().as_deref(),
        Some("It's $49 a seat on the growth plan,")
    );
    // The shortcut itself asks the same way.
    let mut harness = Harness::open(cx);
    harness.send(hint(HintKind::Point, "", "Cheaper under 20 staff"));
    harness.send(CopilotEvent::AssistPressed);
    assert_eq!(harness.actions(), vec![CopilotAction::Assist]);
}

#[gpui::test]
fn a_hint_never_covers_a_line_being_said_or_something_being_read(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    ask_for_a_line(&mut harness, 7);
    harness.send(hint(HintKind::Term, "SLA", "the uptime they guarantee"));
    assert_eq!(harness.hinted(), None);
    assert!(harness.prompted().is_some());

    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(hint(HintKind::Term, "SLA", "the uptime they guarantee"));
    assert_eq!(harness.hinted(), None);
    // Opening the panel puts away a hint that was showing.
    harness.click("copilot-panel");
    harness.send(hint(HintKind::Term, "SLA", "the uptime they guarantee"));
    assert!(harness.hinted().is_some());
    harness.click("copilot-hint-dismiss");
    harness.send(hint(HintKind::Term, "DOOH", "ads on public screens"));
    harness.click("copilot-hint-dismiss");
    assert_eq!(harness.hinted(), None);
}

#[gpui::test]
fn the_live_panel_shows_the_brief_and_keeps_no_task_list(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click("copilot-panel");
    harness.send(CopilotEvent::Checklist(vec![
        ChecklistItem {
            label: "Budget".into(),
            done: true,
        },
        ChecklistItem {
            label: "Next step agreed".into(),
            done: false,
        },
    ]));
    harness.send(CopilotEvent::Brief(
        "**Last time with Sam Lee** \u{00b7} 2026-11-03 \u{00b7} Pricing review".into(),
    ));
    harness.send(CopilotEvent::Promises(vec![
        "Send the pricing sheet by Friday".into(),
    ]));
    harness.send(CopilotEvent::Insights(CopilotInsights {
        topic: "Pricing".into(),
        summary: vec!["Discussing seats".into()],
        suggestions: vec!["Ask about budget".into()],
        ..CopilotInsights::default()
    }));
    // What was promised and what is left to cover go with the meeting to
    // where its follow-through is tracked; the panel does not list them.
    assert!(!harness.has("copilot-checklist"));
    assert!(!harness.has("copilot-promises"));
    assert!(harness.has("copilot-insights"));
    assert!(harness.has("copilot-brief"));
    harness.click("copilot-brief-close");
}

#[gpui::test]
fn typed_notes_and_translations_show_in_the_transcript(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness
        .view
        .update(harness.cx, |view, cx| view.show_transcript(cx));
    harness.send(CopilotEvent::Transcript(them(
        1,
        0,
        "Bonjour, comment allez-vous",
        1_000,
    )));
    assert!(!harness.has("copilot-translation"));
    harness.send(CopilotEvent::Translation {
        line: 1,
        text: "Hello, how are you?".into(),
    });
    harness.send(CopilotEvent::Note {
        at_ms: 4_000,
        text: "they renew in March".into(),
    });
    assert!(harness.has("copilot-translation"));
    assert!(harness.has("copilot-note"));
}

fn prepared_plan() -> Box<MeetingPlan> {
    let question = |label: &str, ask: &str| PlannedQuestion {
        label: label.into(),
        ask: ask.into(),
        ..PlannedQuestion::default()
    };
    let mut plan = MeetingPlan {
        id: "a".into(),
        title: "Vanta call".into(),
        questions: vec![
            question("Real cost", "What would we pay, all in, for two years?"),
            question("Exit", "What do we keep if we leave?"),
        ],
        ..MeetingPlan::default()
    };
    plan.questions[0].state = PlannedState::Partial;
    plan.questions[0].learned = "Year one is $12,000".into();
    plan.questions[0].missing = "the price in year two".into();
    Box::new(plan)
}

fn plan_prompt(id: u64, line: &str, requested: bool) -> CopilotEvent {
    CopilotEvent::PlanPrompt {
        id,
        label: "Real cost".into(),
        follow_up: true,
        line: line.into(),
        requested,
    }
}

#[gpui::test]
fn a_prepared_question_goes_on_the_bar_and_leaves_no_answer_behind(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    assert!(!harness.has("copilot-plan-progress"));
    harness.send(CopilotEvent::Plan(Some(prepared_plan())));
    assert!(harness.has("copilot-plan-progress"));
    harness.send(plan_prompt(1, "And what does year two look like?", false));
    assert_eq!(
        harness.prompted().as_deref(),
        Some("And what does year two look like?")
    );
    assert!(harness.has("copilot-planned-mark"));
    assert!(!harness.has("copilot-plan"), "the panel stays closed");
    harness.let_the_bar_settle();
    harness.click("copilot-dismiss");
    assert_eq!(harness.prompted(), None);
    let answers = harness
        .view
        .read_with(harness.cx, |view, _| view.answers_shown());
    assert_eq!(answers, 0);
}

#[gpui::test]
fn a_prepared_question_never_takes_over_what_is_being_read_or_said(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.send(CopilotEvent::Plan(Some(prepared_plan())));
    harness.send(plan_prompt(1, "First question to say out loud?", true));
    harness.send(plan_prompt(2, "Second question?", false));
    assert_eq!(
        harness.prompted().as_deref(),
        Some("First question to say out loud?")
    );
    harness.let_the_bar_settle();
    harness.click("copilot-dismiss");
    harness.let_the_bar_settle();
    // With the panel open the suggestion joins the questions there.
    harness.click("copilot-plan-progress");
    harness.send(plan_prompt(3, "Third question?", false));
    assert!(harness.has("copilot-plan"));
    assert!(harness.has("copilot-plan-next"));
    assert_eq!(harness.prompted(), None);
    // Things moved on: the suggestion goes with the next reading.
    harness.send(CopilotEvent::Plan(Some(prepared_plan())));
    let next = harness
        .view
        .read_with(harness.cx, |view, _| view.suggested_question());
    assert_eq!(next, None);
    // One the user picks shows whatever is open.
    harness.send(plan_prompt(4, "Picked question?", true));
    assert_eq!(harness.prompted().as_deref(), Some("Picked question?"));
}

#[gpui::test]
fn prepared_questions_are_asked_and_ticked_from_the_panel(cx: &mut TestAppContext) {
    let mut harness = Harness::open_with(cx, CopilotSettings::default());
    harness.send(CopilotEvent::Plan(Some(prepared_plan())));
    harness.click("copilot-plan-progress");
    harness.click("copilot-plan-ask-1");
    harness.click("copilot-plan-tick-0");
    assert_eq!(
        harness.actions(),
        [
            CopilotAction::AskPlanned(1),
            CopilotAction::TickPlanned {
                index: 0,
                done: true
            }
        ]
    );
}
