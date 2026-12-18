use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdictate_core::{
    AnswerStatus, BrainSource, CopilotAction, CopilotEvent, CopilotInsights, CopilotProvider,
    CopilotSettings, HINT_GUIDANCE, HintKind, INSTANT_GUIDANCE, QuickAction, READ_INSTANT_GUIDANCE,
    RewriteEngine, RewriteStyle, Situation, Speaker, TranscriptLine, turn_judge_system_prompt,
};

use crate::copilot::knowledge::Knowledge;
use crate::copilot::providers::{AnswerProvider, AnswerRequest};
use crate::copilot::reveal::RevealGate;
use crate::copilot::stream::StreamEvent;

use super::super::answers::{ActiveAnswer, AnswerKind, MAX_BACKGROUND_ANSWERS};
use super::super::insights::ANTHROPIC_CACHE_KEEPALIVE;
use super::super::{EngineMsg, HotkeyCommand};
use super::{
    Harness, after_a_pause, answers_started, drain, harness, hints_shown, read_hint,
    wait_for_requests,
};

#[test]
fn a_rejected_answer_model_is_replaced_by_the_one_that_worked() {
    let mut settings = CopilotSettings::default();
    settings.set_answer_model("test-adopt-rejected");
    let (mut engine, _incoming, events, _requests, _directory) = harness(settings);
    crate::copilot::providers::remember_replacements(
        &["test-adopt-rejected".to_owned()],
        "test-adopt-working",
    );
    engine.adopt_working_models();
    assert_eq!(engine.settings.answer_model(), "test-adopt-working");
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Notice(notice) if notice.contains("test-adopt-working")
    )));
}

#[test]
fn an_answer_on_screen_keeps_streaming_below_a_new_one() {
    let (mut engine, incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    let ui = Arc::clone(&engine.ui);
    let active = |id: u64, gate: RevealGate| ActiveAnswer {
        id,
        cancel: Arc::new(AtomicBool::new(false)),
        gate: Arc::new(gate),
    };
    // An answer the user is reading is kept while the next one starts.
    engine.active_answer = Some(active(7, RevealGate::shown(Arc::clone(&ui))));
    assert!(engine.may_auto_answer("What does onboarding include?"));
    engine.handle_action(CopilotAction::Ask("And what about onboarding?".into()));
    assert_eq!(engine.background.len(), 1);
    assert_eq!(engine.background[0].id, 7);
    assert!(!engine.background[0].cancel.load(Ordering::Relaxed));
    // A draft nobody saw is dropped instead.
    engine.cancel_answer();
    engine.active_answer = Some(active(8, RevealGate::hidden(Arc::clone(&ui))));
    engine.supersede_answer();
    assert_eq!(engine.background.len(), 1);
    assert!(engine.discarded.contains(&8));
    // Only so many keep streaming at once: the oldest stops.
    for id in 9..12 {
        engine.active_answer = Some(active(id, RevealGate::shown(Arc::clone(&ui))));
        engine.supersede_answer();
    }
    assert_eq!(engine.background.len(), MAX_BACKGROUND_ANSWERS);
    assert!(engine.background.iter().all(|answer| answer.id != 7));
    engine.background.clear();
    drain(&mut engine, &incoming);
}

#[test]
fn a_typed_note_is_kept_for_the_notes_and_not_answered() {
    let (mut engine, _incoming, events, requests, _directory) = harness(CopilotSettings::default());
    engine.handle_action(CopilotAction::Ask("note: they renew in March".into()));
    assert!(engine.active_answer.is_none());
    assert!(requests.lock().unwrap().is_empty());
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Note { text, .. } if text == "they renew in March"
    )));
    engine.publish(TranscriptLine {
        id: 1,
        speaker: Speaker::Them,
        text: "Hello there".into(),
        at_ms: 0,
        voice: None,
    });
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(notes.contains("## Your notes"));
    assert!(notes.contains("they renew in March"));
}

#[test]
fn catching_up_asks_the_quickest_model_once() {
    let (mut engine, incoming, _events, requests, _directory) = harness(CopilotSettings::default());
    engine.handle(EngineMsg::Hotkey(HotkeyCommand::CatchUp));
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "no separate draft");
    assert_eq!(
        requests[0].model,
        CopilotSettings::default().provider.default_fast_model()
    );
    assert!(!requests[0].web_search);
    assert!(requests[0].user.contains("two minutes"));
}

