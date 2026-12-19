use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdictate_core::{
    AlertKind, CallView, CopilotAction, CopilotAlert, CopilotEvent, CopilotInsights,
    CopilotProvider, CopilotSettings, Speaker, TranscriptLine, call_view_system_prompt,
};

use crate::copilot::journal;
use crate::copilot::knowledge::Knowledge;
use crate::copilot::providers::{AnswerProvider, AnswerRequest};
use crate::copilot::stream::StreamEvent;

use super::super::audio::ThemSpan;
use super::super::insights::{INSIGHTS_GIVE_UP, LOOK_AFTER, MISSES_BEFORE_PAUSE};
use super::super::session::IDLE_END;
use super::super::{AudioMsg, Engine, EngineMsg};
use super::{OPENED, drain, harness, wait_for_requests};

#[test]
fn insights_tick_the_checklist_and_collect_promises_once() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings {
        mode: agentdictate_core::CopilotMode::Sales,
        meeting_goal: "get a second meeting".into(),
        ..CopilotSettings::default()
    });
    engine.rebuild_checklist();
    assert_eq!(
        engine.checklist.last().unwrap().label,
        "Get a second meeting"
    );
    for (id, text) in [
        (1, "We have fifty thousand set aside."),
        (2, "Great, thanks."),
    ] {
        engine.publish(TranscriptLine {
            id,
            speaker: Speaker::Them,
            text: text.into(),
            at_ms: id * 1_000,
            voice: None,
        });
    }
    for _ in 0..2 {
        engine.last_insights_at = None;
        engine.lines_at_last_insights = 0;
        engine.maybe_request_insights();
        drain(&mut engine, &incoming);
    }
    assert!(engine.checklist[1].done, "the second item was covered");
    assert!(!engine.checklist[0].done);
    assert_eq!(engine.promises, ["Send the pricing sheet by Friday"]);
    let events = events.lock().unwrap();
    let promised = events
        .iter()
        .filter(|event| matches!(event, CopilotEvent::Promises(_)))
        .count();
    assert_eq!(promised, 1, "the same promise is not announced twice");
    drop(events);
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(notes.contains("- [ ] Send the pricing sheet by Friday"));
}

#[test]
fn hearing_the_users_name_while_only_listening_raises_an_alert() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        user_name: "Morgan".into(),
        ..CopilotSettings::default()
    });
    engine.insights.situation = agentdictate_core::Situation::Presentation;
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("Churn went up two points last quarter.".into()),
    );
    engine.handle_transcribed(
        Speaker::Them,
        4_000,
        6_000,
        Ok("Morgan, can you speak to the renewal numbers?".into()),
    );
    engine.handle_transcribed(
        Speaker::Them,
        7_000,
        9_000,
        Ok("Morgan, are you there?".into()),
    );
    let events = events.lock().unwrap();
    let alerts: Vec<&CopilotAlert> = events
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::Alert(alert) => Some(alert),
            _ => None,
        })
        .collect();
    assert_eq!(alerts.len(), 1, "one alert, not one per mention");
    assert_eq!(alerts[0].kind, AlertKind::Mention);
    assert!(alerts[0].text.contains("renewal numbers"));
    assert!(alerts[0].context.contains("Churn went up"));
}

#[test]
fn the_users_name_raises_no_alert_while_they_take_part() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        user_name: "Morgan".into(),
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(Speaker::Me, 0, 900, Ok("Happy to walk through it.".into()));
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("Thanks Morgan, go ahead.".into()),
    );
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::Alert(_)))
    );
}

#[test]
fn a_figure_the_users_documents_contradict_raises_an_alert() {
    let (mut engine, incoming, events, _requests, directory) = harness(CopilotSettings::default());
    let folder = directory.path().join("knowledge");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("pricing.md"),
        "Pricing sheet. The Team plan costs forty-nine dollars per seat each month.",
    )
    .unwrap();
    engine.knowledge = Arc::new(Knowledge::load(&folder, None));
    engine.handle_transcribed(
        Speaker::Me,
        0,
        2_000,
        Ok("The Team plan is thirty-nine dollars per seat.".into()),
    );
    assert!(engine.self_check_busy);
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(message);
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Alert(alert)
            if alert.kind == AlertKind::Contradiction && alert.text.contains("$49")
    )));
    // A question, or a line with no figure, is not checked.
    engine.last_self_check = None;
    engine.handle_transcribed(Speaker::Me, 3_000, 4_000, Ok("Is it per seat?".into()));
    engine.handle_transcribed(Speaker::Me, 5_000, 6_000, Ok("Sounds good to me.".into()));
    assert!(!engine.self_check_busy);
}

