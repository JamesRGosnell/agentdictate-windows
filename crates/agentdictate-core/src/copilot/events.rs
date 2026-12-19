use serde::{Deserialize, Serialize};

use super::{
    CopilotHint, CopilotInsights, CopilotMode, CopilotSettings, MeetingPlan, ModelChoice,
    RewriteStyle, Speaker, TranscriptLine, VoiceNames, utterance_similarity,
};

/// One-click requests offered under the copilot bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickAction {
    WhatToSay,
    FollowUps,
    Recap,
    FactCheck,
    ExplainScreen,
    /// What the last two minutes covered, for someone who looked away.
    CatchUp,
}

impl QuickAction {
    pub const ALL: [Self; 6] = [
        Self::WhatToSay,
        Self::FollowUps,
        Self::Recap,
        Self::FactCheck,
        Self::ExplainScreen,
        Self::CatchUp,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WhatToSay => "What should I say?",
            Self::FollowUps => "Follow-up questions",
            Self::Recap => "Recap so far",
            Self::FactCheck => "Fact-check",
            Self::ExplainScreen => "Explain my screen",
            Self::CatchUp => "Catch me up",
        }
    }

    /// Instruction appended after the transcript for this action.
    #[must_use]
    pub const fn instruction(self) -> &'static str {
        match self {
            Self::WhatToSay => {
                "What should I say right now? Give me the exact natural line to say out loud first—warm, concise, and peer-to-peer—then at most three short supporting bullets for my reference."
            }
            Self::FollowUps => {
                "Suggest three sharp, low-friction follow-up questions I could ask next—the kind that get them opening up about what actually matters—each with a one-line reason."
            }
            Self::Recap => {
                "Recap the conversation so far in at most five bullets: key points, decisions, numbers, and open questions or action items."
            }
            Self::FactCheck => {
                "Fact-check the most recent factual claims in the conversation. For each claim, say whether it is correct and give the correction or source in one line. Use the web when it helps."
            }
            Self::ExplainScreen => {
                "Look at my screen and explain what matters for this conversation: the key information, what it means, and anything I should mention."
            }
            Self::CatchUp => {
                "I looked away. Catch me up on only the two minutes before the last transcript line, going by the timestamps: at most three short bullets of what was said or decided, then one line that starts \"Waiting on you:\" with anything I am expected to answer or do now, or \"Nothing is waiting on you.\" Do not write a line for me to say."
            }
        }
    }

    #[must_use]
    pub const fn wants_screen(self) -> bool {
        matches!(self, Self::ExplainScreen | Self::WhatToSay)
    }
}

/// Listening state shown in the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListenState {
    Starting,
    Listening,
    Paused,
    Unavailable(String),
}

/// Progress of one streamed answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerStatus {
    Thinking,
    Searching(String),
    Streaming,
    Done,
    Failed(String),
}

impl AnswerStatus {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self, Self::Thinking | Self::Searching(_) | Self::Streaming)
    }
}

/// A web citation attached to an answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerSource {
    pub title: String,
    pub url: String,
}

/// What the copilot can draw on beyond the conversation: the user's own
/// documents and notes from earlier meetings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeSummary {
    pub documents: usize,
    pub meetings: usize,
    pub words: usize,
    /// Files in the knowledge folder that cannot be read, such as PDFs.
    pub unreadable: Vec<String>,
}

/// Shortcut labels as actually registered (fallbacks differ from defaults).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopilotShortcuts {
    pub assist: Vec<String>,
    pub toggle: Vec<String>,
    pub ask: Vec<String>,
    /// Empty when the shortcut could not be registered.
    pub catch_up: Vec<String>,
}

impl Default for CopilotShortcuts {
    fn default() -> Self {
        Self {
            assist: vec!["Ctrl".into(), "\u{21b5}".into()],
            toggle: vec!["Ctrl".into(), "\\".into()],
            ask: vec!["Ctrl".into(), "Shift".into(), "\u{21b5}".into()],
            catch_up: vec!["Ctrl".into(), "Shift".into(), "\u{232b}".into()],
        }
    }
}