#[test]
fn cancelling_an_unfinished_instant_draft_never_starts_research() {
    struct HeldDraft {
        started: mpsc::Sender<()>,
        finish: Arc<Mutex<Receiver<()>>>,
    }
    impl AnswerProvider for HeldDraft {
        fn stream(
            &self,
            _: &AnswerRequest,
            _: &AtomicBool,
            sink: &mut dyn FnMut(StreamEvent),
        ) -> Result<(), String> {
            self.started.send(()).unwrap();
            self.finish
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            sink(StreamEvent::Text("A late draft.".into()));
            Ok(())
        }
    }
    let (mut engine, incoming, _events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let (started, waiting) = mpsc::channel();
    let (finish, held) = mpsc::channel();
    let held = Arc::new(Mutex::new(held));
    engine.services.providers = Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(HeldDraft {
            started: started.clone(),
            finish: Arc::clone(&held),
        }))
    });
    engine.answer(AnswerKind::Typed("What is the price?".into()));
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    engine.cancel_answer();
    // The answer worker must finish while the instant provider is still
    // blocked, not wait eight seconds and then send a researched request.
    let message = incoming.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(&message, EngineMsg::AnswerFinished { text, .. } if text.is_empty()));
    engine.handle(message);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(engine.answers.is_empty());
    finish.send(()).unwrap();
}

#[test]
fn automatic_answers_pause_while_the_user_watches_a_recording() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.apply_insights(Ok(Some(CopilotInsights {
        topic: "Scaling a service business".into(),
        situation: Situation::Media,
        ..CopilotInsights::default()
    })));
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("How do these numbers get pulled out of thin air?".into()),
    );
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 0);
    assert!(requests.lock().unwrap().is_empty(), "nothing is judged");
    // Back in a conversation, questions are judged again.
    engine.apply_insights(Ok(Some(CopilotInsights {
        situation: Situation::Conversation,
        ..CopilotInsights::default()
    })));
    engine.handle_transcribed(
        Speaker::Them,
        4_000,
        6_000,
        Ok("What does pricing look like for a team of ten?".into()),
    );
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 1);
}

#[test]
fn detected_insight_questions_are_offered_but_not_answered() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings::default());
    engine.apply_insights(Ok(Some(CopilotInsights {
        topic: "Sales cadence".into(),
        summary: vec!["Advice on daily check-ins".into()],
        question: Some("Instead of weekly, meet with them every single day".into()),
        suggestions: Vec::new(),
        situation: Situation::Unclear,
        ..CopilotInsights::default()
    })));
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 0);
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Insights(insights) if insights.question.is_some()
    )));
}

#[test]
fn selected_brains_reach_both_answer_lanes_alongside_local_documents() {
    let (mut engine, incoming, _events, requests, directory) = harness(CopilotSettings {
        brain_source: BrainSource::PersonalHq,
        ..CopilotSettings::default()
    });
    let folder = directory.path().join("knowledge");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("old.md"), "LEGACY_DOCUMENT_MARKER").unwrap();
    engine.knowledge = Arc::new(Knowledge::load(&folder, None));
    engine.services.brain = Arc::new(|settings, query| {
        assert_eq!(settings.brain_source, BrainSource::PersonalHq);
        assert_eq!(query, "What is the offer?");
        Ok("LIVE_HQ_OFFER_MARKER".into())
    });
    engine.handle_action(CopilotAction::Ask("What is the offer?".into()));
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.user.contains("LIVE_HQ_OFFER_MARKER")
                && request.system.contains("LEGACY_DOCUMENT_MARKER"))
    );
}

#[test]
fn unavailable_brain_is_reported_and_never_presented_as_an_empty_brain() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        brain_source: BrainSource::PersonalHq,
        ..CopilotSettings::default()
    });
    engine.services.brain = Arc::new(|_, _| Err("Personal HQ is offline".into()));
    engine.handle_action(CopilotAction::Ask("What do we charge?".into()));
    drain(&mut engine, &incoming);
    assert!(events.lock().unwrap().iter().any(
        |event| matches!(event, CopilotEvent::Notice(message) if message.contains("offline"))
    ));
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.user.contains("brain is unavailable"))
    );
}

