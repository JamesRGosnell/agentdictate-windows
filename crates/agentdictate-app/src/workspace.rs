#[cfg(unix)]
use std::{
    ffi::{CString, OsString},
    fs::File,
    io::Read,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, channel},
    },
};

#[cfg(unix)]
use std::os::{
    fd::{AsRawFd, FromRawFd},
    unix::ffi::OsStrExt,
};
#[cfg(windows)]
#[path = "windows/watcher.rs"]
mod windows_watcher;
#[cfg(windows)]
use windows_watcher::DatabaseChangeWatcher;

use agentdictate_core::{
    ClientCommand, DEFAULT_HISTORY_PAGE_SIZE, HISTORY_CONTINUATION_PAGE_SIZE, HistoryPageCursor,
    JobId, ReplacementRule, ServerMessageKind, UsageSnapshot, UsageTotalsSnapshot,
    WorkspaceSnapshot, format_duration_clock,
};
use agentdictate_runtime::IpcClient;
use thiserror::Error;

use crate::daemon::OVERVIEW_RECENT_HISTORY_LIMIT;
use agentdictate_ui::{
    HistoryViewModel, MeetingsViewModel, ModelCatalogViewModel, RecoveryItemViewModel,
    RecoveryStage, ReplacementRuleViewModel, ReplacementsViewModel, TranscriptViewModel,
    UsageDayViewModel, UsagePeriod, UsageTotals, UsageViewModel, WorkspaceAction,
    WorkspaceViewModel,
};

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace state is unavailable")]
    StateUnavailable,
    #[error("workspace request state is unavailable")]
    RequestStateUnavailable,
    #[error("invalid recovery id {id}")]
    InvalidRecoveryId { id: String },
    #[error("replacement {id} was not found")]
    ReplacementNotFound { id: i64 },
    #[error(transparent)]
    Ipc(#[from] agentdictate_runtime::IpcError),
    #[error("{message}")]
    CommandRejected { message: String },
    #[error("that meeting's notes are no longer in the meetings folder")]
    MeetingNotFound,
    #[error("could not open the meeting notes: {0}")]
    MeetingsUnavailable(std::io::Error),
    #[error("{0}")]
    MeetingsAsk(String),
    #[error("the meeting was not prepared. {0}")]
    MeetingPlan(String),
    #[error("the email was not written. {0}")]
    MeetingsEmail(String),
    #[error("the meeting was not sent. {0}")]
    MeetingsLeadlord(String),
    #[error(transparent)]
    DeliveryFocus(#[from] agentdictate_runtime::ExternalError),
    #[error("daemon returned unrelated data for a history request")]
    UnexpectedHistoryResponse,
    #[error("daemon returned a lifecycle snapshot for a workspace request")]
    UnexpectedLifecycleSnapshot,
    #[error("daemon returned history data for a workspace request")]
    UnexpectedHistoryPage,
}

/// Removes a saved meeting's notes file.
type NoteRemover = fn(&std::path::Path) -> std::io::Result<()>;

/// Answers a question from the notes of every saved meeting.
pub type MeetingsAsker = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// Writes the follow-up email of a saved meeting from its notes.
pub type MeetingEmailWriter =
    Arc<dyn Fn(&agentdictate_core::MeetingNotes) -> Result<String, String> + Send + Sync>;

/// Sends a saved meeting, given its id and its notes.
pub type MeetingSender =
    Arc<dyn Fn(&str, &agentdictate_core::MeetingNotes) -> Result<(), String> + Send + Sync>;

/// Sends saved meetings to Leadlord HQ, once the user has set it up.
#[derive(Clone)]
pub struct LeadlordLink {
    pub ready: Arc<dyn Fn() -> bool + Send + Sync>,
    pub send: MeetingSender,
}

/// Turns pasted questions into a meeting plan.
pub type MeetingPreparer =
    Arc<dyn Fn(&str) -> Result<agentdictate_core::MeetingPlan, String> + Send + Sync>;

/// Prepares the next meeting: where its plan is kept, and how pasted
/// questions are turned into one.
#[derive(Clone)]
pub struct MeetingPlanner {
    pub path: PathBuf,
    pub prepare: MeetingPreparer,
}

pub struct WorkspaceClient {
    runtime_directory: PathBuf,
    meetings_dir: Option<PathBuf>,
    remove_note: NoteRemover,
    asker: Option<MeetingsAsker>,
    email_writer: Option<MeetingEmailWriter>,
    leadlord: Option<LeadlordLink>,
    planner: Option<MeetingPlanner>,
    next_request_id: AtomicU64,
    request_gate: Mutex<()>,
    state: Mutex<WorkspaceClientState>,
}

struct WorkspaceClientState {
    snapshot: WorkspaceSnapshot,
    period: UsagePeriod,
    history_next_cursor: Option<HistoryPageCursor>,
    history_customized: bool,
    meetings: MeetingsViewModel,
}

impl WorkspaceClient {
    #[must_use]
    pub fn new(runtime_directory: PathBuf, snapshot: WorkspaceSnapshot) -> Self {
        Self {
            runtime_directory,
            meetings_dir: None,
            remove_note: crate::meetings::recycle,
            asker: None,
            email_writer: None,
            leadlord: None,
            planner: None,
            next_request_id: AtomicU64::new(10_000),
            request_gate: Mutex::new(()),
            state: Mutex::new(WorkspaceClientState {
                history_next_cursor: snapshot.history_next_cursor.clone(),
                snapshot,
                period: UsagePeriod::Last30Days,
                history_customized: false,
                meetings: MeetingsViewModel::default(),
            }),
        }
    }

    /// Lists the meeting copilot's saved notes from `folder` in the Meetings page.
    #[must_use]
    pub fn with_meetings_dir(mut self, folder: PathBuf) -> Self {
        if let Ok(state) = self.state.get_mut() {
            state.meetings.notes = crate::meetings::scan(&folder);
        }
        self.meetings_dir = Some(folder);
        self
    }

    /// Lets the Meetings page ask questions across the saved meetings, and
    /// write their emails, with the copilot's own engine and settings.
    #[must_use]
    pub fn with_copilot(mut self, paths: crate::AppPaths) -> Self {
        let (ready_paths, send_paths) = (paths.clone(), paths.clone());
        self.leadlord = Some(LeadlordLink {
            ready: Arc::new(move || crate::copilot::leadlord_ready(&ready_paths)),
            send: Arc::new(move |id, notes| {
                crate::copilot::send_to_leadlord(&send_paths, id, notes)
            }),
        });
        let email_paths = paths.clone();
        self.email_writer = Some(Arc::new(move |notes| {
            crate::copilot::write_follow_up(&email_paths, notes)
        }));
        let plan_paths = paths.clone();
        self = self.with_meeting_planner(MeetingPlanner {
            path: crate::copilot::meeting_plan_path(&paths),
            prepare: Arc::new(move |text| crate::copilot::prepare_meeting(&plan_paths, text)),
        });
        self.asker = Some(Arc::new(move |question| {
            crate::copilot::ask_meetings(&paths, question)
        }));
        self
    }

    /// Answers questions across the saved meetings with `asker`.
    #[must_use]
    pub fn with_meetings_asker(mut self, asker: MeetingsAsker) -> Self {
        self.asker = Some(asker);
        self
    }

    /// Writes saved meetings' missing emails with `writer`.
    #[must_use]
    pub fn with_meeting_email_writer(mut self, writer: MeetingEmailWriter) -> Self {
        self.email_writer = Some(writer);
        self
    }

    /// Prepares meetings with `planner`.
    #[must_use]
    pub fn with_meeting_planner(mut self, planner: MeetingPlanner) -> Self {
        if let Ok(state) = self.state.get_mut() {
            state.meetings.plan = crate::copilot::load_meeting_plan(&planner.path);
        }
        self.planner = Some(planner);
        self
    }

    fn planner(&self) -> Result<&MeetingPlanner, WorkspaceError> {
        self.planner.as_ref().ok_or_else(|| {
            WorkspaceError::MeetingPlan("Preparing is not available here.".to_owned())
        })
    }

    /// Sends saved meetings to Leadlord HQ through `link`.
    #[must_use]
    pub fn with_leadlord(mut self, link: LeadlordLink) -> Self {
        self.leadlord = Some(link);
        self
    }

    /// One saved meeting as the page shows it.
    fn meeting_detail(
        &self,
        folder: &std::path::Path,
        id: &str,
    ) -> Option<agentdictate_ui::MeetingDetailViewModel> {
        let mut detail = crate::meetings::open(folder, id)?;
        detail.leadlord_ready = self.leadlord.as_ref().is_some_and(|link| (link.ready)());
        Some(detail)
    }

    /// The presentation of the cached state. Every response goes through it,
    /// so the meetings list survives daemon refreshes.
    fn project(state: &WorkspaceClientState) -> WorkspaceViewModel {
        workspace_view_model(&state.snapshot, state.period).with_meetings(state.meetings.clone())
    }

    fn rescan_meetings(&self) -> Result<(), WorkspaceError> {
        // The copilot records how far a meeting got in its plan.
        if let Some(planner) = &self.planner {
            let plan = crate::copilot::load_meeting_plan(&planner.path);
            self.lock_state()?.meetings.plan = plan;
        }
        let Some(folder) = &self.meetings_dir else {
            return Ok(());
        };
        let notes = crate::meetings::scan(folder);
        let mut state = self
            .state
            .lock()
            .map_err(|_| WorkspaceError::StateUnavailable)?;
        state.meetings.notes = notes;
        Ok(())
    }

    /// Shows a meeting's notes file as it now is, in the list and, when it
    /// is the one open, on the page.
    fn reread_meeting(&self, folder: &std::path::Path, id: &str) -> Result<(), WorkspaceError> {
        self.rescan_meetings()?;
        let detail = self.meeting_detail(folder, id);
        let mut state = self.lock_state()?;
        if state
            .meetings
            .selected
            .as_ref()
            .is_some_and(|selected| selected.id == id)
        {
            state.meetings.selected = detail;
        }
        Ok(())
    }

    /// Meetings actions read the notes folder directly; the daemon is not
    /// involved.
    fn perform_meetings(
        &self,
        action: WorkspaceAction,
    ) -> Result<WorkspaceViewModel, WorkspaceError> {
        let folder = self.meetings_dir.clone();
        match action {
            WorkspaceAction::RefreshMeetings | WorkspaceAction::CloseMeeting => {
                self.rescan_meetings()?;
                if matches!(action, WorkspaceAction::CloseMeeting) {
                    self.lock_state()?.meetings.selected = None;
                }
            }
            WorkspaceAction::OpenMeeting { id } => {
                let detail = folder
                    .as_deref()
                    .and_then(|folder| self.meeting_detail(folder, &id))
                    .ok_or(WorkspaceError::MeetingNotFound)?;
                self.lock_state()?.meetings.selected = Some(detail);
            }
            WorkspaceAction::OpenMeetingsFolder => {
                let folder = folder.ok_or(WorkspaceError::MeetingNotFound)?;
                std::fs::create_dir_all(&folder).map_err(WorkspaceError::MeetingsUnavailable)?;
                crate::meetings::reveal(&folder).map_err(WorkspaceError::MeetingsUnavailable)?;
            }
            WorkspaceAction::OpenMeetingFile { id } => {
                let file = folder
                    .as_deref()
                    .and_then(|folder| crate::meetings::note_path(folder, &id))
                    .filter(|file| file.is_file())
                    .ok_or(WorkspaceError::MeetingNotFound)?;
                crate::meetings::reveal(&file).map_err(WorkspaceError::MeetingsUnavailable)?;
            }
            WorkspaceAction::DraftMeetingEmail { id } => {
                let draft = folder
                    .as_deref()
                    .and_then(|folder| crate::meetings::email_draft(folder, &id))
                    .ok_or(WorkspaceError::MeetingNotFound)?;
                let (link, _) = draft.mailto();
                crate::meetings::open_link(&link).map_err(WorkspaceError::MeetingsUnavailable)?;
            }
            WorkspaceAction::AskMeetings { question } => {
                let question = question.trim().to_owned();
                let asker = self.asker.as_ref().ok_or_else(|| {
                    WorkspaceError::MeetingsAsk("Asking is not available here".to_owned())
                })?;
                let answer = asker(&question).map_err(WorkspaceError::MeetingsAsk)?;
                self.lock_state()?.meetings.answer =
                    Some(agentdictate_ui::MeetingsAnswer { question, answer });
            }
            WorkspaceAction::PrepareMeeting { text } => {
                let planner = self.planner()?;
                let plan = (planner.prepare)(&text).map_err(WorkspaceError::MeetingPlan)?;
                crate::copilot::save_meeting_plan(&planner.path, &plan)
                    .map_err(|error| WorkspaceError::MeetingPlan(error.to_string()))?;
                self.lock_state()?.meetings.plan = Some(plan);
            }
            WorkspaceAction::ClearMeetingPlan => {
                crate::copilot::clear_meeting_plan(&self.planner()?.path)
                    .map_err(|error| WorkspaceError::MeetingPlan(error.to_string()))?;
                self.lock_state()?.meetings.plan = None;
            }
            WorkspaceAction::SetMeetingPromise { id, index, done } => {
                let folder = folder.ok_or(WorkspaceError::MeetingNotFound)?;
                crate::meetings::set_promise(&folder, &id, index, done)
                    .map_err(WorkspaceError::MeetingsUnavailable)?;
                self.reread_meeting(&folder, &id)?;
            }
            WorkspaceAction::WriteMeetingEmail { id } => {
                let folder = folder.ok_or(WorkspaceError::MeetingNotFound)?;
                let notes =
                    crate::meetings::read(&folder, &id).ok_or(WorkspaceError::MeetingNotFound)?;
                if notes.follow_up.is_none() {
                    let writer = self.email_writer.as_ref().ok_or_else(|| {
                        WorkspaceError::MeetingsEmail(
                            "Writing emails is not available here.".to_owned(),
                        )
                    })?;
                    let email = writer(&notes).map_err(WorkspaceError::MeetingsEmail)?;
                    crate::meetings::add_follow_up(&folder, &id, &email)
                        .map_err(WorkspaceError::MeetingsUnavailable)?;
                }
                self.reread_meeting(&folder, &id)?;
            }
            WorkspaceAction::SendMeetingToLeadlord { id } => {
                let notes = folder
                    .as_deref()
                    .and_then(|folder| crate::meetings::read(folder, &id))
                    .ok_or(WorkspaceError::MeetingNotFound)?;
                let link = self.leadlord.as_ref().ok_or_else(|| {
                    WorkspaceError::MeetingsLeadlord(
                        "Sending to Leadlord is not available here.".to_owned(),
                    )
                })?;
                (link.send)(&id, &notes).map_err(WorkspaceError::MeetingsLeadlord)?;
            }
            WorkspaceAction::DeleteMeeting { id } => {
                let file = folder
                    .as_deref()
                    .and_then(|folder| crate::meetings::note_path(folder, &id))
                    .filter(|file| file.is_file())
                    .ok_or(WorkspaceError::MeetingNotFound)?;
                (self.remove_note)(&file).map_err(WorkspaceError::MeetingsUnavailable)?;
                self.rescan_meetings()?;
                let mut state = self.lock_state()?;
                if state
                    .meetings
                    .selected
                    .as_ref()
                    .is_some_and(|selected| selected.id == id)
                {
                    state.meetings.selected = None;
                }
            }
            _ => unreachable!("only meetings actions are routed here"),
        }
        Ok(Self::project(&*self.lock_state()?))
    }

    fn lock_state(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, WorkspaceClientState>, WorkspaceError> {
        self.state
            .lock()
            .map_err(|_| WorkspaceError::StateUnavailable)
    }

    pub fn view_model(&self) -> Result<WorkspaceViewModel, WorkspaceError> {
        let state = self
            .state
            .lock()
            .map_err(|_| WorkspaceError::StateUnavailable)?;
        Ok(Self::project(&state))
    }

    pub fn perform(&self, action: WorkspaceAction) -> Result<WorkspaceViewModel, WorkspaceError> {
        if matches!(
            action,
            WorkspaceAction::RefreshMeetings
                | WorkspaceAction::OpenMeeting { .. }
                | WorkspaceAction::CloseMeeting
                | WorkspaceAction::OpenMeetingsFolder
                | WorkspaceAction::OpenMeetingFile { .. }
                | WorkspaceAction::DraftMeetingEmail { .. }
                | WorkspaceAction::WriteMeetingEmail { .. }
                | WorkspaceAction::SendMeetingToLeadlord { .. }
                | WorkspaceAction::DeleteMeeting { .. }
                | WorkspaceAction::AskMeetings { .. }
                | WorkspaceAction::PrepareMeeting { .. }
                | WorkspaceAction::ClearMeetingPlan
                | WorkspaceAction::SetMeetingPromise { .. }
        ) {
            return self.perform_meetings(action);
        }
        if let WorkspaceAction::SearchHistory { query } = action {
            {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| WorkspaceError::StateUnavailable)?;
                state.snapshot.history_search = query;
                state.history_next_cursor = None;
                state.history_customized = !state.snapshot.history_search.trim().is_empty();
            }
            return self.refresh_history_page(false);
        }
        if matches!(action, WorkspaceAction::LoadMoreHistory) {
            {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| WorkspaceError::StateUnavailable)?;
                state.history_customized = true;
            }
            return self.refresh_history_page(true);
        }
        if matches!(action, WorkspaceAction::OpenCopilot) {
            #[cfg(windows)]
            crate::launch_copilot().map_err(|error| WorkspaceError::CommandRejected {
                message: format!("Could not start the meeting copilot: {error}"),
            })?;
            let state = self
                .state
                .lock()
                .map_err(|_| WorkspaceError::StateUnavailable)?;
            return Ok(Self::project(&state));
        }
        if let WorkspaceAction::SelectUsagePeriod(period) = action {
            let mut state = self
                .state
                .lock()
                .map_err(|_| WorkspaceError::StateUnavailable)?;
            state.period = period;
            return Ok(Self::project(&state));
        }
        if matches!(action, WorkspaceAction::ClearRecoveries) {
            let ids: Vec<JobId> = {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| WorkspaceError::StateUnavailable)?;
                state
                    .snapshot
                    .recoveries
                    .iter()
                    .map(|item| item.job_id)
                    .collect()
            };
            let mut latest = None;
            let mut last_rejection = None;
            for job_id in ids {
                let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
                match self
                    .send_workspace_command(ClientCommand::delete_recovery(request_id, job_id))
                {
                    Ok(view) => latest = Some(view),
                    Err(error @ WorkspaceError::CommandRejected { .. }) => {
                        tracing::warn!(%job_id, %error, "skipping recovery item during clear all");
                        last_rejection = Some(error);
                    }
                    Err(error) => return Err(error),
                }
            }
            return match latest {
                Some(view) => Ok(view),
                None => match last_rejection {
                    Some(error) => Err(error),
                    None => self.refresh(),
                },
            };
        }

        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let command = match action {
            WorkspaceAction::RetryRecovery { id, stage } => {
                let job_id = id
                    .parse::<JobId>()
                    .map_err(|_| WorkspaceError::InvalidRecoveryId { id })?;
                #[cfg(windows)]
                crate::system::prepare_recovery_delivery()?;
                match stage {
                    RecoveryStage::Transcription => {
                        ClientCommand::retry_transcription(request_id, job_id)
                    }
                    RecoveryStage::Delivery => ClientCommand::retry_delivery(request_id, job_id),
                }
            }
            WorkspaceAction::DeleteRecovery { id } => {
                let job_id = id
                    .parse::<JobId>()
                    .map_err(|_| WorkspaceError::InvalidRecoveryId { id })?;
                ClientCommand::delete_recovery(request_id, job_id)
            }
            WorkspaceAction::CopyTranscript { id } => {
                ClientCommand::copy_transcript(request_id, id)
            }
            WorkspaceAction::CopyRecovery { id } => {
                let job_id = id
                    .parse::<JobId>()
                    .map_err(|_| WorkspaceError::InvalidRecoveryId { id })?;
                ClientCommand::copy_recovery(request_id, job_id)
            }
            WorkspaceAction::SearchHistory { .. } | WorkspaceAction::LoadMoreHistory => {
                unreachable!("handled above")
            }
            WorkspaceAction::CreateReplacement { draft } => ClientCommand::create_replacement(
                request_id,
                ReplacementRule {
                    id: None,
                    source_phrase: draft.source,
                    replacement_phrase: draft.replacement,
                    enabled: draft.enabled,
                    case_sensitive: draft.case_sensitive,
                    whole_word_only: draft.whole_word_only,
                },
            ),
            WorkspaceAction::UpdateReplacement { id, draft } => ClientCommand::update_replacement(
                request_id,
                ReplacementRule {
                    id: Some(id),
                    source_phrase: draft.source,
                    replacement_phrase: draft.replacement,
                    enabled: draft.enabled,
                    case_sensitive: draft.case_sensitive,
                    whole_word_only: draft.whole_word_only,
                },
            ),
            WorkspaceAction::SetReplacementEnabled { id, enabled } => {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| WorkspaceError::StateUnavailable)?;
                let mut rule = state
                    .snapshot
                    .replacements
                    .iter()
                    .find(|rule| rule.id == Some(id))
                    .cloned()
                    .ok_or(WorkspaceError::ReplacementNotFound { id })?;
                rule.enabled = enabled;
                ClientCommand::update_replacement(request_id, rule)
            }
            WorkspaceAction::DeleteReplacement { id } => {
                ClientCommand::delete_replacement(request_id, id)
            }
            WorkspaceAction::SelectUsagePeriod(_)
            | WorkspaceAction::ClearRecoveries
            | WorkspaceAction::OpenCopilot
            | WorkspaceAction::RefreshMeetings
            | WorkspaceAction::OpenMeeting { .. }
            | WorkspaceAction::CloseMeeting
            | WorkspaceAction::OpenMeetingsFolder
            | WorkspaceAction::OpenMeetingFile { .. }
            | WorkspaceAction::DraftMeetingEmail { .. }
            | WorkspaceAction::WriteMeetingEmail { .. }
            | WorkspaceAction::SendMeetingToLeadlord { .. }
            | WorkspaceAction::DeleteMeeting { .. }
            | WorkspaceAction::AskMeetings { .. }
            | WorkspaceAction::PrepareMeeting { .. }
            | WorkspaceAction::ClearMeetingPlan
            | WorkspaceAction::SetMeetingPromise { .. } => {
                unreachable!("handled above")
            }
        };

        self.send_workspace_command(command)
    }

    /// Re-queries the daemon and atomically replaces the cached workspace.
    /// Requests from actions and filesystem refreshes are serialized so an
    /// older response cannot overwrite a newer local snapshot.
    pub fn refresh(&self) -> Result<WorkspaceViewModel, WorkspaceError> {
        self.rescan_meetings()?;
        // The meeting on the page may have gained its summary since it was
        // opened: the copilot writes that after the meeting is shown.
        if let Some(folder) = &self.meetings_dir {
            let open = self
                .lock_state()?
                .meetings
                .selected
                .as_ref()
                .map(|selected| selected.id.clone());
            if let Some(detail) = open.and_then(|id| self.meeting_detail(folder, &id)) {
                self.lock_state()?.meetings.selected = Some(detail);
            }
        }
        let needs_history_refresh = {
            let state = self
                .state
                .lock()
                .map_err(|_| WorkspaceError::StateUnavailable)?;
            state.history_customized
        };
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let workspace = self.send_workspace_command(ClientCommand::get_workspace(request_id))?;
        if needs_history_refresh {
            self.refresh_history_page(false)
        } else {
            Ok(workspace)
        }
    }

    fn refresh_history_page(&self, append: bool) -> Result<WorkspaceViewModel, WorkspaceError> {
        let (search, after) = {
            let state = self
                .state
                .lock()
                .map_err(|_| WorkspaceError::StateUnavailable)?;
            (
                state.snapshot.history_search.clone(),
                if append {
                    state.history_next_cursor.clone()
                } else {
                    None
                },
            )
        };
        if append && after.is_none() {
            return self.view_model();
        }
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let _request = self
            .request_gate
            .lock()
            .map_err(|_| WorkspaceError::RequestStateUnavailable)?;
        let (mut client, _) = IpcClient::connect(&self.runtime_directory)?;
        let response = client.send(ClientCommand::get_history_page(
            request_id,
            search.clone(),
            if append {
                HISTORY_CONTINUATION_PAGE_SIZE
            } else {
                DEFAULT_HISTORY_PAGE_SIZE
            },
            after,
        ))?;
        let page = match response.kind {
            ServerMessageKind::HistoryPage { page, .. } => *page,
            ServerMessageKind::CommandRejected { error, .. } => {
                return Err(WorkspaceError::CommandRejected { message: error });
            }
            ServerMessageKind::Snapshot { .. } | ServerMessageKind::Workspace { .. } => {
                return Err(WorkspaceError::UnexpectedHistoryResponse);
            }
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| WorkspaceError::StateUnavailable)?;
        if state.snapshot.history_search != page.search {
            return Ok(Self::project(&state));
        }
        if append && !page.cursor_restarted {
            for row in page.rows {
                if !state
                    .snapshot
                    .history
                    .iter()
                    .any(|existing| existing.id == row.id)
                {
                    state.snapshot.history.push(row);
                }
            }
        } else {
            state.snapshot.history = page.rows;
        }
        state.snapshot.history_total = page.total_matches;
        state.history_next_cursor = page.next_cursor.clone();
        state.snapshot.history_next_cursor = page.next_cursor;
        state.snapshot.history_has_more = state.history_next_cursor.is_some();
        state.snapshot.history_search = page.search;
        Ok(Self::project(&state))
    }

    fn send_workspace_command(
        &self,
        command: ClientCommand,
    ) -> Result<WorkspaceViewModel, WorkspaceError> {
        let _request = self
            .request_gate
            .lock()
            .map_err(|_| WorkspaceError::RequestStateUnavailable)?;
        let (mut client, _) = IpcClient::connect(&self.runtime_directory)?;
        let response = client.send(command)?;
        let mut workspace = match response.kind {
            ServerMessageKind::Workspace { workspace, .. } => *workspace,
            ServerMessageKind::CommandRejected { error, .. } => {
                return Err(WorkspaceError::CommandRejected { message: error });
            }
            ServerMessageKind::Snapshot { .. } => {
                return Err(WorkspaceError::UnexpectedLifecycleSnapshot);
            }
            ServerMessageKind::HistoryPage { .. } => {
                return Err(WorkspaceError::UnexpectedHistoryPage);
            }
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| WorkspaceError::StateUnavailable)?;
        if state.history_customized {
            workspace.history = state.snapshot.history.clone();
            workspace.history_total = state.snapshot.history_total;
            workspace.history_has_more = state.snapshot.history_has_more;
            workspace.history_search = state.snapshot.history_search.clone();
            workspace.history_next_cursor = state.history_next_cursor.clone();
        } else {
            state.history_next_cursor = workspace.history_next_cursor.clone();
        }
        state.snapshot = workspace;
        Ok(Self::project(&state))
    }

    /// Watches SQLite database, rollback-journal, and WAL writes and emits a
    /// freshly queried workspace after each filesystem event batch. This is
    /// event-driven: callers do not need a refresh interval or debounce delay.
    pub fn watch(
        self: &Arc<Self>,
        database_file: impl AsRef<Path>,
    ) -> io::Result<Receiver<WorkspaceViewModel>> {
        let watcher = DatabaseChangeWatcher::new(database_file.as_ref())?;
        self.watch_changes(watcher)
    }

    /// Also observes the daemon's atomically replaced model catalog so a
    /// completed background refresh can update Settings without polling.
    pub fn watch_with_catalog(
        self: &Arc<Self>,
        database_file: impl AsRef<Path>,
        catalog_file: impl AsRef<Path>,
    ) -> io::Result<Receiver<WorkspaceViewModel>> {
        let mut watcher =
            DatabaseChangeWatcher::with_catalog(database_file.as_ref(), catalog_file.as_ref())?;
        watcher.add_file(&self.runtime_directory.join(crate::OVERLAY_HEALTH_FILE))?;
        // A meeting's notes change after it is opened here: its summary is
        // written into them a little later.
        #[cfg(windows)]
        if let Some(folder) = &self.meetings_dir {
            watcher.add_directory(folder)?;
        }
        self.watch_changes(watcher)
    }

    fn watch_changes(
        self: &Arc<Self>,
        mut watcher: DatabaseChangeWatcher,
    ) -> io::Result<Receiver<WorkspaceViewModel>> {
        let client = Arc::clone(self);
        let (sender, receiver) = channel();
        std::thread::Builder::new()
            .name("agentdictate-workspace-watch".into())
            .spawn(move || {
                loop {
                    if let Err(error) = watcher.wait_for_change() {
                        tracing::warn!(%error, "workspace file watcher stopped");
                        return;
                    }
                    match client.refresh() {
                        Ok(workspace) => {
                            if sender.send(workspace).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "could not refresh workspace after database change");
                        }
                    }
                }
            })?;
        Ok(receiver)
    }
}

