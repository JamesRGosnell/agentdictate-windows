use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use agentdictate_core::{
    AlertKind, ChecklistItem, CopilotAction, CopilotAlert, CopilotEvent, CopilotInsights,
    CopilotProvider, CopilotSettings, EmailDraft, ListenState, QuickAction, TranscriptLine,
    typed_note,
};

use crate::copilot::journal::{self, Entry, Journal};
use crate::copilot::knowledge::{Knowledge, fingerprint};
use crate::copilot::names::{Clue, Roster};
use crate::copilot::providers::replacement_for;
use crate::copilot::voices::VoiceTracker;

use super::answers::{ActiveAnswer, AnswerKind, GHOST_TTL, GhostDraft};
use super::audio::{EarlyTranscript, LiveLane, PendingMine, ThemSpan, TranscriptionJob};
use super::insights::WindowLooks;
use super::plan::PlanTracker;
use super::turns::PendingTurn;
use super::wrap_up::NOTES_READY_WAIT;
use super::{AudioControl, AudioSink, EngineMsg, HotkeyCommand, Services, UiSink};

/// How often the knowledge folders are checked for added or edited files.
const KNOWLEDGE_CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// How often the desktop is checked for the meeting still going on.
const MEETING_CHECK_INTERVAL: Duration = Duration::from_secs(15);

/// Once the meeting app has let go of the call, the session ends after this
/// long without anyone speaking.
const MEETING_OVER_QUIET: Duration = Duration::from_secs(60);

/// A session no one has spoken in for this long ends, meeting or not.
pub(super) const IDLE_END: Duration = Duration::from_secs(15 * 60);