/// Engine -> UI updates.
#[derive(Clone, Debug, PartialEq)]
pub enum CopilotEvent {
    Listen(ListenState),
    Levels {
        me: f32,
        them: f32,
    },
    Speaking {
        speaker: Speaker,
        active: bool,
    },
    Transcript(TranscriptLine),
    /// Words heard so far of speech still being transcribed; empty once its
    /// line is final.
    PartialTranscript {
        speaker: Speaker,
        text: String,
    },
    AnswerStarted {
        id: u64,
        title: String,
        used_screen: bool,
        model: String,
        automatic: bool,
        /// It is for the user to say, not to read.
        spoken: bool,
    },
    AnswerStatus {
        id: u64,
        status: AnswerStatus,
    },
    AnswerDelta {
        id: u64,
        text: String,
    },
    /// Text from the fast model's instant draft of the same answer.
    InstantDelta {
        id: u64,
        text: String,
    },
    InstantFinished {
        id: u64,
    },
    /// Text of a rewrite of an answer's line to say.
    RewriteDelta {
        id: u64,
        text: String,
    },
    RewriteFinished {
        id: u64,
        error: Option<String>,
    },
    AnswerSource {
        id: u64,
        source: AnswerSource,
    },
    Insights(CopilotInsights),
    Settings(Box<CopilotSettings>),
    Models(Vec<ModelChoice>),
    Shortcuts(CopilotShortcuts),
    Notice(String),
    /// A lasting problem, such as transcription failing, shown until the
    /// engine clears it with `None`.
    Problem(Option<String>),
    /// Toggle requested by the global shortcut or a second launch.
    ToggleVisibility,
    Show,
    /// The assist shortcut; the window knows whether it asks for a line or
    /// for more about the one showing.
    AssistPressed,
    /// Focus the ask box (global shortcut).
    FocusAsk,
    Knowledge(KnowledgeSummary),
    /// People's names by voice, and the names seen in the meeting window,
    /// offered when the user names a voice.
    Speakers {
        names: VoiceNames,
        seen: Vec<String>,
    },
    Ending,
    /// The finished meeting is open on the Meetings page with its
    /// transcript, where its summary follows: the bar has no more to show.
    NotesOpened,
    NotesSaved {
        path: String,
        /// Overview, key points, decisions, and action items, in Markdown.
        summary: Option<String>,
        follow_up: Option<String>,
        /// The user ended the meeting by hand: say the notes are ready
        /// without opening the wrap-up over their work.
        quiet: bool,
    },
    /// Something the user typed to keep, at this session offset.
    Note {
        at_ms: u64,
        text: String,
    },
    /// A transcript line in the user's language.
    Translation {
        line: u64,
        text: String,
    },
    /// Things the user has promised during the meeting, oldest first.
    Promises(Vec<String>),
    /// The meeting's checklist as it stands.
    Checklist(Vec<ChecklistItem>),
    /// The questions the user prepared and where each stands; `None` when
    /// there are none for this meeting.
    Plan(Option<Box<MeetingPlan>>),
    /// A prepared question to say now.
    PlanPrompt {
        id: u64,
        /// The question's few-word name.
        label: String,
        /// It presses on an answer rather than raising a new question.
        follow_up: bool,
        line: String,
        /// The user picked it, so it shows whatever else is open.
        requested: bool,
    },
    /// Something that needs the user's eye now.
    Alert(CopilotAlert),
    /// One short line for the bar, shown without being asked for.
    Hint(CopilotHint),
    /// What to know going in: the last meeting with these people and what
    /// is still owed, in Markdown.
    Brief(String),
    Exit,
}

/// One thing a meeting should cover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecklistItem {
    pub label: String,
    pub done: bool,
}

