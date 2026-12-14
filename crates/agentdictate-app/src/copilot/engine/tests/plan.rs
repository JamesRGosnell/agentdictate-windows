use std::time::{Duration, Instant};

use agentdictate_core::{
    CopilotAction, CopilotEvent, CopilotMode, CopilotSettings, MeetingPlan, PlannedQuestion,
    PlannedState, Speaker, TranscriptLine,
};

use crate::copilot::{plan, store};

use super::super::Engine;
use super::super::plan::PROMPT_QUIET;
use super::{Harness, drain, harness};

fn vendor_plan() -> MeetingPlan {
    let question = |label: &str, ask: &str| PlannedQuestion {
        label: label.into(),
        ask: ask.into(),
        ..PlannedQuestion::default()
    };
    MeetingPlan {
        id: "vanta".into(),
        title: "Vanta call".into(),
        kind: CopilotMode::Vendor,
        background: "You decide whether to buy.".into(),
        questions: vec![
            question("Real cost", "What would we pay, all in, for two years?"),
            question("Exit", "What do we keep if we leave after a year?"),
        ],
        ..MeetingPlan::default()
    }
}

fn prepared() -> Harness {
    let harness = harness(CopilotSettings {
        mode: CopilotMode::Sales,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    plan::save(
        &plan::plan_path(&harness.0.services.settings_path),
        &vendor_plan(),
    )
    .unwrap();
    harness
}

fn say(engine: &mut Engine, id: u64, speaker: Speaker, text: &str) {
    engine.publish(TranscriptLine {
        id,
        speaker,
        text: text.into(),
        at_ms: id * 1_000,
        voice: None,
    });
}

/// A pause in which the next reading may be asked for and shown.
fn pause(engine: &mut Engine) {
    engine.last_speech = Instant::now() - PROMPT_QUIET - Duration::from_millis(1);
    engine.tracker.forget_timing();
}

fn prompts(events: &[CopilotEvent]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::PlanPrompt {
                line, follow_up, ..
            } => Some((line.clone(), *follow_up)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_vague_answer_is_followed_up_and_a_clear_one_moves_on() {
    let (mut engine, incoming, events, _requests, _directory) = prepared();
    engine.load_plan();
    say(
        &mut engine,
        1,
        Speaker::Me,
        "So what does Vanta cost all in?",
    );
    say(
        &mut engine,
        2,
        Speaker::Them,
        "Year one is twelve thousand dollars.",
    );
    pause(&mut engine);
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    let question = &engine.tracker.plan.as_ref().unwrap().questions[0];
    assert_eq!(question.state, PlannedState::Partial);
    assert_eq!(
        prompts(&events.lock().unwrap()),
        [("And what does year two look like?".to_owned(), true)]
    );

    say(
        &mut engine,
        3,
        Speaker::Me,
        "And what does year two look like?",
    );
    say(
        &mut engine,
        4,
        Speaker::Them,
        "Year two goes up to fourteen thousand.",
    );
    pause(&mut engine);
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    let plan = engine.tracker.plan.as_ref().unwrap();
    assert_eq!(plan.progress(), (1, 2));
    assert_eq!(
        prompts(&events.lock().unwrap()).last().unwrap(),
        &("What do we keep if we leave?".to_owned(), false)
    );
    // Progress outlives the process: a reopened copilot carries on.
    let saved = plan::load(&plan::plan_path(&engine.services.settings_path)).unwrap();
    assert_eq!(saved.progress(), (1, 2));
    assert!(saved.used_at.is_some());
}

#[test]
fn a_suggestion_waits_for_quiet_and_dies_when_talk_moves_on() {
    let (mut engine, incoming, events, _requests, _directory) = prepared();
    engine.load_plan();
    say(
        &mut engine,
        1,
        Speaker::Me,
        "Thanks for walking us through Vanta.",
    );
    say(
        &mut engine,
        2,
        Speaker::Them,
        "Year one is twelve thousand dollars.",
    );
    pause(&mut engine);
    engine.me_speaking = true;
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    assert!(
        prompts(&events.lock().unwrap()).is_empty(),
        "not over the user"
    );
    // A short acknowledgement leaves it standing.
    say(&mut engine, 3, Speaker::Me, "Right, okay.");
    engine.me_speaking = false;
    engine.maybe_prompt_plan();
    assert_eq!(prompts(&events.lock().unwrap()).len(), 1);

    // The same gap is not raised twice, and new talk overtakes a suggestion.
    say(
        &mut engine,
        4,
        Speaker::Them,
        "Again, twelve thousand for the first year.",
    );
    pause(&mut engine);
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    assert_eq!(prompts(&events.lock().unwrap()).len(), 1);
}

#[test]
fn the_plans_meeting_type_serves_its_meeting_and_is_never_saved() {
    let (mut engine, incoming, events, _requests, _directory) = prepared();
    engine.load_plan();
    assert_eq!(
        engine.settings.mode,
        CopilotMode::Sales,
        "not yet known to fit"
    );
    say(
        &mut engine,
        1,
        Speaker::Me,
        "Thanks for walking us through Vanta.",
    );
    say(
        &mut engine,
        2,
        Speaker::Them,
        "Year one is twelve thousand dollars.",
    );
    pause(&mut engine);
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    assert_eq!(engine.settings.mode, CopilotMode::Vendor);
    let mut settings = engine.settings.clone();
    settings.meeting_goal = "agree on a next step".into();
    engine.handle_action(CopilotAction::UpdateSettings(Box::new(settings)));
    let saved = store::load(&engine.services.settings_path);
    assert_eq!(saved.mode, CopilotMode::Sales);
    assert_eq!(saved.meeting_goal, "agree on a next step");
    assert_eq!(engine.settings.mode, CopilotMode::Vendor);
    // Picking a type by hand mid-call is kept.
    let mut settings = engine.settings.clone();
    settings.mode = CopilotMode::Negotiation;
    engine.handle_action(CopilotAction::UpdateSettings(Box::new(settings)));
    assert_eq!(
        store::load(&engine.services.settings_path).mode,
        CopilotMode::Negotiation
    );
    drop(events);
}

#[test]
fn another_meeting_neither_prompts_nor_uses_up_the_plan() {
    let (mut engine, incoming, events, requests, _directory) = prepared();
    engine.load_plan();
    say(
        &mut engine,
        1,
        Speaker::Me,
        "Morning, shall we start the standup?",
    );
    say(
        &mut engine,
        2,
        Speaker::Them,
        "Yesterday I fixed the login bug.",
    );
    pause(&mut engine);
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    assert!(prompts(&events.lock().unwrap()).is_empty());
    assert!(matches!(
        events
            .lock()
            .unwrap()
            .iter()
            .rfind(|event| matches!(event, CopilotEvent::Plan(_))),
        Some(CopilotEvent::Plan(None))
    ));
    assert_eq!(engine.settings.mode, CopilotMode::Sales);
    let saved = plan::load(&plan::plan_path(&engine.services.settings_path)).unwrap();
    assert_eq!(saved.used_at, None);
    requests.lock().unwrap().clear();
    engine.handle_action(CopilotAction::Assist);
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.user.contains("<my_plan>"))
    );
}

#[test]
fn the_plan_reaches_answers_and_the_notes() {
    let (mut engine, incoming, _events, requests, _directory) = prepared();
    engine.load_plan();
    say(
        &mut engine,
        1,
        Speaker::Me,
        "Thanks for walking us through Vanta.",
    );
    say(
        &mut engine,
        2,
        Speaker::Them,
        "Year one is twelve thousand dollars.",
    );
    pause(&mut engine);
    engine.maybe_read_plan();
    drain(&mut engine, &incoming);
    requests.lock().unwrap().clear();
    engine.handle_action(CopilotAction::Assist);
    drain(&mut engine, &incoming);
    assert!(requests.lock().unwrap().iter().any(|request| {
        request.user.contains("<my_plan>") && request.user.contains("Still unclear: Year two price")
    }));
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(notes.contains("**Real cost**: Year one is $12,000 Still unclear: Year two price"));
    assert!(notes.contains("**Exit**: Not answered."));
}

#[test]
fn the_user_picks_and_ticks_questions_and_the_window_can_clear_them() {
    let (mut engine, _incoming, events, _requests, _directory) = prepared();
    engine.load_plan();
    engine.handle_action(CopilotAction::AskPlanned(1));
    engine.handle_action(CopilotAction::AskPlanned(9));
    assert_eq!(
        prompts(&events.lock().unwrap()),
        [(
            "What do we keep if we leave after a year?".to_owned(),
            false
        )]
    );
    engine.handle_action(CopilotAction::TickPlanned {
        index: 1,
        done: true,
    });
    let path = plan::plan_path(&engine.services.settings_path);
    assert_eq!(plan::load(&path).unwrap().progress(), (1, 2));
    plan::clear(&path).unwrap();
    // Progress on a plan that was cleared does not bring it back.
    engine.handle_action(CopilotAction::TickPlanned {
        index: 0,
        done: true,
    });
    assert!(plan::load(&path).is_none());
    engine.load_plan();
    assert!(engine.tracker.plan.is_none());
}
