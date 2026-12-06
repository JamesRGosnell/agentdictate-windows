use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdictate_core::{
    AnswerStatus, CopilotEvent, CopilotProvider, CopilotSettings, ENDED_TURN_PAUSE_MS,
    INSTANT_GUIDANCE, QuickAction, Speaker, TranscriptLine, question_pause_ms,
    turn_judge_system_prompt,
};

use crate::copilot::live::{LiveCommand, LiveEvent, LiveStream};
use crate::copilot::vad::{SegmentEvent, Utterance};

use super::super::answers::AnswerKind;
use super::super::audio::{
    DEAF_AFTER, HEARING_LOST_PROBLEM, HEARING_PROBLEM, ThemSpan, is_noise_transcript, lane_index,
};
use super::super::turns::{IDLE_TICK, PendingTurn, RACED_JUDGES, TURN_VERDICT_WAIT, same_question};
use super::super::{AudioMsg, Engine, EngineMsg};
use super::{Harness, after_a_pause, answers_started, drain, harness, wait_for_requests};

#[test]
fn talking_with_nothing_heard_from_the_other_side_is_said_on_the_bar() {
    let (mut engine, _incoming, events, _requests, _directory) =
        harness(CopilotSettings::default());
    engine.start_audio();
    for id in 1..=3 {
        engine.publish(TranscriptLine {
            id,
            speaker: Speaker::Me,
            text: "Can you hear me?".into(),
            at_ms: id * 1_000,
            voice: None,
        });
    }
    engine.check_hearing();
    assert!(engine.shown_problem.is_none(), "too early to tell");
    engine.started = Instant::now() - DEAF_AFTER;
    engine.check_hearing();
    assert_eq!(engine.shown_problem.as_deref(), Some(HEARING_PROBLEM));
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    assert!(engine.shown_problem.is_none());
    let problems = events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| matches!(event, CopilotEvent::Problem(_)))
        .count();
    assert_eq!(problems, 2, "shown once, cleared once");
}

