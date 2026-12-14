use std::sync::Arc;

use crate::{
    HistoryViewModel, MeetingsViewModel, ModelCatalogViewModel, RecoveryStage, ReplacementDraft,
    ReplacementsViewModel, TranscriptViewModel, UsagePeriod, UsageViewModel,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceAction {
    RetryRecovery {
        id: String,
        stage: RecoveryStage,
    },
    DeleteRecovery {
        id: String,
    },
    ClearRecoveries,
    CopyRecovery {
        id: String,
    },
    CopyTranscript {
        id: i64,
    },
    SearchHistory {
        query: String,
    },
    LoadMoreHistory,
    CreateReplacement {
        draft: ReplacementDraft,
    },
    UpdateReplacement {
        id: i64,
        draft: ReplacementDraft,
    },
    SetReplacementEnabled {
        id: i64,
        enabled: bool,
    },
    DeleteReplacement {
        id: i64,
    },
    SelectUsagePeriod(UsagePeriod),
    /// Starts the meeting copilot, or shows the running one.
    OpenCopilot,
    /// Re-reads the saved meetings.
    RefreshMeetings,
    /// Opens a saved meeting's notes in the Meetings page.
    OpenMeeting {
        id: String,
    },
    /// Returns from a meeting to the list.
    CloseMeeting,
    OpenMeetingsFolder,
    /// Opens a saved meeting's notes file in the default app.
    OpenMeetingFile {
        id: String,
    },
    /// Opens a saved meeting's follow-up email as a draft in the mail app.
    DraftMeetingEmail {
        id: String,
    },
    /// Writes the follow-up email of a meeting saved without one, into its
    /// notes.
    WriteMeetingEmail {
        id: String,
    },
    /// Sends a saved meeting, transcript included, to Leadlord HQ.
    SendMeetingToLeadlord {
        id: String,
    },
    /// Moves a saved meeting's notes to the Recycle Bin.
    DeleteMeeting {
        id: String,
    },
    /// Answers a question from the notes of every saved meeting.
    AskMeetings {
        question: String,
    },
    /// Turns what the user pasted into the plan for their next meeting.
    PrepareMeeting {
        text: String,
    },
    /// Forgets the prepared meeting.
    ClearMeetingPlan,
    /// Ticks or unticks something the user promised in a meeting.
    SetMeetingPromise {
        id: String,
        index: usize,
        done: bool,
    },
}

impl WorkspaceAction {
    pub fn selector(&self) -> String {
        match self {
            Self::RetryRecovery { id, .. } => format!("history-retry-recovery-{id}"),
            Self::DeleteRecovery { id } => format!("history-delete-recovery-{id}"),
            Self::ClearRecoveries => "history-clear-recoveries".to_owned(),
            Self::CopyRecovery { id } => format!("history-copy-recovery-{id}"),
            Self::CopyTranscript { id } => format!("history-copy-transcript-{id}"),
            Self::SearchHistory { .. } => "history-search".to_owned(),
            Self::LoadMoreHistory => "history-load-more".to_owned(),
            Self::CreateReplacement { .. } => "replacement-save-new".to_owned(),
            Self::UpdateReplacement { id, .. } => format!("replacement-save-{id}"),
            Self::SetReplacementEnabled { id, .. } => format!("replacement-toggle-{id}"),
            Self::DeleteReplacement { id } => format!("replacement-delete-{id}"),
            Self::SelectUsagePeriod(period) => format!("usage-period-{}", period.slug()),
            Self::OpenCopilot => "overview-copilot-start".to_owned(),
            Self::RefreshMeetings => "meetings-refresh".to_owned(),
            Self::OpenMeeting { id } => format!("meetings-item-{id}"),
            Self::CloseMeeting => "meetings-back".to_owned(),
            Self::OpenMeetingsFolder => "meetings-open-folder".to_owned(),
            Self::OpenMeetingFile { id } => format!("meetings-open-file-{id}"),
            Self::DraftMeetingEmail { id } => format!("meetings-draft-email-{id}"),
            Self::WriteMeetingEmail { id } => format!("meetings-write-email-{id}"),
            Self::SendMeetingToLeadlord { id } => format!("meetings-send-leadlord-{id}"),
            Self::DeleteMeeting { id } => format!("meetings-delete-{id}"),
            Self::AskMeetings { .. } => "meetings-ask".to_owned(),
            Self::PrepareMeeting { .. } => "meeting-plan-save".to_owned(),
            Self::ClearMeetingPlan => "meeting-plan-clear".to_owned(),
            Self::SetMeetingPromise { id, index, .. } => format!("meetings-promise-{id}-{index}"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkspaceViewModel {
    pub overlay_unavailable: bool,
    pub history: HistoryViewModel,
    pub recent_transcripts: Vec<TranscriptViewModel>,
    pub replacements: ReplacementsViewModel,
    pub usage: UsageViewModel,
    pub model_catalog: ModelCatalogViewModel,
    pub meetings: MeetingsViewModel,
}

/// Executes one workspace action and returns the fresh presentation snapshot
/// that replaces all workspace route data atomically.
pub type UiActionError = Box<dyn std::error::Error + Send + Sync + 'static>;

pub type WorkspaceActionSink =
    Arc<dyn Fn(WorkspaceAction) -> Result<WorkspaceViewModel, UiActionError> + Send + Sync>;

impl WorkspaceViewModel {
    pub fn new(
        history: HistoryViewModel,
        recent_transcripts: Vec<TranscriptViewModel>,
        replacements: ReplacementsViewModel,
        usage: UsageViewModel,
    ) -> Self {
        Self {
            overlay_unavailable: false,
            history,
            recent_transcripts,
            replacements,
            usage,
            model_catalog: ModelCatalogViewModel::default(),
            meetings: MeetingsViewModel::default(),
        }
    }

    #[must_use]
    pub fn with_meetings(mut self, meetings: MeetingsViewModel) -> Self {
        self.meetings = meetings;
        self
    }

    #[must_use]
    pub fn with_overlay_unavailable(mut self, unavailable: bool) -> Self {
        self.overlay_unavailable = unavailable;
        self
    }

    #[must_use]
    pub fn with_model_catalog(mut self, model_catalog: ModelCatalogViewModel) -> Self {
        self.model_catalog = model_catalog;
        self
    }
}