#[test]
fn the_other_sides_lines_are_translated_when_asked() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings {
        translate_to: "en".into(),
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        900,
        Ok("Bonjour, comment allez-vous".into()),
    );
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        1_900,
        Ok("Already English here".into()),
    );
    for _ in 0..2 {
        let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
        engine.handle(message);
    }
    let events = events.lock().unwrap();
    let translated: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::Translation { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(translated, ["Hello, how are you?"]);
}

#[test]
fn the_calendar_names_the_meeting_and_its_guests() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings {
        calendar_ics: "C:/calendar.ics".into(),
        ..CopilotSettings::default()
    });
    let now = chrono::Utc::now();
    let stamp = |time: chrono::DateTime<chrono::Utc>| time.format("%Y%m%dT%H%M%SZ").to_string();
    let feed = format!(
        "BEGIN:VEVENT\nSUMMARY:Acme renewal\nDTSTART:{}\nDTEND:{}\nATTENDEE;CN=Sam Lee:mailto:sam@example.com\nATTENDEE;CN=Jamie Fox:mailto:jamie@example.com\nEND:VEVENT\n",
        stamp(now - chrono::Duration::minutes(5)),
        stamp(now + chrono::Duration::minutes(25)),
    );
    engine.services.fetch = Arc::new(move |source| {
        assert_eq!(source, "C:/calendar.ics");
        Ok(feed.clone())
    });
    engine.read_calendar();
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(message);
    assert_eq!(engine.notes_title(), "Acme renewal");
    // The user is not offered as a name for someone else's voice.
    assert_eq!(engine.seen_names, ["Sam Lee"]);
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Speakers { seen, .. } if seen == &["Sam Lee".to_owned()]
    )));
}

#[test]
fn a_finished_meeting_is_sent_to_the_webhook() {
    let (mut engine, incoming, _events, _requests, _directory) = harness(CopilotSettings {
        webhook_url: "https://hooks.example.com/meetings".into(),
        ..CopilotSettings::default()
    });
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&sent);
    engine.services.post = Arc::new(move |address, body| {
        seen.lock()
            .unwrap()
            .push((address.to_owned(), body.to_owned()));
        Ok(())
    });
    engine.notes_ready_wait = Duration::ZERO;
    for (id, text) in [
        (1, "Can we start with a pilot?"),
        (2, "A pilot works."),
        (3, "Good."),
    ] {
        engine.publish(TranscriptLine {
            id,
            speaker: Speaker::Them,
            text: text.into(),
            at_ms: id * 1_000,
            voice: None,
        });
    }
    engine.finish(&incoming, true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while sent.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "https://hooks.example.com/meetings");
    let body: serde_json::Value = serde_json::from_str(&sent[0].1).unwrap();
    assert_eq!(body["summary"], "Agreed on a pilot.");
    assert_eq!(body["transcript"][0]["text"], "Can we start with a pilot?");
}

#[test]
fn the_wrap_up_opens_the_follow_up_as_a_mail_draft() {
    let (mut engine, incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    for (index, text) in ["Can we start small?", "Yes.", "Great."]
        .into_iter()
        .enumerate()
    {
        engine.publish(TranscriptLine {
            id: index as u64 + 1,
            speaker: Speaker::Them,
            text: text.into(),
            at_ms: index as u64 * 2_000,
            voice: None,
        });
    }
    // The first message is read while notes are written; the draft is
    // asked for during the wrap-up.
    for message in [
        EngineMsg::ShowRequested,
        EngineMsg::Action(CopilotAction::DraftEmail),
        EngineMsg::Action(CopilotAction::End),
    ] {
        engine.messages.send(message).unwrap();
    }
    engine.finish(&incoming, false);
    let opened = OPENED.with(|opened| opened.borrow().clone());
    assert_eq!(
        opened,
        ["mailto:?subject=Follow-up&body=Hi%20Sam%2C%0D%0A%0D%0AThanks%20for%20today."]
    );
}

#[test]
fn the_wrap_up_sends_the_saved_meeting_to_leadlord_before_the_copilot_ends() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings::default());
    let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&sent);
    engine.services.leadlord = Arc::new(move |_, id, notes| {
        // Still on its way when the user closes the wrap-up.
        std::thread::sleep(Duration::from_millis(100));
        seen.lock()
            .unwrap()
            .push((id.to_owned(), notes.spoken_lines().len()));
        Ok(())
    });
    for (index, text) in ["Can we start small?", "Yes.", "Great."]
        .into_iter()
        .enumerate()
    {
        engine.publish(TranscriptLine {
            id: index as u64 + 1,
            speaker: Speaker::Them,
            text: text.into(),
            at_ms: index as u64 * 2_000,
            voice: None,
        });
    }
    for message in [
        EngineMsg::ShowRequested,
        EngineMsg::Action(CopilotAction::SendToLeadlord),
        // A second click while it is being sent sends nothing more.
        EngineMsg::Action(CopilotAction::SendToLeadlord),
        EngineMsg::Action(CopilotAction::End),
    ] {
        engine.messages.send(message).unwrap();
    }
    engine.finish(&incoming, false);
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.ends_with(".md"), "{}", sent[0].0);
    assert_eq!(sent[0].1, 3);
    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        CopilotEvent::Notice(notice) if notice.starts_with("Sent to Leadlord")
    )));
}