#[test]
fn losing_the_other_side_mid_call_is_said_on_the_bar() {
    let (mut engine, _incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    engine.start_audio();
    engine.started = Instant::now() - Duration::from_secs(300);
    // They were heard early in the call.
    for active in [true, false] {
        engine.handle_audio(AudioMsg::Speaking {
            speaker: Speaker::Them,
            active,
        });
    }
    let now_ms = engine.elapsed_ms();
    for (id, ago_s) in [(1, 60), (2, 30), (3, 5)] {
        engine.publish(TranscriptLine {
            id,
            speaker: Speaker::Me,
            text: "And the second thing the platform does is this.".into(),
            at_ms: now_ms - ago_s * 1_000,
            voice: None,
        });
    }
    engine.check_hearing();
    assert!(engine.shown_problem.is_none(), "they spoke just now");
    engine.them_last_heard = Some(Instant::now() - DEAF_AFTER);
    // A long pitch to someone listening quietly is not an alarm.
    engine.handle_audio(AudioMsg::Level {
        speaker: Speaker::Them,
        level: 0.3,
    });
    engine.check_hearing();
    assert!(
        engine.shown_problem.is_none(),
        "their line still makes sound"
    );
    engine.them_last_sound = Some(Instant::now() - DEAF_AFTER);
    engine.handle_audio(AudioMsg::Level {
        speaker: Speaker::Them,
        level: 0.02,
    });
    engine.check_hearing();
    assert_eq!(engine.shown_problem.as_deref(), Some(HEARING_LOST_PROBLEM));
    // Their sound coming back clears it.
    engine.handle_audio(AudioMsg::Level {
        speaker: Speaker::Them,
        level: 0.4,
    });
    assert!(engine.shown_problem.is_none());
}

#[test]
fn a_capture_that_cannot_be_started_again_is_said_on_the_bar() {
    let (mut engine, _incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    let lost = "Call audio stopped and could not be started again.".to_owned();
    engine.handle_audio(AudioMsg::CaptureLost {
        speaker: Speaker::Them,
        problem: Some(lost.clone()),
    });
    assert_eq!(engine.shown_problem, Some(lost));
    engine.handle_audio(AudioMsg::CaptureLost {
        speaker: Speaker::Them,
        problem: None,
    });
    assert!(engine.shown_problem.is_none());
}

#[test]
fn a_transcription_failure_stays_shown_until_one_succeeds() {
    let (mut engine, _incoming, events, _requests, _directory) =
        harness(CopilotSettings::default());
    let limit = "ChatGPT transcription limit reached. Try again later.";
    for _ in 0..3 {
        engine.handle_transcribed(Speaker::Me, 0, 500, Err(limit.into()));
    }
    engine.handle_transcribed(Speaker::Me, 1_000, 2_000, Ok("Back again.".into()));
    engine.handle_transcribed(Speaker::Me, 3_000, 4_000, Ok("Still here.".into()));
    let problems: Vec<Option<String>> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::Problem(problem) => Some(problem.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(problems, vec![Some(limit.to_owned()), None]);
}

#[test]
fn speech_that_could_not_be_transcribed_leaves_a_marker_in_the_notes() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(Speaker::Them, 0, 2_000, Ok("Where were we?".into()));
    engine.handle_transcribed(
        Speaker::Them,
        3_000,
        14_200,
        Err("ChatGPT transcription limit reached.".into()),
    );
    let shown: Vec<String> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::Transcript(line) => Some(line.text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, ["Where were we?", "[12 s not transcribed]"]);
    let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
    assert!(notes.contains("[12 s not transcribed]"));
}

#[test]
fn a_question_transcribed_long_after_it_was_asked_is_not_answered() {
    let (mut engine, _incoming, _events, requests, _directory) =
        harness(CopilotSettings::default());
    engine.started = Instant::now() - Duration::from_secs(60);
    engine.handle_transcribed(
        Speaker::Them,
        20_000,
        24_000,
        Ok("What does pricing look like for us?".into()),
    );
    assert!(engine.pending_turn.is_none());
    assert!(
        engine
            .transcript
            .iter()
            .any(|line| line.text.contains("pricing"))
    );
    // The same question heard on time is judged.
    engine.handle_transcribed(
        Speaker::Them,
        56_000,
        59_000,
        Ok("And what about onboarding for us?".into()),
    );
    assert!(engine.pending_turn.is_some());
    wait_for_requests(&requests, 1);
}

/// Feeds the capture thread's messages for a finished system-audio
/// utterance, checking pending work between them as the engine loop does.
fn them_finish_speaking(engine: &mut Engine, seconds: u64) {
    let utterance = Utterance {
        samples: vec![0; (seconds * 16_000) as usize],
        start_sample: 0,
        voiced_blocks: (seconds * 50) as usize,
        peak_rms: 0.2,
        lead_ms: 0,
        tail_ms: 0,
        released_after_ms: 0,
    };
    for message in AudioMsg::from_segment(Speaker::Them, SegmentEvent::Utterance(utterance)) {
        engine.handle_audio(message);
        engine.tick();
    }
}

#[test]
fn a_question_heard_in_partial_words_is_judged_and_drafted_before_it_ends() {
    let ((mut engine, _incoming, _events, requests, _directory), _sent) = live_harness();
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Partial("What does pricing look like for us?".into()),
    );
    let turn = engine.pending_turn.as_ref().expect("judged early");
    assert!(turn.awaiting_final);
    let early = turn.id;
    assert!(turn.draft.is_some(), "the answer is drafted, hidden");
    // More partial words of the same question start nothing new.
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Partial("What does pricing look like for us?".into()),
    );
    assert_eq!(engine.pending_turn.as_ref().unwrap().id, early);
    // Nothing shows while the line is still being heard, verdict or not.
    engine.pending_turn.as_mut().unwrap().verdict = Some(true);
    engine.evaluate_turn();
    assert!(engine.pending_turn.is_some());
    assert_eq!(engine.next_wait(), IDLE_TICK);
    // The final line says the same: the early work is kept.
    engine.consider_turn("What does pricing look like for us?".into(), 4_000, None);
    let turn = engine.pending_turn.as_ref().unwrap();
    assert_eq!(turn.id, early);
    assert!(!turn.awaiting_final);
    assert_eq!(turn.end_ms, 4_000);
    let judged = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.system == turn_judge_system_prompt())
        .count();
    assert!(judged <= 1, "judged once, not again for the final line");
}

#[test]
fn a_partial_question_that_ends_differently_is_judged_again() {
    let ((mut engine, _incoming, _events, _requests, _directory), _sent) = live_harness();
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Partial("Is that included?".into()),
    );
    let early = engine.pending_turn.as_ref().unwrap().id;
    engine.consider_turn(
        "Before that, walk me through how onboarding works for a new team.".into(),
        4_000,
        None,
    );
    let turn = engine.pending_turn.as_ref().unwrap();
    assert_ne!(turn.id, early);
    assert!(!turn.awaiting_final);
}

#[test]
fn a_judged_partial_question_shows_once_the_speaker_pauses() {
    let ((mut engine, _incoming, events, _requests, _directory), _sent) = live_harness();
    engine.started = Instant::now() - Duration::from_secs(10);
    let question = "What does pricing look like for us?";
    let pause = question_pause_ms(question);
    engine.handle_live(Speaker::Them, LiveEvent::Partial(question.into()));
    let started = |events: &Arc<Mutex<Vec<CopilotEvent>>>| {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    CopilotEvent::AnswerStarted {
                        automatic: true,
                        ..
                    }
                )
            })
            .count()
    };
    // Judged, but they have not paused: nothing shows.
    engine.pending_turn.as_mut().unwrap().verdict = Some(true);
    engine.evaluate_turn();
    assert_eq!(started(&events), 0);
    // A pause that speech then breaks shows nothing either.
    engine.them_pause = Some(engine.elapsed_ms() - pause - 100);
    engine.handle_audio(AudioMsg::Resumed {
        speaker: Speaker::Them,
    });
    engine.evaluate_turn();
    assert_eq!(started(&events), 0);
    assert!(engine.pending_turn.is_some());
    // A pause too short to trust waits; the engine wakes when it is not.
    engine.them_pause = Some(engine.elapsed_ms() - pause + 150);
    engine.evaluate_turn();
    assert_eq!(started(&events), 0);
    assert!(engine.next_wait() <= Duration::from_millis(150));
    // Long enough: the draft shows without the final line.
    engine.them_pause = Some(engine.elapsed_ms() - pause - 100);
    engine.evaluate_turn();
    assert_eq!(started(&events), 1);
    assert!(engine.pending_turn.is_none());
    // The final line of the same question starts nothing more.
    engine.consider_turn(question.into(), 9_000, None);
    assert!(engine.pending_turn.is_none());
    assert_eq!(started(&events), 1);
}