/// Instant drafts that start with `draft`, split into small pieces as a
/// stream delivers them; other requests are recorded and answered.
struct Drafting {
    draft: &'static str,
    requests: Arc<Mutex<Vec<AnswerRequest>>>,
}

impl AnswerProvider for Drafting {
    fn stream(
        &self,
        request: &AnswerRequest,
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String> {
        self.requests.lock().unwrap().push(request.clone());
        if request.user.contains(INSTANT_GUIDANCE) {
            for piece in self.draft.as_bytes().chunks(3) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                sink(StreamEvent::Text(
                    String::from_utf8_lossy(piece).into_owned(),
                ));
            }
        } else {
            sink(StreamEvent::Text("Researched.".into()));
        }
        sink(StreamEvent::Done);
        Ok(())
    }
}

fn written_answer_harness(draft: &'static str) -> Harness {
    let harness = harness(CopilotSettings {
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    let (mut engine, incoming, events, requests, directory) = harness;
    let knowledge = directory.path().join("knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    std::fs::write(
        knowledge.join("answers.md"),
        "## \"What does it cost?\"\nAbout $300 a month.\n\n\
## \"We could build this ourselves\"\n(Ask first.)\nSure, you could.\nHow long would it take you?\n",
    )
    .unwrap();
    engine.load_knowledge();
    let loaded = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(loaded);
    let recorded = Arc::clone(&requests);
    engine.services.providers = Arc::new(move |_| {
        Ok(Box::new(Drafting {
            draft,
            requests: Arc::clone(&recorded),
        }) as Box<dyn AnswerProvider>)
    });
    (engine, incoming, events, requests, directory)
}

fn instant_text(events: &Arc<Mutex<Vec<CopilotEvent>>>) -> String {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::InstantDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_written_answer_chosen_by_the_draft_is_shown_word_for_word() {
    let (mut engine, incoming, events, requests, _directory) =
        written_answer_harness("[say: 2]\n[from: mine]");
    engine.answer(AnswerKind::Quick(QuickAction::WhatToSay));
    drain(&mut engine, &incoming);
    assert_eq!(
        instant_text(&events),
        "Sure, you could.\nHow long would it take you?\n[from: mine]"
    );
    let requests = requests.lock().unwrap();
    // Only the draft was asked for: nothing rewords the user's answer.
    assert!(
        requests
            .iter()
            .all(|request| request.user.contains(INSTANT_GUIDANCE))
    );
    assert!(
        requests[0]
            .user
            .contains("2. \"We could build this ourselves\"")
    );
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::AnswerStatus {
            status: AnswerStatus::Done,
            ..
        }
    )));
    assert_eq!(
        engine.answers.last().map(|answer| answer.2.as_str()),
        Some("Sure, you could.\nHow long would it take you?")
    );
}

#[test]
fn a_recap_is_never_replaced_by_a_written_answer() {
    let (mut engine, incoming, events, requests, _directory) = written_answer_harness("[say: 2]");
    engine.answer(AnswerKind::Quick(QuickAction::Recap));
    drain(&mut engine, &incoming);
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.user.contains("I wrote these answers ahead of time"))
    );
    assert!(!instant_text(&events).contains("Sure, you could."));
}

#[test]
fn a_draft_that_writes_its_own_line_loses_none_of_it() {
    let (mut engine, incoming, events, requests, _directory) =
        written_answer_harness("[Their name], that depends.\n[from: none]");
    engine.answer(AnswerKind::Quick(QuickAction::WhatToSay));
    drain(&mut engine, &incoming);
    assert_eq!(
        instant_text(&events),
        "[Their name], that depends.\n[from: none]"
    );
    // The researched answer still follows a draft of its own.
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| !request.user.contains(INSTANT_GUIDANCE))
    );
}

#[test]
fn answers_draw_on_the_users_documents() {
    let (mut engine, incoming, _events, requests, directory) = harness(CopilotSettings::default());
    let knowledge = directory.path().join("knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    std::fs::write(knowledge.join("pricing.md"), "Growth plan: $49 per seat.").unwrap();
    engine.load_knowledge();
    let loaded = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(loaded);
    engine.handle_action(CopilotAction::Ask("What do we charge per seat?".into()));
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|request| {
        request
            .system
            .contains("<my_knowledge>\n[pricing.md]\nGrowth plan: $49 per seat.")
    }));
}