#[test]
fn ending_writes_notes_and_offers_the_follow_up_email() {
    let (mut engine, incoming, events, requests, directory) = harness(CopilotSettings {
        user_name: "Morgan".into(),
        ..CopilotSettings::default()
    });
    for (index, (speaker, text)) in [
        (Speaker::Them, "Can we start with a pilot?"),
        (Speaker::Me, "Yes, thirty days with ten seats."),
        (Speaker::Them, "Great, send the details."),
    ]
    .into_iter()
    .enumerate()
    {
        engine.publish(TranscriptLine {
            id: index as u64 + 1,
            speaker,
            text: text.into(),
            at_ms: index as u64 * 2_000,
            voice: None,
        });
    }
    // Ending twice skips the wrap-up's wait.
    engine
        .messages
        .send(EngineMsg::Action(CopilotAction::End))
        .unwrap();
    engine.finish(&incoming, false);
    let events = events.lock().unwrap();
    let saved = events
        .iter()
        .find_map(|event| match event {
            CopilotEvent::NotesSaved {
                path,
                summary,
                follow_up,
                ..
            } => Some((path.clone(), summary.clone(), follow_up.clone())),
            _ => None,
        })
        .expect("notes are saved");
    assert!(std::path::Path::new(&saved.0).starts_with(directory.path().join("meetings")));
    assert_eq!(saved.1.as_deref(), Some("Agreed on a pilot."));
    assert_eq!(saved.2.as_deref(), Some("Hi Sam,\n\nThanks for today."));
    assert!(matches!(events.last(), Some(CopilotEvent::Exit)));
    let notes = std::fs::read_to_string(&saved.0).unwrap();
    assert!(notes.contains("Hi Sam,"));
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.user.contains("My name is Morgan."))
    );
}

#[test]
fn a_summary_cut_off_is_written_again_and_half_of_one_is_never_saved() {
    struct CutOffNotes {
        cuts: Arc<AtomicUsize>,
    }
    impl AnswerProvider for CutOffNotes {
        fn stream(
            &self,
            _request: &AnswerRequest,
            _cancel: &AtomicBool,
            sink: &mut dyn FnMut(StreamEvent),
        ) -> Result<(), String> {
            let cut = self
                .cuts
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if cut {
                sink(StreamEvent::Text("You cited commit".into()));
                sink(StreamEvent::CutOff);
            } else {
                sink(StreamEvent::Text(
                    "All of it.\n\n**Follow-up email**\nHi Sam,".into(),
                ));
            }
            sink(StreamEvent::Done);
            Ok(())
        }
    }
    for (cuts, email) in [(1, Some("Hi Sam,")), (2, None)] {
        let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings {
            auto_answer: false,
            live_insights: false,
            ..CopilotSettings::default()
        });
        let cuts = Arc::new(AtomicUsize::new(cuts));
        engine.services.providers = Arc::new(move |_| {
            Ok(Box::new(CutOffNotes {
                cuts: Arc::clone(&cuts),
            }) as Box<dyn AnswerProvider>)
        });
        for (index, text) in ["Can we start small?", "Yes.", "Great."]
            .into_iter()
            .enumerate()
        {
            engine.publish(TranscriptLine {
                id: index as u64 + 1,
                speaker: Speaker::Them,
                text: text.into(),
                at_ms: index as u64 * 2_000,
                voice: None,
            });
        }
        engine.notes_ready_wait = Duration::ZERO;
        engine.finish(&incoming, true);
        let events = events.lock().unwrap();
        let (path, follow_up) = events
            .iter()
            .find_map(|event| match event {
                CopilotEvent::NotesSaved {
                    path, follow_up, ..
                } => Some((path.clone(), follow_up.clone())),
                _ => None,
            })
            .expect("notes are saved");
        assert_eq!(follow_up.as_deref(), email);
        let notes = std::fs::read_to_string(path).unwrap();
        assert!(!notes.contains("You cited commit"));
        assert_eq!(notes.contains("All of it."), email.is_some());
        assert!(notes.contains("Can we start small?"));
    }
}