#[test]
fn help_asked_for_mid_sentence_covers_the_words_still_being_spoken() {
    let ((mut engine, _incoming, _events, requests, _directory), _sent) = live_harness();
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Partial("So what we really need is a way to".into()),
    );
    engine.answer(AnswerKind::Quick(QuickAction::WhatToSay));
    wait_for_requests(&requests, 1);
    let asked = requests.lock().unwrap();
    let request = asked
        .iter()
        .find(|request| request.user.contains("<transcript>"))
        .expect("an answer request");
    assert!(
        request
            .user
            .contains("Them (still speaking): So what we really need is a way to"),
        "{}",
        request.user
    );
}

#[test]
fn a_request_the_judge_confirms_is_drafted_before_its_final_line() {
    let ((mut engine, _incoming, events, _requests, _directory), _sent) = live_harness();
    // Not worded as a question, so nothing is drafted on sight.
    engine.handle_live(
        Speaker::Them,
        LiveEvent::TurnEnded(
            "I'd love to hear how you would approach onboarding a new team.".into(),
        ),
    );
    let turn = engine.pending_turn.as_ref().expect("a turn to judge");
    assert!(turn.draft.is_none());
    let id = turn.id;
    engine.handle(EngineMsg::TurnVerdict {
        id,
        respond: Some(true),
    });
    // Drafted now, and still hidden.
    assert!(
        engine
            .pending_turn
            .as_ref()
            .is_some_and(|turn| turn.draft.is_some())
    );
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
    );
}

#[test]
fn a_turn_the_service_ended_shows_after_a_short_pause() {
    let ((mut engine, _incoming, events, _requests, _directory), _sent) = live_harness();
    engine.started = Instant::now() - Duration::from_secs(10);
    let question = "What does pricing look like for us?";
    engine.handle_live(Speaker::Them, LiveEvent::TurnEnded(question.into()));
    let shown = |events: &Arc<Mutex<Vec<CopilotEvent>>>| {
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
    };
    // The words show as partial text until the engine's own commit.
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::PartialTranscript { speaker: Speaker::Them, text } if text == question
    )));
    let turn = engine.pending_turn.as_mut().unwrap();
    assert!(turn.ended && turn.awaiting_final && turn.draft.is_some());
    assert!(turn.pause_ms() < question_pause_ms(question));
    turn.verdict = Some(true);
    // Still inside even the short pause.
    engine.them_pause = Some(engine.elapsed_ms() - ENDED_TURN_PAUSE_MS + 150);
    engine.evaluate_turn();
    assert!(!shown(&events));
    // Past it, well before a pause alone would confirm the line.
    engine.them_pause = Some(engine.elapsed_ms() - ENDED_TURN_PAUSE_MS - 50);
    engine.evaluate_turn();
    assert!(shown(&events));
    assert!(engine.pending_turn.is_none());
}

#[test]
fn a_turn_ended_by_the_service_marks_the_partial_question_already_judged() {
    let ((mut engine, _incoming, _events, requests, _directory), _sent) = live_harness();
    let question = "What does pricing look like for us?";
    engine.handle_live(Speaker::Them, LiveEvent::Partial(question.into()));
    let early = engine.pending_turn.as_ref().unwrap().id;
    engine.handle_live(Speaker::Them, LiveEvent::TurnEnded(question.into()));
    let turn = engine.pending_turn.as_ref().unwrap();
    assert_eq!(turn.id, early, "judged once");
    assert!(turn.ended);
    let judged = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.system == turn_judge_system_prompt())
        .count();
    assert!(judged <= 1);
}

#[test]
fn a_partial_question_the_judge_has_not_confirmed_stays_hidden() {
    let ((mut engine, _incoming, events, _requests, _directory), _sent) = live_harness();
    engine.started = Instant::now() - Duration::from_secs(10);
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Partial("It's cheaper elsewhere, isn't it?".into()),
    );
    engine.them_pause = Some(engine.elapsed_ms() - 2_000);
    // No verdict yet, then a no.
    engine.evaluate_turn();
    engine.pending_turn.as_mut().unwrap().verdict = Some(false);
    engine.evaluate_turn();
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
    );
}

#[test]
fn a_line_that_asks_more_than_its_partial_question_is_judged_again() {
    assert!(same_question(
        "Is that included?",
        "Okay. Is that included?"
    ));
    assert!(!same_question(
        "Is that included?",
        "Is that included? And what does onboarding cost?"
    ));
}