/// Engine state, owned by the engine thread.
pub(crate) struct Engine {
    pub(super) services: Services,
    pub(super) settings: CopilotSettings,
    pub(super) ui: UiSink,
    pub(super) messages: Sender<EngineMsg>,
    pub(super) started: Instant,
    /// When the session started, for the notes.
    pub(super) started_at: chrono::DateTime<chrono::Local>,
    pub(super) session_key: String,
    /// What the notes need, kept on disk as the meeting goes.
    pub(super) journal: Journal,
    pub(super) audio: Option<Box<dyn AudioControl>>,
    pub(super) paused: bool,
    pub(super) jobs: Option<Sender<TranscriptionJob>>,
    pub(super) in_flight: Arc<AtomicUsize>,
    pub(super) early: Vec<EarlyTranscript>,
    pub(super) next_early: u64,
    pub(super) live: [LiveLane; 2],
    pub(super) next_live_tag: u64,
    pub(super) transcript: Vec<TranscriptLine>,
    pub(super) next_line: u64,
    pub(super) them_spans: VecDeque<ThemSpan>,
    pub(super) voices: VoiceTracker,
    pub(super) roster: Roster,
    /// Names the meeting window showed, offered when the user names a voice.
    pub(super) seen_names: Vec<String>,
    pub(super) looks: WindowLooks,
    /// A meeting was detected during this session.
    pub(super) meeting_seen: bool,
    /// When the detected meeting stopped being detected.
    pub(super) meeting_gone_since: Option<Instant>,
    pub(super) meeting_checked_at: Option<Instant>,
    /// When anyone last started speaking.
    pub(super) last_heard: Instant,
    pub(super) pending_mine: Vec<PendingMine>,
    pub(super) them_speaking: bool,
    pub(super) me_speaking: bool,
    /// When anyone last started or stopped speaking.
    pub(super) last_speech: Instant,
    /// When the other side's speech stopped, on the session clock, while a
    /// pause that may end it is under way.
    pub(super) them_pause: Option<u64>,
    pub(super) pending_turn: Option<PendingTurn>,
    pub(super) next_turn: u64,
    /// Drafts discarded unseen, kept out of the meeting notes.
    pub(super) discarded: HashSet<u64>,
    pub(super) knowledge: Arc<Knowledge>,
    pub(super) knowledge_fingerprint: Option<u64>,
    pub(super) knowledge_loading: bool,
    pub(super) knowledge_checked_at: Instant,
    /// Hash of the system prompt last primed onto the answer lanes.
    pub(super) primed_system_hash: Option<u64>,
    /// Last time the primed system prompt cache was touched on Anthropic.
    pub(super) last_cache_touch: Option<Instant>,
    /// Pre-drafted spoken answer held hidden until `Ctrl+Enter`.
    pub(super) ghost: Option<GhostDraft>,
    /// The newest request for a hint, by number.
    pub(super) hint_seq: u64,
    pub(super) hint_cancel: Option<Arc<AtomicBool>>,
    pub(super) hints_in_flight: usize,
    /// What the newest hint was asked about, and when.
    pub(super) hint_asked: Option<(String, Instant)>,
    /// The user has spoken since the newest hint was asked for.
    pub(super) hint_answered: bool,
    /// What this meeting's hints covered, so none is shown twice.
    pub(super) hints_shown: Vec<String>,
    pub(super) last_hint_at: Option<Instant>,
    /// The point on the bar, which a line asked for now should make.
    pub(super) hint_point: Option<(String, Instant)>,
    pub(super) notes_path: Option<PathBuf>,
    /// The follow-up email written with the notes.
    pub(super) follow_up_email: Option<EmailDraft>,
    /// The meeting on its way to Leadlord.
    pub(super) sending: Option<std::thread::JoinHandle<()>>,
    pub(super) next_answer: u64,
    /// The newest answer in progress.
    pub(super) active_answer: Option<ActiveAnswer>,
    /// Earlier answers still streaming in front of the user.
    pub(super) background: Vec<ActiveAnswer>,
    /// What the user typed to keep, by session offset.
    pub(super) my_notes: Vec<(u64, String)>,
    /// Things the user promised, oldest first.
    pub(super) promises: Vec<String>,
    pub(super) checklist: Vec<ChecklistItem>,
    /// The meeting the user prepared, as it goes.
    pub(super) tracker: PlanTracker,
    /// The other side's audio was heard at least once.
    pub(super) them_heard: bool,
    /// When the other side last started speaking, and when any sound was
    /// last heard from them.
    pub(super) them_last_heard: Option<Instant>,
    pub(super) them_last_sound: Option<Instant>,
    /// What the bar says about hearing the other side, if anything.
    pub(super) hearing_problem: Option<&'static str>,
    /// A capture source that stopped and could not be restarted, by side.
    pub(super) capture_problems: [Option<String>; 2],
    pub(super) insights_failures: u8,
    pub(super) insights_problem: Option<String>,
    /// The problem the bar shows now.
    pub(super) shown_problem: Option<String>,
    pub(super) last_mention: Option<Instant>,
    pub(super) self_check_busy: bool,
    pub(super) last_self_check: Option<Instant>,
    /// People already covered by a brief.
    pub(super) briefed: HashSet<String>,
    pub(super) brief_busy: bool,
    /// The calendar's meeting for this session.
    pub(super) calendar: Option<crate::copilot::calendar::CalendarEvent>,
    /// How long the notes-ready bar waits for the user.
    pub(super) notes_ready_wait: Duration,
    /// Answers shown this session, for the notes: id, title, and text.
    pub(super) answers: Vec<(u64, String, String)>,
    /// The rewritten lines the user kept, by answer.
    pub(super) kept: std::collections::HashMap<u64, String>,
    /// Stops the rewrite in progress.
    pub(super) rewrite_cancel: Option<Arc<AtomicBool>>,
    pub(super) last_auto_question: Option<(String, Instant)>,
    pub(super) insights_in_flight: bool,
    /// The insights request in flight, by number.
    pub(super) insights_request: u64,
    pub(super) last_insights_at: Option<Instant>,
    pub(super) lines_at_last_insights: usize,
    pub(super) insights: CopilotInsights,
    pub(super) chatgpt_models: Vec<String>,
    pub(super) ending: bool,
    /// The transcription error shown on the bar, until one succeeds.
    pub(super) transcription_problem: Option<String>,
    /// Run once the session stops listening, before its notes are written.
    pub(super) on_stop_listening: Option<Box<dyn FnOnce() + Send>>,
}