#[test]
fn ending_by_hand_writes_notes_without_reopening_the_bar() {
    let (mut engine, incoming, events, _requests, directory) = harness(CopilotSettings::default());
    engine.publish(TranscriptLine {
        id: 1,
        speaker: Speaker::Them,
        text: "Can we start with a pilot?".into(),
        at_ms: 0,
        voice: None,
    });
    engine.notes_ready_wait = Duration::ZERO;
    engine.finish(&incoming, true);
    let events = events.lock().unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CopilotEvent::Ending | CopilotEvent::Show))
    );
    // The notes are announced quietly instead of opening the wrap-up.
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CopilotEvent::NotesSaved { quiet: true, .. }))
    );
    assert!(matches!(events.last(), Some(CopilotEvent::Exit)));
    let saved = std::fs::read_dir(directory.path().join("meetings"))
        .unwrap()
        .count();
    assert!(saved > 0, "notes are still written");
}

#[test]
fn insights_that_never_come_back_are_asked_for_again() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    for id in 1..=2 {
        engine.publish(TranscriptLine {
            id,
            speaker: Speaker::Them,
            text: "We need this live by spring.".into(),
            at_ms: id * 1_000,
            voice: None,
        });
    }
    // A request that has hung for a minute.
    engine.insights_in_flight = true;
    engine.insights_request = 7;
    engine.last_insights_at = Some(Instant::now() - INSIGHTS_GIVE_UP);
    engine.maybe_request_insights();
    assert_eq!(engine.insights_request, 8);
    wait_for_requests(&requests, 1);
    // The hung request answering late changes nothing.
    engine.handle(EngineMsg::InsightsFinished {
        id: 7,
        result: Ok(Some(CopilotInsights {
            topic: "Stale".into(),
            ..CopilotInsights::default()
        })),
    });
    assert!(engine.insights_in_flight);
    assert_ne!(engine.insights.topic, "Stale");
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(message);
    assert!(!engine.insights_in_flight);
    assert_eq!(engine.insights.topic, "Pricing");
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::Insights(_)))
    );
}

#[test]
fn insights_are_requested_with_the_fast_model_and_forwarded() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        0,
        1_000,
        Ok("Let's talk pricing today.".into()),
    );
    engine.handle_transcribed(Speaker::Me, 2_000, 3_000, Ok("Sounds good to me.".into()));
    engine.tick();
    drain(&mut engine, &incoming);
    assert_eq!(requests.lock().unwrap()[0].model, "gpt-6-luna");
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Insights(insights) if insights.topic == "Pricing"
    )));
}

#[test]
fn settings_updates_are_saved_and_echoed() {
    let (mut engine, _incoming, events, _requests, directory) = harness(CopilotSettings::default());
    let settings = CopilotSettings {
        provider: CopilotProvider::ClaudeCode,
        ..CopilotSettings::default()
    };
    engine.handle_action(CopilotAction::UpdateSettings(Box::new(settings.clone())));
    assert_eq!(
        crate::copilot::store::load(&directory.path().join("copilot.json")),
        settings
    );
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Settings(saved) if saved.provider == CopilotProvider::ClaudeCode
    )));
}

fn said(id: u64, speaker: Speaker, text: &str) -> TranscriptLine {
    TranscriptLine {
        id,
        speaker,
        text: text.into(),
        at_ms: id * 2_000,
        voice: None,
    }
}