/// The meeting's checklist: what its type calls for, then each part of the
/// user's goal.
#[must_use]
pub fn meeting_checklist(mode: CopilotMode, goal: &str) -> Vec<String> {
    let mut items: Vec<String> = mode
        .checklist()
        .iter()
        .map(|item| (*item).to_owned())
        .collect();
    for part in goal.split([',', ';', '\n']) {
        for part in part.split(" and ") {
            let part = part.trim().trim_end_matches('.');
            if part.is_empty() {
                continue;
            }
            let mut label = part.to_owned();
            if let Some(first) = label.get(..1) {
                let upper = first.to_uppercase();
                label.replace_range(..1, &upper);
            }
            if !items
                .iter()
                .any(|item| utterance_similarity(item, &label) >= 0.6)
            {
                items.push(label);
            }
        }
    }
    // Room for every CLOSER stage and three goals of the user's own.
    items.truncate(9);
    items
}

/// Why an alert is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    /// The other side said the user's name while the user only listened.
    Mention,
    /// The user stated something their own documents contradict.
    Contradiction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopilotAlert {
    pub kind: AlertKind,
    /// The line that raised it, or the correction.
    pub text: String,
    /// What was said just before, for a mention.
    pub context: String,
}

/// The note in a typed line that starts with "note:", if it is one.
#[must_use]
pub fn typed_note(text: &str) -> Option<&str> {
    let text = text.trim();
    let rest = ["note:", "note -", "n:"].iter().find_map(|prefix| {
        text.get(..prefix.len())
            .filter(|start| start.eq_ignore_ascii_case(prefix))
            .and_then(|_| text.get(prefix.len()..))
    })?;
    let rest = rest.trim();
    (!rest.is_empty()).then_some(rest)
}

/// UI -> engine requests.
#[derive(Clone, Debug, PartialEq)]
pub enum CopilotAction {
    ToggleListening,
    Assist,
    Quick(QuickAction),
    Ask(String),
    AnswerQuestion(String),
    Cancel,
    ClearAnswers,
    UpdateSettings(Box<CopilotSettings>),
    OpenNotesFolder,
    /// Opens the notes file written when the session ended.
    OpenNotes,
    OpenKnowledgeFolder,
    OpenUrl(String),
    CopyText(String),
    /// Opens the follow-up email as a draft in the user's mail app.
    DraftEmail,
    /// Sends the finished meeting to Leadlord HQ.
    SendToLeadlord,
    /// Rewrites an answer's line to say, `text`, in a style.
    Rewrite {
        id: u64,
        style: RewriteStyle,
        text: String,
    },
    /// The version of an answer's line the user settled on; `None` for the
    /// original.
    KeepVersion {
        id: u64,
        text: Option<String>,
    },
    /// Names one of the other side's voices; an empty name forgets it.
    NameSpeaker {
        voice: u8,
        name: String,
    },
    /// Puts a prepared question, by position, on the bar to say now.
    AskPlanned(usize),
    /// Marks a prepared question answered, or open again.
    TickPlanned {
        index: usize,
        done: bool,
    },
    /// The user opened the wrap-up from the notes-ready bar.
    KeepOpen,
    End,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_notes_are_told_from_questions() {
        assert_eq!(typed_note("note: renews in March"), Some("renews in March"));
        assert_eq!(typed_note("  Note:budget is 50k "), Some("budget is 50k"));
        assert_eq!(typed_note("n: call Sam"), Some("call Sam"));
        assert_eq!(typed_note("note:"), None);
        assert_eq!(typed_note("notes on pricing?"), None);
        assert_eq!(typed_note("What is a noteworthy point?"), None);
    }

    #[test]
    fn the_checklist_joins_the_meeting_type_and_the_goal() {
        let items = meeting_checklist(
            CopilotMode::Sales,
            "get a second meeting, ask about budget and meet their CTO",
        );
        assert_eq!(items[0], "Why they're on the call");
        assert!(items.contains(&"Get a second meeting".to_owned()));
        assert!(items.contains(&"Meet their CTO".to_owned()));
        assert!(items.len() <= 9);
        assert_eq!(
            meeting_checklist(CopilotMode::General, "agree on a launch date"),
            ["Agree on a launch date"]
        );
        assert!(meeting_checklist(CopilotMode::General, "  ").is_empty());
    }
}