#[test]
fn knowledge_summaries_reach_the_panel() {
    let (mut engine, incoming, events, _requests, directory) = harness(CopilotSettings::default());
    let knowledge = directory.path().join("knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    std::fs::write(knowledge.join("offer.txt"), "Done-for-you outbound.").unwrap();
    std::fs::write(knowledge.join("deck.pdf"), "%PDF").unwrap();
    engine.load_knowledge();
    let loaded = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(loaded);
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Knowledge(summary)
            if summary.documents == 1 && summary.unreadable == ["deck.pdf"]
    )));
}

#[test]
fn judging_and_insights_use_the_quickest_model_whatever_drafts_use() {
    let mut settings = CopilotSettings::default();
    settings.set_fast_model("gpt-6-astra");
    let (mut engine, incoming, _events, requests, _directory) = harness(settings);
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does pricing look like for a team of ten?".into()),
    );
    engine.handle_transcribed(Speaker::Me, 4_000, 5_000, Ok("Happy to explain.".into()));
    engine.tick();
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    let model_for = |marker: &dyn Fn(&AnswerRequest) -> bool| {
        requests
            .iter()
            .find(|request| marker(request))
            .map(|request| request.model.clone())
    };
    assert_eq!(
        model_for(&|request| request.system == turn_judge_system_prompt()).as_deref(),
        Some("gpt-6-luna")
    );
    assert_eq!(
        model_for(&|request| request.system.contains("monitor a live meeting")).as_deref(),
        Some("gpt-6-luna")
    );
    assert_eq!(
        model_for(&|request| request.user.contains(INSTANT_GUIDANCE)).as_deref(),
        Some("gpt-6-astra")
    );
}

#[test]
fn assist_attaches_the_screen_and_typed_questions_use_the_answer_model() {
    let (mut engine, incoming, _events, requests, _directory) = harness(CopilotSettings::default());
    engine.handle_action(CopilotAction::Assist);
    drain(&mut engine, &incoming);
    engine.handle_action(CopilotAction::Ask("Who founded Anthropic?".into()));
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    let researched: Vec<_> = requests
        .iter()
        .filter(|request| {
            !request.user.contains(INSTANT_GUIDANCE)
                && !request.user.contains(READ_INSTANT_GUIDANCE)
        })
        .collect();
    assert_eq!(researched.len(), 2);
    assert!(researched[0].image_jpeg.is_some());
    assert!(
        researched[0]
            .user
            .contains("screenshot of my screen is attached")
    );
    assert!(
        researched[1]
            .user
            .contains("typed privately to you while the call goes on: Who founded Anthropic?")
    );
    assert_eq!(researched[1].model, "gpt-6-sol");
    // The instant draft sees the same screenshot.
    assert!(
        requests
            .iter()
            .filter(|request| request.user.contains(INSTANT_GUIDANCE))
            .all(|request| request.image_jpeg.is_some())
    );
}

#[test]
fn instant_drafts_are_skipped_when_disabled() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        instant_answers: false,
        ..CopilotSettings::default()
    });
    engine.handle_action(CopilotAction::Quick(QuickAction::Recap));
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].user.contains("<draft>"));
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::InstantDelta { .. }))
    );
}

#[test]
fn rewrites_stream_from_the_quickest_model_and_the_kept_line_reaches_the_notes() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(Speaker::Them, 0, 1_000, Ok("What does it cost?".into()));
    engine.answers.push((
        4,
        "What does it cost?".into(),
        "It's $20 per seat.\n\nVolume pricing starts at 150 seats.".into(),
    ));
    engine.handle_action(CopilotAction::Rewrite {
        id: 4,
        style: RewriteStyle::Shorter,
        text: "It's $20 per seat.".into(),
    });
    loop {
        let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
        let rewritten = matches!(message, EngineMsg::Rewritten { id: 4, .. });
        engine.handle(message);
        if rewritten {
            break;
        }
    }
    let request = requests
        .lock()
        .unwrap()
        .iter()
        .find(|request| request.user.contains("<line>"))
        .cloned()
        .unwrap();
    assert_eq!(request.model, "gpt-6-luna");
    assert!(!request.web_search);
    assert!(request.user.contains("<line>\nIt's $20 per seat.\n</line>"));
    assert!(request.user.contains("Them: What does it cost?"));
    assert!(request.user.contains("Volume pricing starts at 150 seats."));
    {
        let events = events.lock().unwrap();
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                CopilotEvent::RewriteDelta { id: 4, text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "Say: **$20** per seat.");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, CopilotEvent::RewriteFinished { id: 4, error: None }))
        );
    }
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(notes.contains("150 seats.\n\n**Said instead:** Say: **$20** per seat."));
    // Going back to the original drops the rewrite from the notes.
    engine.handle_action(CopilotAction::KeepVersion { id: 4, text: None });
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(!notes.contains("Said instead"));
}