#[test]
fn streaming_is_retried_after_a_failure_cools_down() {
    let ((mut engine, _incoming, _events, _requests, _directory), sent) = live_harness();
    speech(&mut engine, 16_000);
    engine.handle_live(Speaker::Them, LiveEvent::Failed("socket closed".into()));
    let lane = &mut engine.live[lane_index(Speaker::Them)];
    assert!(lane.failed());
    lane.failed_until = Some(Instant::now() - Duration::from_secs(1));
    let before = sent.lock().unwrap().len();
    engine.handle_audio(AudioMsg::Speech {
        speaker: Speaker::Them,
        start_sample: 99_000,
        samples: vec![0; 16_000],
    });
    let deadline = Instant::now() + Duration::from_millis(500);
    while sent.lock().unwrap().len() == before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        sent.lock().unwrap().len() > before,
        "a new stream carries speech"
    );
}

#[test]
fn partial_words_that_are_not_a_question_start_nothing() {
    let ((mut engine, _incoming, _events, _requests, _directory), _sent) = live_harness();
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Partial("So what we really need is".into()),
    );
    assert!(engine.pending_turn.is_none());
}

#[test]
fn question_timers_wake_at_confirmation_and_verdict_deadlines() {
    let (mut engine, _incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    assert_eq!(engine.next_wait(), IDLE_TICK);
    engine.started =
        Instant::now() - Duration::from_millis(question_pause_ms("What is the price?") - 20);
    engine.pending_turn = Some(PendingTurn {
        id: 1,
        text: "What is the price?".into(),
        end_ms: 0,
        voice: None,
        verdict: Some(true),
        likely: true,
        draft: None,
        heard: Instant::now(),
        awaiting_final: false,
        ended: false,
    });
    assert!(engine.next_wait() <= Duration::from_millis(20));
    engine.them_speaking = true;
    assert_eq!(
        engine.next_wait(),
        IDLE_TICK,
        "continuing speech must not busy-poll"
    );
    engine.them_speaking = false;
    after_a_pause(&mut engine);
    let turn = engine.pending_turn.as_mut().unwrap();
    turn.verdict = None;
    turn.heard = Instant::now() - TURN_VERDICT_WAIT + Duration::from_millis(20);
    assert!(engine.next_wait() <= Duration::from_millis(20));
    assert!(engine.next_wait() >= Duration::from_millis(1));
}

#[test]
fn question_from_the_other_side_triggers_an_automatic_streamed_answer() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does pricing look like for a team of ten?".into()),
    );
    drain(&mut engine, &incoming);
    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        CopilotEvent::AnswerStarted {
            automatic: true,
            used_screen: false,
            ..
        }
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        CopilotEvent::AnswerDelta { text, .. } if text.contains("$20")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        CopilotEvent::AnswerStatus { status: AnswerStatus::Searching(query), .. } if query == "pricing"
    )));
    let requests = requests.lock().unwrap();
    let judge = requests
        .iter()
        .find(|request| request.system == turn_judge_system_prompt())
        .expect("the question is judged before it is shown");
    assert_eq!(judge.model, "gpt-6-luna");
    assert!(judge.user.contains("Me has not spoken yet."));
    let researched: Vec<_> = requests
        .iter()
        .filter(|request| {
            !request.user.contains(INSTANT_GUIDANCE) && request.system != turn_judge_system_prompt()
        })
        .collect();
    assert!(researched[0].user.contains("They just asked"));
    assert!(
        researched[0]
            .user
            .contains("[0:01] Them: What does pricing look like")
    );
    // The researched answer continues the instant draft.
    assert!(
        researched[0]
            .user
            .contains("<draft>\nSay: **$20** per seat.\n</draft>")
    );
    assert!(researched[0].web_search);
    let instant = requests
        .iter()
        .find(|request| request.user.contains(INSTANT_GUIDANCE))
        .expect("an instant draft request");
    assert_eq!(instant.model, "gpt-6-sol");
    assert!(!instant.web_search);
    assert_eq!(engine.answers.len(), 1);
}

#[test]
fn rhetorical_questions_followed_by_more_speech_are_not_answered() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("So why does a sales team need a daily standup?".into()),
    );
    // They carry straight on with their own answer.
    engine.them_spans.push_back(ThemSpan {
        start_ms: 3_700,
        end_ms: 6_000,
        text: None,
        voice: None,
    });
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 0);
    assert!(engine.pending_turn.is_none());
}

#[test]
fn a_rhetorical_question_is_not_answered_as_their_next_sentence_ends() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("How do these numbers get pulled out of thin air?".into()),
    );
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    let verdict = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(verdict);
    // The moment their next sentence ends must not look like a pause
    // after the question.
    them_finish_speaking(&mut engine, 3);
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 0);
}

#[test]
fn questions_wait_while_the_other_side_might_still_be_talking() {
    let (mut engine, incoming, events, _requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does pricing look like for a team of ten?".into()),
    );
    // The verdict arrives while a sound is still being judged as speech.
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(message);
    assert_eq!(answers_started(&events), 0);
    assert!(engine.pending_turn.is_some());
    // The sound was not speech: the question stands and is answered.
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: false,
    });
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 1);
}