#[test]
fn a_meeting_cut_off_before_it_ends_is_recovered_from_its_record() {
    let (mut engine, _incoming, _events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.publish(said(1, Speaker::Them, "Can we start with a pilot?"));
    engine.publish(said(2, Speaker::Me, "Yes, thirty days with ten seats."));
    engine.add_note("they renew in March".into());
    engine.keep_answer(1, "Pilot".into(), "Offer **30 days**.".into());
    let record = engine.journal.path().to_owned();
    let notes_dir = engine.services.notes_dir.clone();
    // Killed by a reinstall: the session never finishes.
    drop(engine);
    let kept = std::fs::read_to_string(&record).unwrap();
    assert!(kept.contains("Can we start with a pilot?"));
    let recovered = journal::recover(&notes_dir, "the-next-session");
    assert_eq!(recovered.len(), 1);
    let notes = std::fs::read_to_string(&recovered[0]).unwrap();
    for expected in [
        "Can we start with a pilot?",
        "Yes, thirty days with ten seats.",
        "they renew in March",
        "Offer **30 days**.",
        "(recovered)",
    ] {
        assert!(notes.contains(expected), "{expected} is in the notes");
    }
    assert!(!record.exists(), "the record is gone once recovered");
}

#[test]
fn listening_is_let_go_before_the_notes_are_written() {
    let (mut engine, incoming, _events, _requests, directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.publish(said(1, Speaker::Them, "Can we start with a pilot?"));
    engine.notes_ready_wait = Duration::ZERO;
    let meetings = directory.path().join("meetings");
    let notes_count = {
        let meetings = meetings.clone();
        move || {
            std::fs::read_dir(&meetings)
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| {
                            entry
                                .path()
                                .extension()
                                .is_some_and(|extension| extension == "md")
                        })
                        .count()
                })
                .unwrap_or(0)
        }
    };
    let at_release = Arc::new(Mutex::new(None));
    {
        let at_release = Arc::clone(&at_release);
        let notes_count = notes_count.clone();
        engine.when_listening_stops(move || {
            *at_release.lock().unwrap() = Some(notes_count());
        });
    }
    engine.finish(&incoming, true);
    assert_eq!(
        *at_release.lock().unwrap(),
        Some(0),
        "let go before the notes"
    );
    assert_eq!(notes_count(), 1);
}

/// Answers at once, except the meeting summary, which waits to be let go.
struct SlowSummary {
    release: Arc<Mutex<Receiver<()>>>,
}