#[test]
fn claude_rewrites_through_the_claude_cli_and_falls_back_to_the_quickest_model() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        rewrite_engine: RewriteEngine::ClaudeSonnet,
        ..CopilotSettings::default()
    });
    // Only the ChatGPT route answers here, so Claude fails like a
    // signed-out CLI would.
    let scripted = Arc::clone(&engine.services.providers);
    engine.services.providers = Arc::new(move |settings: &CopilotSettings| {
        if settings.provider == CopilotProvider::ClaudeCode {
            Err("Claude Code is signed out.".to_owned())
        } else {
            scripted(settings)
        }
    });
    engine
        .answers
        .push((2, "Price?".into(), "It's $20 per seat.".into()));
    engine.handle_action(CopilotAction::Rewrite {
        id: 2,
        style: RewriteStyle::Casual,
        text: "It's $20 per seat.".into(),
    });
    loop {
        let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
        let rewritten = matches!(message, EngineMsg::Rewritten { id: 2, .. });
        engine.handle(message);
        if rewritten {
            break;
        }
    }
    let request = requests
        .lock()
        .unwrap()
        .iter()
        .find(|request| request.user.contains("<line>"))
        .cloned()
        .unwrap();
    assert_eq!(request.model, "gpt-6-luna");
    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        CopilotEvent::Notice(notice) if notice.starts_with("Claude is unavailable")
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CopilotEvent::RewriteFinished { id: 2, error: None }))
    );
}

#[test]
fn answers_know_the_user_from_the_start_and_the_lanes_are_primed() {
    let (mut engine, incoming, _events, requests, directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    let documents = directory.path().join("knowledge");
    std::fs::create_dir_all(&documents).unwrap();
    let policy = format!(
        "# Refunds\n\nRefunds within 30 days. {}",
        "Details. ".repeat(600)
    );
    std::fs::write(documents.join("refunds.md"), &policy).unwrap();
    engine.handle(EngineMsg::KnowledgeLoaded {
        knowledge: Arc::new(Knowledge::load(&documents, None)),
        fingerprint: 1,
    });
    wait_for_requests(&requests, 2);
    {
        let requests = requests.lock().unwrap();
        let keys: Vec<&str> = requests
            .iter()
            .map(|request| request.cache_key.as_str())
            .collect();
        assert!(keys.contains(&format!("{}-instant", engine.session_key).as_str()));
        assert!(keys.contains(&engine.session_key.as_str()));
        assert!(
            requests
                .iter()
                .all(|request| request.system.contains("Refunds within 30 days."))
        );
    }
    // A reload with unchanged content does not prime again.
    engine.handle(EngineMsg::KnowledgeLoaded {
        knowledge: Arc::new(Knowledge::load(&documents, None)),
        fingerprint: 2,
    });
    engine.handle_action(CopilotAction::Assist);
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    let answers: Vec<&AnswerRequest> = requests
        .iter()
        .filter(|request| request.user != "Reply with OK.")
        .collect();
    assert!(!answers.is_empty());
    assert!(answers.iter().all(|request| {
        request.system.contains("Refunds within 30 days.")
            && !request.user.contains("Refunds within 30 days.")
    }));
    assert_eq!(requests.len() - answers.len(), 2);
}

#[test]
fn answer_lanes_prime_even_with_a_selected_brain_and_reprime_when_playbook_changes() {
    let (mut engine, _incoming, _events, requests, directory) = harness(CopilotSettings {
        auto_answer: false,
        brain_source: BrainSource::PersonalHq,
        ..CopilotSettings::default()
    });
    let documents = directory.path().join("knowledge");
    std::fs::create_dir_all(&documents).unwrap();
    let v1 = format!("# Playbook\n\nVersion one. {}", "Details. ".repeat(600));
    std::fs::write(documents.join("sales.md"), &v1).unwrap();
    engine.handle(EngineMsg::KnowledgeLoaded {
        knowledge: Arc::new(Knowledge::load(&documents, None)),
        fingerprint: 1,
    });
    wait_for_requests(&requests, 2);
    assert_eq!(requests.lock().unwrap().len(), 2);

    // Editing the playbook mid-call updates the system prompt and primes again.
    let v2 = format!("# Playbook\n\nVersion two. {}", "Details. ".repeat(600));
    std::fs::write(documents.join("sales.md"), &v2).unwrap();
    engine.handle(EngineMsg::KnowledgeLoaded {
        knowledge: Arc::new(Knowledge::load(&documents, None)),
        fingerprint: 2,
    });
    wait_for_requests(&requests, 4);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[2..]
            .iter()
            .all(|request| request.system.contains("Version two."))
    );
}