#[test]
fn a_slow_judge_holds_a_one_on_one_question_only_briefly() {
    let (mut engine, _incoming, events, _requests, _directory) =
        harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    let ask = |engine: &mut Engine| {
        engine.pending_turn = Some(PendingTurn {
            id: 1,
            text: "What does pricing look like for a team of ten?".into(),
            end_ms: 3_000,
            voice: None,
            verdict: None,
            likely: true,
            draft: None,
            heard: Instant::now() - Duration::from_millis(1_600),
            awaiting_final: false,
            ended: false,
        });
        engine.evaluate_turn();
    };
    // Before the user takes part, the judge decides who was asked.
    ask(&mut engine);
    assert_eq!(answers_started(&events), 0);
    assert!(engine.pending_turn.is_some());
    // Talking with one person, the question is theirs to answer.
    engine.publish(TranscriptLine {
        id: 9,
        speaker: Speaker::Me,
        text: "Happy to walk you through it.".into(),
        at_ms: 25_000,
        voice: None,
    });
    ask(&mut engine);
    assert_eq!(answers_started(&events), 1);
    assert!(engine.pending_turn.is_none());
}

#[test]
fn a_question_asked_again_is_answered_despite_the_judge() {
    let (mut engine, _incoming, events, _requests, _directory) =
        harness(CopilotSettings::default());
    // Well past the question asked at 20 s.
    engine.started = Instant::now() - Duration::from_secs(30);
    let them = |id, at_ms, text: &str| TranscriptLine {
        id,
        speaker: Speaker::Them,
        text: text.into(),
        at_ms,
        voice: None,
    };
    engine.publish(TranscriptLine {
        id: 1,
        speaker: Speaker::Me,
        text: "Go ahead, ask it anything.".into(),
        at_ms: 2_000,
        voice: None,
    });
    let ask = |engine: &mut Engine| {
        engine.pending_turn = Some(PendingTurn {
            id: 1,
            text: "What is the capital of India?".into(),
            end_ms: 20_000,
            voice: None,
            verdict: Some(false),
            likely: true,
            draft: None,
            heard: Instant::now(),
            awaiting_final: false,
            ended: false,
        });
        engine.evaluate_turn();
    };
    // Asked once, the judge's no stands.
    engine.publish(them(3, 18_000, "What is the capital of India?"));
    ask(&mut engine);
    assert_eq!(answers_started(&events), 0);
    // Asked a second time, the user gets help.
    engine.publish(them(
        2,
        5_000,
        "Charles asked one I wouldn't know. What is the capital of India?",
    ));
    ask(&mut engine);
    assert_eq!(answers_started(&events), 1);
}

fn provisional(samples: usize) -> Utterance {
    Utterance {
        samples: vec![0; samples],
        start_sample: 1_600,
        voiced_blocks: 100,
        peak_rms: 0.2,
        lead_ms: 0,
        tail_ms: 160,
        released_after_ms: 140,
    }
}

fn them_said(engine: &mut Engine, utterance: Utterance) {
    for message in AudioMsg::from_segment(Speaker::Them, SegmentEvent::Utterance(utterance)) {
        engine.handle_audio(message);
    }
}

/// A harness whose sides stream to a fake: commands land in the
/// returned list, and the test plays the service's part.
fn live_harness() -> (Harness, Arc<Mutex<Vec<(Speaker, LiveCommand)>>>) {
    let (mut engine, incoming, events, requests, directory) = harness(CopilotSettings::default());
    let sent = Arc::new(Mutex::new(Vec::new()));
    let commands = Arc::clone(&sent);
    engine.services.live = Some(Arc::new(move |speaker, _events| {
        let (sender, receiver) = mpsc::channel::<LiveCommand>();
        let commands = Arc::clone(&commands);
        std::thread::spawn(move || {
            for command in receiver {
                commands.lock().unwrap().push((speaker, command));
            }
        });
        LiveStream::new(sender)
    }));
    engine.start_transcription_workers();
    ((engine, incoming, events, requests, directory), sent)
}

