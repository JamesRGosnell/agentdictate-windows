mod answers;
mod audio_and_turns;
mod insights_and_wrap_up;
mod plan;

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdictate_core::{
    CopilotEvent, CopilotSettings, call_view_system_prompt, plan_track_system_prompt,
    self_check_system_prompt, turn_judge_system_prompt,
};

use crate::copilot::providers::{AnswerProvider, AnswerRequest};
use crate::copilot::stream::StreamEvent;

use super::{AudioControl, AudioSink, CallShot, Engine, EngineMsg, Platform, Services};

struct FakeAudio;

impl AudioControl for FakeAudio {
    fn set_paused(&self, _paused: bool) {}
    fn stop(self: Box<Self>) {}
}

struct FakePlatform;

impl Platform for FakePlatform {
    fn start_audio(
        &self,
        _microphone: bool,
        _system_audio: bool,
        _sink: AudioSink,
    ) -> Result<Box<dyn AudioControl>, String> {
        Ok(Box::new(FakeAudio))
    }
    fn capture_screen(&self) -> Result<Vec<u8>, String> {
        Ok(vec![0xff, 0xd8])
    }
    fn capture_call_window(&self) -> Result<CallShot, String> {
        Ok(CallShot {
            title: Some("Weekly sync | Microsoft Teams".into()),
            jpeg: Arc::new(vec![0xff, 0xd8]),
        })
    }
    fn meeting_signal(&self) -> Option<String> {
        None
    }
    fn copy_text(&self, _text: &str) {}
    fn open(&self, target: &str) {
        OPENED.with(|opened| opened.borrow_mut().push(target.to_owned()));
    }
    fn open_meeting(&self, notes_file: &str) -> bool {
        // What the page would find at the moment it opens.
        if let Some(folder) = MEETINGS_DIR.with(|folder| folder.borrow().clone()) {
            let notes = folder.join(notes_file);
            MEETING_AS_OPENED.with(|seen| {
                *seen.borrow_mut() = Some(AsOpened {
                    notes: std::fs::read_to_string(&notes).unwrap_or_default(),
                    marked: crate::meetings::summary_marker(&notes).exists(),
                });
            });
        }
        MEETINGS_PAGE.with(|page| {
            page.borrow_mut()
                .as_mut()
                .map(|opened| opened.push(notes_file.to_owned()))
                .is_some()
        })
    }
}

/// A meeting's notes as the Meetings page found them when it was opened.
struct AsOpened {
    notes: String,
    /// The marker saying the summary is on its way was beside them.
    marked: bool,
}

thread_local! {
    /// Where this test's meetings are saved, once it wants them looked at
    /// as the Meetings page opens.
    static MEETINGS_DIR: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
    static MEETING_AS_OPENED: std::cell::RefCell<Option<AsOpened>> =
        const { std::cell::RefCell::new(None) };
    /// What the engine opened on this test's thread.
    static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The meetings opened on the Meetings page on this test's thread;
    /// `None` while that page cannot be opened, as on most test platforms.
    static MEETINGS_PAGE: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Handles engine messages until the hint asked for has been read.
fn read_hint(engine: &mut Engine, incoming: &Receiver<EngineMsg>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.hints_in_flight > 0 && Instant::now() < deadline {
        if let Ok(message) = incoming.recv_timeout(Duration::from_millis(50)) {
            engine.handle(message);
        }
    }
}

fn hints_shown(events: &Arc<Mutex<Vec<CopilotEvent>>>) -> Vec<agentdictate_core::CopilotHint> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            CopilotEvent::Hint(hint) => Some(hint.clone()),
            _ => None,
        })
        .collect()
}

struct ScriptedProvider {
    requests: Arc<Mutex<Vec<AnswerRequest>>>,
}