#[test]
fn ghost_pre_draft_reveals_instantly_on_assist_and_runs_research_only_when_revealed() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("We could probably build this ourselves in three months.".into()),
    );
    // The point to make goes on the bar, and the line behind it is drafted
    // out of sight on the instant lane alone: no answer shows and no
    // researched call starts yet.
    read_hint(&mut engine, &incoming);
    let hints = hints_shown(&events);
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].kind, HintKind::Point);
    assert_eq!(hints[0].text, "Ask what is driving build over buy");
    wait_for_requests(&requests, 2);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(requests.lock().unwrap().len(), 2);
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
    );
    assert!(engine.ghost.is_some());

    // Pressing Ctrl+Enter (Assist) reveals the buffered draft at 0 ms and
    // unlocks the researched lane behind it.
    engine.handle_action(CopilotAction::Assist);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { spoken: true, .. }))
    );
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].user.ends_with(HINT_GUIDANCE));
    // The line makes the point the bar showed.
    assert!(requests[1].user.contains(INSTANT_GUIDANCE));
    assert!(
        requests[1]
            .user
            .contains("The point I want to make is: Ask what is driving build over buy.")
    );
    assert!(!requests[2].user.contains(INSTANT_GUIDANCE));
}

#[test]
fn unrevealed_ghost_pre_draft_never_shows_runs_no_research_and_stays_out_of_notes() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("What does your pricing structure look like?".into()),
    );
    read_hint(&mut engine, &incoming);
    wait_for_requests(&requests, 2);
    assert!(engine.ghost.is_some());
    // The user answers on their own without pressing Ctrl+Enter.
    engine.handle_transcribed(
        Speaker::Me,
        3_000,
        5_000,
        Ok("It's three hundred a month per team.".into()),
    );
    drain(&mut engine, &incoming);
    assert!(engine.ghost.is_none());
    assert_eq!(requests.lock().unwrap().len(), 2);
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
    );
    // The notes keep what the bar showed, and nothing of the unseen line.
    assert_eq!(engine.answers.len(), 1);
    assert_eq!(engine.answers[0].1, "Hint: the point to make");
    assert_eq!(engine.answers[0].2, "Ask what is driving build over buy");
}

#[test]
fn call_state_cue_and_open_checklist_reach_answers_without_changing_system_prompt() {
    let (mut engine, incoming, _events, requests, _directory) = harness(CopilotSettings {
        mode: agentdictate_core::CopilotMode::Sales,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.rebuild_checklist();
    engine.apply_insights(Ok(Some(CopilotInsights {
        topic: "Pilot timing".into(),
        cue: "Dealer exec - buying signal on pilot".into(),
        covered: vec![1],
        ..CopilotInsights::default()
    })));
    engine.handle_action(CopilotAction::Assist);
    drain(&mut engine, &incoming);
    let requests = requests.lock().unwrap();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|request| {
        request
            .user
            .contains("Dealer exec - buying signal on pilot")
            && request.user.contains("Still uncovered: Their problem")
            && !request
                .system
                .contains("Dealer exec - buying signal on pilot")
    }));
}