fn commits(sent: &Mutex<Vec<(Speaker, LiveCommand)>>) -> Vec<u64> {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let tags: Vec<u64> = sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, command)| match command {
                LiveCommand::Commit { tag } => Some(*tag),
                _ => None,
            })
            .collect();
        if !tags.is_empty() || Instant::now() > deadline {
            return tags;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether an upload transcription comes back soon.
fn uploaded(incoming: &Receiver<EngineMsg>) -> bool {
    let deadline = Instant::now() + Duration::from_millis(300);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match incoming.recv_timeout(left) {
            Ok(EngineMsg::Transcribed { .. } | EngineMsg::EarlyTranscribed { .. }) => {
                return true;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

fn speech(engine: &mut Engine, samples: usize) {
    engine.handle_audio(AudioMsg::Speech {
        speaker: Speaker::Them,
        start_sample: 1_600,
        samples: vec![0; samples],
    });
}

#[test]
fn streamed_speech_shows_partial_words_then_its_final_line() {
    let ((mut engine, incoming, events, _requests, _directory), sent) = live_harness();
    speech(&mut engine, 16_000);
    engine.handle_live(Speaker::Them, LiveEvent::Partial("What's the".into()));
    speech(&mut engine, 16_000);
    them_said(
        &mut engine,
        Utterance {
            released_after_ms: 400,
            ..provisional(32_000)
        },
    );
    let tags = commits(&sent);
    assert_eq!(tags.len(), 1);
    engine.handle_live(
        Speaker::Them,
        LiveEvent::Committed {
            tag: tags[0],
            text: "What's the price?".into(),
        },
    );
    assert_eq!(engine.transcript.len(), 1);
    assert_eq!(engine.transcript[0].text, "What's the price?");
    assert!(engine.them_spans.iter().all(|span| span.text.is_some()));
    // Nothing was uploaded.
    assert!(!uploaded(&incoming));
    assert_eq!(engine.in_flight.load(Ordering::Acquire), 0);
    let events = events.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        CopilotEvent::PartialTranscript { speaker: Speaker::Them, text } if text == "What's the"
    )));
    assert!(matches!(
        events.iter().rev().find(|event| matches!(event, CopilotEvent::PartialTranscript { .. })),
        Some(CopilotEvent::PartialTranscript { text, .. }) if text.is_empty()
    ));
}

#[test]
fn speech_that_goes_on_after_a_pause_joins_both_streamed_parts() {
    let ((mut engine, incoming, _events, _requests, _directory), sent) = live_harness();
    speech(&mut engine, 16_000);
    engine.handle_audio(AudioMsg::Provisional {
        speaker: Speaker::Them,
        utterance: provisional(16_000),
    });
    speech(&mut engine, 16_000);
    them_said(
        &mut engine,
        Utterance {
            released_after_ms: 400,
            ..provisional(32_000)
        },
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    let tags = loop {
        let tags = commits(&sent);
        if tags.len() == 2 || Instant::now() > deadline {
            break tags;
        }
    };
    assert_eq!(tags.len(), 2, "one commit at the pause, one at the end");
    for (tag, text) in [(tags[1], "the price?"), (tags[0], "What's")] {
        engine.handle_live(
            Speaker::Them,
            LiveEvent::Committed {
                tag,
                text: text.into(),
            },
        );
    }
    assert_eq!(engine.transcript.len(), 1);
    assert_eq!(engine.transcript[0].text, "What's the price?");
    assert!(!uploaded(&incoming));
    assert_eq!(engine.in_flight.load(Ordering::Acquire), 0);
}

#[test]
fn a_failed_stream_uploads_what_it_was_waiting_on_and_what_follows() {
    let ((mut engine, incoming, _events, _requests, _directory), sent) = live_harness();
    speech(&mut engine, 32_000);
    them_said(
        &mut engine,
        Utterance {
            released_after_ms: 400,
            ..provisional(32_000)
        },
    );
    assert_eq!(commits(&sent).len(), 1);
    engine.handle_live(Speaker::Them, LiveEvent::Failed("socket closed".into()));
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(message);
    assert_eq!(engine.transcript.len(), 1);
    assert_eq!(engine.transcript[0].text, "64044 bytes");
    // Later speech on that side goes straight to upload.
    let streamed = sent.lock().unwrap().len();
    engine.handle_audio(AudioMsg::Speech {
        speaker: Speaker::Them,
        start_sample: 99_000,
        samples: vec![0; 16_000],
    });
    assert_eq!(sent.lock().unwrap().len(), streamed);
    assert!(engine.live[lane_index(Speaker::Them)].stream.is_none());
    assert_eq!(engine.in_flight.load(Ordering::Acquire), 0);
}

#[test]
fn speech_the_stream_missed_part_of_is_uploaded() {
    let ((mut engine, incoming, _events, _requests, _directory), sent) = live_harness();
    // The stream holds less than the utterance (it was flushed early).
    speech(&mut engine, 16_000);
    them_said(
        &mut engine,
        Utterance {
            released_after_ms: 400,
            ..provisional(32_000)
        },
    );
    assert!(commits(&sent).is_empty());
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    engine.handle(message);
    assert_eq!(engine.transcript[0].text, "64044 bytes");
}

#[test]
fn a_pause_that_ends_speech_uses_the_transcript_started_early() {
    let (mut engine, incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    engine.start_transcription_workers();
    engine.handle_audio(AudioMsg::Provisional {
        speaker: Speaker::Them,
        utterance: provisional(32_000),
    });
    // The pause went on long enough to end the utterance as it stood.
    them_said(
        &mut engine,
        Utterance {
            released_after_ms: 400,
            ..provisional(32_000)
        },
    );
    let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(message, EngineMsg::EarlyTranscribed { .. }));
    engine.handle(message);
    assert_eq!(engine.transcript.len(), 1);
    assert_eq!(engine.transcript[0].text, "64044 bytes");
    assert!(engine.them_spans.iter().all(|span| span.text.is_some()));
    // Nothing was transcribed twice.
    assert!(incoming.recv_timeout(Duration::from_millis(200)).is_err());
    assert!(engine.early.is_empty());
}

#[test]
fn speech_that_goes_on_after_a_pause_is_transcribed_in_full() {
    let (mut engine, incoming, _events, _requests, _directory) =
        harness(CopilotSettings::default());
    engine.start_transcription_workers();
    engine.handle_audio(AudioMsg::Provisional {
        speaker: Speaker::Them,
        utterance: provisional(32_000),
    });
    them_said(&mut engine, provisional(48_000));
    for _ in 0..2 {
        let message = incoming.recv_timeout(Duration::from_secs(5)).unwrap();
        engine.handle(message);
    }
    let lines: Vec<&str> = engine
        .transcript
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(lines, vec!["96044 bytes"]);
    assert!(engine.early.is_empty());
}

#[test]
fn questions_the_judge_rejects_are_discarded_unseen() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("Daily coaching is the whole game, isn't it?".into()),
    );
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 0);
    // A fast rejection can now cancel before the draft starts. Any
    // draft that did start still never reaches the window or notes.
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.system == turn_judge_system_prompt())
    );
    assert!(events.lock().unwrap().iter().all(|event| !matches!(
        event,
        CopilotEvent::AnswerDelta { .. } | CopilotEvent::InstantDelta { .. }
    )));
    assert!(engine.answers.is_empty());
}