impl AnswerProvider for SlowSummary {
    fn stream(
        &self,
        request: &AnswerRequest,
        _cancel: &AtomicBool,
        sink: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String> {
        if request
            .system
            .starts_with(agentdictate_core::notes_system_prompt())
        {
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
            sink(StreamEvent::Text("Agreed on a pilot.".into()));
        }
        sink(StreamEvent::Done);
        Ok(())
    }
}

#[test]
fn notes_are_on_disk_while_the_summary_is_still_being_written() {
    let (mut engine, incoming, _events, _requests, directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    let (release, wait) = mpsc::channel();
    let wait = Arc::new(Mutex::new(wait));
    engine.services.providers = Arc::new(move |_| {
        Ok(Box::new(SlowSummary {
            release: Arc::clone(&wait),
        }) as Box<dyn AnswerProvider>)
    });
    engine.publish(said(1, Speaker::Them, "Can we start with a pilot?"));
    engine.publish(said(2, Speaker::Me, "Yes, thirty days with ten seats."));
    engine.publish(said(3, Speaker::Them, "Great, send the details."));
    engine.notes_ready_wait = Duration::ZERO;
    let record = engine.journal.path().to_owned();
    assert!(record.exists());
    let finishing = std::thread::spawn(move || engine.finish(&incoming, true));
    let meetings = directory.path().join("meetings");
    let notes_files = || -> Vec<PathBuf> {
        std::fs::read_dir(&meetings)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        let name = path.file_name().unwrap().to_string_lossy().into_owned();
                        !name.starts_with('.') && name.ends_with(".md")
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while (notes_files().is_empty() || record.exists()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let files = notes_files();
    assert_eq!(files.len(), 1, "the notes exist before the summary");
    let early = std::fs::read_to_string(&files[0]).unwrap();
    assert!(early.contains("Great, send the details."));
    assert!(!early.contains("Agreed on a pilot."));
    assert!(!record.exists(), "the saved notes replace the record");
    release.send(()).unwrap();
    finishing.join().unwrap();
    assert_eq!(notes_files(), files, "the summary rewrites the same file");
    let done = std::fs::read_to_string(&files[0]).unwrap();
    assert!(done.contains("Agreed on a pilot."));
    assert!(done.contains("Great, send the details."));
}

#[test]
fn notes_are_written_with_transcript_and_answers() {
    let (mut engine, _incoming, _events, _requests, directory) =
        harness(CopilotSettings::default());
    engine.publish(TranscriptLine {
        id: 1,
        speaker: Speaker::Them,
        text: "Hello there".into(),
        at_ms: 0,
        voice: None,
    });
    engine.answers.push((1, "Q".into(), "A".into()));
    let path = engine.write_notes(Some("Summary text")).unwrap();
    assert!(path.starts_with(directory.path().join("meetings")));
    let notes = std::fs::read_to_string(path).unwrap();
    assert!(notes.contains("Summary text"));
    assert!(notes.contains("Hello there"));
}

fn speakers(events: &Arc<Mutex<Vec<CopilotEvent>>>) -> Option<agentdictate_core::VoiceNames> {
    events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            CopilotEvent::Speakers { names, .. } => Some(names.clone()),
            _ => None,
        })
}

#[test]
fn people_named_in_the_conversation_are_named_in_answers_and_notes() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(Speaker::Them, 0, 1_000, Ok("Hi, I'm Sam from Acme.".into()));
    engine.apply_insights(Ok(Some(CopilotInsights {
        speakers: [("Them".to_owned(), "Sam".to_owned())].into(),
        ..CopilotInsights::default()
    })));
    // Labels for voices nobody heard are ignored.
    engine.apply_insights(Ok(Some(CopilotInsights {
        speakers: [("Them C".to_owned(), "Joey".to_owned())].into(),
        ..CopilotInsights::default()
    })));
    assert_eq!(speakers(&events).unwrap()[&0], "Sam");
    engine.handle_action(CopilotAction::Assist);
    drain(&mut engine, &incoming);
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.user.contains("Them (Sam): Hi, I'm Sam"))
    );

    // The user's name for a voice wins and reaches the notes.
    engine.handle_action(CopilotAction::NameSpeaker {
        voice: 0,
        name: "Samuel Lee".into(),
    });
    engine.apply_insights(Ok(Some(CopilotInsights {
        speakers: [("Them (Samuel Lee)".to_owned(), "Pam".to_owned())].into(),
        ..CopilotInsights::default()
    })));
    engine.apply_insights(Ok(Some(CopilotInsights {
        speakers: [("Them (Samuel Lee)".to_owned(), "Pam".to_owned())].into(),
        ..CopilotInsights::default()
    })));
    assert_eq!(speakers(&events).unwrap()[&0], "Samuel Lee");
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(notes.contains("- **With:** Samuel Lee"));
    assert!(notes.contains("Samuel Lee:** Hi, I'm Sam"));
}

/// Lets the other side speak long enough for a window capture, then ends
/// the utterance as `voice` and waits for the window to be read.
fn look_while_they_speak(engine: &mut Engine, incoming: &Receiver<EngineMsg>, voice: u8) {
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    engine.looks.speech_started = Some(Instant::now() - LOOK_AFTER);
    engine.looks.last_capture = None;
    engine.tick();
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    let EngineMsg::WindowCaptured { at_ms, .. } = &message else {
        panic!("expected a window capture");
    };
    let at_ms = *at_ms;
    engine.handle(message);
    engine.them_spans.push_back(ThemSpan {
        start_ms: at_ms.saturating_sub(1_000),
        end_ms: at_ms + 500,
        text: None,
        voice: Some(voice),
    });
    engine.match_shots();
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(message, EngineMsg::WindowRead { .. }));
    engine.handle(message);
}

#[test]
fn the_meeting_window_names_whoever_it_shows_speaking() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings::default());
    for print in [0.0, 9.0] {
        engine
            .voices
            .assign(Some(crate::copilot::voices::VoicePrint {
                timbre: [print; 12],
                log_pitch: None,
                voiced_seconds: 3.0,
            }));
    }
    look_while_they_speak(&mut engine, &incoming, 0);
    // One reading is not enough.
    assert_eq!(speakers(&events).unwrap_or_default().get(&0), None);
    look_while_they_speak(&mut engine, &incoming, 0);
    let names = speakers(&events).unwrap();
    assert_eq!(names[&0], "Sam Lee");
    let seen = events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|event| match event {
            CopilotEvent::Speakers { seen, .. } => Some(seen.clone()),
            _ => None,
        });
    assert_eq!(seen.unwrap(), vec!["Sam Lee", "Joey Tran"]);
    let reading = requests
        .lock()
        .unwrap()
        .iter()
        .find(|request| request.system == call_view_system_prompt())
        .cloned()
        .unwrap();
    assert!(reading.image_jpeg.is_some());
    assert_eq!(reading.model, "gpt-6-luna");
    assert!(reading.user.contains("Weekly sync | Microsoft Teams"));
    // A named voice is not looked at again.
    assert!(!engine.roster.needs_look(0));
}

