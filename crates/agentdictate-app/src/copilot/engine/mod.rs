//! The meeting copilot session: audio in, transcript and answers out.
//!
//! One engine thread owns all session state. Audio processing, transcription
//! workers, and answer streams run on their own threads and report back
//! through [`EngineMsg`]; streamed answer text goes straight to the UI so a
//! busy engine never delays the words the user is waiting for.

mod answers;
mod audio;
mod insights;
mod plan;
mod session;
#[cfg(test)]
mod tests;
mod turns;
mod wrap_up;

#[cfg(windows)]
pub(in crate::copilot) use answers::{
    HINT_GAP, HINT_TRANSCRIPT_CHARS, hint_candidate, hint_request,
};
pub(crate) use session::Engine;

use std::path::PathBuf;
use std::sync::Arc;

use agentdictate_core::{
    CallView, CopilotAction, CopilotEvent, CopilotHint, CopilotInsights, CopilotProvider,
    CopilotSettings, MeetingNotes, ModelChoice, PlanReading, Speaker,
};

use super::knowledge::Knowledge;
use super::live::{LiveEvent, LiveFactory};
use super::providers::AnswerProvider;
use super::vad::{SegmentEvent, Utterance};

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
    /// Opens the saved meeting, by its notes file's name, on the Meetings
    /// page of the main window; `false` when that cannot be done here.
    fn open_meeting(&self, _notes_file: &str) -> bool {
        false
    }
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
    /// Where the prepared questions stand; `None` when the reading failed.
    PlanRead {
        id: u64,
        /// The plan that was read, which may have been replaced since.
        plan: String,
        reading: Option<PlanReading>,
    },
    /// The calendar's meeting for now, if it has one.
    Calendar(Option<super::calendar::CalendarEvent>),
    /// Whether a glance would help with what the other side said, and what
    /// to show; a newer request makes this one stale.
    HintRead {
        seq: u64,
        question: String,
        hint: Option<CopilotHint>,
        /// The user was only listening when it was asked for.
        only_listening: bool,
    },
}