#[test]
fn a_billed_provider_races_two_judgments_and_answers_once() {
    let settings = CopilotSettings {
        provider: CopilotProvider::OpenaiApi,
        ..CopilotSettings::default()
    };
    let (mut engine, incoming, events, requests, _directory) = harness(settings);
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does the pro plan cost per seat?".into()),
    );
    let turn_id = engine.pending_turn.as_ref().expect("a turn to judge").id;
    // Only the first judgment is reported.
    let mut verdicts = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match incoming.recv_timeout(Duration::from_millis(200)) {
            Ok(message) => {
                if matches!(&message, EngineMsg::TurnVerdict { id, .. } if *id == turn_id) {
                    verdicts += 1;
                }
                engine.handle(message);
            }
            Err(_)
                if engine.active_answer.is_none()
                    && engine.background.is_empty()
                    && !engine.insights_in_flight
                    && engine.pending_turn.is_none() =>
            {
                break;
            }
            Err(_) => engine.evaluate_turn(),
        }
    }
    assert_eq!(verdicts, 1);
    assert_eq!(answers_started(&events), 1);
    let judged = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.system == turn_judge_system_prompt())
        .count();
    assert_eq!(judged, RACED_JUDGES);
    // The instant draft is raced too, and only the first one is shown.
    let drafted = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.user.ends_with(INSTANT_GUIDANCE))
        .count();
    assert_eq!(drafted, RACED_JUDGES);
    let events = events.lock().unwrap();
    let shown: String = events
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::InstantDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, "Say: **$20** per seat.");
    let finished = events
        .iter()
        .filter(|event| matches!(event, CopilotEvent::InstantFinished { .. }))
        .count();
    assert_eq!(finished, 1);
}

#[test]
fn a_subscription_asks_for_one_judgment() {
    let (mut engine, incoming, _events, requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does the pro plan cost per seat?".into()),
    );
    drain(&mut engine, &incoming);
    let judged = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.system == turn_judge_system_prompt())
        .count();
    assert_eq!(judged, 1);
}

#[test]
fn answers_are_drafted_unseen_and_appear_once_the_judge_agrees() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does pricing look like for a team of ten?".into()),
    );
    // The judge and both answer lanes run at once.
    wait_for_requests(&requests, 3);
    assert_eq!(answers_started(&events), 0, "drafted out of sight");
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 1);
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::AnswerDelta { text, .. } if text.contains("$20")
    )));
    assert_eq!(engine.answers.len(), 1);
}

#[test]
fn requests_without_a_question_mark_are_answered_once_judged() {
    let (mut engine, incoming, events, requests, _directory) = harness(CopilotSettings::default());
    after_a_pause(&mut engine);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("I'd love to understand how you handle security reviews.".into()),
    );
    drain(&mut engine, &incoming);
    assert_eq!(answers_started(&events), 1);
    assert_eq!(
        requests.lock().unwrap()[0].system,
        turn_judge_system_prompt()
    );
}

#[test]
fn microphone_echo_of_system_audio_is_dropped() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.them_spans.push_back(ThemSpan {
        start_ms: 1_000,
        end_ms: 4_000,
        text: None,
        voice: None,
    });
    engine.handle_transcribed(
        Speaker::Me,
        1_200,
        4_100,
        Ok("we will ship the pricing page on monday".into()),
    );
    assert_eq!(engine.pending_mine.len(), 1);
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        4_000,
        Ok("We will ship the pricing page on Monday.".into()),
    );
    assert!(engine.pending_mine.is_empty());
    let lines: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::Transcript(line) => Some(line.speaker),
            _ => None,
        })
        .collect();
    assert_eq!(lines, vec![Speaker::Them]);
}

#[test]
fn microphone_lines_wait_while_the_other_side_is_still_speaking() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    engine.handle_transcribed(
        Speaker::Me,
        1_000,
        3_000,
        Ok("the quarterly numbers look strong this time".into()),
    );
    assert_eq!(engine.pending_mine.len(), 1);
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: false,
    });
    engine.them_spans.push_back(ThemSpan {
        start_ms: 500,
        end_ms: 6_000,
        text: None,
        voice: None,
    });
    engine.handle_transcribed(
        Speaker::Them,
        500,
        6_000,
        Ok("I think the quarterly numbers look strong this time around.".into()),
    );
    assert!(engine.pending_mine.is_empty());
    let mine = events.lock().unwrap().iter().any(
        |event| matches!(event, CopilotEvent::Transcript(line) if line.speaker == Speaker::Me),
    );
    assert!(!mine, "echo of the other side must not appear as the user");
}