impl AnswerProvider for ScriptedProvider {
    fn stream(
        &self,
        request: &AnswerRequest,
        _cancel: &AtomicBool,
        sink: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), String> {
        self.requests.lock().unwrap().push(request.clone());
        if request.system.contains("monitor a live meeting") {
            sink(StreamEvent::Text(
                r#"{"topic":"Pricing","summary":["Discussing plans"],"question":null,"suggestions":["Suggest a reply"],"promises":["Send the pricing sheet by Friday"],"covered":[2]}"#.into(),
            ));
        } else if request.system == plan_track_system_prompt() {
            sink(StreamEvent::Text(
                if request.user.contains("fourteen thousand") {
                    r#"{"fits":true,"updates":[{"n":1,"state":"answered","learned":"$12,000, then $14,000"}],"next":{"n":2,"kind":"question","line":"What do we keep if we leave?"}}"#
                } else if request.user.contains("twelve thousand") {
                    r#"{"fits":true,"updates":[{"n":1,"state":"partial","learned":"Year one is $12,000","missing":"Year two price","ask":"And what does year two look like?"}],"next":{"n":1,"kind":"follow_up","line":"And what does year two look like?"}}"#
                } else {
                    r#"{"fits":false,"updates":[],"next":{"n":1,"kind":"question","line":"What does it cost?"}}"#
                }
                .into(),
            ));
        } else if request.system == self_check_system_prompt() {
            sink(StreamEvent::Text(
                if request.user.contains("thirty-nine dollars") {
                    r#"{"contradiction": "You said $39; your pricing sheet says $49 per seat."}"#
                } else {
                    r#"{"contradiction": null}"#
                }
                .into(),
            ));
        } else if request.system.starts_with("You translate one line") {
            sink(StreamEvent::Text(
                if request.user.contains("Bonjour") {
                    "Hello, how are you?"
                } else {
                    "SAME"
                }
                .into(),
            ));
        } else if request
            .system
            .starts_with(agentdictate_core::notes_system_prompt())
        {
            sink(StreamEvent::Text(
                "Agreed on a pilot.\n\n**Follow-up email**\nHi Sam,\n\nThanks for today.".into(),
            ));
        } else if request.system == call_view_system_prompt() {
            sink(StreamEvent::Text(
                r#"{"call":true,"speaking":"Sam Lee","participants":["Sam Lee","Joey Tran"],"me":null}"#.into(),
            ));
        } else if request.user.ends_with(agentdictate_core::HINT_GUIDANCE) {
            // The latest thing said decides the hint, as it would for a model.
            let said = request
                .user
                .rsplit("<transcript>")
                .next()
                .and_then(|rest| rest.split("</transcript>").next())
                .and_then(|transcript| transcript.trim().lines().last())
                .unwrap_or_default()
                .to_owned();
            sink(StreamEvent::Text(
                if said.contains("SLA") {
                    "[term] SLA: the uptime they guarantee, with penalties"
                } else if said.contains("build this ourselves")
                    || said.contains("pricing structure")
                {
                    "[point] Ask what is driving build over buy\n[from: mine]"
                } else if said.contains("per seat") {
                    "[fact] Growth plan is $49 per seat\n[from: mine]"
                } else {
                    "NONE"
                }
                .into(),
            ));
        } else if request.system == turn_judge_system_prompt() {
            // Tag questions in these fixtures are rhetorical.
            let directed = !request.user.contains("isn't it");
            sink(StreamEvent::Text(format!(r#"{{"answer": {directed}}}"#)));
        } else {
            sink(StreamEvent::Searching("pricing".into()));
            sink(StreamEvent::Text("Say: **$20** per seat.".into()));
        }
        sink(StreamEvent::Done);
        Ok(())
    }
}

type Harness = (
    Engine,
    Receiver<EngineMsg>,
    Arc<Mutex<Vec<CopilotEvent>>>,
    Arc<Mutex<Vec<AnswerRequest>>>,
    tempfile::TempDir,
);

fn harness(settings: CopilotSettings) -> Harness {
    let directory = tempfile::tempdir().unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider_requests = Arc::clone(&requests);
    let ui_events = Arc::clone(&events);
    let (messages, incoming) = mpsc::channel();
    let services = Services {
        platform: Arc::new(FakePlatform),
        providers: Arc::new(move |_| {
            Ok(Box::new(ScriptedProvider {
                requests: Arc::clone(&provider_requests),
            }) as Box<dyn AnswerProvider>)
        }),
        brain: Arc::new(|_, _| panic!("Brain reads must be mocked explicitly")),
        transcriber: Arc::new(|wav, _| Ok(format!("{} bytes", wav.len()))),
        models: Arc::new(|provider| provider.suggested_models()),
        settings_path: directory.path().join("copilot.json"),
        notes_dir: directory.path().join("meetings"),
        knowledge_dir: directory.path().join("knowledge"),
        language: String::new(),
        live: None,
        account_name: "Jamie".into(),
        fetch: Arc::new(|_| Err("no calendar in tests".into())),
        post: Arc::new(|_, _| Ok(())),
        leadlord: Arc::new(|_, _, _| panic!("Leadlord must be mocked explicitly")),
    };
    let engine = Engine::new(
        services,
        settings,
        Arc::new(move |event| ui_events.lock().unwrap().push(event)),
        messages,
    );
    (engine, incoming, events, requests, directory)
}

fn drain(engine: &mut Engine, incoming: &Receiver<EngineMsg>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match incoming.recv_timeout(Duration::from_millis(50)) {
            Ok(message) => {
                engine.handle(message);
            }
            Err(_)
                if engine.active_answer.is_none()
                    && engine.background.is_empty()
                    && !engine.insights_in_flight
                    && engine.hints_in_flight == 0
                    && !engine.tracker.is_reading()
                    && engine.pending_turn.is_none() =>
            {
                return;
            }
            Err(_) => engine.evaluate_turn(),
        }
    }
}

fn wait_for_requests(requests: &Arc<Mutex<Vec<AnswerRequest>>>, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while requests.lock().unwrap().len() < count && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Places the session clock well past the fixture utterances, as if the
/// other side had already been silent for a while.
fn after_a_pause(engine: &mut Engine) {
    engine.started = Instant::now() - Duration::from_secs(15);
}

fn answers_started(events: &Arc<Mutex<Vec<CopilotEvent>>>) -> usize {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
        .count()
}