#[cfg(unix)]
struct DatabaseChangeWatcher {
    descriptor: File,
    watched_names: Vec<Vec<u8>>,
}

#[cfg(unix)]
impl DatabaseChangeWatcher {
    fn new(database_file: &Path) -> io::Result<Self> {
        Self::for_files(database_file, None)
    }

    fn with_catalog(database_file: &Path, catalog_file: &Path) -> io::Result<Self> {
        Self::for_files(database_file, Some(catalog_file))
    }

    fn for_files(database_file: &Path, catalog_file: Option<&Path>) -> io::Result<Self> {
        // SAFETY: `inotify_init1` has no pointer parameters. On success the
        // returned descriptor is uniquely owned by `File` below.
        let raw_descriptor = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if raw_descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_descriptor` was just returned by `inotify_init1` and has
        // not been wrapped or closed elsewhere.
        let descriptor = unsafe { File::from_raw_fd(raw_descriptor) };
        let mask = libc::IN_MODIFY
            | libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_ATTRIB;
        for file in [Some(database_file), catalog_file].into_iter().flatten() {
            let parent = file
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let parent = CString::new(parent.as_os_str().as_bytes()).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "workspace directory contains a NUL byte",
                )
            })?;
            // SAFETY: the descriptor is live and `parent` owns a
            // NUL-terminated path for the duration of the call.
            if unsafe { libc::inotify_add_watch(raw_descriptor, parent.as_ptr(), mask) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let database_name = database_file.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "database path has no file name",
            )
        })?;
        let sidecar_name = |suffix: &str| {
            let mut name = OsString::from(database_name);
            name.push(suffix);
            name.as_os_str().as_bytes().to_vec()
        };
        let mut watched_names = vec![
            database_name.as_bytes().to_vec(),
            sidecar_name("-wal"),
            sidecar_name("-journal"),
        ];
        if let Some(catalog_name) = catalog_file.and_then(Path::file_name) {
            watched_names.push(catalog_name.as_bytes().to_vec());
        }
        Ok(Self {
            descriptor,
            watched_names,
        })
    }

    fn add_file(&mut self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("watch file has no parent"))?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("watch file has no name"))?;
        let parent = CString::new(parent.as_os_str().as_bytes()).map_err(io::Error::other)?;
        // SAFETY: descriptor is owned, and parent is NUL-terminated for this call.
        let result = unsafe {
            libc::inotify_add_watch(
                self.descriptor.as_raw_fd(),
                parent.as_ptr(),
                libc::IN_MASK_ADD | libc::IN_CLOSE_WRITE | libc::IN_CREATE | libc::IN_MOVED_TO,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        self.watched_names.push(name.as_bytes().to_vec());
        Ok(())
    }

    fn wait_for_change(&mut self) -> io::Result<()> {
        let mut buffer = [0_u8; 4096];
        loop {
            let bytes_read = match self.descriptor.read(&mut buffer) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "database change watcher closed",
                    ));
                }
                Ok(bytes_read) => bytes_read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let mut offset = 0;
            let mut relevant = false;
            while offset + std::mem::size_of::<libc::inotify_event>() <= bytes_read {
                // SAFETY: the bounds check above guarantees the fixed event
                // header is present. Inotify records need not be Rust-aligned,
                // so this uses an unaligned read.
                let event = unsafe {
                    std::ptr::read_unaligned(
                        buffer.as_ptr().add(offset).cast::<libc::inotify_event>(),
                    )
                };
                let name_start = offset + std::mem::size_of::<libc::inotify_event>();
                let name_end = name_start
                    .saturating_add(event.len as usize)
                    .min(bytes_read);
                let name = buffer[name_start..name_end]
                    .split(|byte| *byte == 0)
                    .next()
                    .unwrap_or_default();
                if event.mask & libc::IN_IGNORED != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "database directory is no longer watched",
                    ));
                }
                relevant |= event.mask & libc::IN_Q_OVERFLOW != 0
                    || self
                        .watched_names
                        .iter()
                        .any(|watched_name| watched_name.as_slice() == name);
                offset = name_end;
            }
            if relevant {
                return Ok(());
            }
        }
    }
}

#[must_use]
pub fn workspace_view_model(
    snapshot: &WorkspaceSnapshot,
    period: UsagePeriod,
) -> WorkspaceViewModel {
    let recoveries = snapshot
        .recoveries
        .iter()
        .map(|entry| {
            let delivery = !entry.final_text.trim().is_empty()
                && (entry.delivery_ambiguous
                    || matches!(
                        entry.stage,
                        agentdictate_core::JobStage::ReadyToDeliver
                            | agentdictate_core::JobStage::Delivering
                            | agentdictate_core::JobStage::Failed
                    ));
            RecoveryItemViewModel::new(
                entry.job_id.to_string(),
                if delivery {
                    RecoveryStage::Delivery
                } else {
                    RecoveryStage::Transcription
                },
                entry.updated_at.format("%b %e, %H:%M UTC").to_string(),
                format_duration_clock(entry.duration_seconds),
                entry
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "Recording saved safely".to_owned()),
                (!entry.final_text.trim().is_empty()).then(|| entry.final_text.clone()),
            )
        })
        .collect();
    let transcripts = snapshot.history.iter().map(transcript_view_model).collect();
    let recent_transcripts = snapshot
        .recent_history
        .iter()
        .take(OVERVIEW_RECENT_HISTORY_LIMIT)
        .map(transcript_view_model)
        .collect();
    let replacements = snapshot
        .replacements
        .iter()
        .filter_map(|rule| {
            Some(ReplacementRuleViewModel::new(
                rule.id?,
                rule.source_phrase.clone(),
                rule.replacement_phrase.clone(),
                rule.enabled,
                rule.case_sensitive,
                rule.whole_word_only,
            ))
        })
        .collect();
    WorkspaceViewModel::new(
        HistoryViewModel::from_page(
            recoveries,
            transcripts,
            snapshot.history_total,
            snapshot.history_search.clone(),
            snapshot.history_has_more,
        ),
        recent_transcripts,
        ReplacementsViewModel::new(replacements),
        usage_view_model(&snapshot.usage, period),
    )
    .with_model_catalog(ModelCatalogViewModel::from(snapshot.model_catalog.clone()))
    .with_overlay_unavailable(snapshot.overlay_unavailable)
}

fn transcript_view_model(entry: &agentdictate_core::HistorySnapshot) -> TranscriptViewModel {
    TranscriptViewModel::new(
        entry.id,
        entry.created_at.format("%b %e, %H:%M UTC").to_string(),
        entry.preview_text.clone(),
        entry.word_count,
        format_duration_clock(entry.duration_seconds),
    )
}

fn usage_view_model(snapshot: &UsageSnapshot, period: UsagePeriod) -> UsageViewModel {
    let totals = match period {
        UsagePeriod::Last7Days => snapshot.last_7_days,
        UsagePeriod::Last30Days => snapshot.last_30_days,
        UsagePeriod::AllTime => snapshot.all_time,
    };
    let (activity, limit, weekly) = match period {
        UsagePeriod::Last7Days => (&snapshot.activity, Some(7), false),
        UsagePeriod::Last30Days => (&snapshot.activity, Some(30), false),
        UsagePeriod::AllTime => (&snapshot.weekly_activity, None, true),
    };
    let activity = activity
        .iter()
        .rev()
        .take(limit.unwrap_or(usize::MAX))
        .rev()
        .map(|day| {
            UsageDayViewModel::new(
                if weekly {
                    format!("Week of {}", day.date.format("%b %-d"))
                } else {
                    day.date.format("%b %-d").to_string()
                },
                day.totals.dictations,
                day.totals.words,
                day.totals.audio_seconds.round().max(0.0) as u64,
                day.totals.estimated_cost,
            )
        })
        .collect();
    UsageViewModel::new(period, ui_usage_totals(totals), activity)
}

fn ui_usage_totals(totals: UsageTotalsSnapshot) -> UsageTotals {
    UsageTotals {
        dictations: totals.dictations,
        words: totals.words,
        audio_seconds: totals.audio_seconds.round().max(0.0) as u64,
        estimated_cost_usd: totals.estimated_cost,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use agentdictate_core::{
        AppSnapshot, ClientCommandKind, HistoryPageSnapshot, HistorySnapshot, ModelCatalogEntry,
        ModelCatalogOrigin, ModelCatalogSnapshot, ModelCatalogStatus, ModelCatalogSupport,
        ServerMessage, UsageDaySnapshot,
    };
    use agentdictate_runtime::{IpcHandler, IpcServer};
    use chrono::{TimeZone, Utc};
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn the_open_meeting_is_read_again_when_its_notes_change() {
        let folder = tempdir().unwrap();
        let id = "2026-10-13 0900 Pilot.md".to_owned();
        let notes = folder.path().join(&id);
        std::fs::write(
            &notes,
            "# Pilot\n\n## Transcript\n\n**[0:01] Them:** Hello\n",
        )
        .unwrap();
        let client =
            WorkspaceClient::new(folder.path().join("runtime"), WorkspaceSnapshot::default())
                .with_meetings_dir(folder.path().to_path_buf());
        // The meeting opens as it ends, while its summary is being written.
        let marker = crate::meetings::summary_marker(&notes);
        std::fs::write(&marker, b"").unwrap();
        let opened = client.perform(WorkspaceAction::OpenMeeting { id }).unwrap();
        let selected = opened.meetings.selected.unwrap();
        assert!(selected.summary_pending);
        assert!(selected.summary.is_empty());
        // The copilot writes the summary into the notes and takes its
        // marker away; a refresh, which the folder's change causes, shows it.
        // No daemon answers here, and the page is read again regardless.
        std::fs::write(
            &notes,
            "# Pilot\n\n## Summary\n\nAgreed on a pilot.\n\n## Transcript\n\n**[0:01] Them:** Hello\n",
        )
        .unwrap();
        std::fs::remove_file(&marker).unwrap();
        let _ = client.refresh();
        let selected = client.view_model().unwrap().meetings.selected.unwrap();
        assert!(!selected.summary_pending);
        assert!(selected.summary.contains("Agreed on a pilot"));
    }

    #[test]
    fn deleting_a_meeting_removes_its_notes_and_closes_it() {
        fn remove(path: &std::path::Path) -> std::io::Result<()> {
            std::fs::remove_file(path)
        }
        let folder = tempdir().unwrap();
        for name in ["2026-10-13 0900 Pilot.md", "2026-10-14 1000 Budget.md"] {
            std::fs::write(folder.path().join(name), format!("# {name}\n")).unwrap();
        }
        let mut client =
            WorkspaceClient::new(folder.path().join("runtime"), WorkspaceSnapshot::default())
                .with_meetings_dir(folder.path().to_path_buf());
        client.remove_note = remove;
        let id = "2026-10-13 0900 Pilot.md".to_owned();
        client
            .perform(WorkspaceAction::OpenMeeting { id: id.clone() })
            .unwrap();
        let view = client
            .perform(WorkspaceAction::DeleteMeeting { id: id.clone() })
            .unwrap();
        assert!(!folder.path().join(&id).exists());
        assert_eq!(view.meetings.notes.len(), 1);
        assert!(view.meetings.selected.is_none());
        assert!(matches!(
            client.perform(WorkspaceAction::DeleteMeeting { id }),
            Err(WorkspaceError::MeetingNotFound)
        ));
        // Paths outside the folder are never removed.
        assert!(matches!(
            client.perform(WorkspaceAction::DeleteMeeting {
                id: "../2026-10-14 1000 Budget.md".to_owned()
            }),
            Err(WorkspaceError::MeetingNotFound)
        ));
    }

    #[test]
    fn a_meeting_is_prepared_kept_and_cleared() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("meeting-plan.json");
        let planner = MeetingPlanner {
            path: path.clone(),
            prepare: Arc::new(|text| {
                if text.contains('?') {
                    Ok(agentdictate_core::MeetingPlan {
                        id: "a".into(),
                        source: text.to_owned(),
                        questions: vec![agentdictate_core::PlannedQuestion::default()],
                        ..agentdictate_core::MeetingPlan::default()
                    })
                } else {
                    Err("No questions were found.".to_owned())
                }
            }),
        };
        let client =
            WorkspaceClient::new(folder.path().join("runtime"), WorkspaceSnapshot::default())
                .with_meeting_planner(planner);
        let prepare = |text: &str| {
            client.perform(WorkspaceAction::PrepareMeeting {
                text: text.to_owned(),
            })
        };
        assert!(
            prepare("What is it all in?")
                .unwrap()
                .meetings
                .plan
                .is_some()
        );
        // A failure keeps the plan there was.
        assert_eq!(
            prepare("hello").unwrap_err().to_string(),
            "the meeting was not prepared. No questions were found."
        );
        // Progress the copilot recorded shows when the page is opened.
        let mut plan = crate::copilot::load_meeting_plan(&path).unwrap();
        assert!(plan.tick(0, true));
        crate::copilot::save_meeting_plan(&path, &plan).unwrap();
        let view = client.perform(WorkspaceAction::RefreshMeetings).unwrap();
        assert_eq!(view.meetings.plan.unwrap().progress(), (1, 1));
        let view = client.perform(WorkspaceAction::ClearMeetingPlan).unwrap();
        assert!(view.meetings.plan.is_none());
        assert!(!path.exists());
    }

    #[test]
    fn a_missing_email_is_written_into_the_notes_once() {
        let folder = tempdir().unwrap();
        let id = "2026-12-02 1600 Pilot.md".to_owned();
        std::fs::write(
            folder.path().join(&id),
            "# Pilot\n\n## Summary\n\nAgreed on a pilot.\n\n## Transcript\n\n**[0:00] Them:** Hello\n",
        )
        .unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let client =
            WorkspaceClient::new(folder.path().join("runtime"), WorkspaceSnapshot::default())
                .with_meetings_dir(folder.path().to_path_buf());
        client
            .perform(WorkspaceAction::OpenMeeting { id: id.clone() })
            .unwrap();
        let write = WorkspaceAction::WriteMeetingEmail { id: id.clone() };
        // A failure is reported and leaves the notes alone.
        let before = std::fs::read_to_string(folder.path().join(&id)).unwrap();
        let client = client
            .with_meeting_email_writer(Arc::new(|_| Err("The reply was cut off.".to_owned())));
        assert_eq!(
            client.perform(write.clone()).unwrap_err().to_string(),
            "the email was not written. The reply was cut off."
        );
        assert_eq!(
            std::fs::read_to_string(folder.path().join(&id)).unwrap(),
            before
        );
        let client = client.with_meeting_email_writer(Arc::new(move |notes| {
            seen.lock().unwrap().push(notes.summary.clone());
            Ok("Subject: Pilot\n\nHi Sam,".to_owned())
        }));
        for _ in 0..2 {
            let view = client.perform(write.clone()).unwrap();
            let detail = view.meetings.selected.unwrap();
            assert_eq!(
                detail.follow_up.as_deref(),
                Some("Subject: Pilot\n\nHi Sam,")
            );
            assert_eq!(detail.summary, "Agreed on a pilot.");
            assert!(detail.transcript.contains("Hello"));
        }
        assert_eq!(*asked.lock().unwrap(), ["Agreed on a pilot."]);
    }

    #[test]
    fn a_saved_meeting_is_sent_to_leadlord_once_it_is_set_up() {
        let folder = tempdir().unwrap();
        let id = "2026-12-02 1600 Pilot.md".to_owned();
        std::fs::write(
            folder.path().join(&id),
            "# Pilot\n\n## Transcript\n\n**[0:00] Them:** Hello\n",
        )
        .unwrap();
        let client =
            WorkspaceClient::new(folder.path().join("runtime"), WorkspaceSnapshot::default())
                .with_meetings_dir(folder.path().to_path_buf());
        let open = WorkspaceAction::OpenMeeting { id: id.clone() };
        let send = WorkspaceAction::SendMeetingToLeadlord { id: id.clone() };
        let can_send = |client: &WorkspaceClient| {
            let view = client.perform(open.clone()).unwrap();
            view.meetings.selected.unwrap().can_send_to_leadlord()
        };
        assert!(!can_send(&client));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&sent);
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let is_ready = Arc::clone(&ready);
        let client = client.with_leadlord(LeadlordLink {
            ready: Arc::new(move || is_ready.load(Ordering::SeqCst)),
            send: Arc::new(move |id, notes| {
                let mut seen = seen.lock().unwrap();
                seen.push((id.to_owned(), notes.title.clone()));
                if seen.len() > 1 {
                    return Err("It was deleted in HQ.".to_owned());
                }
                Ok(())
            }),
        });
        assert!(!can_send(&client));
        ready.store(true, Ordering::SeqCst);
        assert!(can_send(&client));
        client.perform(send.clone()).unwrap();
        assert_eq!(*sent.lock().unwrap(), [(id, "Pilot".to_owned())]);
        assert_eq!(
            client.perform(send).unwrap_err().to_string(),
            "the meeting was not sent. It was deleted in HQ."
        );
    }

    #[test]
    fn maps_workspace_data_and_switches_period_without_losing_activity() {
        let snapshot = WorkspaceSnapshot {
            history: vec![HistorySnapshot {
                id: 4,
                created_at: Utc.with_ymd_and_hms(2026, 8, 18, 9, 30, 0).unwrap(),
                preview_text: "one two three".into(),
                word_count: 3,
                duration_seconds: 7.0,
            }],
            usage: UsageSnapshot {
                last_7_days: UsageTotalsSnapshot {
                    dictations: 2,
                    ..UsageTotalsSnapshot::default()
                },
                last_30_days: UsageTotalsSnapshot {
                    dictations: 5,
                    ..UsageTotalsSnapshot::default()
                },
                all_time: UsageTotalsSnapshot {
                    dictations: 9,
                    ..UsageTotalsSnapshot::default()
                },
                activity: vec![UsageDaySnapshot {
                    date: chrono::NaiveDate::from_ymd_opt(2026, 8, 18).unwrap(),
                    totals: UsageTotalsSnapshot {
                        dictations: 2,
                        ..UsageTotalsSnapshot::default()
                    },
                }],
                weekly_activity: vec![UsageDaySnapshot {
                    date: chrono::NaiveDate::from_ymd_opt(2026, 8, 17).unwrap(),
                    totals: UsageTotalsSnapshot {
                        dictations: 9,
                        ..UsageTotalsSnapshot::default()
                    },
                }],
            },
            model_catalog: ModelCatalogSnapshot {
                transcription_models: vec![ModelCatalogEntry {
                    id: "account-transcriber".to_owned(),
                    origin: ModelCatalogOrigin::Account,
                    support: ModelCatalogSupport::Unverified,
                    reasoning_efforts: Vec::new(),
                }],
                status: ModelCatalogStatus::Builtin,
                ..ModelCatalogSnapshot::default()
            },
            ..WorkspaceSnapshot::default()
        };

        let week = workspace_view_model(&snapshot, UsagePeriod::Last7Days);
        let all = workspace_view_model(&snapshot, UsagePeriod::AllTime);

        assert_eq!(week.history.transcripts[0].text, "one two three");
        assert_eq!(week.usage.totals.dictations, 2);
        assert_eq!(week.usage.activity[0].dictations, 2);
        assert_eq!(
            week.model_catalog.transcription_models[0].label,
            "account-transcriber — compatibility unverified"
        );
        assert_eq!(all.usage.totals.dictations, 9);
        assert_eq!(all.usage.activity.len(), 1);
        assert_eq!(all.usage.activity[0].dictations, 9);
        assert_eq!(all.usage.activity[0].label, "Week of Aug 17");
    }

    #[test]
    fn invalid_recovery_id_is_typed() {
        let directory = tempdir().unwrap();
        let client = WorkspaceClient::new(
            directory.path().join("runtime"),
            WorkspaceSnapshot::default(),
        );

        let error = client
            .perform(WorkspaceAction::RetryRecovery {
                id: "not-a-job-id".to_owned(),
                stage: RecoveryStage::Transcription,
            })
            .unwrap_err();

        match error {
            WorkspaceError::InvalidRecoveryId { id } => assert_eq!(id, "not-a-job-id"),
            error => panic!("expected InvalidRecoveryId, got {error:?}"),
        }
    }

    #[test]
    fn missing_socket_surfaces_ipc_error() {
        let directory = tempdir().unwrap();
        let client = WorkspaceClient::new(
            directory.path().join("missing-runtime"),
            WorkspaceSnapshot::default(),
        );

        let error = client.refresh().unwrap_err();

        match error {
            WorkspaceError::Ipc(agentdictate_runtime::IpcError::Io(error)) => {
                assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
            }
            error => panic!("expected Ipc, got {error:?}"),
        }
    }

    enum WorkspaceResponse {
        Rejected(String),
        LifecycleSnapshot,
    }

    struct WorkspaceResponseHandler {
        response: WorkspaceResponse,
    }

    impl IpcHandler for WorkspaceResponseHandler {
        fn snapshot(&self, request_id: u64) -> ServerMessage {
            lifecycle_snapshot_message(request_id)
        }

        fn handle(&mut self, command: ClientCommand) -> ServerMessage {
            let ClientCommandKind::GetWorkspace { request_id } = command.kind else {
                panic!("workspace client sent an unexpected command")
            };
            match &self.response {
                WorkspaceResponse::Rejected(message) => {
                    ServerMessage::command_rejected(request_id, message.clone())
                }
                WorkspaceResponse::LifecycleSnapshot => lifecycle_snapshot_message(request_id),
            }
        }
    }

    fn lifecycle_snapshot_message(request_id: u64) -> ServerMessage {
        ServerMessage::snapshot(
            request_id,
            AppSnapshot {
                sequence: 0,
                workflow: agentdictate_core::Workflow::new().snapshot(),
                hotkey: agentdictate_core::HotkeyReadiness::Ready,
                recoverable_count: 0,
                last_transcript: None,
            },
            &agentdictate_core::Settings::default(),
        )
    }

    #[test]
    fn command_rejection_message_is_preserved() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let server_thread = std::thread::spawn(move || {
            server
                .serve_next(&mut WorkspaceResponseHandler {
                    response: WorkspaceResponse::Rejected("daemon said no".to_owned()),
                })
                .unwrap();
        });
        let client = WorkspaceClient::new(runtime_directory, WorkspaceSnapshot::default());

        let error = client.refresh().unwrap_err();

        match error {
            WorkspaceError::CommandRejected { message } => assert_eq!(message, "daemon said no"),
            error => panic!("expected CommandRejected, got {error:?}"),
        }
        server_thread.join().unwrap();
    }

    #[test]
    fn unexpected_workspace_response_is_typed() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let server_thread = std::thread::spawn(move || {
            server
                .serve_next(&mut WorkspaceResponseHandler {
                    response: WorkspaceResponse::LifecycleSnapshot,
                })
                .unwrap();
        });
        let client = WorkspaceClient::new(runtime_directory, WorkspaceSnapshot::default());

        let error = client.refresh().unwrap_err();

        assert!(matches!(error, WorkspaceError::UnexpectedLifecycleSnapshot));
        server_thread.join().unwrap();
    }

    struct WorkspaceHandler {
        snapshot: Arc<Mutex<WorkspaceSnapshot>>,
    }

    struct HistoryHandler;

    impl IpcHandler for HistoryHandler {
        fn snapshot(&self, request_id: u64) -> ServerMessage {
            ServerMessage::snapshot(
                request_id,
                AppSnapshot {
                    sequence: 0,
                    workflow: agentdictate_core::Workflow::new().snapshot(),
                    hotkey: agentdictate_core::HotkeyReadiness::Ready,
                    recoverable_count: 0,
                    last_transcript: None,
                },
                &agentdictate_core::Settings::default(),
            )
        }

        fn handle(&mut self, command: ClientCommand) -> ServerMessage {
            let ClientCommandKind::GetHistoryPage {
                request_id,
                request,
            } = command.kind
            else {
                panic!("history client sent an unexpected command")
            };
            assert_eq!(request.search, "needle");
            assert_eq!(request.page_size, 20);
            assert!(request.after.is_none());
            ServerMessage::history_page(
                request_id,
                HistoryPageSnapshot {
                    search: request.search,
                    total_matches: 3,
                    cursor_restarted: false,
                    next_cursor: None,
                    rows: vec![HistorySnapshot {
                        id: 99,
                        created_at: Utc.with_ymd_and_hms(2026, 8, 18, 13, 0, 0).unwrap(),
                        preview_text: "needle transcript".into(),
                        word_count: 2,
                        duration_seconds: 3.0,
                    }],
                },
            )
        }
    }

    #[test]
    fn history_search_updates_only_the_bounded_history_projection() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let server_thread =
            std::thread::spawn(move || server.serve_next(&mut HistoryHandler).unwrap());
        let client = WorkspaceClient::new(
            runtime_directory,
            WorkspaceSnapshot {
                history_next_cursor: Some(HistoryPageCursor::new("stale-query-cursor")),
                history_has_more: true,
                recent_history: vec![HistorySnapshot {
                    id: 7,
                    created_at: Utc.with_ymd_and_hms(2026, 8, 18, 12, 0, 0).unwrap(),
                    preview_text: "newest transcript".into(),
                    word_count: 2,
                    duration_seconds: 2.0,
                }],
                ..WorkspaceSnapshot::default()
            },
        );

        let workspace = client
            .perform(WorkspaceAction::SearchHistory {
                query: "needle".into(),
            })
            .unwrap();

        assert_eq!(workspace.history.search, "needle");
        assert_eq!(workspace.history.transcript_count, 3);
        assert_eq!(workspace.history.transcripts.len(), 1);
        assert_eq!(workspace.history.transcripts[0].text, "needle transcript");
        assert_eq!(workspace.recent_transcripts.len(), 1);
        assert_eq!(workspace.recent_transcripts[0].id, 7);
        assert_eq!(workspace.recent_transcripts[0].text, "newest transcript");
        server_thread.join().unwrap();
    }

    struct LoadMoreHistoryHandler;

    impl IpcHandler for LoadMoreHistoryHandler {
        fn snapshot(&self, request_id: u64) -> ServerMessage {
            ServerMessage::snapshot(
                request_id,
                AppSnapshot {
                    sequence: 0,
                    workflow: agentdictate_core::Workflow::new().snapshot(),
                    hotkey: agentdictate_core::HotkeyReadiness::Ready,
                    recoverable_count: 0,
                    last_transcript: None,
                },
                &agentdictate_core::Settings::default(),
            )
        }

        fn handle(&mut self, command: ClientCommand) -> ServerMessage {
            let ClientCommandKind::GetHistoryPage {
                request_id,
                request,
            } = command.kind
            else {
                panic!("history client sent an unexpected command")
            };
            assert!(request.search.is_empty());
            assert_eq!(request.page_size, 50);
            assert_eq!(
                request.after.as_ref().map(HistoryPageCursor::as_str),
                Some("page-one")
            );
            ServerMessage::history_page(
                request_id,
                HistoryPageSnapshot {
                    search: request.search,
                    total_matches: 88,
                    cursor_restarted: false,
                    next_cursor: Some(HistoryPageCursor::new("page-two")),
                    rows: vec![HistorySnapshot {
                        id: 88,
                        created_at: Utc.with_ymd_and_hms(2026, 8, 17, 13, 0, 0).unwrap(),
                        preview_text: "older transcript page".into(),
                        word_count: 3,
                        duration_seconds: 4.0,
                    }],
                },
            )
        }
    }

    #[test]
    fn loading_more_history_does_not_replace_overview_recents() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let server_thread =
            std::thread::spawn(move || server.serve_next(&mut LoadMoreHistoryHandler).unwrap());
        let client = WorkspaceClient::new(
            runtime_directory,
            WorkspaceSnapshot {
                history: vec![HistorySnapshot {
                    id: 89,
                    created_at: Utc.with_ymd_and_hms(2026, 8, 18, 13, 0, 0).unwrap(),
                    preview_text: "newer transcript page".into(),
                    word_count: 3,
                    duration_seconds: 3.0,
                }],
                history_next_cursor: Some(HistoryPageCursor::new("page-one")),
                history_has_more: true,
                recent_history: vec![HistorySnapshot {
                    id: 7,
                    created_at: Utc.with_ymd_and_hms(2026, 8, 18, 12, 0, 0).unwrap(),
                    preview_text: "newest transcript".into(),
                    word_count: 2,
                    duration_seconds: 2.0,
                }],
                ..WorkspaceSnapshot::default()
            },
        );

        let workspace = client.perform(WorkspaceAction::LoadMoreHistory).unwrap();

        assert_eq!(workspace.history.transcript_count, 88);
        assert_eq!(
            workspace
                .history
                .transcripts
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![89, 88]
        );
        assert_eq!(workspace.recent_transcripts.len(), 1);
        assert_eq!(workspace.recent_transcripts[0].id, 7);
        server_thread.join().unwrap();
    }

    struct RestartedHistoryCursorHandler;

    impl IpcHandler for RestartedHistoryCursorHandler {
        fn snapshot(&self, request_id: u64) -> ServerMessage {
            HistoryHandler.snapshot(request_id)
        }

        fn handle(&mut self, command: ClientCommand) -> ServerMessage {
            let ClientCommandKind::GetHistoryPage {
                request_id,
                request,
            } = command.kind
            else {
                panic!("history client sent an unexpected command")
            };
            assert_eq!(
                request.after.as_ref().map(HistoryPageCursor::as_str),
                Some("expired-cursor")
            );
            assert_eq!(request.page_size, 50);
            ServerMessage::history_page(
                request_id,
                HistoryPageSnapshot {
                    search: request.search,
                    total_matches: 1,
                    cursor_restarted: true,
                    next_cursor: None,
                    rows: vec![HistorySnapshot {
                        id: 100,
                        created_at: Utc.with_ymd_and_hms(2026, 8, 19, 13, 0, 0).unwrap(),
                        preview_text: "fresh first page".into(),
                        word_count: 3,
                        duration_seconds: 4.0,
                    }],
                },
            )
        }
    }

    #[test]
    fn an_expired_history_cursor_atomically_replaces_stale_rows_with_page_one() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let server_thread = std::thread::spawn(move || {
            server
                .serve_next(&mut RestartedHistoryCursorHandler)
                .unwrap();
        });
        let client = WorkspaceClient::new(
            runtime_directory,
            WorkspaceSnapshot {
                history: vec![HistorySnapshot {
                    id: 99,
                    created_at: Utc.with_ymd_and_hms(2026, 8, 18, 13, 0, 0).unwrap(),
                    preview_text: "stale prior page".into(),
                    word_count: 3,
                    duration_seconds: 3.0,
                }],
                history_next_cursor: Some(HistoryPageCursor::new("expired-cursor")),
                history_has_more: true,
                ..WorkspaceSnapshot::default()
            },
        );

        let workspace = client.perform(WorkspaceAction::LoadMoreHistory).unwrap();

        assert_eq!(workspace.history.transcript_count, 1);
        assert_eq!(workspace.history.transcripts.len(), 1);
        assert_eq!(workspace.history.transcripts[0].id, 100);
        assert_eq!(workspace.history.transcripts[0].text, "fresh first page");
        assert!(!workspace.history.has_more);
        server_thread.join().unwrap();
    }

    impl IpcHandler for WorkspaceHandler {
        fn snapshot(&self, request_id: u64) -> ServerMessage {
            ServerMessage::snapshot(
                request_id,
                AppSnapshot {
                    sequence: 0,
                    workflow: agentdictate_core::Workflow::new().snapshot(),
                    hotkey: agentdictate_core::HotkeyReadiness::Ready,
                    recoverable_count: 0,
                    last_transcript: None,
                },
                &agentdictate_core::Settings::default(),
            )
        }

        fn handle(&mut self, command: ClientCommand) -> ServerMessage {
            let ClientCommandKind::GetWorkspace { request_id } = command.kind else {
                panic!("workspace watcher sent an unexpected command")
            };
            ServerMessage::workspace(request_id, self.snapshot.lock().unwrap().clone())
        }
    }

    #[test]
    fn database_wal_change_emits_a_fresh_workspace_view_model_without_polling() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let database_file = directory.path().join("agentdictate.sqlite");
        std::fs::write(&database_file, []).unwrap();
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let remote_snapshot = Arc::new(Mutex::new(WorkspaceSnapshot::default()));
        let server_snapshot = Arc::clone(&remote_snapshot);
        let server_thread = std::thread::spawn(move || {
            server
                .serve_next(&mut WorkspaceHandler {
                    snapshot: server_snapshot,
                })
                .unwrap();
        });
        let client = Arc::new(WorkspaceClient::new(
            runtime_directory,
            WorkspaceSnapshot::default(),
        ));
        let updates = client.watch(&database_file).unwrap();
        remote_snapshot.lock().unwrap().history = vec![HistorySnapshot {
            id: 99,
            created_at: Utc.with_ymd_and_hms(2026, 8, 18, 13, 0, 0).unwrap(),
            preview_text: "fresh transcript".into(),
            word_count: 2,
            duration_seconds: 3.0,
        }];

        std::fs::write(
            database_file.with_extension("sqlite-wal"),
            b"committed change",
        )
        .unwrap();

        let update = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(update.history.transcripts.len(), 1);
        assert_eq!(update.history.transcripts[0].text, "fresh transcript");
        assert_eq!(client.view_model().unwrap(), update);
        server_thread.join().unwrap();
    }

    #[test]
    fn overlay_health_change_refreshes_the_workspace_without_a_database_write() {
        let directory = tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        let database = directory.path().join("history.sqlite");
        let catalog = directory.path().join("catalog.json");
        let server = IpcServer::bind(&runtime).unwrap();
        let server_thread = std::thread::spawn(move || {
            server
                .serve_next(&mut WorkspaceHandler {
                    snapshot: Arc::new(Mutex::new(WorkspaceSnapshot {
                        overlay_unavailable: true,
                        ..WorkspaceSnapshot::default()
                    })),
                })
                .unwrap();
        });
        let client = Arc::new(WorkspaceClient::new(
            runtime.clone(),
            WorkspaceSnapshot::default(),
        ));
        let updates = client.watch_with_catalog(&database, &catalog).unwrap();
        std::fs::write(runtime.join(crate::OVERLAY_HEALTH_FILE), []).unwrap();
        assert!(
            updates
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .overlay_unavailable
        );
        assert!(client.view_model().unwrap().overlay_unavailable);
        server_thread.join().unwrap();
    }

    #[test]
    fn atomic_model_catalog_change_emits_a_fresh_workspace_without_polling() {
        let directory = tempdir().unwrap();
        let runtime_directory = directory.path().join("runtime");
        let database_file = directory.path().join("data/agentdictate.sqlite");
        let catalog_file = directory.path().join("cache/model-catalog.json");
        std::fs::create_dir_all(database_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(catalog_file.parent().unwrap()).unwrap();
        std::fs::write(&database_file, []).unwrap();
        let server = IpcServer::bind(&runtime_directory).unwrap();
        let remote_snapshot = Arc::new(Mutex::new(WorkspaceSnapshot::default()));
        let server_snapshot = Arc::clone(&remote_snapshot);
        let server_thread = std::thread::spawn(move || {
            server
                .serve_next(&mut WorkspaceHandler {
                    snapshot: server_snapshot,
                })
                .unwrap();
        });
        let client = Arc::new(WorkspaceClient::new(
            runtime_directory,
            WorkspaceSnapshot::default(),
        ));
        let updates = client
            .watch_with_catalog(&database_file, &catalog_file)
            .unwrap();
        remote_snapshot.lock().unwrap().history_total = 41;

        let temporary = catalog_file.with_extension("json.tmp");
        std::fs::write(&temporary, b"fresh catalog").unwrap();
        std::fs::rename(temporary, catalog_file).unwrap();

        let update = updates.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(update.history.transcript_count, 41);
        server_thread.join().unwrap();
    }
}