#[test]
fn echo_fragments_spanning_two_utterances_are_dropped() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    for (start_ms, end_ms, text) in [
        (1_000, 3_000, "The thing about pricing is"),
        (
            3_400,
            6_000,
            "that most founders get it wrong every single time.",
        ),
    ] {
        engine.them_spans.push_back(ThemSpan {
            start_ms,
            end_ms,
            text: None,
            voice: None,
        });
        engine.handle_transcribed(Speaker::Them, start_ms, end_ms, Ok(text.into()));
    }
    // Straddles both lines, and a fragment of the second one.
    engine.handle_transcribed(
        Speaker::Me,
        2_400,
        4_200,
        Ok("pricing is that most founders".into()),
    );
    engine.handle_transcribed(
        Speaker::Me,
        4_800,
        5_900,
        Ok("get it wrong every time".into()),
    );
    assert!(engine.pending_mine.is_empty());
    let mine = events.lock().unwrap().iter().any(
        |event| matches!(event, CopilotEvent::Transcript(line) if line.speaker == Speaker::Me),
    );
    assert!(!mine, "speaker echo must not appear as the user");
}

#[test]
fn echo_heard_mid_sentence_waits_for_the_sentence_to_be_transcribed() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    after_a_pause(&mut engine);
    engine.handle_audio(AudioMsg::Speaking {
        speaker: Speaker::Them,
        active: true,
    });
    let now = engine.elapsed_ms();
    engine.handle_transcribed(
        Speaker::Me,
        now - 2_500,
        now - 1_500,
        Ok("And we want full".into()),
    );
    them_finish_speaking(&mut engine, 4);
    let mine = |events: &Arc<Mutex<Vec<CopilotEvent>>>| {
        events.lock().unwrap().iter().any(
            |event| matches!(event, CopilotEvent::Transcript(line) if line.speaker == Speaker::Me),
        )
    };
    assert!(!mine(&events), "held until their sentence is known");
    assert_eq!(engine.pending_mine.len(), 1);
    let span = engine.them_spans.back().unwrap();
    let (start_ms, end_ms) = (span.start_ms, span.end_ms);
    engine.handle_transcribed(
        Speaker::Them,
        start_ms,
        end_ms,
        Ok("We're doing a 1,000-person event in Vegas, and we want full AV.".into()),
    );
    assert!(engine.pending_mine.is_empty());
    assert!(!mine(&events), "speaker echo must not appear as the user");
}

#[test]
fn replies_that_repeat_the_question_are_kept() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.them_spans.push_back(ThemSpan {
        start_ms: 1_000,
        end_ms: 3_000,
        text: None,
        voice: None,
    });
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("What does pricing look like for a team of ten?".into()),
    );
    // A quick reply, starting 0.6 s after they finished.
    engine.handle_transcribed(
        Speaker::Me,
        3_600,
        5_000,
        Ok("Pricing for a team of ten, sure.".into()),
    );
    assert!(events.lock().unwrap().iter().any(
        |event| matches!(event, CopilotEvent::Transcript(line) if line.speaker == Speaker::Me),
    ));
}

#[test]
fn the_same_call_heard_on_two_devices_appears_once() {
    let (mut engine, _incoming, events, _requests, _directory) = harness(CopilotSettings {
        auto_answer: false,
        ..CopilotSettings::default()
    });
    engine.handle_transcribed(
        Speaker::Them,
        1_000,
        3_000,
        Ok("Let's review the launch checklist together.".into()),
    );
    engine.handle_transcribed(
        Speaker::Them,
        1_200,
        3_100,
        Ok("Let's review the launch checklist together".into()),
    );
    let lines = events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| matches!(event, CopilotEvent::Transcript(_)))
        .count();
    assert_eq!(lines, 1);
}

#[test]
fn genuine_overlapping_speech_is_kept_after_the_echo_wait() {
    let (mut engine, _incoming, events, _requests, _directory) =
        harness(CopilotSettings::default());
    engine.them_spans.push_back(ThemSpan {
        start_ms: 0,
        end_ms: 3_000,
        text: Some("The budget is tight this quarter.".into()),
        voice: None,
    });
    engine.handle_transcribed(
        Speaker::Me,
        500,
        2_500,
        Ok("Understood, let me check.".into()),
    );
    assert!(engine.pending_mine.is_empty());
    assert!(events.lock().unwrap().iter().any(|event| matches!(
        event,
        CopilotEvent::Transcript(line) if line.speaker == Speaker::Me
    )));
}

#[test]
fn stock_noise_phrases_are_filtered_only_for_short_audio() {
    assert!(is_noise_transcript("Thank you.", 900));
    assert!(!is_noise_transcript("Thank you.", 4_000));
    assert!(!is_noise_transcript("Thank you for the update", 900));
    assert!(is_noise_transcript("  ", 10_000));
}