impl Engine {
    pub(crate) fn new(
        services: Services,
        settings: CopilotSettings,
        ui: UiSink,
        messages: Sender<EngineMsg>,
    ) -> Self {
        let session_key = uuid::Uuid::new_v4().to_string();
        let started_at = chrono::Local::now();
        let journal = Journal::new(&services.notes_dir, &session_key, started_at);
        Self {
            services,
            settings,
            ui,
            messages,
            started: Instant::now(),
            started_at,
            session_key,
            journal,
            audio: None,
            paused: false,
            jobs: None,
            in_flight: Arc::new(AtomicUsize::new(0)),
            early: Vec::new(),
            next_early: 1,
            live: [LiveLane::default(), LiveLane::default()],
            next_live_tag: 1,
            transcript: Vec::new(),
            next_line: 1,
            them_spans: VecDeque::new(),
            voices: VoiceTracker::default(),
            roster: Roster::default(),
            seen_names: Vec::new(),
            looks: WindowLooks::default(),
            meeting_seen: false,
            meeting_gone_since: None,
            meeting_checked_at: None,
            last_heard: Instant::now(),
            pending_mine: Vec::new(),
            them_speaking: false,
            me_speaking: false,
            last_speech: Instant::now(),
            them_pause: None,
            pending_turn: None,
            next_turn: 1,
            discarded: HashSet::new(),
            knowledge: Arc::new(Knowledge::default()),
            knowledge_fingerprint: None,
            knowledge_loading: false,
            knowledge_checked_at: Instant::now(),
            primed_system_hash: None,
            last_cache_touch: None,
            ghost: None,
            hint_seq: 0,
            hint_cancel: None,
            hints_in_flight: 0,
            hint_asked: None,
            hint_answered: false,
            hints_shown: Vec::new(),
            last_hint_at: None,
            hint_point: None,
            notes_path: None,
            follow_up_email: None,
            sending: None,
            next_answer: 1,
            active_answer: None,
            background: Vec::new(),
            my_notes: Vec::new(),
            promises: Vec::new(),
            checklist: Vec::new(),
            tracker: PlanTracker::default(),
            them_heard: false,
            them_last_heard: None,
            them_last_sound: None,
            hearing_problem: None,
            capture_problems: [None, None],
            insights_failures: 0,
            insights_problem: None,
            shown_problem: None,
            last_mention: None,
            self_check_busy: false,
            last_self_check: None,
            briefed: HashSet::new(),
            brief_busy: false,
            calendar: None,
            notes_ready_wait: NOTES_READY_WAIT,
            answers: Vec::new(),
            kept: std::collections::HashMap::new(),
            rewrite_cancel: None,
            last_auto_question: None,
            insights_in_flight: false,
            insights_request: 0,
            last_insights_at: None,
            lines_at_last_insights: 0,
            insights: CopilotInsights::default(),
            chatgpt_models: Vec::new(),
            ending: false,
            transcription_problem: None,
            on_stop_listening: None,
        }
    }

    /// Calls `release` as soon as the session stops listening, so what only
    /// a listening copilot may hold is let go while the notes are written.
    pub(crate) fn when_listening_stops(&mut self, release: impl FnOnce() + Send + 'static) {
        self.on_stop_listening = Some(Box::new(release));
    }