#[test]
fn anthropic_prompt_cache_keepalive_fires_only_when_active_and_due() {
    let (mut engine, _incoming, _events, requests, directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    let documents = directory.path().join("knowledge");
    std::fs::create_dir_all(&documents).unwrap();
    let playbook = format!("# Playbook\n\nFacts. {}", "Details. ".repeat(600));
    std::fs::write(documents.join("sales.md"), &playbook).unwrap();
    engine.handle(EngineMsg::KnowledgeLoaded {
        knowledge: Arc::new(Knowledge::load(&documents, None)),
        fingerprint: 1,
    });
    wait_for_requests(&requests, 2);
    // Before the keep-warm interval elapses, tick sends nothing.
    engine.maybe_keep_cache_warm();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(requests.lock().unwrap().len(), 2);

    // Once 4m20s have passed during an active call, one keep-warm ping fires.
    engine.last_cache_touch =
        Some(Instant::now() - ANTHROPIC_CACHE_KEEPALIVE - Duration::from_secs(1));
    engine.maybe_keep_cache_warm();
    wait_for_requests(&requests, 3);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].max_output_tokens, 1);
    assert!(requests[2].system.contains("Facts."));
}

#[test]
fn a_term_they_use_is_explained_once_on_the_bar_and_drafts_nothing() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("Our SLA covers ninety-nine point nine percent uptime.".into()),
    );
    read_hint(&mut engine, &incoming);
    let hints = hints_shown(&events);
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].kind, HintKind::Term);
    assert_eq!(hints[0].label, "SLA");
    // What a term means needs no line to say behind it.
    assert!(engine.ghost.is_none());
    assert_eq!(requests.lock().unwrap().len(), 1);
    {
        let requests = requests.lock().unwrap();
        assert!(requests[0].user.ends_with(HINT_GUIDANCE));
        assert!(!requests[0].web_search);
        assert!(requests[0].max_output_tokens <= 100);
    }
    // The same term again is not explained twice, and the model is told
    // what it already showed.
    engine.last_hint_at = None;
    engine.handle_transcribed(
        Speaker::Them,
        30_000,
        32_000,
        Ok("And the SLA has credits if we ever miss it.".into()),
    );
    read_hint(&mut engine, &incoming);
    assert_eq!(hints_shown(&events).len(), 1);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .user
            .contains("never to be repeated or reworded: sla.")
    );
}

#[test]
fn nothing_is_hinted_when_hints_are_off_or_the_engine_is_not_billed_by_use() {
    for settings in [
        CopilotSettings {
            provider: CopilotProvider::AnthropicApi,
            hints: false,
            auto_answer: false,
            live_insights: false,
            ..CopilotSettings::default()
        },
        // The signed-in ChatGPT route has usage limits a hint for every
        // line would run into.
        CopilotSettings {
            auto_answer: false,
            live_insights: false,
            ..CopilotSettings::default()
        },
    ] {
        let (mut engine, incoming, events, requests, _directory) = harness(settings);
        engine.handle_transcribed(
            Speaker::Them,
            0,
            2_000,
            Ok("Our SLA covers ninety-nine point nine percent uptime.".into()),
        );
        drain(&mut engine, &incoming);
        assert!(hints_shown(&events).is_empty());
        assert!(requests.lock().unwrap().is_empty());
    }
}

