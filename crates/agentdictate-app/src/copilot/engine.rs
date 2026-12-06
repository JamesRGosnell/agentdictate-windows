//! The meeting copilot session: audio in, transcript and answers out.
//!
//! One engine thread owns all session state. Audio processing, transcription
//! workers, and answer streams run on their own threads and report back
//! through [`EngineMsg`]; streamed answer text goes straight to the UI so a
//! busy engine never delays the words the user is waiting for.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

use agentdictate_core::{
    AlertKind, AnswerStatus, BrainSource, CallView, ChecklistItem, CopilotAction, CopilotAlert,
    CopilotEffort, CopilotEvent, CopilotInsights, CopilotProvider, CopilotSettings, EmailDraft,
    Grounding, HeardSpan, INSTANT_GUIDANCE, JUDGE_TRANSCRIPT_CHARS, ListenState, MeetingNotes,
    ModelChoice, NotesExtras, QuickAction, RewriteEngine, RewriteStyle, Scorecard, Speaker,
    SpeakerLabels, TranscriptLine, TurnContext, WrittenChoice, answer_system_prompt,
    answer_user_prompt, asked_again, call_state_context, call_view_system_prompt,
    call_view_user_prompt, combined_answer, detected_question_instruction, insights_system_prompt,
    insights_user_prompt_with, is_echo_of, judge_transcript, kept_talking, language_name,
    meeting_checklist, meeting_notes_with, mentions_name, notes_prompt, only_listening,
    parse_call_view, parse_insights, parse_meeting_notes, parse_self_check, parse_translation,
    question_pause_ms, render_transcript, researched_guidance, rewrite_instruction,
    self_check_system_prompt, self_check_user_prompt, since_user_spoke_ms, split_follow_up,
    split_grounding, states_a_figure, translation_system_prompt, turn_candidate,
    turn_judge_system_prompt, turn_judge_user_prompt, turn_likely_question, typed_note,
    typed_question_instruction, utterance_similarity, written_answer_instruction, written_choice,
};

use agentdictate_core::ENDED_TURN_PAUSE_MS;

use super::{
    journal::{self, Entry, Journal},
    knowledge::{Knowledge, fingerprint},
    live::{LiveCommand, LiveEvent, LiveFactory, LiveStream},
    names::{Clue, Roster},
    providers::{
        AnswerProvider, AnswerRequest, DOCUMENT_MAX_TOKENS, complete, complete_document,
        judge_turn, replacement_for,
    },
    reveal::RevealGate,
    stream::StreamEvent,
    vad::{SegmentEvent, Utterance, wav_bytes},
    voices::{VoiceTracker, voice_print},
};

const TRANSCRIPTION_WORKERS: usize = 3;
/// Provisional utterances whose early transcripts are kept at once; a few
/// cover two playback devices carrying the same call.
const MAX_EARLY_TRANSCRIPTS: usize = 4;
const ANSWER_TRANSCRIPT_CHARS: usize = 24_000;
const INSIGHTS_TRANSCRIPT_CHARS: usize = 8_000;
const INSIGHTS_INTERVAL: Duration = Duration::from_secs(20);
/// New transcript lines required before insights are refreshed.
const INSIGHTS_MIN_NEW_LINES: usize = 2;
const AUTO_ANSWER_COOLDOWN: Duration = Duration::from_secs(6);
/// How often the knowledge folders are checked for added or edited files.
const KNOWLEDGE_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// Connections opened when a session starts: the judge, the instant draft,
/// and the researched answer run at the same time.
const WARM_CONNECTIONS: usize = 3;
/// Judgments asked for at once where requests are billed singly: most come
/// back in about a second but one in ten takes twice that, and the first
/// to arrive decides.
const RACED_JUDGES: usize = 2;
/// Longest the researched answer waits for the instant draft it continues.
const INSTANT_WAIT: Duration = Duration::from_secs(8);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(25);
const IDLE_TICK: Duration = Duration::from_millis(250);
/// How long the wrap-up stays open when the user leaves it alone.
const WRAP_UP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Longest the notes' summary is waited for, a second attempt included. The
/// transcript is already saved by then, and a service that goes quiet is
/// given up on sooner.
const NOTES_WAIT: Duration = Duration::from_secs(120);
const ECHO_WAIT: Duration = Duration::from_secs(4);
/// Longest a microphone line waits for the other side to finish speaking;
/// covers the longest system-audio utterance (18 s) plus its transcription.
const ECHO_WAIT_WHILE_SPEAKING: Duration = Duration::from_secs(30);
/// System-audio speech within this much of a microphone line can be its
/// source. Echo is heard while they speak, so this only absorbs timing drift
/// between the two captures; a reply that starts after they finish is kept.
const ECHO_WINDOW_MS: u64 = 500;
/// Turns still waiting this long, for example while sound keeps playing, are
/// dropped as stale.
const TURN_EXPIRY: Duration = Duration::from_secs(8);
/// Longest the fast model's judgment is awaited before deciding from the
/// wording alone.
const TURN_VERDICT_WAIT: Duration = Duration::from_secs(3);
/// Longest a line worded like a question waits for the judgment when the
/// user is talking with one person. The judge mostly catches questions put
/// to someone else, which such a call rarely has, and it can take seconds.
const ONE_ON_ONE_VERDICT_WAIT: Duration = Duration::from_millis(1_500);
/// The user spoke this recently, so they are in the conversation.
const ONE_ON_ONE_RECENT_MS: u64 = 120_000;
/// How long the other side must have been speaking before the meeting
/// window is read for who it shows speaking: apps highlight the speaker
/// after a moment.
const LOOK_AFTER: Duration = Duration::from_millis(1_200);
/// Least time between two captures of the meeting window.
const LOOK_INTERVAL: Duration = Duration::from_secs(4);
/// Meeting-window readings per session, so a call nobody can be named in
/// costs little.
const MAX_WINDOW_READINGS: usize = 40;
/// Readings in a row without a call in view before the window is left alone
/// for [`LOOK_PAUSE`].
const MISSES_BEFORE_PAUSE: u8 = 3;
const LOOK_PAUSE: Duration = Duration::from_secs(180);
/// Captures not matched to a voice within this time are dropped.
const SHOT_TTL: Duration = Duration::from_secs(30);
/// Slack when matching a capture to the speech it was taken during.
const SHOT_SLACK_MS: u64 = 300;
/// Primers shorter than this are cheap to read cold; longer ones are sent
/// once at the start so the first answer reuses them.
const PRIME_MIN_CHARS: usize = 4_000;
/// How long a silent ghost pre-draft stays fresh for an instant `Ctrl+Enter`
/// reveal while `auto_answer` is off.
const GHOST_TTL: Duration = Duration::from_secs(20);
/// Substantive non-question lines of at least this many words (such as
/// objections) also trigger a ghost pre-draft on billed API providers.
const GHOST_MIN_WORDS: usize = 6;
/// Keep Anthropic's 5-minute ephemeral prompt cache warm during active calls.
const ANTHROPIC_CACHE_KEEPALIVE: Duration = Duration::from_secs(260);
/// Only send cache keep-warm pings while someone spoke this recently.
const CACHE_KEEPALIVE_ACTIVE_CALL: Duration = Duration::from_secs(5 * 60);
/// The Claude model that rewrites through the claude CLI.
const CLAUDE_REWRITE_MODEL: &str = "sonnet";
/// Claude Sonnet on the Anthropic API, used for rewrites when its key is
/// saved: it starts a line in under a second, the CLI in about five.
const CLAUDE_API_REWRITE_MODEL: &str = "claude-sonnet-5-5";
/// Names seen in the meeting window kept for the user to pick from.
const MAX_SEEN_NAMES: usize = 16;
/// How often the desktop is checked for the meeting still going on.
const MEETING_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// Once the meeting app has let go of the call, the session ends after this
/// long without anyone speaking.
const MEETING_OVER_QUIET: Duration = Duration::from_secs(60);
/// A session no one has spoken in for this long ends, meeting or not.
const IDLE_END: Duration = Duration::from_secs(15 * 60);
/// Answers left streaming while a newer one takes the top of the panel.
const MAX_BACKGROUND_ANSWERS: usize = 2;
/// How long the user talks with nothing heard from the other side before
/// the bar says so.
const DEAF_AFTER: Duration = Duration::from_secs(90);
const DEAF_MIN_MY_LINES: usize = 3;
/// The user spoke this recently, so they are still talking.
const STILL_TALKING: Duration = Duration::from_secs(20);
/// A level from the other side's audio at or above this (about -48 dBFS)
/// is sound, even if not speech; below it is the near silence of audio
/// that no longer reaches the copilot.
const THEM_SOUND_LEVEL: f32 = 0.15;
/// An insights request out this long is given up on and asked again.
const INSIGHTS_GIVE_UP: Duration = Duration::from_secs(60);
/// Insights failures in a row before the bar says so.
const INSIGHTS_FAILURES_SHOWN: u8 = 3;
/// The least time between two alerts that the user was mentioned.
const MENTION_COOLDOWN: Duration = Duration::from_secs(30);
/// How much conversation a mention alert shows before the mention.
const MENTION_CONTEXT_MS: u64 = 30_000;
/// The least time between two checks of the user's own statements.
const SELF_CHECK_GAP: Duration = Duration::from_secs(8);
/// How long the notes-ready bar stays after the user ended the meeting.
const NOTES_READY_WAIT: Duration = Duration::from_secs(25);
/// A line from the other side transcribed this long after it was said is
/// not judged or answered.
const LATE_LINE: Duration = Duration::from_secs(20);
const HEARING_PROBLEM: &str = "Can't hear the other side. Check that the call plays through your default speakers or headset.";
const HEARING_LOST_PROBLEM: &str = "Can't hear the other side any more. Check that the call still plays through your default speakers or headset.";

/// Audio pipeline output, independent of the capture backend.
#[derive(Clone, Debug)]
pub(crate) enum AudioMsg {
    Level {
        speaker: Speaker,
        level: f32,
    },
    Speaking {
        speaker: Speaker,
        active: bool,
    },
    /// The next stretch of speech in progress, for streaming transcription.
    Speech {
        speaker: Speaker,
        start_sample: u64,
        samples: Vec<i16>,
    },
    /// Speech that paused long enough to have ended, sent ahead of its
    /// [`AudioMsg::Utterance`] so transcription can start early.
    Provisional {
        speaker: Speaker,
        utterance: Utterance,
    },
    /// Speech went on after a provisional pause.
    Resumed {
        speaker: Speaker,
    },
    Utterance {
        speaker: Speaker,
        utterance: Utterance,
    },
    Problem(String),
    /// Informational capture state, such as active echo cancellation.
    Status(String),
    /// A side's capture stopped and could not be started again, or with
    /// `None`, works again.
    CaptureLost {
        speaker: Speaker,
        problem: Option<String>,
    },
}

impl AudioMsg {
    /// Messages for a segmenter event. A finished utterance is sent before the
    /// end of speech, so the engine never sees a speaker go quiet without the
    /// speech it judges echo and questions against.
    pub(crate) fn from_segment(speaker: Speaker, event: SegmentEvent) -> Vec<Self> {
        match event {
            SegmentEvent::SpeechStarted => vec![Self::Speaking {
                speaker,
                active: true,
            }],
            SegmentEvent::SpeechDiscarded => vec![Self::Speaking {
                speaker,
                active: false,
            }],
            SegmentEvent::Speech {
                start_sample,
                samples,
            } => vec![Self::Speech {
                speaker,
                start_sample,
                samples,
            }],
            SegmentEvent::Provisional(utterance) => vec![Self::Provisional { speaker, utterance }],
            SegmentEvent::Resumed => vec![Self::Resumed { speaker }],
            SegmentEvent::Utterance(utterance) => vec![
                Self::Utterance { speaker, utterance },
                Self::Speaking {
                    speaker,
                    active: false,
                },
            ],
        }
    }
}

pub(crate) trait AudioControl: Send {
    fn set_paused(&self, paused: bool);
    /// Stops capture, flushing any utterance in progress through the sink.
    fn stop(self: Box<Self>);
}

pub(crate) type AudioSink = Arc<dyn Fn(AudioMsg) + Send + Sync>;

/// Desktop services the engine needs from the host platform.
pub(crate) trait Platform: Send + Sync {
    fn start_audio(
        &self,
        microphone: bool,
        system_audio: bool,
        sink: AudioSink,
    ) -> Result<Box<dyn AudioControl>, String>;
    fn capture_screen(&self) -> Result<Vec<u8>, String>;
    /// The meeting app's window, or the screen when none is found.
    fn capture_call_window(&self) -> Result<CallShot, String>;
    /// Why the desktop looks like a meeting is in progress, or `None`.
    fn meeting_signal(&self) -> Option<String>;
    fn copy_text(&self, text: &str);
    fn open(&self, target: &str);
}

/// A capture of the meeting app's window.
#[derive(Clone, Debug)]
pub(crate) struct CallShot {
    /// The window's title, when a meeting window was found.
    pub title: Option<String>,
    pub jpeg: Arc<Vec<u8>>,
}

pub(crate) type ProviderFactory =
    Arc<dyn Fn(&CopilotSettings) -> Result<Box<dyn AnswerProvider>, String> + Send + Sync>;
pub(crate) type Transcriber = Arc<dyn Fn(Vec<u8>, &str) -> Result<String, String> + Send + Sync>;
pub(crate) type ModelLoader = Arc<dyn Fn(CopilotProvider) -> Vec<ModelChoice> + Send + Sync>;
pub(crate) type UiSink = Arc<dyn Fn(CopilotEvent) + Send + Sync>;
pub(crate) type BrainReader =
    Arc<dyn Fn(&CopilotSettings, &str) -> Result<String, String> + Send + Sync>;

pub(crate) struct Services {
    pub platform: Arc<dyn Platform>,
    pub providers: ProviderFactory,
    pub brain: BrainReader,
    pub transcriber: Transcriber,
    pub models: ModelLoader,
    pub settings_path: PathBuf,
    pub notes_dir: PathBuf,
    /// Documents the user wants answers to draw on.
    pub knowledge_dir: PathBuf,
    pub language: String,
    /// Streams speech for live transcription; `None` transcribes by upload.
    pub live: Option<LiveFactory>,
    /// The user's name from the computer's account, for the mention alert.
    pub account_name: String,
    /// Reads a calendar feed from an address or a file.
    pub fetch: Fetcher,
    /// Sends a finished meeting, as JSON, to an address.
    pub post: Poster,
    /// Sends a saved meeting to Leadlord HQ, by its notes file's name.
    pub leadlord: LeadlordSender,
}

pub(crate) type Fetcher = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
pub(crate) type Poster = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;
pub(crate) type LeadlordSender =
    Arc<dyn Fn(&CopilotSettings, &str, &MeetingNotes) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HotkeyCommand {
    Assist,
    Toggle,
    Ask,
    CatchUp,
}

pub(crate) enum EngineMsg {
    Action(CopilotAction),
    Audio(AudioMsg),
    Transcribed {
        speaker: Speaker,
        start_ms: u64,
        end_ms: u64,
        text: Result<String, String>,
    },
    /// News from a side's streaming transcription.
    Live {
        speaker: Speaker,
        event: LiveEvent,
    },
    /// A provisional utterance's transcript.
    EarlyTranscribed {
        id: u64,
        text: Result<String, String>,
    },
    AnswerFinished {
        id: u64,
        title: String,
        text: String,
    },
    InsightsFinished {
        /// Which request this answers; a request given up on is ignored.
        id: u64,
        result: Result<Option<CopilotInsights>, String>,
    },
    /// Whether the user should respond to a turn; `None` when the judge failed.
    TurnVerdict {
        id: u64,
        respond: Option<bool>,
    },
    Hotkey(HotkeyCommand),
    ShowRequested,
    ModelsLoaded(CopilotProvider, Vec<ModelChoice>),
    KnowledgeLoaded {
        knowledge: Arc<Knowledge>,
        fingerprint: u64,
    },
    /// The meeting window, captured while the other side spoke.
    WindowCaptured {
        at_ms: u64,
        shot: Result<CallShot, String>,
    },
    /// A rewrite of an answer's line finished with this text.
    Rewritten {
        id: u64,
        text: String,
    },
    /// Who the meeting window showed speaking while `voice` spoke.
    WindowRead {
        voice: u8,
        view: Result<Option<CallView>, String>,
    },
    /// A transcript line in the user's language, when it needed translating.
    Translated {
        line: u64,
        text: Option<String>,
    },
    /// What the user's documents contradict in something the user said.
    SelfChecked(Option<String>),
    /// What to know about the people on the call, from earlier meetings.
    BriefReady(Option<String>),
    /// The calendar's meeting for now, if it has one.
    Calendar(Option<super::calendar::CalendarEvent>),
}

struct TranscriptionJob {
    speaker: Speaker,
    start_ms: u64,
    end_ms: u64,
    wav: Vec<u8>,
    /// Set for a provisional utterance, whose transcript is used only if
    /// the utterance ends as it stood.
    early: Option<u64>,
    queued_at: Instant,
}