    pub(super) fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Runs the session until the user ends it.
    /// Runs until the session ends; true when the user ended it.
    pub(crate) fn run(mut self, incoming: Receiver<EngineMsg>) -> bool {
        self.recover_cut_off_meetings();
        self.start_transcription_workers();
        self.load_models(self.settings.provider);
        self.load_knowledge();
        self.warm_up();
        self.start_audio();
        self.rebuild_checklist();
        self.load_plan();
        self.read_calendar();
        let user_ended = loop {
            match incoming.recv_timeout(self.next_wait()) {
                Ok(message) => {
                    if self.handle(message) {
                        break true;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break false,
            }
            if self.tick() {
                break false;
            }
        };
        self.finish(&incoming, user_ended);
        user_ended
    }

    /// Saves the notes of meetings an earlier copilot never finished, for
    /// example because it was closed by a reinstall.
    fn recover_cut_off_meetings(&self) {
        let notes_dir = self.services.notes_dir.clone();
        let current = self.session_key.clone();
        let ui = Arc::clone(&self.ui);
        let _ = std::thread::Builder::new()
            .name("copilot-recover".into())
            .spawn(move || {
                let recovered = journal::recover(&notes_dir, &current);
                if !recovered.is_empty() {
                    ui(CopilotEvent::Notice(
                        "Saved the notes of a meeting that was cut off".into(),
                    ));
                }
            });
    }

    /// Keeps `entry` for the notes, on disk, in case the session never
    /// gets to write them.
    pub(super) fn record(&self, entry: Entry) {
        if self.settings.save_notes {
            self.journal.append(&entry);
        }
    }

    /// Keeps a shown answer for the notes.
    pub(super) fn keep_answer(&mut self, id: u64, title: String, text: String) {
        self.record(Entry::Answer {
            id,
            title: title.clone(),
            text: text.clone(),
        });
        self.answers.push((id, title, text));
    }

    /// Keeps, or with `None` forgets, the rewritten line the user kept for
    /// an answer.
    fn keep_version(&mut self, id: u64, text: Option<String>) {
        self.record(Entry::Kept {
            id,
            text: text.clone(),
        });
        match text {
            Some(text) => {
                self.kept.insert(id, text);
            }
            None => {
                self.kept.remove(&id);
            }
        }
    }

    fn load_models(&self, provider: CopilotProvider) {
        let loader = Arc::clone(&self.services.models);
        let messages = self.messages.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-models".into())
            .spawn(move || {
                let models = loader(provider);
                let _ = messages.send(EngineMsg::ModelsLoaded(provider, models));
            });
    }

    /// The folders answers draw on: the knowledge folder, plus meeting notes
    /// when the user allows it.
    fn knowledge_folders(&self) -> (PathBuf, Option<PathBuf>) {
        (
            self.services.knowledge_dir.clone(),
            self.settings
                .use_past_meetings
                .then(|| self.services.notes_dir.clone()),
        )
    }

    pub(super) fn load_knowledge(&mut self) {
        if self.knowledge_loading {
            return;
        }
        self.knowledge_loading = true;
        self.knowledge_checked_at = Instant::now();
        let (documents, meetings) = self.knowledge_folders();
        let messages = self.messages.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-knowledge".into())
            .spawn(move || {
                let mut folders = vec![documents.as_path()];
                folders.extend(meetings.as_deref());
                let fingerprint = fingerprint(&folders);
                let knowledge = Arc::new(Knowledge::load(&documents, meetings.as_deref()));
                let _ = messages.send(EngineMsg::KnowledgeLoaded {
                    knowledge,
                    fingerprint,
                });
            });
    }

    /// Reloads the knowledge when its files have changed.
    fn check_knowledge(&mut self) {
        if self.knowledge_loading || self.knowledge_checked_at.elapsed() < KNOWLEDGE_CHECK_INTERVAL
        {
            return;
        }
        self.knowledge_checked_at = Instant::now();
        self.load_plan();
        let (documents, meetings) = self.knowledge_folders();
        let mut folders = vec![documents.as_path()];
        folders.extend(meetings.as_deref());
        if self.knowledge_fingerprint != Some(fingerprint(&folders)) {
            self.load_knowledge();
        }
    }

    pub(super) fn start_audio(&mut self) {
        if self.audio.is_some() {
            return;
        }
        if !self.settings.capture_microphone && !self.settings.capture_system_audio {
            (self.ui)(CopilotEvent::Listen(ListenState::Unavailable(
                "Turn on the microphone or system audio in settings.".into(),
            )));
            return;
        }
        (self.ui)(CopilotEvent::Listen(ListenState::Starting));
        let messages = self.messages.clone();
        let sink: AudioSink = Arc::new(move |message| {
            let _ = messages.send(EngineMsg::Audio(message));
        });
        match self.services.platform.start_audio(
            self.settings.capture_microphone,
            self.settings.capture_system_audio,
            sink,
        ) {
            Ok(audio) => {
                self.audio = Some(audio);
                self.paused = false;
                (self.ui)(CopilotEvent::Listen(ListenState::Listening));
            }
            Err(error) => {
                tracing::error!(%error, "copilot audio capture failed");
                (self.ui)(CopilotEvent::Listen(ListenState::Unavailable(error)));
            }
        }
    }

    pub(super) fn stop_audio(&mut self) {
        if let Some(audio) = self.audio.take() {
            audio.stop();
        }
    }

    /// Returns true when the session should end.
    pub(super) fn handle(&mut self, message: EngineMsg) -> bool {
        match message {
            EngineMsg::Action(action) => return self.handle_action(action),
            EngineMsg::Audio(message) => self.handle_audio(message),
            EngineMsg::Transcribed {
                speaker,
                start_ms,
                end_ms,
                text,
            } => self.handle_transcribed(speaker, start_ms, end_ms, text),
            EngineMsg::EarlyTranscribed { id, text } => self.handle_early_transcribed(id, text),
            EngineMsg::Live { speaker, event } => self.handle_live(speaker, event),
            EngineMsg::AnswerFinished { id, title, text } => {
                self.handle_answer_finished(id, title, text);
            }
            EngineMsg::InsightsFinished { id, result } => self.handle_insights(id, result),
            EngineMsg::TurnVerdict { id, respond } => {
                if let Some(turn) = self.pending_turn.as_mut().filter(|turn| turn.id == id) {
                    // Without a verdict, the wording decides.
                    turn.verdict = Some(respond.unwrap_or(turn.likely));
                }
                self.draft_confirmed_turn();
                self.evaluate_turn();
            }
            // The window answers with [`CopilotAction::Assist`] when the user
            // wants a line, and shows itself if hidden.
            EngineMsg::Hotkey(HotkeyCommand::Assist) => (self.ui)(CopilotEvent::AssistPressed),
            EngineMsg::Hotkey(HotkeyCommand::CatchUp) => {
                (self.ui)(CopilotEvent::Show);
                self.answer(AnswerKind::Quick(QuickAction::CatchUp))
            }
            EngineMsg::Hotkey(HotkeyCommand::Toggle) => (self.ui)(CopilotEvent::ToggleVisibility),
            EngineMsg::Hotkey(HotkeyCommand::Ask) => {
                (self.ui)(CopilotEvent::Show);
                (self.ui)(CopilotEvent::FocusAsk);
            }
            EngineMsg::ShowRequested => (self.ui)(CopilotEvent::Show),
            EngineMsg::KnowledgeLoaded {
                knowledge,
                fingerprint,
            } => {
                let summary = knowledge.summary();
                tracing::info!(
                    documents = summary.documents,
                    meetings = summary.meetings,
                    words = summary.words,
                    unreadable = summary.unreadable.len(),
                    "copilot knowledge loaded"
                );
                self.knowledge = knowledge;
                self.knowledge_fingerprint = Some(fingerprint);
                self.knowledge_loading = false;
                (self.ui)(CopilotEvent::Knowledge(summary));
                self.prime_answer_lanes();
                self.maybe_brief();
            }
            EngineMsg::WindowCaptured { at_ms, shot } => {
                self.looks.busy = false;
                match shot {
                    Ok(shot) => {
                        self.looks.shots.push((at_ms, Instant::now(), shot));
                        self.match_shots();
                    }
                    Err(error) => tracing::debug!(%error, "meeting window capture failed"),
                }
            }
            EngineMsg::WindowRead { voice, view } => self.handle_window_read(voice, view),
            EngineMsg::Rewritten { id, text } => self.keep_version(id, Some(text)),
            EngineMsg::Translated { line, text } => {
                if let Some(text) = text {
                    (self.ui)(CopilotEvent::Translation { line, text });
                }
            }
            EngineMsg::SelfChecked(contradiction) => {
                self.self_check_busy = false;
                if let Some(text) = contradiction {
                    tracing::info!("the user's documents contradict what they said");
                    (self.ui)(CopilotEvent::Alert(CopilotAlert {
                        kind: AlertKind::Contradiction,
                        text,
                        context: String::new(),
                    }));
                }
            }
            EngineMsg::BriefReady(brief) => {
                self.brief_busy = false;
                if let Some(brief) = brief {
                    (self.ui)(CopilotEvent::Brief(brief));
                }
            }
            EngineMsg::PlanRead { id, plan, reading } => self.handle_plan_read(id, &plan, reading),
            EngineMsg::Calendar(event) => self.handle_calendar(event),
            EngineMsg::HintRead {
                seq,
                question,
                hint,
                only_listening,
            } => self.handle_hint_read(seq, &question, hint, only_listening),
            EngineMsg::ModelsLoaded(provider, models) => {
                if provider == CopilotProvider::ChatgptSubscription {
                    self.chatgpt_models = models.iter().map(|model| model.id.clone()).collect();
                }
                if provider == self.settings.provider {
                    (self.ui)(CopilotEvent::Models(models));
                }
            }
        }
        false
    }

    pub(super) fn handle_action(&mut self, action: CopilotAction) -> bool {
        match action {
            CopilotAction::ToggleListening => {
                if self.audio.is_none() {
                    self.start_audio();
                } else {
                    self.paused = !self.paused;
                    if let Some(audio) = &self.audio {
                        audio.set_paused(self.paused);
                    }
                    (self.ui)(CopilotEvent::Listen(if self.paused {
                        ListenState::Paused
                    } else {
                        ListenState::Listening
                    }));
                }
            }
            CopilotAction::Assist => self.assist(),
            CopilotAction::Quick(action) => self.answer(AnswerKind::Quick(action)),
            CopilotAction::Ask(question) => {
                if let Some(note) = typed_note(&question) {
                    self.add_note(note.to_owned());
                } else if !question.trim().is_empty() {
                    self.answer(AnswerKind::Typed(question));
                }
            }
            CopilotAction::AnswerQuestion(question) => {
                self.answer(AnswerKind::Detected {
                    question,
                    automatic: false,
                });
            }
            CopilotAction::Cancel => self.cancel_answer(),
            CopilotAction::ClearAnswers => self.cancel_answer(),
            CopilotAction::UpdateSettings(settings) => self.update_settings(*settings),
            CopilotAction::OpenNotesFolder => {
                let _ = std::fs::create_dir_all(&self.services.notes_dir);
                self.services
                    .platform
                    .open(&self.services.notes_dir.to_string_lossy());
            }
            CopilotAction::OpenNotes => {
                if let Some(path) = &self.notes_path {
                    self.services.platform.open(&path.to_string_lossy());
                }
            }
            CopilotAction::OpenKnowledgeFolder => {
                let _ = std::fs::create_dir_all(&self.services.knowledge_dir);
                self.services
                    .platform
                    .open(&self.services.knowledge_dir.to_string_lossy());
                // Pick up new files soon after the user adds them.
                self.knowledge_checked_at = Instant::now()
                    .checked_sub(KNOWLEDGE_CHECK_INTERVAL - Duration::from_secs(3))
                    .unwrap_or_else(Instant::now);
            }
            CopilotAction::OpenUrl(url) => {
                if url.starts_with("https://") || url.starts_with("http://") {
                    self.services.platform.open(&url);
                }
            }
            CopilotAction::CopyText(text) => {
                self.services.platform.copy_text(&text);
                (self.ui)(CopilotEvent::Notice("Copied".into()));
            }
            CopilotAction::DraftEmail => {
                if let Some(draft) = &self.follow_up_email {
                    // Mail apps cut long links: such an email waits on the
                    // clipboard to be pasted in.
                    let (link, complete) = draft.mailto();
                    if !complete {
                        self.services.platform.copy_text(&draft.body);
                    }
                    self.services.platform.open(&link);
                    (self.ui)(CopilotEvent::Notice(if complete {
                        "Opening a draft in your mail app".into()
                    } else {
                        "Opening a draft; paste the email from your clipboard".into()
                    }));
                }
            }
            CopilotAction::SendToLeadlord => self.send_to_leadlord(),
            CopilotAction::Rewrite { id, style, text } => self.rewrite(id, style, &text),
            CopilotAction::KeepVersion { id, text } => self.keep_version(id, text),
            CopilotAction::NameSpeaker { voice, name } => {
                self.roster.note(voice, &name, Clue::User);
                tracing::info!(voice, named = !name.trim().is_empty(), "speaker named");
                self.publish_speakers();
                self.maybe_brief();
            }
            CopilotAction::AskPlanned(index) => self.ask_planned(index),
            CopilotAction::TickPlanned { index, done } => self.tick_planned(index, done),
            CopilotAction::KeepOpen => {}
            CopilotAction::End => return true,
        }
        false
    }

    pub(super) fn update_settings(&mut self, settings: CopilotSettings) {
        let previous = std::mem::replace(&mut self.settings, settings);
        if previous.mode != self.settings.mode {
            // Their own choice mid-call replaces the plan's and is kept.
            self.tracker.saved_mode = None;
        }
        // The meeting type a plan brought is for this meeting only.
        let mut saved = self.settings.clone();
        saved.mode = self.tracker.saved_mode.unwrap_or(saved.mode);
        if let Err(error) = crate::copilot::store::save(&self.services.settings_path, &saved) {
            tracing::error!(%error, "could not save copilot settings");
            (self.ui)(CopilotEvent::Notice("Settings could not be saved".into()));
        }
        tracing::info!(settings = ?self.settings.redacted(), "copilot settings updated");
        (self.ui)(CopilotEvent::Settings(Box::new(self.settings.clone())));
        if previous.provider != self.settings.provider {
            self.load_models(self.settings.provider);
        }
        if previous.use_past_meetings != self.settings.use_past_meetings {
            self.knowledge_fingerprint = None;
            self.load_knowledge();
        }
        if previous.mode != self.settings.mode
            || previous.meeting_goal != self.settings.meeting_goal
        {
            self.rebuild_checklist();
        }
        if previous.mode != self.settings.mode
            || previous.profile != self.settings.profile
            || previous.custom_instructions != self.settings.custom_instructions
            || previous.translate_to != self.settings.translate_to
            || previous.provider != self.settings.provider
            || previous.web_search != self.settings.web_search
            || previous.answer_models != self.settings.answer_models
            || previous.fast_models != self.settings.fast_models
        {
            self.drop_ghost();
            self.prime_answer_lanes();
        }
        if previous.auto_answer != self.settings.auto_answer {
            self.drop_ghost();
        }
        if previous.capture_microphone != self.settings.capture_microphone
            || previous.capture_system_audio != self.settings.capture_system_audio
        {
            self.stop_audio();
            self.start_audio();
        }
    }

    /// Shows the bar's most pressing lasting problem, or clears it.
    pub(super) fn refresh_problem(&mut self) {
        let problem = self
            .transcription_problem
            .clone()
            .or_else(|| self.capture_problems.iter().flatten().next().cloned())
            .or_else(|| self.hearing_problem.map(str::to_owned))
            .or_else(|| self.insights_problem.clone());
        if problem != self.shown_problem {
            self.shown_problem = problem.clone();
            (self.ui)(CopilotEvent::Problem(problem));
        }
    }

    /// The user's name as the other side would say it.
    pub(super) fn user_name(&self) -> String {
        let name = self.settings.user_name.trim();
        if name.is_empty() {
            self.services.account_name.trim().to_owned()
        } else {
            name.to_owned()
        }
    }

    /// The quickest model, for small side jobs that must keep pace.
    pub(super) fn quick_settings(&self) -> CopilotSettings {
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.provider.default_fast_model());
        settings
    }

    /// Keeps something the user typed for the notes.
    pub(super) fn add_note(&mut self, note: String) {
        let at_ms = self.elapsed_ms();
        self.record(Entry::Note {
            at_ms,
            text: note.clone(),
        });
        self.my_notes.push((at_ms, note.clone()));
        (self.ui)(CopilotEvent::Note { at_ms, text: note });
        (self.ui)(CopilotEvent::Notice("Note saved".into()));
    }

    /// Switches the saved answer and draft models to the ones that actually
    /// answered when the service rejected the chosen ones, so the header
    /// names the real model and later sessions skip the failed request.
    pub(super) fn adopt_working_models(&mut self) {
        let answer = replacement_for(&self.settings.answer_model());
        let fast = replacement_for(&self.settings.fast_model());
        if answer.is_none() && fast.is_none() {
            return;
        }
        let mut settings = self.settings.clone();
        let mut switched = Vec::new();
        if let Some(model) = answer {
            switched.push(format!("{} \u{2192} {model}", settings.answer_model()));
            settings.set_answer_model(model);
        }
        if let Some(model) = fast {
            switched.push(format!("{} \u{2192} {model}", settings.fast_model()));
            settings.set_fast_model(model);
        }
        tracing::info!(?switched, "switched to the models the service accepts");
        self.update_settings(settings);
        (self.ui)(CopilotEvent::Notice(format!(
            "Your plan doesn't offer that model; using {}",
            switched.join(", ")
        )));
    }

    /// Runs periodic work; returns true when the session should end.
    pub(super) fn tick(&mut self) -> bool {
        self.check_knowledge();
        if self
            .ghost
            .as_ref()
            .is_some_and(|ghost| ghost.started.elapsed() > GHOST_TTL)
        {
            self.drop_ghost();
        }
        self.maybe_keep_cache_warm();
        if !self.pending_mine.is_empty() {
            self.resolve_pending_mine(false);
        }
        self.evaluate_turn();
        self.maybe_request_insights();
        self.maybe_read_plan();
        self.maybe_prompt_plan();
        self.maybe_look_at_window();
        self.check_hearing();
        match self.session_over() {
            Some(reason) => {
                tracing::info!(reason, "copilot session ending on its own");
                (self.ui)(CopilotEvent::Notice(format!("Wrapping up: {reason}")));
                true
            }
            None => false,
        }
    }

    /// Why the session is over without the user ending it: the meeting it
    /// listened to ended and the line went quiet, or no one has spoken for
    /// a long time. A forgotten session never keeps listening.
    fn session_over(&mut self) -> Option<&'static str> {
        if self.ending {
            return None;
        }
        if self
            .meeting_checked_at
            .is_none_or(|at| at.elapsed() >= MEETING_CHECK_INTERVAL)
        {
            self.meeting_checked_at = Some(Instant::now());
            if self.services.platform.meeting_signal().is_some() {
                self.meeting_seen = true;
                self.meeting_gone_since = None;
            } else if self.meeting_seen && self.meeting_gone_since.is_none() {
                tracing::info!("the meeting is no longer detected");
                self.meeting_gone_since = Some(Instant::now());
            }
        }
        let quiet = self.last_heard.elapsed();
        if quiet >= MEETING_OVER_QUIET
            && self
                .meeting_gone_since
                .is_some_and(|since| since.elapsed() >= MEETING_OVER_QUIET)
        {
            return Some("the meeting ended");
        }
        (quiet >= IDLE_END && !self.paused).then_some("no one has spoken for 15 minutes")
    }
}