#[test]
fn a_point_is_not_shown_once_the_user_has_answered() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("What does your pricing structure look like?".into()),
    );
    wait_for_requests(&requests, 1);
    // The user replies before the hint comes back.
    engine.handle_transcribed(
        Speaker::Me,
        3_000,
        5_000,
        Ok("It's three hundred a month per team.".into()),
    );
    read_hint(&mut engine, &incoming);
    drain(&mut engine, &incoming);
    assert!(hints_shown(&events).is_empty());
    assert!(engine.ghost.is_none());
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn a_typed_question_is_answered_to_be_read_not_said() {
    let (mut engine, incoming, events, requests, directory) = harness(CopilotSettings {
        mode: agentdictate_core::CopilotMode::Sales,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    // A written answer is for what they say, never for what the user types.
    let documents = directory.path().join("knowledge");
    std::fs::create_dir_all(&documents).unwrap();
    std::fs::write(
        documents.join("playbook.md"),
        "## \"What is an SLA?\"\nIt's our uptime promise.\n",
    )
    .unwrap();
    engine.handle(EngineMsg::KnowledgeLoaded {
        knowledge: Arc::new(Knowledge::load(&documents, None)),
        fingerprint: 1,
    });
    engine.handle_action(CopilotAction::Ask("what's an SLA".into()));
    drain(&mut engine, &incoming);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { spoken: false, .. }))
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert!(request.user.contains("typed privately to you"));
        assert!(!request.user.contains(INSTANT_GUIDANCE));
        assert!(!request.user.contains("I wrote these answers ahead of time"));
        // The sales note that ends every line with a question for them.
        assert!(!request.user.contains("This is a B2B sales call."));
    }
    assert!(requests[0].user.ends_with(READ_INSTANT_GUIDANCE));
    assert!(
        requests[1]
            .user
            .contains("I'm already reading this quick answer")
    );
}

#[test]
fn a_fact_from_the_brain_reaches_the_bar_and_a_brain_that_fails_costs_only_that() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        brain_source: BrainSource::PersonalHq,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.services.brain = Arc::new(|_, query| {
        assert_eq!(query, "And what do you charge per seat?");
        Ok("<source title=\"Pricing\" revision=4>\nGrowth plan: $49 per seat.\n</source>".into())
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("And what do you charge per seat?".into()),
    );
    read_hint(&mut engine, &incoming);
    let hints = hints_shown(&events);
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].kind, HintKind::Fact);
    assert_eq!(hints[0].text, "Growth plan is $49 per seat");
    assert_eq!(hints[0].grounding, Some(agentdictate_core::Grounding::Mine));
    assert!(
        requests.lock().unwrap()[0]
            .user
            .contains("<source title=\"Pricing\" revision=4>")
    );
    // A fact is not a point: no line is drafted behind it.
    assert!(engine.ghost.is_none());

    engine.services.brain = Arc::new(|_, _| Err("Personal HQ is offline".into()));
    engine.last_hint_at = None;
    engine.handle_transcribed(
        Speaker::Them,
        30_000,
        32_000,
        Ok("Our SLA covers ninety-nine point nine percent uptime.".into()),
    );
    read_hint(&mut engine, &incoming);
    assert_eq!(hints_shown(&events).len(), 2);
    // Only an answer the user asks for reports the brain's failure.
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::Notice(_)))
    );
}

#[test]
fn a_point_waits_for_a_pause_and_a_brain_with_no_pages_adds_nothing() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        brain_source: BrainSource::PersonalHq,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.services.brain = Arc::new(|_, _| {
        Ok("Selected brain: Personal HQ.\nNo matching pages were returned.".into())
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("What does your pricing structure look like?".into()),
    );
    // The user starts answering before the point comes back: it would only
    // pull their eyes off what they are saying.
    engine.me_speaking = true;
    read_hint(&mut engine, &incoming);
    assert!(hints_shown(&events).is_empty());
    assert!(engine.ghost.is_none());
    assert!(engine.answers.is_empty());
    assert!(!requests.lock().unwrap()[0].user.contains("Selected brain"));

    // What a term means still shows while they speak, once, in any wording.
    engine.handle_transcribed(
        Speaker::Them,
        30_000,
        32_000,
        Ok("Our SLA covers ninety-nine point nine percent uptime.".into()),
    );
    read_hint(&mut engine, &incoming);
    assert_eq!(hints_shown(&events).len(), 1);
    assert_eq!(engine.answers[0].1, "Hint: SLA");
}

#[test]
fn only_a_brain_that_answers_at_once_is_read_for_every_line() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings {
        provider: CopilotProvider::AnthropicApi,
        // Reached through a command line: too slow to read for each line.
        brain_source: BrainSource::Leadlord,
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    engine.services.brain = Arc::new(|_, _| panic!("a slow brain is not read for a hint"));
    engine.handle_transcribed(
        Speaker::Them,
        0,
        2_000,
        Ok("Our SLA covers ninety-nine point nine percent uptime.".into()),
    );
    read_hint(&mut engine, &incoming);
    assert_eq!(hints_shown(&events).len(), 1);
}