/// Wait for a complete draft so research can continue it without repetition,
/// but stop promptly when the question or answer has been cancelled.
fn wait_for_instant(done: &Receiver<()>, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + INSTANT_WAIT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        match done.recv_timeout(left.min(CANCEL_CHECK_INTERVAL)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                return !cancel.load(Ordering::Relaxed);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Wait for a ghost pre-draft to be revealed by `Ctrl+Enter`, stopping
/// promptly on cancel, discard, or expiry without ever running research.
fn wait_for_reveal(reveal: &Receiver<bool>, cancel: &AtomicBool, deadline: Instant) -> bool {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        match reveal.recv_timeout(left.min(CANCEL_CHECK_INTERVAL)) {
            Ok(true) => return !cancel.load(Ordering::Relaxed),
            Ok(false) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Fewer new samples than this (100 ms) are not committed on their own:
/// the service needs at least that much audio to transcribe.
const MIN_COMMIT_SAMPLES: usize = 1_600;

/// Whether a final line asks what was judged from its partial words.
fn same_question(partial: &str, line: &str) -> bool {
    let partial = partial.trim();
    // A line that goes on past the question asks something more.
    line.trim_end().ends_with(partial) || utterance_similarity(partial, line) >= 0.7
}

/// After a stream fails, its side uploads speech for this long before
/// streaming is tried again.
const LIVE_RETRY_AFTER: Duration = Duration::from_secs(120);

/// One side's streaming transcription.
#[derive(Default)]
struct LiveLane {
    stream: Option<LiveStream>,
    /// The stream failed; this side is transcribed by upload until then.
    failed_until: Option<Instant>,
    /// The utterance being streamed, by its first sample.
    utterance: Option<u64>,
    /// Samples of that utterance appended, and of those, committed.
    appended: usize,
    committed: usize,
    /// Commits of that utterance, in order.
    tags: Vec<u64>,
    /// Finished text by commit.
    texts: HashMap<u64, String>,
    /// Transcriptions waiting on commits, kept whole so a failed stream can
    /// hand them to the upload path.
    waiting: Vec<LiveWaiting>,
    /// Text heard so far of speech not yet transcribed in full.
    partial: String,
}

struct LiveWaiting {
    job: TranscriptionJob,
    tags: Vec<u64>,
}

impl LiveLane {
    fn failed(&self) -> bool {
        self.failed_until
            .is_some_and(|until| Instant::now() < until)
    }
}

const fn lane_index(speaker: Speaker) -> usize {
    match speaker {
        Speaker::Me => 0,
        Speaker::Them => 1,
    }
}

/// A provisional utterance being transcribed ahead of its end.
struct EarlyTranscript {
    id: u64,
    speaker: Speaker,
    start_sample: u64,
    samples: usize,
    text: Option<Result<String, String>>,
    /// The finished utterance's times, once it turned out to be this one.
    adopted: Option<(u64, u64)>,
}

struct ThemSpan {
    start_ms: u64,
    end_ms: u64,
    text: Option<String>,
    /// The other side's voice that spoke, when told apart.
    voice: Option<u8>,
}

/// A line from the other side that may call for the user to respond.
struct PendingTurn {
    id: u64,
    text: String,
    end_ms: u64,
    /// The other side's voice that spoke the line, when told apart.
    voice: Option<u8>,
    verdict: Option<bool>,
    /// Worded like a question, so an answer is drafted before the verdict.
    likely: bool,
    draft: Option<Draft>,
    heard: Instant,
    /// Started from words still being heard; waits for the line to be
    /// final before it can be shown, and is redone if the line changed.
    awaiting_final: bool,
    /// The transcription service judged the turn complete from its words.
    ended: bool,
}

impl PendingTurn {
    /// Quiet the other side must keep before the answer shows.
    fn pause_ms(&self) -> u64 {
        if self.ended {
            ENDED_TURN_PAUSE_MS
        } else {
            question_pause_ms(&self.text)
        }
    }
}

/// An answer drafted ahead of the verdict, hidden until confirmed.
struct Draft {
    id: u64,
    gate: Arc<RevealGate>,
    /// Title and text, when the draft finished while still hidden.
    finished: Option<(String, String)>,
}

/// Reading names from the meeting app's window while the other side speaks.
#[derive(Default)]
struct WindowLooks {
    /// When the other side's current speech began.
    speech_started: Option<Instant>,
    /// The current speech was captured already.
    captured: bool,
    /// A capture or reading is under way.
    busy: bool,
    last_capture: Option<Instant>,
    /// Captures waiting for the voice that was speaking.
    shots: Vec<(u64, Instant, CallShot)>,
    readings: usize,
    misses: u8,
    resume_at: Option<Instant>,
}

struct PendingMine {
    line: TranscriptLine,
    end_ms: u64,
    deadline: Instant,
}

struct ActiveAnswer {
    id: u64,
    cancel: Arc<AtomicBool>,
    gate: Arc<RevealGate>,
}

/// A hidden instant draft pre-computed while `auto_answer` is off so pressing
/// `Ctrl+Enter` reveals a smart answer at 0 ms without waiting.
struct GhostDraft {
    id: u64,
    question: String,
    started: Instant,
    cancel: Arc<AtomicBool>,
    gate: Arc<RevealGate>,
    /// Signals the worker to run researched follow-up once revealed.
    reveal_tx: Option<Sender<bool>>,
    /// Saved if the instant draft finished before the user revealed it.
    finished: Option<(String, String)>,
    /// Set when promoted to `active_answer` so dropping does not cancel it.
    promoted: bool,
}

impl Drop for GhostDraft {
    fn drop(&mut self) {
        if !self.promoted {
            self.cancel.store(true, Ordering::Relaxed);
            if let Some(tx) = self.reveal_tx.take() {
                let _ = tx.send(false);
            }
        }
    }
}

struct LaunchedAnswer {
    id: u64,
    gate: Arc<RevealGate>,
    cancel: Arc<AtomicBool>,
    reveal_tx: Option<Sender<bool>>,
}

/// Engine state, owned by the engine thread.
pub(crate) struct Engine {
    services: Services,
    settings: CopilotSettings,
    ui: UiSink,
    messages: Sender<EngineMsg>,
    started: Instant,
    /// When the session started, for the notes.
    started_at: chrono::DateTime<chrono::Local>,
    session_key: String,
    /// What the notes need, kept on disk as the meeting goes.
    journal: Journal,
    audio: Option<Box<dyn AudioControl>>,
    paused: bool,
    jobs: Option<Sender<TranscriptionJob>>,
    in_flight: Arc<AtomicUsize>,
    early: Vec<EarlyTranscript>,
    next_early: u64,
    live: [LiveLane; 2],
    next_live_tag: u64,
    transcript: Vec<TranscriptLine>,
    next_line: u64,
    them_spans: VecDeque<ThemSpan>,
    voices: VoiceTracker,
    roster: Roster,
    /// Names the meeting window showed, offered when the user names a voice.
    seen_names: Vec<String>,
    looks: WindowLooks,
    /// A meeting was detected during this session.
    meeting_seen: bool,
    /// When the detected meeting stopped being detected.
    meeting_gone_since: Option<Instant>,
    meeting_checked_at: Option<Instant>,
    /// When anyone last started speaking.
    last_heard: Instant,
    pending_mine: Vec<PendingMine>,
    them_speaking: bool,
    /// When the other side's speech stopped, on the session clock, while a
    /// pause that may end it is under way.
    them_pause: Option<u64>,
    pending_turn: Option<PendingTurn>,
    next_turn: u64,
    /// Drafts discarded unseen, kept out of the meeting notes.
    discarded: HashSet<u64>,
    knowledge: Arc<Knowledge>,
    knowledge_fingerprint: Option<u64>,
    knowledge_loading: bool,
    knowledge_checked_at: Instant,
    /// Hash of the system prompt last primed onto the answer lanes.
    primed_system_hash: Option<u64>,
    /// Last time the primed system prompt cache was touched on Anthropic.
    last_cache_touch: Option<Instant>,
    /// Pre-drafted spoken answer held hidden until `Ctrl+Enter`.
    ghost: Option<GhostDraft>,
    notes_path: Option<PathBuf>,
    /// The follow-up email written with the notes.
    follow_up_email: Option<EmailDraft>,
    /// The meeting on its way to Leadlord.
    sending: Option<std::thread::JoinHandle<()>>,
    next_answer: u64,
    /// The newest answer in progress.
    active_answer: Option<ActiveAnswer>,
    /// Earlier answers still streaming in front of the user.
    background: Vec<ActiveAnswer>,
    /// What the user typed to keep, by session offset.
    my_notes: Vec<(u64, String)>,
    /// Things the user promised, oldest first.
    promises: Vec<String>,
    checklist: Vec<ChecklistItem>,
    /// The other side's audio was heard at least once.
    them_heard: bool,
    /// When the other side last started speaking, and when any sound was
    /// last heard from them.
    them_last_heard: Option<Instant>,
    them_last_sound: Option<Instant>,
    /// What the bar says about hearing the other side, if anything.
    hearing_problem: Option<&'static str>,
    /// A capture source that stopped and could not be restarted, by side.
    capture_problems: [Option<String>; 2],
    insights_failures: u8,
    insights_problem: Option<String>,
    /// The problem the bar shows now.
    shown_problem: Option<String>,
    last_mention: Option<Instant>,
    self_check_busy: bool,
    last_self_check: Option<Instant>,
    /// People already covered by a brief.
    briefed: HashSet<String>,
    brief_busy: bool,
    /// The calendar's meeting for this session.
    calendar: Option<super::calendar::CalendarEvent>,
    /// How long the notes-ready bar waits for the user.
    notes_ready_wait: Duration,
    /// Answers shown this session, for the notes: id, title, and text.
    answers: Vec<(u64, String, String)>,
    /// The rewritten lines the user kept, by answer.
    kept: std::collections::HashMap<u64, String>,
    /// Stops the rewrite in progress.
    rewrite_cancel: Option<Arc<AtomicBool>>,
    last_auto_question: Option<(String, Instant)>,
    insights_in_flight: bool,
    /// The insights request in flight, by number.
    insights_request: u64,
    last_insights_at: Option<Instant>,
    lines_at_last_insights: usize,
    insights: CopilotInsights,
    chatgpt_models: Vec<String>,
    ending: bool,
    /// The transcription error shown on the bar, until one succeeds.
    transcription_problem: Option<String>,
    /// Run once the session stops listening, before its notes are written.
    on_stop_listening: Option<Box<dyn FnOnce() + Send>>,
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
            notes_path: None,
            follow_up_email: None,
            sending: None,
            next_answer: 1,
            active_answer: None,
            background: Vec::new(),
            my_notes: Vec::new(),
            promises: Vec::new(),
            checklist: Vec::new(),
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

    fn elapsed_ms(&self) -> u64 {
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
    fn record(&self, entry: Entry) {
        if self.settings.save_notes {
            self.journal.append(&entry);
        }
    }

    /// Keeps a shown answer for the notes.
    fn keep_answer(&mut self, id: u64, title: String, text: String) {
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

    fn start_transcription_workers(&mut self) {
        let (jobs, queue) = mpsc::channel::<TranscriptionJob>();
        let queue = Arc::new(Mutex::new(queue));
        for index in 0..TRANSCRIPTION_WORKERS {
            let queue = Arc::clone(&queue);
            let transcriber = Arc::clone(&self.services.transcriber);
            let messages = self.messages.clone();
            let in_flight = Arc::clone(&self.in_flight);
            let language = self.services.language.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("copilot-transcribe-{index}"))
                .spawn(move || {
                    loop {
                        let job = match queue.lock() {
                            Ok(queue) => queue.recv(),
                            Err(_) => return,
                        };
                        let Ok(job) = job else { return };
                        let queue_wait_ms = job.queued_at.elapsed().as_millis() as u64;
                        let started = Instant::now();
                        let text = transcriber(job.wav, &language);
                        tracing::info!(
                            speaker = ?job.speaker,
                            audio_ms = job.end_ms.saturating_sub(job.start_ms),
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            ok = text.is_ok(),
                            early = job.early.is_some(),
                            queue_wait_ms,
                            "copilot utterance transcribed"
                        );
                        in_flight.fetch_sub(1, Ordering::AcqRel);
                        let message = match job.early {
                            Some(id) => EngineMsg::EarlyTranscribed { id, text },
                            None => EngineMsg::Transcribed {
                                speaker: job.speaker,
                                start_ms: job.start_ms,
                                end_ms: job.end_ms,
                                text,
                            },
                        };
                        if messages.send(message).is_err() {
                            return;
                        }
                    }
                });
            if let Err(error) = spawned {
                tracing::error!(%error, "could not start copilot transcription worker");
            }
        }
        self.jobs = Some(jobs);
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

    /// Signs in and opens connections before the first question, one per
    /// lane that runs at once (judge, instant draft, researched answer), so
    /// the first answer is as quick as later ones.
    fn warm_up(&self) {
        if self.settings.provider == CopilotProvider::ClaudeCode {
            // Each request starts a CLI process; there is nothing to keep warm.
            return;
        }
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.provider.default_fast_model());
        let request = AnswerRequest {
            system: "Reply with OK.".to_owned(),
            user: "OK?".to_owned(),
            image_jpeg: None,
            model: settings.answer_model(),
            // Warm-up only opens TLS connections; no reasoning needed.
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 16,
            cache_key: format!("{}-warm-up", self.session_key),
        };
        // Each raced judgment needs a connection of its own.
        for lane in 0..WARM_CONNECTIONS + self.judges() - 1 {
            let providers = Arc::clone(&self.services.providers);
            let settings = settings.clone();
            let request = request.clone();
            let _ = std::thread::Builder::new()
                .name(format!("copilot-warm-up-{lane}"))
                .spawn(move || {
                    let started = Instant::now();
                    let cancel = AtomicBool::new(false);
                    let result = providers(&settings)
                        .and_then(|provider| complete(provider.as_ref(), &request, &cancel));
                    match result {
                        Ok(_) => tracing::info!(
                            lane,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "copilot connection warmed"
                        ),
                        Err(error) => tracing::warn!(lane, %error, "copilot warm-up failed"),
                    }
                });
        }
    }

    /// Sends the answer lanes their standing instructions, with everything
    /// the copilot knows about the user, once at the start (and again if the
    /// system prompt changes mid-call): the provider keeps them cached, so
    /// answers start faster even when a live brain is also selected.
    fn prime_answer_lanes(&mut self) {
        if self.knowledge.primer().len() < PRIME_MIN_CHARS
            || self.settings.provider == CopilotProvider::ClaudeCode
        {
            return;
        }
        let system = answer_system_prompt(&self.settings, self.knowledge.primer());
        let mut hasher = DefaultHasher::new();
        system.hash(&mut hasher);
        self.settings.provider.hash(&mut hasher);
        self.settings.fast_model().hash(&mut hasher);
        self.settings.answer_model().hash(&mut hasher);
        self.settings.web_search.hash(&mut hasher);
        let hash = hasher.finish();
        if self.primed_system_hash == Some(hash) {
            return;
        }
        self.primed_system_hash = Some(hash);
        if self.settings.provider == CopilotProvider::AnthropicApi {
            self.last_cache_touch = Some(Instant::now());
        }
        // Each lane is primed as its answers are asked for, so the same
        // prefix is found again.
        let lanes = [
            (
                self.settings.fast_model(),
                false,
                format!("{}-instant", self.session_key),
                CopilotEffort::None,
            ),
            (
                self.settings.answer_model(),
                self.settings.web_search,
                self.session_key.clone(),
                self.settings.effort,
            ),
        ];
        for (model, web_search, cache_key, effort) in lanes {
            let mut settings = self.settings.clone();
            settings.set_answer_model(model.clone());
            let request = AnswerRequest {
                system: system.clone(),
                user: "Reply with OK.".to_owned(),
                image_jpeg: None,
                model,
                effort,
                web_search,
                max_output_tokens: 16,
                cache_key,
            };
            let providers = Arc::clone(&self.services.providers);
            let _ = std::thread::Builder::new()
                .name("copilot-prime".into())
                .spawn(move || {
                    let started = Instant::now();
                    let cancel = AtomicBool::new(false);
                    let result = providers(&settings)
                        .and_then(|provider| complete(provider.as_ref(), &request, &cancel));
                    match result {
                        Ok(_) => tracing::info!(
                            model = %request.model,
                            chars = request.system.len(),
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "copilot answer lane primed with the user's knowledge"
                        ),
                        Err(error) => tracing::warn!(%error, "copilot priming failed"),
                    }
                });
        }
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

    fn load_knowledge(&mut self) {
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
        let (documents, meetings) = self.knowledge_folders();
        let mut folders = vec![documents.as_path()];
        folders.extend(meetings.as_deref());
        if self.knowledge_fingerprint != Some(fingerprint(&folders)) {
            self.load_knowledge();
        }
    }

    fn start_audio(&mut self) {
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

    fn stop_audio(&mut self) {
        if let Some(audio) = self.audio.take() {
            audio.stop();
        }
    }

    /// Returns true when the session should end.
    fn handle(&mut self, message: EngineMsg) -> bool {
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
            EngineMsg::Calendar(event) => self.handle_calendar(event),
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

    fn handle_action(&mut self, action: CopilotAction) -> bool {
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
            CopilotAction::KeepOpen => {}
            CopilotAction::End => return true,
        }
        false
    }

    fn update_settings(&mut self, settings: CopilotSettings) {
        let previous = std::mem::replace(&mut self.settings, settings);
        if let Err(error) = super::store::save(&self.services.settings_path, &self.settings) {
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

    fn handle_audio(&mut self, message: AudioMsg) {
        match message {
            AudioMsg::Level { speaker, level } => {
                if speaker == Speaker::Them && level >= THEM_SOUND_LEVEL {
                    self.them_last_sound = Some(Instant::now());
                    if self.hearing_problem == Some(HEARING_LOST_PROBLEM) {
                        self.hearing_problem = None;
                        self.refresh_problem();
                    }
                }
                // Levels are coalesced per source by the capture threads.
                (self.ui)(match speaker {
                    Speaker::Me => CopilotEvent::Levels {
                        me: level,
                        them: -1.0,
                    },
                    Speaker::Them => CopilotEvent::Levels {
                        me: -1.0,
                        them: level,
                    },
                });
            }
            AudioMsg::Speaking { speaker, active } => {
                if active {
                    self.last_heard = Instant::now();
                }
                if speaker == Speaker::Them {
                    if active {
                        self.them_last_heard = Some(Instant::now());
                        self.them_heard = true;
                        if self.hearing_problem.take().is_some() {
                            self.refresh_problem();
                        }
                    }
                    self.them_speaking = active;
                    if active {
                        self.them_pause = None;
                    }
                    self.looks.speech_started = active.then(Instant::now);
                    self.looks.captured = false;
                    if !active {
                        self.evaluate_turn();
                    }
                }
                (self.ui)(CopilotEvent::Speaking { speaker, active });
            }
            AudioMsg::Speech {
                speaker,
                start_sample,
                samples,
            } => self.stream_speech(speaker, start_sample, samples),
            AudioMsg::Provisional { speaker, utterance } => {
                if speaker == Speaker::Them {
                    self.them_pause = Some(self.speech_times(&utterance).1);
                }
                self.transcribe_early(speaker, &utterance);
                if speaker == Speaker::Them {
                    self.evaluate_turn();
                }
            }
            AudioMsg::Resumed { speaker } => {
                if speaker == Speaker::Them {
                    self.them_pause = None;
                }
            }
            AudioMsg::Utterance { speaker, utterance } => self.queue_utterance(speaker, utterance),
            AudioMsg::Problem(problem) => {
                tracing::warn!(%problem, "copilot audio problem");
                (self.ui)(CopilotEvent::Notice(problem));
            }
            AudioMsg::Status(status) => tracing::info!(%status, "copilot audio status"),
            AudioMsg::CaptureLost { speaker, problem } => {
                match &problem {
                    Some(problem) => {
                        tracing::warn!(?speaker, %problem, "copilot audio capture lost");
                    }
                    None => tracing::info!(?speaker, "copilot audio capture restored"),
                }
                self.capture_problems[lane_index(speaker)] = problem;
                self.refresh_problem();
            }
        }
    }

    /// When an utterance's speech began and ended on the session clock, so
    /// the two sides line up: the segmenter releases an utterance after a
    /// stretch of silence, and pads it with audio from before speech began.
    fn speech_times(&self, utterance: &Utterance) -> (u64, u64) {
        let released = self
            .elapsed_ms()
            .saturating_sub(utterance.released_after_ms);
        let start_ms = released.saturating_sub(utterance.duration_ms()) + utterance.lead_ms;
        let end_ms = released.saturating_sub(utterance.tail_ms).max(start_ms);
        (start_ms, end_ms)
    }

    /// Starts transcribing speech that paused, before the pause is long
    /// enough to end it, so the text is ready sooner if it did end.
    fn transcribe_early(&mut self, speaker: Speaker, utterance: &Utterance) {
        let Some(jobs) = self.jobs.clone() else {
            return;
        };
        // A longer copy of the same speech replaces a shorter one.
        self.early.retain(|early| {
            !(early.speaker == speaker && early.start_sample == utterance.start_sample)
        });
        if self.early.len() >= MAX_EARLY_TRANSCRIPTS {
            self.early.remove(0);
        }
        let (start_ms, end_ms) = self.speech_times(utterance);
        let id = self.next_early;
        self.next_early += 1;
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let job = TranscriptionJob {
            speaker,
            start_ms,
            end_ms,
            wav: wav_bytes(&utterance.samples),
            early: Some(id),
            queued_at: Instant::now(),
        };
        let sent = match self.stream_job(speaker, utterance, job) {
            None => true,
            Some(job) => jobs.send(job).is_ok(),
        };
        if !sent {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        self.early.push(EarlyTranscript {
            id,
            speaker,
            start_sample: utterance.start_sample,
            samples: utterance.samples.len(),
            text: None,
            adopted: None,
        });
    }

    /// Uses a provisional utterance's transcript once the utterance ended as
    /// it stood; otherwise keeps it until that is known.
    fn handle_early_transcribed(&mut self, id: u64, text: Result<String, String>) {
        // Speech that went on is transcribed again in full.
        let Some(index) = self.early.iter().position(|early| early.id == id) else {
            return;
        };
        match self.early[index].adopted {
            Some((start_ms, end_ms)) => {
                let early = self.early.remove(index);
                self.handle_transcribed(early.speaker, start_ms, end_ms, text);
            }
            None => self.early[index].text = Some(text),
        }
    }

    fn queue_utterance(&mut self, speaker: Speaker, utterance: Utterance) {
        let (start_ms, end_ms) = self.speech_times(&utterance);
        if speaker == Speaker::Them {
            // Voices are assigned in the order people spoke.
            let voice = self.voices.assign(voice_print(&utterance.samples));
            self.them_spans.push_back(ThemSpan {
                start_ms,
                end_ms,
                text: None,
                voice,
            });
            while self
                .them_spans
                .front()
                .is_some_and(|span| span.end_ms + 60_000 < end_ms)
            {
                self.them_spans.pop_front();
            }
            self.match_shots();
        }
        if let Some(index) = self.early.iter().position(|early| {
            early.speaker == speaker && early.start_sample == utterance.start_sample
        }) {
            let mut early = self.early.remove(index);
            // The pause ended the speech: its early transcript is this one.
            if early.samples == utterance.samples.len() {
                match early.text.take() {
                    Some(text) => self.handle_transcribed(speaker, start_ms, end_ms, text),
                    None => {
                        early.adopted = Some((start_ms, end_ms));
                        self.early.push(early);
                    }
                }
                return;
            }
        }
        let Some(jobs) = self.jobs.clone() else {
            return;
        };
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let job = TranscriptionJob {
            speaker,
            start_ms,
            end_ms,
            wav: wav_bytes(&utterance.samples),
            early: None,
            queued_at: Instant::now(),
        };
        let sent = match self.stream_job(speaker, &utterance, job) {
            None => true,
            Some(job) => jobs.send(job).is_ok(),
        };
        if !sent {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Streams speech in progress to its side's live transcription, opening
    /// the stream on first use.
    fn stream_speech(&mut self, speaker: Speaker, start_sample: u64, samples: Vec<i16>) {
        let Some(factory) = self.services.live.clone() else {
            return;
        };
        let messages = self.messages.clone();
        let lane = &mut self.live[lane_index(speaker)];
        if lane.failed() {
            return;
        }
        if lane.utterance != Some(start_sample) {
            // Audio of an earlier utterance that was never committed (its
            // transcript came by upload) must not lead this one.
            if lane.appended > lane.committed
                && let Some(stream) = &lane.stream
            {
                stream.send(LiveCommand::Clear);
            }
            lane.utterance = Some(start_sample);
            lane.appended = 0;
            lane.committed = 0;
            lane.tags.clear();
            lane.partial.clear();
        }
        let stream = lane.stream.get_or_insert_with(|| {
            factory(
                speaker,
                Box::new(move |event| {
                    let _ = messages.send(EngineMsg::Live { speaker, event });
                }),
            )
        });
        lane.appended += samples.len();
        if !stream.send(LiveCommand::Append(samples)) {
            self.live_failed(speaker, "streaming transcription stopped".into());
        }
    }

    /// Transcribes `job` from the live stream when the stream holds exactly
    /// `utterance`'s audio; otherwise hands it back for upload. The caller
    /// has counted the job in flight either way.
    fn stream_job(
        &mut self,
        speaker: Speaker,
        utterance: &Utterance,
        job: TranscriptionJob,
    ) -> Option<TranscriptionJob> {
        let tag = self.next_live_tag;
        let lane = &mut self.live[lane_index(speaker)];
        let Some(stream) = lane.stream.as_ref().filter(|_| !lane.failed()) else {
            return Some(job);
        };
        if lane.utterance != Some(utterance.start_sample)
            || lane.appended != utterance.samples.len()
        {
            return Some(job);
        }
        let fresh = lane.appended - lane.committed;
        if fresh >= MIN_COMMIT_SAMPLES || (fresh > 0 && lane.tags.is_empty()) {
            if !stream.send(LiveCommand::Commit { tag }) {
                return Some(job);
            }
            self.next_live_tag += 1;
            lane.tags.push(tag);
            lane.committed = lane.appended;
        }
        if lane.tags.is_empty() {
            return Some(job);
        }
        lane.waiting.push(LiveWaiting {
            job,
            tags: lane.tags.clone(),
        });
        self.resolve_live(speaker);
        None
    }

    fn handle_live(&mut self, speaker: Speaker, event: LiveEvent) {
        let lane = &mut self.live[lane_index(speaker)];
        match event {
            LiveEvent::Partial(text) => {
                if lane.failed() {
                    return;
                }
                lane.partial = text;
                let mut shown: Vec<&str> = lane
                    .tags
                    .iter()
                    .filter_map(|tag| lane.texts.get(tag).map(String::as_str))
                    .collect();
                shown.push(&lane.partial);
                let text = shown.join(" ").trim().to_owned();
                (self.ui)(CopilotEvent::PartialTranscript {
                    speaker,
                    text: text.clone(),
                });
                if speaker == Speaker::Them {
                    tracing::debug!(
                        words = text.split_whitespace().count(),
                        ends_question = text.trim_end().ends_with('?'),
                        speaking = self.them_speaking,
                        paused = self.them_pause.is_some(),
                        "partial words from the other side"
                    );
                    self.consider_partial_turn(&text);
                }
            }
            LiveEvent::TurnEnded(text) => {
                if lane.failed() {
                    return;
                }
                lane.partial = text;
                let mut shown: Vec<&str> = lane
                    .tags
                    .iter()
                    .filter_map(|tag| lane.texts.get(tag).map(String::as_str))
                    .collect();
                shown.push(&lane.partial);
                let text = shown.join(" ").trim().to_owned();
                (self.ui)(CopilotEvent::PartialTranscript {
                    speaker,
                    text: text.clone(),
                });
                if speaker == Speaker::Them {
                    self.consider_ended_turn(&text);
                }
            }
            LiveEvent::Committed { tag, text } => {
                lane.partial.clear();
                lane.texts.insert(tag, text);
                self.resolve_live(speaker);
            }
            LiveEvent::Failed(error) => self.live_failed(speaker, error),
        }
    }

    /// What a side has said that is not yet a line of the transcript: the
    /// text of its commits so far and the words still streaming in.
    fn unfinished_words(&self, speaker: Speaker) -> String {
        let lane = &self.live[lane_index(speaker)];
        if lane.failed() {
            return String::new();
        }
        lane.tags
            .iter()
            .filter_map(|tag| lane.texts.get(tag).map(String::as_str))
            .chain(std::iter::once(lane.partial.as_str()))
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Finishes every waiting transcription whose commits are all back.
    fn resolve_live(&mut self, speaker: Speaker) {
        let lane = &mut self.live[lane_index(speaker)];
        let mut done = Vec::new();
        lane.waiting.retain_mut(|waiting| {
            if !waiting.tags.iter().all(|tag| lane.texts.contains_key(tag)) {
                return true;
            }
            let text = waiting
                .tags
                .iter()
                .filter_map(|tag| lane.texts.get(tag))
                .map(|text| text.trim())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            done.push((
                waiting.job.early,
                waiting.job.start_ms,
                waiting.job.end_ms,
                text,
            ));
            false
        });
        // Keep only text that a waiting job or the current utterance needs.
        let needed: HashSet<u64> = lane
            .waiting
            .iter()
            .flat_map(|waiting| waiting.tags.iter().copied())
            .chain(lane.tags.iter().copied())
            .collect();
        lane.texts.retain(|tag, _| needed.contains(tag));
        for (early, start_ms, end_ms, text) in done {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            // The last words often arrive only now. The line itself may wait,
            // or be dropped as noise, echo or a repeat.
            for text in [text.clone(), String::new()] {
                (self.ui)(CopilotEvent::PartialTranscript { speaker, text });
            }
            match early {
                Some(id) => self.handle_early_transcribed(id, Ok(text)),
                None => self.handle_transcribed(speaker, start_ms, end_ms, Ok(text)),
            }
        }
    }

    /// Moves a side to upload transcription for the rest of the session,
    /// handing over what it was waiting on so nothing said is lost.
    fn live_failed(&mut self, speaker: Speaker, error: String) {
        let lane = &mut self.live[lane_index(speaker)];
        if lane.failed() {
            return;
        }
        tracing::warn!(
            ?speaker,
            %error,
            retry_secs = LIVE_RETRY_AFTER.as_secs(),
            "streaming transcription failed; uploading speech until it is retried"
        );
        lane.failed_until = Some(Instant::now() + LIVE_RETRY_AFTER);
        lane.stream = None;
        lane.partial.clear();
        // A new stream starts from the next utterance.
        lane.utterance = None;
        lane.appended = 0;
        lane.committed = 0;
        lane.tags.clear();
        let waiting = std::mem::take(&mut lane.waiting);
        (self.ui)(CopilotEvent::PartialTranscript {
            speaker,
            text: String::new(),
        });
        for waiting in waiting {
            // Still counted in flight; the upload worker finishes it.
            let sent = self
                .jobs
                .as_ref()
                .is_some_and(|jobs| jobs.send(waiting.job).is_ok());
            if !sent {
                self.in_flight.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    fn handle_transcribed(
        &mut self,
        speaker: Speaker,
        start_ms: u64,
        end_ms: u64,
        text: Result<String, String>,
    ) {
        let text = match text {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(%error, ?speaker, "copilot transcription failed");
                // Shown on the bar until a transcription succeeds again, so
                // the user knows speech is being missed.
                if self.transcription_problem.as_deref() != Some(error.as_str()) {
                    self.transcription_problem = Some(error);
                    self.refresh_problem();
                }
                self.publish_gap(speaker, start_ms, end_ms);
                if speaker == Speaker::Them {
                    self.forget_them_span(start_ms, end_ms);
                }
                return;
            }
        };
        if self.transcription_problem.take().is_some() {
            self.refresh_problem();
        }
        let text = text.trim().to_owned();
        if is_noise_transcript(&text, end_ms.saturating_sub(start_ms)) {
            if speaker == Speaker::Them {
                self.forget_them_span(start_ms, end_ms);
            }
            return;
        }
        let mut line = TranscriptLine {
            id: self.next_line,
            speaker,
            text,
            at_ms: start_ms,
            voice: None,
        };
        self.next_line += 1;
        match speaker {
            Speaker::Them => {
                if let Some(span) = self
                    .them_spans
                    .iter_mut()
                    .find(|span| span.start_ms == start_ms && span.end_ms == end_ms)
                {
                    span.text = Some(line.text.clone());
                    line.voice = span.voice;
                }
                // The same call can reach two playback devices (for example a
                // virtual device chained to speakers); keep one copy.
                let duplicate = self.transcript.iter().rev().take(8).any(|existing| {
                    existing.speaker == Speaker::Them
                        && existing.at_ms.abs_diff(line.at_ms) < 4_000
                        && utterance_similarity(&existing.text, &line.text) >= 0.8
                });
                if duplicate {
                    tracing::info!("dropped duplicate system-audio line");
                    return;
                }
                let text = line.text.clone();
                let voice = line.voice;
                self.publish(line);
                self.resolve_pending_mine(false);
                self.alert_if_mentioned(&text, start_ms);
                // A line that took this long to arrive was asked long ago;
                // the conversation has moved on.
                let late_ms = self.elapsed_ms().saturating_sub(end_ms);
                if late_ms > LATE_LINE.as_millis() as u64 {
                    tracing::info!(late_ms, "a line arrived too late to answer");
                } else {
                    self.consider_ghost_turn(&text);
                    self.consider_turn(text, end_ms, voice);
                }
            }
            Speaker::Me => {
                let nearby = self.nearby_them(start_ms, end_ms);
                if nearby.is_empty() && !self.them_speaking {
                    self.publish(line);
                } else {
                    // While the other side is still mid-utterance, its span
                    // does not exist yet; wait for it before judging echo.
                    let wait = if self.them_speaking {
                        ECHO_WAIT_WHILE_SPEAKING
                    } else {
                        ECHO_WAIT
                    };
                    self.pending_mine.push(PendingMine {
                        line,
                        end_ms,
                        deadline: Instant::now() + wait,
                    });
                    self.resolve_pending_mine(false);
                }
            }
        }
    }

    fn forget_them_span(&mut self, start_ms: u64, end_ms: u64) {
        self.them_spans
            .retain(|span| !(span.start_ms == start_ms && span.end_ms == end_ms));
        self.resolve_pending_mine(false);
    }

    /// Indices of system-audio spans near enough in time to be the source of
    /// a microphone utterance.
    fn nearby_them(&self, start_ms: u64, end_ms: u64) -> Vec<usize> {
        self.them_spans
            .iter()
            .enumerate()
            .filter(|(_, span)| {
                span.end_ms + ECHO_WINDOW_MS >= start_ms && span.start_ms <= end_ms + ECHO_WINDOW_MS
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Publishes or drops microphone lines that might be speaker echo once
    /// the overlapping system-audio text is known.
    fn resolve_pending_mine(&mut self, force: bool) {
        let now = Instant::now();
        let pending = std::mem::take(&mut self.pending_mine);
        for item in pending {
            let start_ms = item.line.at_ms;
            let nearby = self.nearby_them(start_ms, item.end_ms);
            let all_known = nearby
                .iter()
                .all(|index| self.them_spans[*index].text.is_some());
            if (!all_known || self.them_speaking) && !force && now < item.deadline {
                self.pending_mine.push(item);
                continue;
            }
            // Echo fragments can straddle two system-audio utterances.
            let theirs = nearby
                .iter()
                .filter_map(|index| self.them_spans[*index].text.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            let echo = !theirs.is_empty() && is_echo_of(&item.line.text, &theirs);
            if echo {
                tracing::info!("dropped microphone echo of system audio");
            } else {
                self.publish(item.line);
            }
        }
    }

    fn publish(&mut self, line: TranscriptLine) {
        self.insert_line(&line);
        match line.speaker {
            Speaker::Them => self.translate(&line),
            Speaker::Me => {
                // Once the user speaks a substantive reply on their own, any
                // pre-drafted ghost line for the prior turn is stale.
                if line.text.split_whitespace().count() >= 4 {
                    self.drop_ghost();
                }
                self.check_my_statement(&line.text);
            }
        }
        (self.ui)(CopilotEvent::Transcript(line));
    }

    /// Adds a line to the transcript in time order and keeps it for the
    /// notes.
    fn insert_line(&mut self, line: &TranscriptLine) {
        let position = self
            .transcript
            .iter()
            .position(|existing| existing.at_ms > line.at_ms)
            .unwrap_or(self.transcript.len());
        self.transcript.insert(position, line.clone());
        self.record(Entry::Line { line: line.clone() });
    }

    /// Marks where speech could not be transcribed, so the transcript and
    /// notes show what is missing instead of closing over it.
    fn publish_gap(&mut self, speaker: Speaker, start_ms: u64, end_ms: u64) {
        let voice = match speaker {
            Speaker::Them => self
                .them_spans
                .iter()
                .find(|span| span.start_ms == start_ms && span.end_ms == end_ms)
                .and_then(|span| span.voice),
            Speaker::Me => None,
        };
        let line = TranscriptLine {
            id: self.next_line,
            speaker,
            text: format!(
                "[{} not transcribed]",
                journal::gap_label(end_ms.saturating_sub(start_ms))
            ),
            at_ms: start_ms,
            voice,
        };
        self.next_line += 1;
        self.insert_line(&line);
        (self.ui)(CopilotEvent::Transcript(line));
    }

    /// Shows the bar's most pressing lasting problem, or clears it.
    fn refresh_problem(&mut self) {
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

    /// Says so on the bar when the user has been talking for a while and
    /// nothing has been heard from the other side: the call's sound is
    /// probably going somewhere the copilot does not listen.
    /// The same once the other side has gone silent for that long while
    /// the user kept talking: the call's sound has moved somewhere else.
    fn check_hearing(&mut self) {
        if self.hearing_problem.is_some()
            || self.ending
            || self.paused
            || self.audio.is_none()
            || !self.settings.capture_system_audio
        {
            return;
        }
        if !self.them_heard {
            if self.started.elapsed() < DEAF_AFTER {
                return;
            }
            let mine = self
                .transcript
                .iter()
                .filter(|line| line.speaker == Speaker::Me)
                .count();
            if mine >= DEAF_MIN_MY_LINES {
                tracing::warn!("nothing heard from the other side");
                self.hearing_problem = Some(HEARING_PROBLEM);
                self.refresh_problem();
            }
            return;
        }
        // Any sound at all from their side, even someone listening quietly,
        // means the call still reaches the copilot.
        let Some(quiet) = self
            .them_last_heard
            .into_iter()
            .chain(self.them_last_sound)
            .max()
            .map(|at| at.elapsed())
        else {
            return;
        };
        if quiet < DEAF_AFTER {
            return;
        }
        let since_ms = self.elapsed_ms().saturating_sub(quiet.as_millis() as u64);
        let mine = self
            .transcript
            .iter()
            .filter(|line| line.speaker == Speaker::Me && line.at_ms >= since_ms)
            .count();
        let still_talking = self
            .since_me_spoke_ms()
            .is_some_and(|since| since <= STILL_TALKING.as_millis() as u64);
        if mine >= DEAF_MIN_MY_LINES && still_talking {
            tracing::warn!(
                quiet_secs = quiet.as_secs(),
                "the other side went silent while the user kept talking"
            );
            self.hearing_problem = Some(HEARING_LOST_PROBLEM);
            self.refresh_problem();
        }
    }

    /// The user's name as the other side would say it.
    fn user_name(&self) -> String {
        let name = self.settings.user_name.trim();
        if name.is_empty() {
            self.services.account_name.trim().to_owned()
        } else {
            name.to_owned()
        }
    }

    /// Alerts the user when the other side says their name while they are
    /// only listening, with what was said just before.
    fn alert_if_mentioned(&mut self, text: &str, at_ms: u64) {
        if self.ending || !mentions_name(text, &self.user_name()) {
            return;
        }
        // While the user takes part, questions to them are answered anyway.
        let listening = !self.insights.situation.user_takes_part()
            || only_listening(&self.transcript, self.elapsed_ms());
        if !listening
            || self
                .last_mention
                .is_some_and(|at| at.elapsed() < MENTION_COOLDOWN)
        {
            return;
        }
        self.last_mention = Some(Instant::now());
        let labels = SpeakerLabels::new(&self.transcript, &self.roster.names());
        let context = self
            .transcript
            .iter()
            .filter(|line| line.at_ms < at_ms && line.at_ms + MENTION_CONTEXT_MS >= at_ms)
            .map(|line| format!("{}: {}", labels.display(line), line.text.trim()))
            .collect::<Vec<_>>()
            .join("\n");
        tracing::info!("the other side said the user's name");
        (self.ui)(CopilotEvent::Show);
        (self.ui)(CopilotEvent::Alert(CopilotAlert {
            kind: AlertKind::Mention,
            text: text.trim().to_owned(),
            context,
        }));
    }

    /// The quickest model, for small side jobs that must keep pace.
    fn quick_settings(&self) -> CopilotSettings {
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.provider.default_fast_model());
        settings
    }

    /// Translates one of the other side's lines when the user asked for it.
    fn translate(&self, line: &TranscriptLine) {
        let language = self.settings.translate_to.trim();
        if language.is_empty() || self.ending {
            return;
        }
        let settings = self.quick_settings();
        let request = AnswerRequest {
            system: translation_system_prompt(language_name(language)),
            user: line.text.clone(),
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 400,
            cache_key: format!("{}-translate", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let messages = self.messages.clone();
        let (id, original) = (line.id, line.text.clone());
        let _ = std::thread::Builder::new()
            .name("copilot-translate".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let text = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                    .map_err(|error| tracing::warn!(%error, "copilot translation failed"))
                    .ok()
                    .and_then(|text| parse_translation(&text, &original));
                let _ = messages.send(EngineMsg::Translated { line: id, text });
            });
    }

    /// Checks a figure the user just stated against their own documents.
    fn check_my_statement(&mut self, line: &str) {
        if self.ending
            || self.self_check_busy
            || !states_a_figure(line)
            || self
                .last_self_check
                .is_some_and(|at| at.elapsed() < SELF_CHECK_GAP)
        {
            return;
        }
        let knowledge = self.knowledge.document_excerpts(line);
        if knowledge.trim().is_empty() {
            return;
        }
        self.self_check_busy = true;
        self.last_self_check = Some(Instant::now());
        let settings = self.quick_settings();
        let request = AnswerRequest {
            system: self_check_system_prompt().to_owned(),
            user: self_check_user_prompt(line, &knowledge),
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 200,
            cache_key: format!("{}-selfcheck", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let messages = self.messages.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-self-check".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let contradiction = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                    .map_err(|error| tracing::warn!(%error, "copilot self-check failed"))
                    .ok()
                    .and_then(|text| parse_self_check(&text));
                let _ = messages.send(EngineMsg::SelfChecked(contradiction));
            });
    }

    /// Keeps something the user typed for the notes.
    fn add_note(&mut self, note: String) {
        let at_ms = self.elapsed_ms();
        self.record(Entry::Note {
            at_ms,
            text: note.clone(),
        });
        self.my_notes.push((at_ms, note.clone()));
        (self.ui)(CopilotEvent::Note { at_ms, text: note });
        (self.ui)(CopilotEvent::Notice("Note saved".into()));
    }

    /// The checklist for this meeting's type and goal, keeping what is
    /// already ticked.
    fn rebuild_checklist(&mut self) {
        let done: HashSet<String> = self
            .checklist
            .iter()
            .filter(|item| item.done)
            .map(|item| item.label.clone())
            .collect();
        self.checklist = meeting_checklist(self.settings.mode, &self.settings.meeting_goal)
            .into_iter()
            .map(|label| ChecklistItem {
                done: done.contains(&label),
                label,
            })
            .collect();
        (self.ui)(CopilotEvent::Checklist(self.checklist.clone()));
    }

    /// Takes in what insights heard: checklist items covered, and promises
    /// the user made.
    fn note_progress(&mut self, insights: &CopilotInsights) {
        let mut ticked = false;
        for number in &insights.covered {
            if let Some(item) = number
                .checked_sub(1)
                .and_then(|index| self.checklist.get_mut(index))
                .filter(|item| !item.done)
            {
                item.done = true;
                ticked = true;
            }
        }
        if ticked {
            (self.ui)(CopilotEvent::Checklist(self.checklist.clone()));
        }
        let mut promised = false;
        for promise in &insights.promises {
            if !self
                .promises
                .iter()
                .any(|known| utterance_similarity(known, promise) >= 0.6)
            {
                self.record(Entry::Promise {
                    text: promise.clone(),
                });
                self.promises.push(promise.clone());
                promised = true;
            }
        }
        if promised {
            (self.ui)(CopilotEvent::Promises(self.promises.clone()));
        }
    }

    /// Reads the calendar feed for the meeting happening now.
    fn read_calendar(&self) {
        let source = self.settings.calendar_ics.trim().to_owned();
        if source.is_empty() {
            return;
        }
        let fetch = Arc::clone(&self.services.fetch);
        let messages = self.messages.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-calendar".into())
            .spawn(move || {
                let event = match fetch(&source) {
                    Ok(feed) => super::calendar::current_event(&feed, chrono::Utc::now()),
                    Err(error) => {
                        tracing::warn!(%error, "the calendar could not be read");
                        None
                    }
                };
                let _ = messages.send(EngineMsg::Calendar(event));
            });
    }

    fn handle_calendar(&mut self, event: Option<super::calendar::CalendarEvent>) {
        let Some(event) = event else {
            return;
        };
        tracing::info!(
            attendees = event.attendees.len(),
            "the calendar names this meeting"
        );
        let me = self.user_name();
        for name in &event.attendees {
            if !mentions_name(name, &me)
                && !self
                    .seen_names
                    .iter()
                    .any(|seen| seen.eq_ignore_ascii_case(name))
                && self.seen_names.len() < MAX_SEEN_NAMES
            {
                self.seen_names.push(name.clone());
            }
        }
        self.calendar = Some(event);
        self.record(Entry::Title {
            title: self.notes_title(),
        });
        self.publish_speakers();
        self.maybe_brief();
    }

    /// The people known to be on the call: named voices and calendar guests.
    fn people(&self) -> Vec<String> {
        let me = self.user_name();
        let mut people: Vec<String> = self.roster.names().into_values().collect();
        if let Some(event) = &self.calendar {
            people.extend(event.attendees.iter().cloned());
        }
        people.retain(|name| !mentions_name(name, &me));
        people.sort();
        people.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        people
    }

    /// Looks up earlier meetings with people who are newly known to be on
    /// the call, for the brief.
    fn maybe_brief(&mut self) {
        if self.brief_busy || self.ending || !self.settings.use_past_meetings {
            return;
        }
        let people: Vec<String> = self
            .people()
            .into_iter()
            .filter(|name| !self.briefed.contains(&name.to_lowercase()))
            .collect();
        if people.is_empty() {
            return;
        }
        for name in &people {
            self.briefed.insert(name.to_lowercase());
        }
        self.brief_busy = true;
        let folder = self.services.notes_dir.clone();
        let messages = self.messages.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-brief".into())
            .spawn(move || {
                let brief = super::people::brief(&folder, &people);
                let _ = messages.send(EngineMsg::BriefReady(brief));
            });
    }

    /// Switches the saved answer and draft models to the ones that actually
    /// answered when the service rejected the chosen ones, so the header
    /// names the real model and later sessions skip the failed request.
    fn adopt_working_models(&mut self) {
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

    fn handle_answer_finished(&mut self, id: u64, title: String, text: String) {
        self.adopt_working_models();
        if self
            .active_answer
            .as_ref()
            .is_some_and(|active| active.id == id)
        {
            self.active_answer = None;
        }
        self.background.retain(|answer| answer.id != id);
        if self.discarded.remove(&id) || text.trim().is_empty() {
            return;
        }
        // A draft that finished unseen joins the notes only if it is shown.
        if let Some(draft) = self
            .pending_turn
            .as_mut()
            .and_then(|turn| turn.draft.as_mut())
            .filter(|draft| draft.id == id && draft.gate.is_hidden())
        {
            draft.finished = Some((title, text));
            return;
        }
        if let Some(ghost) = self
            .ghost
            .as_mut()
            .filter(|ghost| ghost.id == id && ghost.gate.is_hidden())
        {
            ghost.finished = Some((title, text));
            return;
        }
        self.keep_answer(id, title, text);
    }

    /// Judges whether a line from the other side calls for the user to
    /// respond. A line worded like a question gets its answer drafted at once,
    /// hidden until the judgment and a pause confirm it, so confirming adds no
    /// delay; other lines are answered once the judge asks for it.
    fn consider_turn(&mut self, text: String, end_ms: u64, voice: Option<u8>) {
        if !self.may_consider_turn(&text) {
            if self
                .pending_turn
                .as_ref()
                .is_some_and(|turn| turn.awaiting_final)
            {
                self.drop_turn();
            }
            return;
        }
        // Its answer already shows, drafted from the partial words.
        if self.last_auto_question.as_ref().is_some_and(|(shown, at)| {
            at.elapsed() < AUTO_ANSWER_COOLDOWN && same_question(shown, &text)
        }) {
            return;
        }
        // The question was already being judged and drafted from the words
        // heard so far: keep that work when the final line says the same.
        if let Some(turn) = self
            .pending_turn
            .as_mut()
            .filter(|turn| turn.awaiting_final && same_question(&turn.text, &text))
        {
            tracing::info!(
                turn_id = turn.id,
                head_start_ms = turn.heard.elapsed().as_millis() as u64,
                "a question judged from partial words became final"
            );
            turn.awaiting_final = false;
            turn.text = text;
            turn.end_ms = end_ms;
            turn.voice = voice;
            turn.heard = Instant::now();
            self.evaluate_turn();
            return;
        }
        self.start_turn(text, end_ms, voice, false);
    }

    fn may_consider_turn(&self, text: &str) -> bool {
        self.settings.auto_answer
            && !self.ending
            && self.insights.situation.user_takes_part()
            && turn_candidate(text)
            && !only_listening(&self.transcript, self.elapsed_ms())
    }

    /// Judges and drafts a question the other side is still finishing, so
    /// the answer is ready sooner. Nothing shows before the line is final
    /// and the usual pause confirms it.
    fn consider_partial_turn(&mut self, text: &str) {
        let text = text.trim();
        if !text.ends_with('?') || !turn_likely_question(text) {
            return;
        }
        self.consider_ghost_turn(text);
        if !self.may_consider_turn(text) {
            return;
        }
        if self
            .pending_turn
            .as_ref()
            .is_some_and(|turn| turn.awaiting_final && same_question(&turn.text, text))
        {
            return;
        }
        tracing::info!("judging a question from partial words");
        self.start_turn(text.to_owned(), 0, None, true);
    }

    /// Judges and drafts a turn the transcription service has judged
    /// complete, without waiting for the engine's own pause to end it.
    fn consider_ended_turn(&mut self, text: &str) {
        let text = text.trim();
        self.consider_ghost_turn(text);
        if !self.may_consider_turn(text) {
            return;
        }
        if let Some(turn) = self
            .pending_turn
            .as_mut()
            .filter(|turn| turn.awaiting_final && same_question(&turn.text, text))
        {
            turn.ended = true;
            self.evaluate_turn();
            return;
        }
        tracing::info!("judging a turn the transcription service ended");
        self.start_turn(text.to_owned(), 0, None, true);
        if let Some(turn) = self.pending_turn.as_mut() {
            turn.ended = true;
        }
    }

    fn start_turn(&mut self, text: String, end_ms: u64, voice: Option<u8>, awaiting_final: bool) {
        self.drop_turn();
        let id = self.next_turn;
        self.next_turn += 1;
        self.request_turn_verdict(id, &text);
        let likely = turn_likely_question(&text);
        let draft = if likely && self.may_auto_answer(&text) {
            self.answer_with(
                AnswerKind::Detected {
                    question: text.clone(),
                    automatic: true,
                },
                true,
            )
            .map(|(id, gate)| Draft {
                id,
                gate,
                finished: None,
            })
        } else {
            None
        };
        self.pending_turn = Some(PendingTurn {
            id,
            text,
            end_ms,
            voice,
            verdict: None,
            likely,
            draft,
            heard: Instant::now(),
            awaiting_final,
            ended: false,
        });
    }

    fn request_turn_verdict(&self, id: u64, latest: &str) {
        let mut settings = self.settings.clone();
        // Judging keeps pace with the call whatever model drafts answers.
        settings.set_answer_model(self.settings.provider.default_fast_model());
        let context = TurnContext {
            situation: self.insights.situation,
            me_last_spoke_secs: self.since_me_spoke_ms().map(|since| since / 1_000),
        };
        let request = AnswerRequest {
            system: turn_judge_system_prompt().to_owned(),
            user: turn_judge_user_prompt(
                &render_transcript(
                    &judge_transcript(&self.transcript),
                    &self.roster.names(),
                    JUDGE_TRANSCRIPT_CHARS,
                ),
                latest,
                context,
            ),
            image_jpeg: None,
            model: settings.answer_model(),
            // A verdict needs no reasoning; providers that require reasoning
            // automatically fall back to low effort and remember that model.
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 200,
            cache_key: format!("{}-turns", self.session_key),
        };
        let judges = self.judges();
        let request = Arc::new(request);
        let settings = Arc::new(settings);
        // Set by the first judgment; the others stop and stay silent.
        let decided = Arc::new(AtomicBool::new(false));
        let undecided = Arc::new(AtomicUsize::new(judges));
        for _ in 0..judges {
            let providers = Arc::clone(&self.services.providers);
            let messages = self.messages.clone();
            let request = Arc::clone(&request);
            let settings = Arc::clone(&settings);
            let decided = Arc::clone(&decided);
            let undecided = Arc::clone(&undecided);
            let _ = std::thread::Builder::new()
                .name("copilot-turn".into())
                .spawn(move || {
                    let started = Instant::now();
                    let respond = providers(&settings)
                        .and_then(|provider| judge_turn(provider.as_ref(), &request, &decided))
                        .ok()
                        .and_then(|judged| judged.respond);
                    let last = undecided.fetch_sub(1, Ordering::AcqRel) == 1;
                    // A failed judgment is reported only when none is left to
                    // do better.
                    if respond.is_none() && !last {
                        return;
                    }
                    if decided.swap(true, Ordering::AcqRel) {
                        return;
                    }
                    tracing::info!(
                        turn_id = id,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        ?respond,
                        "copilot turn judged"
                    );
                    let _ = messages.send(EngineMsg::TurnVerdict { id, respond });
                });
        }
    }

    /// How many judgments one turn asks for. A subscription's allowance is
    /// counted in requests and a CLI request is a process, so those ask once.
    fn judges(&self) -> usize {
        match self.settings.provider {
            CopilotProvider::OpenaiApi | CopilotProvider::AnthropicApi => RACED_JUDGES,
            CopilotProvider::ChatgptSubscription | CopilotProvider::ClaudeCode => 1,
        }
    }

    fn verdict_wait(&self, likely: bool) -> Duration {
        if likely && self.one_on_one() {
            ONE_ON_ONE_VERDICT_WAIT
        } else {
            TURN_VERDICT_WAIT
        }
    }

    /// Wake at the question's actual confirmation deadline when audio goes
    /// quiet, rather than rounding it up to the next 250 ms maintenance tick.
    fn next_wait(&self) -> Duration {
        // A question judged from partial words shows once its pause is long
        // enough.
        if let Some(turn) = self
            .pending_turn
            .as_ref()
            .filter(|turn| turn.awaiting_final)
        {
            return self.them_pause.map_or(IDLE_TICK, |ended| {
                let left = (ended + turn.pause_ms())
                    .saturating_sub(self.elapsed_ms())
                    .max(1);
                IDLE_TICK.min(Duration::from_millis(left))
            });
        }
        let Some(turn) = self.pending_turn.as_ref().filter(|_| !self.them_speaking) else {
            return IDLE_TICK;
        };
        let pause_left = Duration::from_millis(
            (turn.end_ms + question_pause_ms(&turn.text)).saturating_sub(self.elapsed_ms()),
        );
        let verdict_left = if turn.verdict.is_some() {
            Duration::ZERO
        } else {
            self.verdict_wait(turn.likely)
                .saturating_sub(turn.heard.elapsed())
        };
        IDLE_TICK.min(pause_left.max(verdict_left).max(Duration::from_millis(1)))
    }

    /// Shows or starts the answer to the pending turn once the other side has
    /// paused and the judge agrees; discards it if they kept talking.
    fn evaluate_turn(&mut self) {
        let Some(turn) = self.pending_turn.as_ref() else {
            return;
        };
        if turn.awaiting_final {
            // Speech that runs on long past the question was not a question
            // to answer.
            if turn.heard.elapsed() > TURN_EXPIRY {
                self.drop_turn();
                return;
            }
            // The words so far end a question, the judge agrees, and the
            // speaker has paused: the answer shows without waiting for the
            // final line.
            let paused = self
                .them_pause
                .is_some_and(|ended| self.elapsed_ms() >= ended + turn.pause_ms());
            if paused && turn.verdict == Some(true) && turn.draft.is_some() {
                self.reveal_partial_turn();
            }
            return;
        }
        let resumed = self.them_spans.iter().any(|span| {
            kept_talking(
                turn.end_ms,
                turn.voice,
                &HeardSpan {
                    start_ms: span.start_ms,
                    end_ms: span.end_ms,
                    voice: span.voice,
                    text: span.text.as_deref(),
                },
            )
        });
        if resumed {
            tracing::info!("the other side kept talking; not answering");
            self.drop_turn();
            return;
        }
        if turn.heard.elapsed() > TURN_EXPIRY {
            self.drop_turn();
            return;
        }
        // A brief sound may be the start of more speech; wait to find out.
        if self.them_speaking || self.elapsed_ms() < turn.end_ms + question_pause_ms(&turn.text) {
            return;
        }
        let verdict_wait = self.verdict_wait(turn.likely);
        let respond = match turn.verdict {
            Some(respond) => respond,
            None if turn.heard.elapsed() >= verdict_wait => turn.likely,
            None => return,
        };
        // Asking again means nobody answered the first time.
        let respond = respond || {
            let again = asked_again(&self.transcript, &turn.text);
            if again {
                tracing::info!("the other side asked again; answering");
            }
            again
        };
        if !respond {
            tracing::info!("the line was not aimed at the user; not answering");
            self.drop_turn();
            return;
        }
        let Some(turn) = self.pending_turn.take() else {
            return;
        };
        if let Some(draft) = turn.draft
            && draft.gate.reveal()
        {
            tracing::info!(
                answer_id = draft.id,
                turn_id = turn.id,
                waited_ms = turn.heard.elapsed().as_millis() as u64,
                speech_end_to_reveal_ms = self.elapsed_ms().saturating_sub(turn.end_ms),
                "answering the other side automatically"
            );
            self.last_auto_question = Some((turn.text, Instant::now()));
            if let Some((title, text)) = draft.finished {
                self.keep_answer(draft.id, title, text);
            }
            return;
        }
        self.maybe_auto_answer(turn.text);
    }

    /// Starts the hidden draft of a turn the judge has confirmed and that
    /// was not worded plainly enough to be drafted on sight, so its answer
    /// is under way while the pause, or the final line, is still awaited.
    fn draft_confirmed_turn(&mut self) {
        let Some((id, question)) = self
            .pending_turn
            .as_ref()
            .filter(|turn| turn.verdict == Some(true) && turn.draft.is_none())
            .map(|turn| (turn.id, turn.text.clone()))
        else {
            return;
        };
        if !self.may_auto_answer(&question) {
            return;
        }
        let draft = self
            .answer_with(
                AnswerKind::Detected {
                    question,
                    automatic: true,
                },
                true,
            )
            .map(|(id, gate)| Draft {
                id,
                gate,
                finished: None,
            });
        if let Some(turn) = self.pending_turn.as_mut().filter(|turn| turn.id == id) {
            turn.draft = draft;
        }
    }

    /// Shows the answer drafted from a question's partial words.
    fn reveal_partial_turn(&mut self) {
        let Some(turn) = self.pending_turn.take() else {
            return;
        };
        let Some(draft) = turn.draft else {
            return;
        };
        if !draft.gate.reveal() {
            return;
        }
        tracing::info!(
            answer_id = draft.id,
            turn_id = turn.id,
            waited_ms = turn.heard.elapsed().as_millis() as u64,
            speech_end_to_reveal_ms = self
                .them_pause
                .map(|ended| self.elapsed_ms().saturating_sub(ended)),
            "answering the other side from partial words"
        );
        self.last_auto_question = Some((turn.text, Instant::now()));
        if let Some((title, text)) = draft.finished {
            self.keep_answer(draft.id, title, text);
        }
    }

    /// How long ago the user last spoke, if they have, ignoring the other
    /// side's audio echoing into the microphone.
    fn since_me_spoke_ms(&self) -> Option<u64> {
        since_user_spoke_ms(&self.transcript, self.elapsed_ms())
    }

    /// Whether the user is talking with one person: a single voice on the
    /// other side, and the user speaking recently.
    fn one_on_one(&self) -> bool {
        self.voices.count() <= 1
            && self
                .since_me_spoke_ms()
                .is_some_and(|since| since <= ONE_ON_ONE_RECENT_MS)
    }

    /// Forgets the pending turn, discarding its hidden draft unseen.
    fn drop_turn(&mut self) {
        let Some(draft) = self.pending_turn.take().and_then(|turn| turn.draft) else {
            return;
        };
        if draft.gate.discard() {
            self.discarded.insert(draft.id);
            if let Some(active) = self.active_answer.take_if(|active| active.id == draft.id) {
                active.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Whether an automatic answer may start now: not a repeat of the last
    /// one. An answer still streaming in front of the user is left to
    /// finish below the new one.
    fn may_auto_answer(&self, question: &str) -> bool {
        !self
            .last_auto_question
            .as_ref()
            .is_some_and(|(previous, at)| {
                at.elapsed() < AUTO_ANSWER_COOLDOWN
                    || utterance_similarity(previous, question) >= 0.6
            })
    }

    fn maybe_auto_answer(&mut self, question: String) {
        if !self.settings.auto_answer || self.ending || !self.may_auto_answer(&question) {
            return;
        }
        tracing::info!("answering the other side automatically");
        self.last_auto_question = Some((question.clone(), Instant::now()));
        self.answer(AnswerKind::Detected {
            question,
            automatic: true,
        });
    }

    /// Silently pre-drafts the spoken line while `auto_answer` is off on billed
    /// API providers so `Ctrl+Enter` reveals a full-intelligence answer at 0 ms.
    /// Never runs web search or research unless the user actually asks.
    fn consider_ghost_turn(&mut self, text: &str) {
        let text = text.trim();
        if self.settings.auto_answer
            || self.ending
            || !self.settings.instant_answers
            || !matches!(
                self.settings.provider,
                CopilotProvider::AnthropicApi | CopilotProvider::OpenaiApi
            )
            || !self.insights.situation.user_takes_part()
            || !turn_candidate(text)
            || only_listening(&self.transcript, self.elapsed_ms())
        {
            return;
        }
        let substantive =
            turn_likely_question(text) || text.split_whitespace().count() >= GHOST_MIN_WORDS;
        if !substantive {
            return;
        }
        if self.ghost.as_ref().is_some_and(|ghost| {
            ghost.started.elapsed() <= GHOST_TTL && same_question(&ghost.question, text)
        }) {
            return;
        }
        self.drop_ghost();
        if let Some(launched) =
            self.launch_answer(AnswerKind::Quick(QuickAction::WhatToSay), true, true)
        {
            tracing::info!(
                answer_id = launched.id,
                "pre-drafting ghost answer in background"
            );
            self.ghost = Some(GhostDraft {
                id: launched.id,
                question: text.to_owned(),
                started: Instant::now(),
                cancel: launched.cancel,
                gate: launched.gate,
                reveal_tx: launched.reveal_tx,
                finished: None,
                promoted: false,
            });
        }
    }

    fn discard_ghost(&mut self, mut ghost: GhostDraft) {
        ghost.cancel.store(true, Ordering::Relaxed);
        if let Some(tx) = ghost.reveal_tx.take() {
            let _ = tx.send(false);
        }
        if ghost.gate.discard() {
            self.discarded.insert(ghost.id);
        }
    }

    fn drop_ghost(&mut self) {
        if let Some(ghost) = self.ghost.take() {
            self.discard_ghost(ghost);
        }
    }

    /// Reveals a fresh ghost pre-draft at 0 ms when `Ctrl+Enter` is pressed,
    /// or starts a fresh spoken answer when none is ready.
    fn assist(&mut self) {
        if let Some(mut ghost) = self.ghost.take() {
            if ghost.started.elapsed() <= GHOST_TTL {
                self.supersede_answer();
                if ghost.gate.reveal() {
                    let head_start_ms = ghost.started.elapsed().as_millis() as u64;
                    tracing::info!(
                        answer_id = ghost.id,
                        head_start_ms,
                        "revealing ghost pre-draft on Assist"
                    );
                    if let Some(tx) = ghost.reveal_tx.take() {
                        let _ = tx.send(true);
                    }
                    if let Some((title, text)) = ghost.finished.take() {
                        ghost.promoted = true;
                        self.keep_answer(ghost.id, title, text);
                    } else {
                        ghost.promoted = true;
                        self.active_answer = Some(ActiveAnswer {
                            id: ghost.id,
                            cancel: Arc::clone(&ghost.cancel),
                            gate: Arc::clone(&ghost.gate),
                        });
                    }
                    return;
                }
            }
            self.discard_ghost(ghost);
        }
        self.answer(AnswerKind::Quick(QuickAction::WhatToSay));
    }

    fn cancel_answer(&mut self) {
        self.drop_ghost();
        if let Some(active) = self.active_answer.take() {
            self.stop(active);
        }
    }

    fn stop(&mut self, active: ActiveAnswer) {
        active.cancel.store(true, Ordering::Relaxed);
        if active.gate.discard() {
            self.discarded.insert(active.id);
        } else {
            active.gate.send(CopilotEvent::AnswerStatus {
                id: active.id,
                status: AnswerStatus::Done,
            });
        }
    }

    /// Makes room for a new answer. A draft nobody saw is dropped; an answer
    /// the user is reading keeps streaming below the new one, so the first
    /// half of a two-part question is not lost.
    fn supersede_answer(&mut self) {
        let Some(active) = self.active_answer.take() else {
            return;
        };
        if active.gate.is_hidden() {
            self.stop(active);
            return;
        }
        self.background.push(active);
        while self.background.len() > MAX_BACKGROUND_ANSWERS {
            let oldest = self.background.remove(0);
            self.stop(oldest);
        }
    }

    fn answer(&mut self, kind: AnswerKind) {
        self.drop_ghost();
        self.answer_with(kind, false);
    }

    /// Starts an answer, shown at once or held hidden for [`RevealGate::reveal`].
    fn answer_with(&mut self, kind: AnswerKind, hidden: bool) -> Option<(u64, Arc<RevealGate>)> {
        self.launch_answer(kind, hidden, false)
            .map(|launched| (launched.id, launched.gate))
    }

    /// Launches a normal, auto-answer, or silent ghost answer worker.
    fn launch_answer(
        &mut self,
        kind: AnswerKind,
        hidden: bool,
        ghost: bool,
    ) -> Option<LaunchedAnswer> {
        if self.ending {
            return None;
        }
        if !ghost {
            self.supersede_answer();
        }
        let id = self.next_answer;
        self.next_answer += 1;
        let (title, instruction, automatic, wants_screen) = match &kind {
            AnswerKind::Quick(action) => (
                action.label().to_owned(),
                action.instruction().to_owned(),
                false,
                action.wants_screen(),
            ),
            AnswerKind::Typed(question) => (
                question.trim().to_owned(),
                typed_question_instruction(question),
                false,
                true,
            ),
            AnswerKind::Detected {
                question,
                automatic,
            } => (
                question.trim().to_owned(),
                detected_question_instruction(question),
                *automatic,
                false,
            ),
        };
        let use_screen = wants_screen && self.settings.screen_context;
        // Catching up is a summary of what was just said: the quickest
        // model writes it at once, with nothing to look up.
        let catch_up = matches!(kind, AnswerKind::Quick(QuickAction::CatchUp));
        let model = if catch_up {
            self.settings.provider.default_fast_model().to_owned()
        } else {
            self.settings.answer_model()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let ui = Arc::clone(&self.ui);
        let gate = Arc::new(if hidden {
            RevealGate::hidden(ui)
        } else {
            RevealGate::shown(ui)
        });
        let (reveal_tx, reveal_rx) = if ghost {
            let (tx, rx) = mpsc::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        if !ghost {
            self.active_answer = Some(ActiveAnswer {
                id,
                cancel: Arc::clone(&cancel),
                gate: Arc::clone(&gate),
            });
        }
        gate.send(CopilotEvent::AnswerStarted {
            id,
            title: title.clone(),
            used_screen: use_screen,
            model: model.clone(),
            automatic,
            spoken: matches!(
                kind,
                AnswerKind::Quick(QuickAction::WhatToSay) | AnswerKind::Detected { .. }
            ),
        });
        let mut transcript = render_transcript(
            &self.transcript,
            &self.roster.names(),
            ANSWER_TRANSCRIPT_CHARS,
        );
        // Help asked for mid-sentence covers the words still being spoken,
        // which have no line yet. A detected question is those words.
        if !matches!(kind, AnswerKind::Detected { .. }) {
            for (speaker, label) in [(Speaker::Them, "Them"), (Speaker::Me, "Me")] {
                let words = self.unfinished_words(speaker);
                if words.is_empty() {
                    continue;
                }
                if !transcript.is_empty() && !transcript.ends_with('\n') {
                    transcript.push('\n');
                }
                transcript.push_str(&format!("{label} (still speaking): {words}\n"));
            }
        }
        let knowledge = self.knowledge_for(&kind);
        let call_state = if matches!(
            kind,
            AnswerKind::Quick(QuickAction::WhatToSay | QuickAction::FollowUps)
                | AnswerKind::Detected { .. }
                | AnswerKind::Typed(_)
        ) {
            call_state_context(&self.insights.cue, &self.checklist)
        } else {
            String::new()
        };
        let brain_query = match &kind {
            AnswerKind::Typed(question) | AnswerKind::Detected { question, .. } => question.clone(),
            AnswerKind::Quick(_) => self
                .transcript
                .iter()
                .rev()
                .take(2)
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        };
        let known = Arc::clone(&self.knowledge);
        // Only a line to say may be one of the user's written answers: a
        // recap or a fact-check is never replaced by one.
        let written = Arc::new(
            if matches!(
                kind,
                AnswerKind::Quick(QuickAction::WhatToSay)
                    | AnswerKind::Detected { .. }
                    | AnswerKind::Typed(_)
            ) {
                self.knowledge.written_answers().to_vec()
            } else {
                Vec::new()
            },
        );
        let brain = Arc::clone(&self.services.brain);
        let mut settings = self.settings.clone();
        if catch_up {
            settings.set_answer_model(model.clone());
            settings.web_search = false;
            settings.effort = CopilotEffort::None;
        }
        let fast_model = settings.fast_model();
        // The instant draft also helps when it uses the answer model: without
        // web search it starts in about a second, and it selects verbatim
        // written answers.
        let instant = !catch_up
            && settings.instant_answers
            && (fast_model != model || settings.web_search || !written.is_empty());
        // Ghost pre-drafts already have a head start, so one stream suffices.
        let instant_racers = if ghost { 1 } else { self.judges() };
        if self.settings.provider == CopilotProvider::AnthropicApi {
            self.last_cache_touch = Some(Instant::now());
        }
        let providers = Arc::clone(&self.services.providers);
        let platform = Arc::clone(&self.services.platform);
        let thread_gate = Arc::clone(&gate);
        let thread_cancel = Arc::clone(&cancel);
        let messages = self.messages.clone();
        let session_key = self.session_key.clone();
        let spawned = std::thread::Builder::new()
            .name(if ghost { "copilot-ghost" } else { "copilot-answer" }.into())
            .spawn(move || {
                let gate = thread_gate;
                let cancel = thread_cancel;
                if cancel.load(Ordering::Relaxed) {
                    let _ = messages.send(EngineMsg::AnswerFinished {
                        id,
                        title,
                        text: String::new(),
                    });
                    return;
                }
                let started = Instant::now();
                // Ghost pre-drafts defer screen capture until the user actually
                // reveals the line; live asks capture screen and query any
                // selected brain in parallel so neither blocks the other.
                let capture_now = use_screen && !ghost;
                let (mut image, brain_result) = if capture_now
                    && settings.brain_source != BrainSource::None
                {
                    std::thread::scope(|threads| {
                        let screen_job = threads.spawn(|| platform.capture_screen());
                        let brain_res = brain(&settings, &brain_query);
                        let screen_res = screen_job
                            .join()
                            .unwrap_or_else(|_| Err("screen capture thread stopped".into()));
                        (
                            match screen_res {
                                Ok(jpeg) => Some(Arc::new(jpeg)),
                                Err(error) => {
                                    tracing::warn!(%error, "screen capture failed");
                                    None
                                }
                            },
                            Some(brain_res),
                        )
                    })
                } else {
                    let image = if capture_now {
                        match platform.capture_screen() {
                            Ok(jpeg) => Some(Arc::new(jpeg)),
                            Err(error) => {
                                tracing::warn!(%error, "screen capture failed");
                                None
                            }
                        }
                    } else {
                        None
                    };
                    let brain_res = (settings.brain_source != BrainSource::None)
                        .then(|| brain(&settings, &brain_query));
                    (image, brain_res)
                };
                // A brain adds to the user's own documents; it never replaces
                // them.
                let knowledge = match brain_result {
                    None => knowledge,
                    Some(Ok(context)) => format!("{context}\n{knowledge}"),
                    Some(Err(error)) => {
                        gate.send(CopilotEvent::Notice(error.to_string()));
                        format!(
                            "The selected {} brain is unavailable. Answer from my documents below when they cover the question; otherwise state that you could not check it, and do not invent its contents.\n{knowledge}",
                            settings.brain_source.label()
                        )
                    }
                };
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let system = answer_system_prompt(&settings, known.primer());
                let user_instruction = if call_state.is_empty() {
                    instruction
                } else {
                    format!("{call_state}\n\n{instruction}")
                };
                let user =
                    answer_user_prompt(&transcript, &user_instruction, image.is_some(), &knowledge);
                let instant_text = Arc::new(Mutex::new(String::new()));
                // Set when the draft picked one of the user's written answers.
                let chosen = Arc::new(AtomicBool::new(false));
                let (instant_done, instant_finished) = mpsc::channel::<()>();
                if instant {
                    let mut fast_settings = settings.clone();
                    fast_settings.set_answer_model(fast_model.clone());
                    let choose = if written.is_empty() {
                        String::new()
                    } else {
                        format!("{}\n\n", written_answer_instruction(&written))
                    };
                    let request = AnswerRequest {
                        system: system.clone(),
                        user: format!(
                            "{user}\n\n{choose}{}{INSTANT_GUIDANCE}",
                            settings.mode.instant_note()
                        ),
                        image_jpeg: image.clone(),
                        model: fast_model,
                        // The first words matter most: no reasoning first.
                        effort: CopilotEffort::None,
                        web_search: false,
                        max_output_tokens: 1024,
                        cache_key: format!("{session_key}-instant"),
                    };
                    // On a billed provider the draft is asked for twice and
                    // the first to produce a word is shown: one slow start
                    // no longer delays the line.
                    let request = Arc::new(request);
                    let fast_settings = Arc::new(fast_settings);
                    let winner = Arc::new(AtomicUsize::new(0));
                    let running = Arc::new(AtomicUsize::new(instant_racers));
                    for racer in 1..=instant_racers {
                        let providers = Arc::clone(&providers);
                        let gate = Arc::clone(&gate);
                        let cancel = Arc::clone(&cancel);
                        let instant_text = Arc::clone(&instant_text);
                        let request = Arc::clone(&request);
                        let fast_settings = Arc::clone(&fast_settings);
                        let winner = Arc::clone(&winner);
                        let running = Arc::clone(&running);
                        let instant_done = instant_done.clone();
                        let written = Arc::clone(&written);
                        let chosen = Arc::clone(&chosen);
                        // Set when this draft lost the race or the answer
                        // was cancelled.
                        let stop = Arc::new(AtomicBool::new(false));
                        let _ = std::thread::Builder::new()
                            .name("copilot-instant".into())
                            .spawn(move || {
                                // Held back until it is clear whether the
                                // draft picks one of the user's own answers.
                                let mut held = String::new();
                                let mut deciding = !written.is_empty();
                                let result = providers(&fast_settings).and_then(|provider| {
                                    provider.stream(&request, &stop, &mut |event| {
                                        if cancel.load(Ordering::Relaxed) {
                                            stop.store(true, Ordering::Relaxed);
                                            return;
                                        }
                                        let StreamEvent::Text(mut delta) = event else {
                                            return;
                                        };
                                        match winner.compare_exchange(
                                            0,
                                            racer,
                                            Ordering::AcqRel,
                                            Ordering::Acquire,
                                        ) {
                                            Ok(_) => tracing::info!(
                                                answer_id = id,
                                                racer,
                                                first_text_ms =
                                                    started.elapsed().as_millis() as u64,
                                                "copilot instant draft streaming"
                                            ),
                                            Err(first) if first != racer => {
                                                stop.store(true, Ordering::Relaxed);
                                                return;
                                            }
                                            Err(_) => {}
                                        }
                                        if deciding {
                                            held.push_str(&delta);
                                            match written_choice(&held, written.len()) {
                                                WrittenChoice::Undecided => return,
                                                WrittenChoice::Chosen(index) => {
                                                    deciding = false;
                                                    held.clear();
                                                    chosen.store(true, Ordering::Release);
                                                    stop.store(true, Ordering::Relaxed);
                                                    tracing::info!(
                                                        answer_id = id,
                                                        entry = index + 1,
                                                        "copilot instant draft chose a written answer"
                                                    );
                                                    // The user's own words, and they are theirs.
                                                    delta = format!(
                                                        "{}\n[from: mine]",
                                                        written[index].text
                                                    );
                                                }
                                                WrittenChoice::Own => {
                                                    deciding = false;
                                                    delta = std::mem::take(&mut held);
                                                }
                                            }
                                        } else if chosen.load(Ordering::Acquire) {
                                            return;
                                        }
                                        if let Ok(mut text) = instant_text.lock() {
                                            text.push_str(&delta);
                                        }
                                        gate.send(CopilotEvent::InstantDelta { id, text: delta });
                                    })
                                });
                                // A draft too short to tell is shown as it is.
                                if !held.trim().is_empty()
                                    && winner.load(Ordering::Acquire) == racer
                                    && !cancel.load(Ordering::Relaxed)
                                {
                                    if let Ok(mut text) = instant_text.lock() {
                                        text.push_str(&held);
                                    }
                                    gate.send(CopilotEvent::InstantDelta { id, text: held });
                                }
                                let last = running.fetch_sub(1, Ordering::AcqRel) == 1;
                                let first = winner.load(Ordering::Acquire);
                                if let Err(error) = result
                                    && (first == racer || first == 0)
                                {
                                    tracing::warn!(%error, "copilot instant draft failed");
                                }
                                // The draft shown has ended, or none started.
                                if first == racer || (last && first == 0) {
                                    gate.send(CopilotEvent::InstantFinished { id });
                                    let _ = instant_done.send(());
                                }
                            });
                    }
                } else {
                    drop(instant_done);
                }
                // The researched answer continues the draft the user is
                // already reading, so it starts once the draft is written.
                let (draft, grounding) = if instant {
                    if !wait_for_instant(&instant_finished, &cancel) {
                        let _ = messages.send(EngineMsg::AnswerFinished {
                            id,
                            title,
                            text: String::new(),
                        });
                        return;
                    }
                    instant_text
                        .lock()
                        .map(|text| split_grounding(&text))
                        .unwrap_or_default()
                } else {
                    (String::new(), None)
                };
                if cancel.load(Ordering::Relaxed) {
                    let _ = messages.send(EngineMsg::AnswerFinished {
                        id,
                        title,
                        text: String::new(),
                    });
                    return;
                }
                // The user's own words are said as written: research would
                // only reword or second-guess them.
                if chosen.load(Ordering::Acquire) && !draft.trim().is_empty() {
                    gate.send(CopilotEvent::AnswerStatus {
                        id,
                        status: AnswerStatus::Done,
                    });
                    let _ = messages.send(EngineMsg::AnswerFinished {
                        id,
                        title,
                        text: draft.trim().to_owned(),
                    });
                    return;
                }
                // A ghost pre-draft never runs research or web search until
                // the user actually presses Ctrl+Enter to reveal it.
                if let Some(reveal_rx) = reveal_rx {
                    if !wait_for_reveal(&reveal_rx, &cancel, started + GHOST_TTL) {
                        let _ = messages.send(EngineMsg::AnswerFinished {
                            id,
                            title,
                            text: String::new(),
                        });
                        return;
                    }
                    if use_screen && image.is_none() {
                        match platform.capture_screen() {
                            Ok(jpeg) => image = Some(Arc::new(jpeg)),
                            Err(error) => tracing::warn!(%error, "screen capture failed"),
                        }
                    }
                }
                let user = if ghost && image.is_some() {
                    answer_user_prompt(&transcript, &user_instruction, true, &knowledge)
                } else {
                    user
                };
                let has_draft = !draft.trim().is_empty();
                let request = AnswerRequest {
                    system,
                    user: if has_draft {
                        format!("{user}\n\n{}", researched_guidance(&draft))
                    } else {
                        user
                    },
                    image_jpeg: image,
                    model,
                    effort: settings.effort,
                    // A draft drawn from the user's own documents or the
                    // conversation needs no web search to continue: it
                    // would add seconds, and could override their documents.
                    web_search: settings.web_search && grounding != Some(Grounding::Mine),
                    max_output_tokens: 4096,
                    cache_key: session_key,
                };
                let mut text = String::new();
                let result = providers(&settings).and_then(|provider| {
                    let mut streaming = false;
                    provider.stream(&request, &cancel, &mut |event| {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        match event {
                            StreamEvent::Text(delta) => {
                                if !streaming {
                                    streaming = true;
                                    tracing::info!(
                                        answer_id = id,
                                        first_text_ms = started.elapsed().as_millis() as u64,
                                        "copilot answer streaming"
                                    );
                                    gate.send(CopilotEvent::AnswerStatus {
                                        id,
                                        status: AnswerStatus::Streaming,
                                    });
                                }
                                text.push_str(&delta);
                                gate.send(CopilotEvent::AnswerDelta { id, text: delta });
                            }
                            StreamEvent::Searching(query) => {
                                gate.send(CopilotEvent::AnswerStatus {
                                    id,
                                    status: AnswerStatus::Searching(query),
                                })
                            }
                            StreamEvent::Source(source) => {
                                gate.send(CopilotEvent::AnswerSource { id, source });
                            }
                            // What was said so far still helps mid-call.
                            StreamEvent::CutOff => {
                                tracing::warn!(answer_id = id, "copilot answer was cut off");
                            }
                            StreamEvent::Done | StreamEvent::Error(_) => {}
                        }
                    })
                });
                if !cancel.load(Ordering::Relaxed) {
                    let status = match result {
                        // The draft stands on its own if the follow-up fails.
                        Ok(()) if text.trim().is_empty() && !has_draft => {
                            AnswerStatus::Failed("The model returned no answer.".into())
                        }
                        Ok(()) => AnswerStatus::Done,
                        Err(error) if has_draft => {
                            tracing::warn!(%error, "copilot researched follow-up failed");
                            AnswerStatus::Done
                        }
                        Err(error) => {
                            tracing::warn!(%error, "copilot answer failed");
                            AnswerStatus::Failed(error)
                        }
                    };
                    gate.send(CopilotEvent::AnswerStatus { id, status });
                }
                tracing::info!(
                    answer_id = id,
                    total_ms = started.elapsed().as_millis() as u64,
                    chars = text.len(),
                    "copilot answer finished"
                );
                if let Ok(instant) = instant_text.lock() {
                    text = combined_answer(&instant, &text);
                }
                if gate.is_discarded() {
                    text.clear();
                }
                let _ = messages.send(EngineMsg::AnswerFinished { id, title, text });
            });
        if let Err(error) = spawned {
            tracing::error!(%error, "could not start copilot answer");
            return None;
        }
        Some(LaunchedAnswer {
            id,
            gate,
            cancel,
            reveal_tx,
        })
    }

    /// Rewrites an answer's line to say with the quickest model, streaming
    /// the new line to the answer card: restyling a written line needs speed
    /// more than knowledge, and specifics come from the user's documents.
    fn rewrite(&mut self, id: u64, style: RewriteStyle, line: &str) {
        if line.trim().is_empty() || self.ending {
            return;
        }
        if let Some(cancel) = self.rewrite_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.rewrite_cancel = Some(Arc::clone(&cancel));
        let names = self.roster.names();
        let transcript = render_transcript(&self.transcript, &names, ANSWER_TRANSCRIPT_CHARS);
        // Specifics come from the user's own documents.
        let knowledge = if style == RewriteStyle::Specific {
            self.knowledge_for(&AnswerKind::Typed(line.to_owned()))
        } else {
            String::new()
        };
        // What research added to the answer can make the line specific.
        let details = self
            .answers
            .iter()
            .rev()
            .find(|(answer, _, _)| *answer == id)
            .map(|(_, _, text)| text.as_str())
            .unwrap_or_default();
        let mut fallback = self.settings.clone();
        fallback.set_answer_model(self.settings.provider.default_fast_model());
        // Claude rewrites on the Anthropic API when its key is saved, else
        // through the claude CLI; the quickest model steps in when Claude is
        // unavailable.
        let claude_api = !self.settings.anthropic_api_key.trim().is_empty();
        let (settings, fallback) = match self.settings.rewrite_engine {
            RewriteEngine::ClaudeSonnet if claude_api => {
                let mut claude = self.settings.clone();
                claude.provider = CopilotProvider::AnthropicApi;
                claude.set_answer_model(CLAUDE_API_REWRITE_MODEL);
                // The quickest model of the chosen engine steps in if it fails.
                let fallback = Some(fallback);
                (claude, fallback)
            }
            RewriteEngine::ClaudeSonnet => {
                let mut claude = self.settings.clone();
                claude.provider = CopilotProvider::ClaudeCode;
                claude.set_answer_model(CLAUDE_REWRITE_MODEL);
                // A fallback through the same CLI would fail the same way.
                let fallback =
                    (self.settings.provider != CopilotProvider::ClaudeCode).then_some(fallback);
                (claude, fallback)
            }
            RewriteEngine::Quickest => (fallback, None),
        };
        // A line to say needs no reasoning first; providers that require
        // reasoning automatically fall back to low effort.
        let effort = CopilotEffort::None;
        let mut request = AnswerRequest {
            system: answer_system_prompt(&self.settings, self.knowledge.primer()),
            user: answer_user_prompt(
                &transcript,
                &rewrite_instruction(style, line, details),
                false,
                &knowledge,
            ),
            image_jpeg: None,
            model: settings.answer_model(),
            effort,
            web_search: false,
            max_output_tokens: 400,
            cache_key: format!("{}-instant", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let ui = Arc::clone(&self.ui);
        let messages = self.messages.clone();
        let brain = Arc::clone(&self.services.brain);
        let brain_settings = self.settings.clone();
        let brain_query = line.to_owned();
        let spawned = std::thread::Builder::new()
            .name("copilot-rewrite".into())
            .spawn(move || {
                if style == RewriteStyle::Specific
                    && brain_settings.brain_source != BrainSource::None
                {
                    match brain(&brain_settings, &brain_query) {
                        Ok(context) => request
                            .user
                            .push_str(&format!("\n<knowledge>\n{context}\n</knowledge>")),
                        Err(error) => {
                            ui(CopilotEvent::RewriteFinished {
                                id,
                                error: Some(error),
                            });
                            return;
                        }
                    }
                }
                let mut text = String::new();
                let attempt =
                    |settings: &CopilotSettings, request: &AnswerRequest, text: &mut String| {
                        let started = Instant::now();
                        let result = providers(settings).and_then(|provider| {
                            provider.stream(request, &cancel, &mut |event| {
                                if cancel.load(Ordering::Relaxed) {
                                    return;
                                }
                                if let StreamEvent::Text(delta) = event {
                                    text.push_str(&delta);
                                    ui(CopilotEvent::RewriteDelta { id, text: delta });
                                }
                            })
                        });
                        tracing::info!(
                            model = %request.model,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            ok = result.is_ok(),
                            "copilot rewrite finished"
                        );
                        result
                    };
                let mut result = attempt(&settings, &request, &mut text);
                if let (Err(error), Some(fallback)) = (&result, &fallback)
                    && text.is_empty()
                    && !cancel.load(Ordering::Relaxed)
                {
                    tracing::warn!(%error, "Claude could not rewrite; using the quickest model");
                    ui(CopilotEvent::Notice(format!(
                        "Claude is unavailable, so the fastest model rewrote it. {error}"
                    )));
                    request.model = fallback.answer_model();
                    result = attempt(fallback, &request, &mut text);
                }
                if cancel.load(Ordering::Relaxed) {
                    ui(CopilotEvent::RewriteFinished {
                        id,
                        error: Some("Rewrite stopped".into()),
                    });
                    return;
                }
                let error = match result {
                    Err(error) => Some(error),
                    Ok(()) if text.trim().is_empty() => Some("The rewrite came back empty".into()),
                    Ok(()) => None,
                };
                if let Some(error) = &error {
                    tracing::warn!(%error, "copilot rewrite failed");
                }
                let rewritten = error.is_none();
                ui(CopilotEvent::RewriteFinished { id, error });
                if rewritten {
                    let _ = messages.send(EngineMsg::Rewritten {
                        id,
                        text: text.trim().to_owned(),
                    });
                }
            });
        if let Err(error) = spawned {
            tracing::error!(%error, "could not start a copilot rewrite");
        }
    }

    /// Excerpts from the user's documents and meetings for an answer: the
    /// question itself leads the search, the latest conversation informs it.
    fn knowledge_for(&self, kind: &AnswerKind) -> String {
        let recent = |count: usize| {
            let lines: Vec<&str> = self
                .transcript
                .iter()
                .rev()
                .take(count)
                .map(|line| line.text.as_str())
                .collect();
            lines.into_iter().rev().collect::<Vec<_>>().join(" ")
        };
        let focus = match kind {
            AnswerKind::Typed(question) | AnswerKind::Detected { question, .. } => question.clone(),
            AnswerKind::Quick(_) => recent(2),
        };
        self.knowledge
            .excerpts_with_documents(&focus, &recent(6), true)
    }

    /// Keeps Anthropic's 5-minute ephemeral prompt cache hot during active calls
    /// so questions after quiet stretches hit cached TTFT.
    fn maybe_keep_cache_warm(&mut self) {
        if self.ending
            || self.settings.provider != CopilotProvider::AnthropicApi
            || self.primed_system_hash.is_none()
            || self.last_heard.elapsed() >= CACHE_KEEPALIVE_ACTIVE_CALL
        {
            return;
        }
        let Some(touched) = self.last_cache_touch else {
            return;
        };
        if touched.elapsed() < ANTHROPIC_CACHE_KEEPALIVE {
            return;
        }
        self.last_cache_touch = Some(Instant::now());
        let mut settings = self.settings.clone();
        let fast_model = settings.fast_model();
        settings.set_answer_model(fast_model.clone());
        let request = AnswerRequest {
            system: answer_system_prompt(&self.settings, self.knowledge.primer()),
            user: "Reply with OK.".to_owned(),
            image_jpeg: None,
            model: fast_model,
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 1,
            cache_key: format!("{}-instant", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let _ = std::thread::Builder::new()
            .name("copilot-cache-keepalive".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                if let Err(error) = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                {
                    tracing::debug!(%error, "copilot prompt cache keep-warm failed");
                }
            });
    }

    /// Runs periodic work; returns true when the session should end.
    fn tick(&mut self) -> bool {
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

    fn publish_speakers(&self) {
        self.record(Entry::Names {
            names: self.roster.names(),
        });
        (self.ui)(CopilotEvent::Speakers {
            names: self.roster.names(),
            seen: self.seen_names.clone(),
        });
    }

    /// Captures the meeting window while the other side speaks, when someone
    /// may still need a name: apps highlight whoever is talking.
    fn maybe_look_at_window(&mut self) {
        let looks = &self.looks;
        let allowed = self.settings.screen_context
            && self.settings.provider.supports_screen()
            && !self.ending
            && !self.paused;
        let due = looks
            .speech_started
            .is_some_and(|started| started.elapsed() >= LOOK_AFTER)
            && !looks.captured
            && !looks.busy
            && looks.readings < MAX_WINDOW_READINGS
            && looks
                .last_capture
                .is_none_or(|at| at.elapsed() >= LOOK_INTERVAL)
            && looks.resume_at.is_none_or(|at| Instant::now() >= at);
        if !allowed || !due {
            return;
        }
        // Until someone has spoken, the speaker may be anyone.
        let heard = self.voices.count();
        if heard > 0 && !(0..heard).any(|voice| self.roster.needs_look(voice as u8)) {
            return;
        }
        self.looks.captured = true;
        self.looks.busy = true;
        self.looks.last_capture = Some(Instant::now());
        let at_ms = self.elapsed_ms();
        let platform = Arc::clone(&self.services.platform);
        let messages = self.messages.clone();
        let spawned = std::thread::Builder::new()
            .name("copilot-window".into())
            .spawn(move || {
                let shot = platform.capture_call_window();
                let _ = messages.send(EngineMsg::WindowCaptured { at_ms, shot });
            });
        if spawned.is_err() {
            self.looks.busy = false;
        }
    }

    /// Pairs captures with the voice that was speaking when they were
    /// taken, and reads the window for voices that still need a name.
    fn match_shots(&mut self) {
        self.looks
            .shots
            .retain(|(_, taken, _)| taken.elapsed() < SHOT_TTL);
        let mut index = 0;
        while index < self.looks.shots.len() {
            let at_ms = self.looks.shots[index].0;
            let Some(voice) = self
                .them_spans
                .iter()
                .find(|span| {
                    span.start_ms <= at_ms + SHOT_SLACK_MS && at_ms <= span.end_ms + SHOT_SLACK_MS
                })
                .map(|span| span.voice)
            else {
                // The speech is still going on.
                index += 1;
                continue;
            };
            let (_, _, shot) = self.looks.shots.remove(index);
            if let Some(voice) = voice
                && self.roster.needs_look(voice)
                && !self.looks.busy
                && self.looks.readings < MAX_WINDOW_READINGS
            {
                self.read_window(voice, shot);
            }
        }
    }

    fn read_window(&mut self, voice: u8, shot: CallShot) {
        self.looks.busy = true;
        self.looks.readings += 1;
        self.roster.looked(voice);
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.provider.default_fast_model());
        let request = AnswerRequest {
            system: call_view_system_prompt().to_owned(),
            user: call_view_user_prompt(shot.title.as_deref(), &self.settings.profile),
            image_jpeg: Some(shot.jpeg),
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 300,
            cache_key: format!("{}-window", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let messages = self.messages.clone();
        let spawned = std::thread::Builder::new()
            .name("copilot-window-read".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let view = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                    .map(|text| parse_call_view(&text));
                let _ = messages.send(EngineMsg::WindowRead { voice, view });
            });
        if spawned.is_err() {
            self.looks.busy = false;
        }
    }

    fn handle_window_read(&mut self, voice: u8, view: Result<Option<CallView>, String>) {
        self.looks.busy = false;
        let view = match view {
            Ok(Some(view)) if view.call => view,
            Ok(_) => {
                self.looks.misses += 1;
                if self.looks.misses >= MISSES_BEFORE_PAUSE {
                    tracing::info!("no meeting window in view; looking again later");
                    self.looks.misses = 0;
                    self.looks.resume_at = Some(Instant::now() + LOOK_PAUSE);
                }
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "meeting window reading failed");
                return;
            }
        };
        self.looks.misses = 0;
        let mut changed = false;
        for name in &view.participants {
            if self.seen_names.len() < MAX_SEEN_NAMES
                && !self
                    .seen_names
                    .iter()
                    .any(|seen| seen.eq_ignore_ascii_case(name))
            {
                self.seen_names.push(name.clone());
                changed = true;
            }
        }
        if let Some(name) = &view.speaking {
            changed |= self.roster.note(voice, name, Clue::Seen);
        }
        if let [only] = view.participants.as_slice()
            && self.voices.count() <= 1
        {
            changed |= self.roster.note(voice, only, Clue::OnlyOther);
        }
        tracing::info!(
            voice,
            speaking = view.speaking.is_some(),
            participants = view.participants.len(),
            "meeting window read"
        );
        if changed {
            self.publish_speakers();
        }
    }

    /// Names voices the conversation identified, by their transcript labels.
    fn name_from_conversation(&mut self, speakers: &std::collections::BTreeMap<String, String>) {
        if speakers.is_empty() {
            return;
        }
        let labels = SpeakerLabels::new(&self.transcript, &self.roster.names());
        let heard = labels.voices(&self.transcript);
        let mut changed = false;
        for (label, name) in speakers {
            if let Some(voice) = labels
                .voice_for_label(label)
                .filter(|voice| heard.contains(voice))
            {
                changed |= self.roster.note(voice, name, Clue::Heard);
            }
        }
        if changed {
            tracing::info!(
                names = self.roster.names().len(),
                "speakers named from the conversation"
            );
            self.publish_speakers();
        }
    }

    fn maybe_request_insights(&mut self) {
        if !self.settings.live_insights || self.ending {
            return;
        }
        if self.insights_in_flight {
            // A request that never came back would freeze the panel for
            // the rest of the call.
            if self
                .last_insights_at
                .is_some_and(|at| at.elapsed() < INSIGHTS_GIVE_UP)
            {
                return;
            }
            tracing::warn!(
                waited_secs = INSIGHTS_GIVE_UP.as_secs(),
                "copilot insights request never finished; asking again"
            );
            self.insights_in_flight = false;
        }
        let new_lines = self
            .transcript
            .len()
            .saturating_sub(self.lines_at_last_insights);
        if new_lines < INSIGHTS_MIN_NEW_LINES || self.transcript.len() < 2 {
            return;
        }
        if self
            .last_insights_at
            .is_some_and(|at| at.elapsed() < INSIGHTS_INTERVAL)
        {
            return;
        }
        self.insights_in_flight = true;
        self.insights_request += 1;
        let id = self.insights_request;
        self.last_insights_at = Some(Instant::now());
        self.lines_at_last_insights = self.transcript.len();
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.provider.default_fast_model());
        let request = AnswerRequest {
            system: insights_system_prompt().to_owned(),
            user: insights_user_prompt_with(
                &render_transcript(
                    &self.transcript,
                    &self.roster.names(),
                    INSIGHTS_TRANSCRIPT_CHARS,
                ),
                &self
                    .checklist
                    .iter()
                    .map(|item| item.label.clone())
                    .collect::<Vec<_>>(),
            ),
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 800,
            cache_key: format!("{}-insights", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let messages = self.messages.clone();
        let _ = std::thread::Builder::new()
            .name("copilot-insights".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let result = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                    .map(|text| parse_insights(&text));
                let _ = messages.send(EngineMsg::InsightsFinished { id, result });
            });
    }

    fn handle_insights(&mut self, id: u64, result: Result<Option<CopilotInsights>, String>) {
        if id != self.insights_request || !self.insights_in_flight {
            tracing::info!("ignored insights from a request given up on");
            return;
        }
        self.apply_insights(result);
    }

    fn apply_insights(&mut self, result: Result<Option<CopilotInsights>, String>) {
        self.insights_in_flight = false;
        let insights = match result {
            Ok(Some(insights)) => insights,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "copilot insights failed");
                // Said on the bar once it keeps failing, so a silent panel
                // is not mistaken for a quiet meeting.
                self.insights_failures = self.insights_failures.saturating_add(1);
                if self.insights_failures >= INSIGHTS_FAILURES_SHOWN {
                    self.insights_problem = Some(format!("Live insights are failing. {error}"));
                    self.refresh_problem();
                }
                return;
            }
        };
        self.insights_failures = 0;
        if self.insights_problem.take().is_some() {
            self.refresh_problem();
        }
        self.note_progress(&insights);
        // A detected question is offered as a click-to-answer card; only the
        // other side's own pause-confirmed questions are answered unprompted.
        let before = self.insights.situation;
        self.name_from_conversation(&insights.speakers);
        self.maybe_brief();
        self.insights = insights.clone();
        self.record(Entry::Title {
            title: self.notes_title(),
        });
        (self.ui)(CopilotEvent::Insights(insights));
        let after = self.insights.situation;
        if before.user_takes_part() && !after.user_takes_part() {
            tracing::info!(situation = ?after, "automatic answers paused");
            self.drop_turn();
            self.drop_ghost();
        } else if !before.user_takes_part() && after.user_takes_part() {
            tracing::info!(situation = ?after, "automatic answers resumed");
        }
    }

    /// Ends the session: drains audio and transcription, then writes notes.
    /// When the user ended it, the bar is already gone, so the notes are
    /// written out of sight and land on the Meetings page; a session that
    /// ended on its own shows the wrap-up instead.
    fn finish(mut self, incoming: &Receiver<EngineMsg>, user_ended: bool) {
        self.ending = true;
        self.cancel_answer();
        for answer in std::mem::take(&mut self.background) {
            self.stop(answer);
        }
        self.stop_audio();
        // The goal was for this meeting only.
        if !self.settings.meeting_goal.trim().is_empty() {
            let mut settings = self.settings.clone();
            settings.meeting_goal.clear();
            self.update_settings(settings);
        }
        // A new session may start from here on, while this one finishes;
        // the settings are saved first so it reads them as left.
        if let Some(release) = self.on_stop_listening.take() {
            release();
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut close_requested = false;
        loop {
            // Flushed utterances arrive as audio messages; transcripts follow.
            match incoming.recv_timeout(Duration::from_millis(100)) {
                // The last stretch of speech is streamed so its utterance can
                // be committed rather than uploaded again.
                Ok(EngineMsg::Audio(AudioMsg::Speech {
                    speaker,
                    start_sample,
                    samples,
                })) => self.stream_speech(speaker, start_sample, samples),
                Ok(EngineMsg::Audio(AudioMsg::Utterance { speaker, utterance })) => {
                    self.queue_utterance(speaker, utterance);
                }
                Ok(EngineMsg::Transcribed {
                    speaker,
                    start_ms,
                    end_ms,
                    text,
                }) => self.handle_transcribed(speaker, start_ms, end_ms, text),
                Ok(EngineMsg::EarlyTranscribed { id, text }) => {
                    self.handle_early_transcribed(id, text);
                }
                Ok(EngineMsg::Live { speaker, event }) => self.handle_live(speaker, event),
                Ok(EngineMsg::AnswerFinished { id, title, text }) => {
                    self.handle_answer_finished(id, title, text);
                }
                // Ending again while notes are written skips the wrap-up.
                Ok(EngineMsg::Action(CopilotAction::End)) => close_requested = true,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.in_flight.load(Ordering::Acquire) == 0 || Instant::now() >= deadline {
                break;
            }
        }
        self.resolve_pending_mine(true);
        drop(self.jobs.take());
        if !self.settings.save_notes || self.transcript.is_empty() {
            self.journal.remove();
            (self.ui)(CopilotEvent::Exit);
            return;
        }
        if !user_ended {
            (self.ui)(CopilotEvent::Ending);
        }
        // The notes are saved before the summary is asked for, which can
        // take a minute: closing the copilot meanwhile loses nothing.
        let saved = self.save_notes(None);
        let summary = self.summarize();
        let saved = if summary.is_some() || saved.is_err() {
            self.save_notes(summary.as_deref())
        } else {
            saved
        };
        match saved {
            Ok(path) => {
                tracing::info!(path = %path.display(), summary = summary.is_some(), "meeting notes saved");
                let (summary, follow_up) = summary
                    .as_deref()
                    .map(split_follow_up)
                    .map_or((None, None), |(notes, email)| {
                        ((!notes.is_empty()).then_some(notes), email)
                    });
                self.follow_up_email = follow_up
                    .as_deref()
                    .map(|email| EmailDraft::from_follow_up(email, &self.notes_title()));
                self.send_webhook(&path, summary.as_deref(), follow_up.as_deref());
                // A meeting ended by hand closes at once; its notes are
                // announced on a small bar that goes away by itself.
                (self.ui)(CopilotEvent::NotesSaved {
                    path: path.to_string_lossy().into_owned(),
                    summary,
                    follow_up,
                    quiet: user_ended,
                });
                self.notes_path = Some(path);
                if !close_requested {
                    self.wrap_up(incoming, user_ended);
                }
            }
            Err(error) => tracing::error!(%error, "could not save meeting notes"),
        }
        (self.ui)(CopilotEvent::Exit);
        // The process ends with this: a meeting on its way out goes first.
        if let Some(sending) = self.sending.take() {
            let _ = sending.join();
        }
    }

    /// Sends the saved meeting to Leadlord HQ, once at a time.
    fn send_to_leadlord(&mut self) {
        if self
            .sending
            .as_ref()
            .is_some_and(|sending| !sending.is_finished())
        {
            return;
        }
        let Some(path) = &self.notes_path else {
            return;
        };
        let (Some(id), Ok(markdown)) = (
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            std::fs::read_to_string(path),
        ) else {
            (self.ui)(CopilotEvent::Notice("The notes could not be read".into()));
            return;
        };
        (self.ui)(CopilotEvent::Notice("Sending to Leadlord\u{2026}".into()));
        let send = Arc::clone(&self.services.leadlord);
        let settings = self.settings.clone();
        let ui = Arc::clone(&self.ui);
        self.sending = std::thread::Builder::new()
            .name("copilot-leadlord".into())
            .spawn(move || {
                let result = send(&settings, &id, &parse_meeting_notes(&markdown));
                ui(CopilotEvent::Notice(match result {
                    Ok(()) => "Sent to Leadlord. Its recap follows in HQ".into(),
                    Err(error) => error,
                }));
            })
            .ok();
    }

    /// Keeps the wrap-up open for copying the follow-up and opening the
    /// notes, until the user is done with it.
    fn wrap_up(&mut self, incoming: &Receiver<EngineMsg>, quiet: bool) {
        // The notes-ready bar leaves on its own unless the user uses it.
        let mut deadline = Instant::now()
            + if quiet {
                self.notes_ready_wait
            } else {
                WRAP_UP_TIMEOUT
            };
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match incoming.recv_timeout(left) {
                Ok(EngineMsg::Action(CopilotAction::End)) => return,
                Ok(EngineMsg::Action(
                    action @ (CopilotAction::CopyText(_)
                    | CopilotAction::DraftEmail
                    | CopilotAction::SendToLeadlord
                    | CopilotAction::OpenNotes
                    | CopilotAction::OpenNotesFolder
                    | CopilotAction::KeepOpen
                    | CopilotAction::OpenUrl(_)),
                )) => {
                    deadline = Instant::now() + WRAP_UP_TIMEOUT;
                    self.handle_action(action);
                }
                Ok(EngineMsg::ShowRequested | EngineMsg::Hotkey(_)) => {
                    deadline = Instant::now() + WRAP_UP_TIMEOUT;
                    (self.ui)(CopilotEvent::Show);
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }

    fn summarize(&self) -> Option<String> {
        if self.transcript.len() < 3 {
            return None;
        }
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.fast_model());
        let mut user = format!(
            "<transcript>\n{}\n</transcript>",
            render_transcript(&self.transcript, &self.roster.names(), 60_000)
        );
        if !self.my_notes.is_empty() {
            user.push_str("\n\n<my_notes>\n");
            for (at_ms, note) in &self.my_notes {
                user.push_str(&format!(
                    "[{}] {}\n",
                    agentdictate_core::format_offset(*at_ms),
                    note.trim()
                ));
            }
            user.push_str("</my_notes>");
        }
        let name = self.user_name();
        if !name.is_empty() {
            user.push_str(&format!(
                "

My name is {name}. Sign the follow-up email with it."
            ));
        }
        let request = AnswerRequest {
            system: notes_prompt(self.settings.mode),
            user,
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: DOCUMENT_MAX_TOKENS,
            cache_key: format!("{}-notes", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let (sender, receiver) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("copilot-notes".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let result = providers(&settings)
                    .and_then(|provider| complete_document(provider.as_ref(), &request, &cancel));
                let _ = sender.send(result);
            });
        match receiver.recv_timeout(NOTES_WAIT) {
            Ok(Ok(summary)) => Some(summary),
            Ok(Err(error)) => {
                tracing::warn!(%error, "meeting summary failed");
                None
            }
            Err(_) => {
                tracing::warn!("meeting summary took too long");
                None
            }
        }
    }

    /// The meeting's title: what the calendar calls it, or the topic
    /// insights last named.
    fn notes_title(&self) -> String {
        let calendar = self
            .calendar
            .as_ref()
            .map(|event| event.title.trim())
            .unwrap_or_default();
        let topic = self.insights.topic.trim();
        if !calendar.is_empty() {
            calendar.to_owned()
        } else if topic.is_empty() {
            "Meeting notes".to_owned()
        } else {
            topic.to_owned()
        }
    }

    /// Sends the finished meeting to the user's webhook, if one is set.
    fn send_webhook(&self, path: &std::path::Path, summary: Option<&str>, follow_up: Option<&str>) {
        let url = self.settings.webhook_url.trim().to_owned();
        if url.is_empty() {
            return;
        }
        let labels = SpeakerLabels::new(&self.transcript, &self.roster.names());
        let body = serde_json::json!({
            "title": self.notes_title(),
            "started": (chrono::Local::now()
                - chrono::Duration::milliseconds(self.started.elapsed().as_millis() as i64))
            .to_rfc3339(),
            "duration_seconds": self.elapsed_ms() / 1_000,
            "people": self.people(),
            "summary": summary,
            "follow_up_email": follow_up,
            "commitments": self.promises,
            "notes": self.my_notes.iter().map(|(_, note)| note).collect::<Vec<_>>(),
            "transcript": self.transcript.iter().map(|line| serde_json::json!({
                "at_seconds": line.at_ms / 1_000,
                "speaker": labels.display(line),
                "text": line.text,
            })).collect::<Vec<_>>(),
            "file": path.to_string_lossy(),
        })
        .to_string();
        let post = Arc::clone(&self.services.post);
        let _ = std::thread::Builder::new()
            .name("copilot-webhook".into())
            .spawn(move || match post(&url, &body) {
                Ok(()) => tracing::info!("meeting sent to the webhook"),
                Err(error) => tracing::warn!(%error, "the webhook did not accept the meeting"),
            });
    }

    /// Writes the notes, to the same file each time, and drops the record
    /// they now make unnecessary.
    fn save_notes(&mut self, summary: Option<&str>) -> std::io::Result<PathBuf> {
        let result = self.write_notes(summary);
        match &result {
            Ok(path) => {
                self.notes_path = Some(path.clone());
                self.journal.remove();
            }
            Err(error) => tracing::warn!(%error, "meeting notes could not be written"),
        }
        result
    }

    fn write_notes(&self, summary: Option<&str>) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(&self.services.notes_dir)?;
        let started = self.started_at;
        let title = self.notes_title();
        let path = self.notes_path.clone().unwrap_or_else(|| {
            self.services
                .notes_dir
                .join(format!("{}.md", journal::notes_file_stem(&started, &title)))
        });
        // A rewritten line the user kept follows the answer it came from.
        let answers: Vec<(String, String)> = self
            .answers
            .iter()
            .map(|(id, title, text)| {
                let text = match self.kept.get(id) {
                    Some(kept) => format!("{text}\n\n**Said instead:** {kept}"),
                    None => text.clone(),
                };
                (title.clone(), text)
            })
            .collect();
        let extras = NotesExtras {
            promises: self.promises.clone(),
            my_notes: self.my_notes.clone(),
            scorecard: Scorecard::measure(&self.transcript).markdown(),
            invited: self.people(),
        };
        let markdown = meeting_notes_with(
            &title,
            &started.format("%Y-%m-%d %H:%M").to_string(),
            self.elapsed_ms(),
            summary,
            &self.transcript,
            &self.roster.names(),
            &answers,
            &extras,
        );
        journal::write_atomically(&path, &markdown)?;
        Ok(path)
    }
}

enum AnswerKind {
    Quick(QuickAction),
    Typed(String),
    Detected { question: String, automatic: bool },
}

/// Speech models sometimes invent stock phrases from noise or silence.
fn is_noise_transcript(text: &str, duration_ms: u64) -> bool {
    let normalized: String = text
        .to_lowercase()
        .chars()
        .filter(|character| character.is_alphanumeric() || character.is_whitespace())
        .collect();
    let normalized = normalized.trim();
    if normalized.is_empty() {
        return true;
    }
    const STOCK: [&str; 8] = [
        "thank you",
        "thanks for watching",
        "thank you for watching",
        "you",
        "bye",
        "uh",
        "um",
        "subtitles by the amaraorg community",
    ];
    duration_ms < 2_500 && STOCK.contains(&normalized)
}

#[cfg(test)]
mod tests {
    use agentdictate_core::Situation;

    use super::*;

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
    }

    thread_local! {
        /// What the engine opened on this test's thread.
        static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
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
                    "Agreed on a pilot.\n\n**Follow-up email**\nHi Sam,\n\nThanks for today."
                        .into(),
                ));
            } else if request.system == call_view_system_prompt() {
                sink(StreamEvent::Text(
                    r#"{"call":true,"speaking":"Sam Lee","participants":["Sam Lee","Joey Tran"],"me":null}"#.into(),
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

    #[test]
    fn a_rejected_answer_model_is_replaced_by_the_one_that_worked() {
        let mut settings = CopilotSettings::default();
        settings.set_answer_model("test-adopt-rejected");
        let (mut engine, _incoming, events, _requests, _directory) = harness(settings);
        super::super::providers::remember_replacements(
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
        let (mut engine, _incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, _events, requests, _directory) =
            harness(CopilotSettings::default());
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
    fn a_figure_the_users_documents_contradict_raises_an_alert() {
        let (mut engine, incoming, events, _requests, directory) =
            harness(CopilotSettings::default());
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

    fn answers_started(events: &Arc<Mutex<Vec<CopilotEvent>>>) -> usize {
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
            .count()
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
    fn question_from_the_other_side_triggers_an_automatic_streamed_answer() {
        let (mut engine, incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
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
                !request.user.contains(INSTANT_GUIDANCE)
                    && request.system != turn_judge_system_prompt()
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
        let (mut engine, incoming, events, _requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, _requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, _requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, requests, directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, _events, requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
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
    fn automatic_answers_pause_while_the_user_watches_a_recording() {
        let (mut engine, incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, _requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, requests, _directory) =
            written_answer_harness("[say: 2]");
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
        let (mut engine, incoming, _events, requests, directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, _requests, directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, _requests, _directory) =
            harness(CopilotSettings::default());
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
        let (mut engine, incoming, events, _requests, directory) =
            harness(CopilotSettings::default());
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
    fn assist_attaches_the_screen_and_typed_questions_use_the_answer_model() {
        let (mut engine, incoming, _events, requests, _directory) =
            harness(CopilotSettings::default());
        engine.handle_action(CopilotAction::Assist);
        drain(&mut engine, &incoming);
        engine.handle_action(CopilotAction::Ask("Who founded Anthropic?".into()));
        drain(&mut engine, &incoming);
        let requests = requests.lock().unwrap();
        let researched: Vec<_> = requests
            .iter()
            .filter(|request| !request.user.contains(INSTANT_GUIDANCE))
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
                .contains("My question: Who founded Anthropic?")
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
        let (mut engine, _incoming, events, _requests, directory) =
            harness(CopilotSettings::default());
        let settings = CopilotSettings {
            provider: CopilotProvider::ClaudeCode,
            ..CopilotSettings::default()
        };
        engine.handle_action(CopilotAction::UpdateSettings(Box::new(settings.clone())));
        assert_eq!(
            super::super::store::load(&directory.path().join("copilot.json")),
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
        let (mut engine, incoming, events, requests, _directory) =
            harness(CopilotSettings::default());
        for print in [0.0, 9.0] {
            engine.voices.assign(Some(super::super::voices::VoicePrint {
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
            assert!(events.iter().any(|event| matches!(
                event,
                CopilotEvent::RewriteFinished { id: 4, error: None }
            )));
        }
        let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
        assert!(notes.contains("150 seats.\n\n**Said instead:** Say: **$20** per seat."));
        // Going back to the original drops the rewrite from the notes.
        engine.handle_action(CopilotAction::KeepVersion { id: 4, text: None });
        let notes = std::fs::read_to_string(engine.write_notes(None).unwrap()).unwrap();
        assert!(!notes.contains("Said instead"));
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
        // Ghost draft runs only the instant lane in the background; nothing
        // appears on the bar and no researched call starts yet.
        wait_for_requests(&requests, 1);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(requests.lock().unwrap().len(), 1);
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
        assert_eq!(requests.len(), 2);
        assert!(requests[0].user.contains(INSTANT_GUIDANCE));
        assert!(!requests[1].user.contains(INSTANT_GUIDANCE));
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
        wait_for_requests(&requests, 1);
        // The user answers on their own without pressing Ctrl+Enter.
        engine.handle_transcribed(
            Speaker::Me,
            3_000,
            5_000,
            Ok("It's three hundred a month per team.".into()),
        );
        drain(&mut engine, &incoming);
        assert!(engine.ghost.is_none());
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert!(
            !events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, CopilotEvent::AnswerStarted { .. }))
        );
        assert!(engine.answers.is_empty());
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
    fn stock_noise_phrases_are_filtered_only_for_short_audio() {
        assert!(is_noise_transcript("Thank you.", 900));
        assert!(!is_noise_transcript("Thank you.", 4_000));
        assert!(!is_noise_transcript("Thank you for the update", 900));
        assert!(is_noise_transcript("  ", 10_000));
    }
}