#[test]
fn the_window_is_left_alone_when_no_call_is_in_view_or_screens_are_off() {
    let (mut engine, _incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    for _ in 0..MISSES_BEFORE_PAUSE {
        engine.handle(EngineMsg::WindowRead {
            voice: 0,
            view: Ok(Some(CallView::default())),
        });
    }
    assert!(engine.looks.resume_at.is_some());
    let (mut engine, _incoming, _events, _requests, _directory) = harness(CopilotSettings {
        screen_context: false,
        ..CopilotSettings::default()
    });
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    engine.looks.speech_started = Some(Instant::now() - LOOK_AFTER);
    engine.tick();
    assert!(!engine.looks.busy && !engine.looks.captured);
}

#[test]
fn sessions_end_on_their_own_once_the_meeting_is_over_and_quiet() {
    let (mut engine, _incoming, events, _requests, _directory) =
        harness(CopilotSettings::default());
    let long_ago = Instant::now() - Duration::from_secs(120);
    assert!(!engine.tick());
    // The meeting app let go of the call, but someone just spoke.
    engine.meeting_seen = true;
    engine.meeting_gone_since = Some(long_ago);
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    assert!(!engine.tick());
    engine.last_heard = long_ago;
    assert!(engine.tick());
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Notice(notice) if notice == "Wrapping up: the meeting ended"
    )));

    // Without a meeting, only a long silence ends it, and not while paused.
    let (mut engine, _incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    engine.last_heard = long_ago;
    assert!(!engine.tick());
    engine.last_heard = Instant::now() - IDLE_END;
    engine.paused = true;
    assert!(!engine.tick());
    engine.paused = false;
    assert!(engine.tick());
}

#[test]
fn a_finished_meeting_opens_on_the_meetings_page_instead_of_a_wrap_up() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        live_insights: false,
        ..CopilotSettings::default()
    });
    for (index, (speaker, text)) in [
        (Speaker::Them, "Can we start with a pilot?"),
        (Speaker::Me, "Yes, thirty days with ten seats."),
        (Speaker::Them, "Great, send the details."),
    ]
    .into_iter()
    .enumerate()
    {
        engine.publish(TranscriptLine {
            id: index as u64 + 1,
            speaker,
            text: text.into(),
            at_ms: index as u64 * 2_000,
            voice: None,
        });
    }
    super::MEETINGS_PAGE.with(|page| *page.borrow_mut() = Some(Vec::new()));
    let notes_dir = engine.services.notes_dir.clone();
    super::MEETINGS_DIR.with(|folder| *folder.borrow_mut() = Some(notes_dir.clone()));
    // Nothing waits on the user: the session is over once the page is open.
    engine.finish(&incoming, true);
    let opened = super::MEETINGS_PAGE.with(|page| page.borrow_mut().take().unwrap());
    assert_eq!(opened.len(), 1);
    assert!(opened[0].ends_with(".md"));
    assert!(notes_dir.join(&opened[0]).is_file());
    // The page opened with the transcript, before the summary was asked
    // for, with a marker beside the notes saying it was on its way. The
    // marker is gone once the notes are whole.
    let seen = super::MEETING_AS_OPENED.with(|seen| seen.borrow_mut().take().unwrap());
    assert!(seen.marked, "the summary was not marked as on its way");
    assert!(seen.notes.contains("Can we start with a pilot?"));
    assert!(!crate::meetings::summary_marker(&notes_dir.join(&opened[0])).exists());
    let events = events.lock().unwrap();
    // The bar leaves as the page opens.
    assert!(events.contains(&CopilotEvent::NotesOpened));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CopilotEvent::NotesSaved { .. }))
    );
    assert_eq!(events.last(), Some(&CopilotEvent::Exit));
}
