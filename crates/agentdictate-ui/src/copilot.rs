//! Toolkit-free state for the meeting copilot window.

use std::collections::HashMap;

use agentdictate_core::{
    AnswerSource, AnswerStatus, ChecklistItem, CopilotAlert, CopilotEvent, CopilotHint,
    CopilotInsights, CopilotSettings, CopilotShortcuts, FollowUp, Grounding, KnowledgeSummary,
    ListenState, MeetingPlan, ModelChoice, RewriteStyle, Speaker, SpeakerLabels, TranscriptLine,
    VoiceNames, researched_follow_up, split_grounding,
};

/// Logical window metrics. The window resizes between the bar alone and the
/// bar with its panel so the transparent area never blocks the meeting app.
pub const COPILOT_WIDTH: f32 = 720.0;
pub const COPILOT_BAR_HEIGHT: f32 = 54.0;
/// The panel at its tallest: the settings sheet, the transcript, and the
/// wrap-up, which the user opens to read through.
pub const COPILOT_PANEL_HEIGHT: f32 = 480.0;
/// The panel while it shows live answers, which are glanced at mid-call.
pub const COPILOT_LIVE_HEIGHT: f32 = 380.0;
/// The panel is narrower than the window, which is as wide as the longest
/// line to say: what is read needs less of the screen than what is said.
pub const COPILOT_PANEL_WIDTH: f32 = 480.0;
pub const COPILOT_PANEL_GAP: f32 = 6.0;
pub const COPILOT_TOP_MARGIN: f32 = 10.0;

/// Sent as [`agentdictate_core::CopilotAction::OpenUrl`] by the in-call
/// sheet's "More settings" link; the copilot process opens the main window's
/// Settings for it rather than a browser.
pub const COPILOT_SETTINGS_LINK: &str = "agentdictate://settings/meeting-copilot";

/// Number of recent level samples kept for each mini waveform.
pub const LEVEL_HISTORY: usize = 14;
/// How many hints the panel can show again.
const HINTS_KEPT: usize = 24;

/// A visible, rounded part of the copilot window in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CopilotShape {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
}

/// Host-window operations the copilot UI needs from the platform.
pub trait CopilotWindowHost: 'static {
    /// Sets the logical client size without moving or activating the window.
    fn resize(&self, width: f32, height: f32);
    fn set_visible(&self, visible: bool);
    /// Makes the window keyboard-focusable so the user can type.
    fn begin_typing(&self);
    /// Returns to the non-activating overlay, optionally refocusing the app
    /// that was active before typing began.
    fn end_typing(&self, restore_focus: bool);
    /// Includes or excludes the window from screen capture.
    fn set_capture_excluded(&self, excluded: bool);
    /// Limits the window to its visible shapes, so clicks on the transparent
    /// area around the bar and panel reach the windows underneath.
    fn set_shape(&self, _shapes: &[CopilotShape]) {}
    /// The mouse has left the window. A platform that tells the toolkit only
    /// that it left, not where it went, says here that it is outside, so
    /// nothing stays drawn as if under the mouse.
    fn mouse_left(&self) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerCardModel {
    pub id: u64,
    pub title: String,
    pub body: String,
    /// The fast model's draft, shown above the researched answer.
    pub instant: String,
    /// The draft as it arrived, with the marker that says where its facts
    /// come from.
    pub instant_raw: String,
    /// Where the draft says its facts come from.
    pub grounding: Option<Grounding>,
    pub instant_active: bool,
    pub status: AnswerStatus,
    pub sources: Vec<AnswerSource>,
    pub used_screen: bool,
    pub model: String,
    pub automatic: bool,
    /// Rewrites of the line to say, oldest first.
    pub versions: Vec<String>,
    /// The version shown: 0 for the original, then each rewrite.
    pub shown: usize,
    /// The style of the rewrite streaming in.
    pub rewriting: Option<RewriteStyle>,
    /// It is a question the user prepared, put on the bar to say now.
    pub planned: bool,
    /// It is a line to say, as against something the user asked to read.
    pub spoken: bool,
}

impl AnswerCardModel {
    /// The line to say as first written: the instant draft, the correction
    /// that replaced it, or the answer itself.
    #[must_use]
    pub fn original_line(&self) -> String {
        if self.instant.trim().is_empty() {
            return self.body.trim().to_owned();
        }
        match researched_follow_up(&self.body) {
            FollowUp::Correction(line) if !line.is_empty() => line,
            _ => self.instant.trim().to_owned(),
        }
    }

    /// The line to say as shown now.
    #[must_use]
    pub fn line_to_say(&self) -> String {
        match self.shown {
            0 => self.original_line(),
            version => self.versions.get(version - 1).cloned().unwrap_or_default(),
        }
    }

    /// Whether research replaced the line to say.
    #[must_use]
    pub fn is_corrected(&self) -> bool {
        self.status == AnswerStatus::Done
            && !self.instant.trim().is_empty()
            && matches!(researched_follow_up(&self.body), FollowUp::Correction(line) if !line.is_empty())
    }

    /// The line to follow on the bar: the draft written to be said, or the
    /// correction that replaced it, once whole rather than word by word under
    /// the user's eyes. With no draft, a line to say is the answer's opening
    /// paragraph, before any supporting bullets.
    #[must_use]
    pub fn script(&self) -> String {
        if self.is_corrected() {
            self.original_line()
        } else if self.spoken && !self.instant_active && self.instant.trim().is_empty() {
            lead_paragraph(&self.body)
        } else {
            self.instant.trim().to_owned()
        }
    }

    /// Whether the line to say is complete and can be rewritten.
    #[must_use]
    pub fn line_ready(&self) -> bool {
        let written = if self.instant.trim().is_empty() {
            self.status == AnswerStatus::Done
        } else {
            !self.instant_active
        };
        written && self.rewriting.is_none() && !self.line_to_say().trim().is_empty()
    }

    #[must_use]
    pub fn status_label(&self) -> Option<String> {
        match &self.status {
            AnswerStatus::Thinking => Some(if self.used_screen {
                "Reading your screen and the conversation".to_owned()
            } else {
                "Thinking".to_owned()
            }),
            AnswerStatus::Searching(query) if query == "Searching the web" => {
                Some("Searching the web".to_owned())
            }
            AnswerStatus::Searching(query) => Some(format!("Searching \u{201c}{query}\u{201d}")),
            AnswerStatus::Streaming | AnswerStatus::Done => None,
            AnswerStatus::Failed(message) => Some(message.clone()),
        }
    }
}

/// An answer's opening paragraph: what comes before the first blank line,
/// bullet, heading, or table.
fn lead_paragraph(text: &str) -> String {
    text.trim_start()
        .lines()
        .map(str::trim)
        .take_while(|line| {
            !line.is_empty()
                && !line.starts_with(['-', '#', '|', '\u{2022}'])
                && !line.starts_with("* ")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the window should do after applying an engine event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopilotEffect {
    None,
    ToggleVisibility,
    Show,
    /// The assist shortcut was pressed.
    Assist,
    FocusAsk,
    ScrollTranscript,
    Exit,
}

#[derive(Clone, Debug)]
pub struct CopilotViewModel {
    pub listen: ListenState,
    pub levels_me: Vec<f32>,
    pub levels_them: Vec<f32>,
    pub speaking_me: bool,
    pub speaking_them: bool,
    pub transcript: Vec<TranscriptLine>,
    /// Words heard so far of each side's speech still being transcribed.
    pub partial_me: String,
    pub partial_them: String,
    /// Newest last.
    pub answers: Vec<AnswerCardModel>,
    pub insights: CopilotInsights,
    pub settings: CopilotSettings,
    pub models: Vec<ModelChoice>,
    pub shortcuts: CopilotShortcuts,
    pub notice: Option<String>,
    /// A lasting problem shown on the bar until it clears.
    pub problem: Option<String>,
    pub ending: bool,
    pub notes_path: Option<String>,
    /// The meeting summary shown when the session ends.
    pub wrap_up: Option<String>,
    pub follow_up: Option<String>,
    pub knowledge: KnowledgeSummary,
    /// People's names on the other side, by voice.
    pub speaker_names: VoiceNames,
    /// Names the meeting window showed, offered when naming a voice.
    pub seen_names: Vec<String>,
    pub session_started_unix_ms: i64,
    /// What the user typed to keep, by session offset.
    pub notes: Vec<(u64, String)>,
    /// The other side's lines in the user's language, by line.
    pub translations: HashMap<u64, String>,
    /// Things the user has promised during the meeting.
    pub promises: Vec<String>,
    pub checklist: Vec<ChecklistItem>,
    /// The questions the user prepared, as the meeting answers them.
    pub plan: Option<Box<MeetingPlan>>,
    /// The line suggested while the panel was open, until things move on.
    pub plan_next: Option<String>,
    /// Something that needs the user's eye, until dismissed.
    pub alert: Option<CopilotAlert>,
    /// The one short line the bar shows by itself, until it has been read.
    pub hint: Option<CopilotHint>,
    /// Every hint so far with when it came, oldest first: one that was
    /// missed on the bar can still be read in the panel.
    pub hints: Vec<(u64, CopilotHint)>,
    /// What earlier meetings say about the people on the call.
    pub brief: Option<String>,
    /// The meeting was ended by hand: its notes are announced on the bar
    /// alone until the user opens the wrap-up.
    pub notes_quiet: bool,
}

impl CopilotViewModel {
    fn partial_mut(&mut self, speaker: Speaker) -> &mut String {
        match speaker {
            Speaker::Me => &mut self.partial_me,
            Speaker::Them => &mut self.partial_them,
        }
    }

    #[must_use]
    pub fn new(settings: CopilotSettings, session_started_unix_ms: i64) -> Self {
        let models = settings.provider.suggested_models();
        Self {
            listen: ListenState::Starting,
            levels_me: vec![0.0; LEVEL_HISTORY],
            levels_them: vec![0.0; LEVEL_HISTORY],
            speaking_me: false,
            speaking_them: false,
            transcript: Vec::new(),
            partial_me: String::new(),
            partial_them: String::new(),
            answers: Vec::new(),
            insights: CopilotInsights::default(),
            settings,
            models,
            shortcuts: CopilotShortcuts::default(),
            notice: None,
            problem: None,
            ending: false,
            notes_path: None,
            wrap_up: None,
            follow_up: None,
            knowledge: KnowledgeSummary::default(),
            speaker_names: VoiceNames::new(),
            seen_names: Vec::new(),
            session_started_unix_ms,
            notes: Vec::new(),
            translations: HashMap::new(),
            promises: Vec::new(),
            checklist: Vec::new(),
            plan: None,
            plan_next: None,
            alert: None,
            hint: None,
            hints: Vec::new(),
            brief: None,
            notes_quiet: false,
        }
    }

    /// How far into the session it is now, in milliseconds.
    fn offset_now(&self) -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        now.saturating_sub(self.session_started_unix_ms).max(0) as u64
    }

    /// How many checklist items are done, and how many there are.
    #[must_use]
    pub fn checklist_progress(&self) -> (usize, usize) {
        (
            self.checklist.iter().filter(|item| item.done).count(),
            self.checklist.len(),
        )
    }

    /// How many prepared questions are still unanswered.
    #[must_use]
    pub fn questions_left(&self) -> usize {
        self.plan.as_ref().map_or(0, |plan| {
            let (done, total) = plan.progress();
            total - done
        })
    }

    /// Takes away prepared questions shown on the bar, other than `keep`:
    /// once said or passed over, the list of questions is where they stand.
    pub fn drop_planned(&mut self, keep: Option<u64>) {
        self.answers
            .retain(|answer| !answer.planned || Some(answer.id) == keep);
    }

    /// Answers still being written, other than the newest.
    #[must_use]
    pub fn streaming_earlier(&self) -> Vec<u64> {
        let newest = self.answers.last().map(|answer| answer.id);
        self.answers
            .iter()
            .filter(|answer| {
                Some(answer.id) != newest && (answer.status.is_active() || answer.instant_active)
            })
            .map(|answer| answer.id)
            .collect()
    }

    /// How the transcript names who spoke.
    #[must_use]
    pub fn speaker_labels(&self) -> SpeakerLabels {
        SpeakerLabels::new(&self.transcript, &self.speaker_names)
    }

    /// Names to offer when naming a voice: people the meeting window showed
    /// who have no voice yet.
    #[must_use]
    pub fn name_suggestions(&self) -> Vec<String> {
        self.seen_names
            .iter()
            .filter(|name| {
                !self
                    .speaker_names
                    .values()
                    .any(|taken| taken.eq_ignore_ascii_case(name))
            })
            .cloned()
            .collect()
    }

    /// Starts rewriting an answer's line to say as shown; returns the line.
    pub fn begin_rewrite(&mut self, id: u64, style: RewriteStyle) -> Option<String> {
        let answer = self.answer_mut(id)?;
        if !answer.line_ready() {
            return None;
        }
        let line = answer.line_to_say();
        answer.versions.push(String::new());
        answer.shown = answer.versions.len();
        answer.rewriting = Some(style);
        Some(line)
    }

    /// Shows the previous or next version of an answer's line; returns the
    /// rewrite now kept, or `None` inside for the original.
    pub fn step_version(&mut self, id: u64, forward: bool) -> Option<Option<String>> {
        let answer = self.answer_mut(id)?;
        if answer.rewriting.is_some() {
            return None;
        }
        let next = if forward {
            answer.shown + 1
        } else {
            answer.shown.checked_sub(1)?
        };
        if next > answer.versions.len() {
            return None;
        }
        answer.shown = next;
        Some(
            next.checked_sub(1)
                .map(|index| answer.versions[index].clone()),
        )
    }

    /// Names a voice right away; the engine confirms it.
    pub fn name_speaker(&mut self, voice: u8, name: &str) {
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            self.speaker_names.remove(&voice);
        } else {
            self.speaker_names.insert(voice, name);
        }
    }

    /// How many words the other side has said.
    #[must_use]
    pub fn them_words(&self) -> usize {
        self.transcript
            .iter()
            .filter(|line| line.speaker == Speaker::Them)
            .map(|line| line.text.as_str())
            .chain(std::iter::once(self.partial_them.as_str()))
            .map(|text| text.split_whitespace().count())
            .sum()
    }

    #[must_use]
    pub fn latest_answer(&self) -> Option<&AnswerCardModel> {
        self.answers.last()
    }

    #[must_use]
    pub fn answer_active(&self) -> bool {
        self.answers
            .last()
            .is_some_and(|answer| answer.status.is_active())
    }

    /// Label of the current answer model, as shown in the panel header.
    #[must_use]
    pub fn model_label(&self) -> String {
        let id = self.settings.answer_model();
        self.models
            .iter()
            .find(|model| model.id == id)
            .map_or(id, |model| model.label.clone())
    }

    fn push_level(levels: &mut Vec<f32>, level: f32) {
        if level < 0.0 {
            return;
        }
        levels.push(level.clamp(0.0, 1.0));
        if levels.len() > LEVEL_HISTORY {
            levels.remove(0);
        }
    }

    fn answer_mut(&mut self, id: u64) -> Option<&mut AnswerCardModel> {
        self.answers.iter_mut().rev().find(|answer| answer.id == id)
    }

    pub fn clear_answers(&mut self) {
        self.answers.clear();
    }

    pub fn apply(&mut self, event: CopilotEvent) -> CopilotEffect {
        match event {
            CopilotEvent::Listen(state) => {
                if !matches!(state, ListenState::Listening | ListenState::Starting) {
                    self.speaking_me = false;
                    self.speaking_them = false;
                }
                self.listen = state;
            }
            CopilotEvent::Levels { me, them } => {
                Self::push_level(&mut self.levels_me, me);
                Self::push_level(&mut self.levels_them, them);
            }
            CopilotEvent::Speaking { speaker, active } => match speaker {
                Speaker::Me => self.speaking_me = active,
                Speaker::Them => self.speaking_them = active,
            },
            CopilotEvent::PartialTranscript { speaker, text } => {
                *self.partial_mut(speaker) = text;
                return CopilotEffect::ScrollTranscript;
            }
            CopilotEvent::Transcript(line) => {
                self.partial_mut(line.speaker).clear();
                let position = self
                    .transcript
                    .iter()
                    .position(|existing| existing.at_ms > line.at_ms)
                    .unwrap_or(self.transcript.len());
                self.transcript.insert(position, line);
                return CopilotEffect::ScrollTranscript;
            }
            CopilotEvent::AnswerStarted {
                id,
                title,
                used_screen,
                model,
                automatic,
                spoken,
            } => {
                self.answers.push(AnswerCardModel {
                    id,
                    title,
                    body: String::new(),
                    instant: String::new(),
                    instant_raw: String::new(),
                    grounding: None,
                    instant_active: false,
                    status: AnswerStatus::Thinking,
                    sources: Vec::new(),
                    used_screen,
                    model,
                    automatic,
                    versions: Vec::new(),
                    shown: 0,
                    rewriting: None,
                    planned: false,
                    spoken,
                });
                if self.answers.len() > 30 {
                    self.answers.remove(0);
                }
            }
            CopilotEvent::PlanPrompt {
                id,
                label,
                follow_up,
                line,
                requested,
            } => {
                let title = format!(
                    "{} \u{00b7} {label}",
                    if follow_up { "Follow up" } else { "Ask" }
                );
                self.answers.push(AnswerCardModel {
                    id,
                    title,
                    body: String::new(),
                    instant: line.clone(),
                    instant_raw: line,
                    grounding: None,
                    instant_active: false,
                    status: AnswerStatus::Done,
                    sources: Vec::new(),
                    used_screen: false,
                    model: String::new(),
                    automatic: !requested,
                    versions: Vec::new(),
                    shown: 0,
                    rewriting: None,
                    planned: true,
                    spoken: true,
                });
            }
            CopilotEvent::AnswerStatus { id, status } => {
                if let Some(answer) = self.answer_mut(id) {
                    // A late "searching" update must not hide streamed text.
                    let regress =
                        matches!(status, AnswerStatus::Searching(_)) && !answer.body.is_empty();
                    let reopened = answer.status == AnswerStatus::Done && status.is_active();
                    if !(regress || reopened) {
                        answer.status = status;
                    }
                }
            }
            CopilotEvent::AnswerDelta { id, text } => {
                if let Some(answer) = self.answer_mut(id) {
                    answer.body.push_str(&text);
                    if matches!(
                        answer.status,
                        AnswerStatus::Thinking | AnswerStatus::Searching(_)
                    ) {
                        answer.status = AnswerStatus::Streaming;
                    }
                }
            }
            CopilotEvent::InstantDelta { id, text } => {
                if let Some(answer) = self.answer_mut(id) {
                    answer.instant_raw.push_str(&text);
                    let (shown, grounding) = split_grounding(&answer.instant_raw);
                    answer.instant = shown;
                    answer.grounding = grounding;
                    answer.instant_active = true;
                }
            }
            CopilotEvent::InstantFinished { id } => {
                if let Some(answer) = self.answer_mut(id) {
                    answer.instant_active = false;
                }
            }
            CopilotEvent::RewriteDelta { id, text } => {
                if let Some(answer) = self.answer_mut(id)
                    && answer.rewriting.is_some()
                    && let Some(version) = answer.versions.last_mut()
                {
                    version.push_str(&text);
                }
            }
            CopilotEvent::RewriteFinished { id, error } => {
                if let Some(answer) = self.answer_mut(id) {
                    answer.rewriting = None;
                    if answer
                        .versions
                        .last()
                        .is_some_and(|version| error.is_some() || version.trim().is_empty())
                    {
                        answer.versions.pop();
                        answer.shown = answer.shown.min(answer.versions.len());
                    }
                }
                if let Some(error) = error {
                    self.notice = Some(error);
                }
            }
            CopilotEvent::AnswerSource { id, source } => {
                if let Some(answer) = self.answer_mut(id)
                    && !answer
                        .sources
                        .iter()
                        .any(|existing| existing.url == source.url)
                {
                    answer.sources.push(source);
                }
            }
            CopilotEvent::Insights(insights) => self.insights = insights,
            CopilotEvent::Settings(settings) => {
                let provider_changed = settings.provider != self.settings.provider;
                self.settings = *settings;
                if provider_changed {
                    self.models = self.settings.provider.suggested_models();
                }
            }
            CopilotEvent::Models(models) => {
                if !models.is_empty() {
                    self.models = models;
                }
            }
            CopilotEvent::Shortcuts(shortcuts) => self.shortcuts = shortcuts,
            CopilotEvent::Notice(notice) => self.notice = Some(notice),
            CopilotEvent::Problem(problem) => self.problem = problem,
            CopilotEvent::ToggleVisibility => return CopilotEffect::ToggleVisibility,
            CopilotEvent::Show => return CopilotEffect::Show,
            CopilotEvent::AssistPressed => return CopilotEffect::Assist,
            CopilotEvent::FocusAsk => return CopilotEffect::FocusAsk,
            CopilotEvent::Ending | CopilotEvent::NotesOpened => self.ending = true,
            CopilotEvent::Knowledge(knowledge) => self.knowledge = knowledge,
            CopilotEvent::Speakers { names, seen } => {
                self.speaker_names = names;
                self.seen_names = seen;
            }
            CopilotEvent::NotesSaved {
                path,
                summary,
                follow_up,
                quiet,
            } => {
                self.notes_path = Some(path);
                self.wrap_up = summary;
                self.follow_up = follow_up;
                self.notes_quiet = quiet;
            }
            CopilotEvent::Note { at_ms, text } => self.notes.push((at_ms, text)),
            CopilotEvent::Translation { line, text } => {
                self.translations.insert(line, text);
            }
            CopilotEvent::Promises(promises) => self.promises = promises,
            CopilotEvent::Checklist(checklist) => self.checklist = checklist,
            CopilotEvent::Plan(plan) => {
                self.plan = plan;
                self.plan_next = None;
            }
            CopilotEvent::Alert(alert) => self.alert = Some(alert),
            CopilotEvent::Hint(hint) => {
                self.hints.push((self.offset_now(), hint.clone()));
                if self.hints.len() > HINTS_KEPT {
                    self.hints.remove(0);
                }
                self.hint = Some(hint);
            }
            CopilotEvent::Brief(brief) => self.brief = Some(brief),
            CopilotEvent::Exit => return CopilotEffect::Exit,
        }
        CopilotEffect::None
    }
}

/// Shortens a URL to its host for source chips.
#[must_use]
pub fn source_host(url: &str) -> String {
    let without_scheme = url.split("://").nth(1).unwrap_or(url);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    host.trim_start_matches("www.").to_owned()
}

/// How the copilot opens, as one choice over the two saved switches
/// `auto_start` and `launch_from_dictation_hotkey`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopilotOpens {
    /// The dictation shortcut opens it during a detected call.
    Shortcut,
    /// It opens by itself as a call starts; the shortcut still reopens it.
    Automatically,
    /// Only from the tray or the Overview.
    TrayOnly,
}

impl CopilotOpens {
    pub const ALL: [Self; 3] = [Self::Shortcut, Self::Automatically, Self::TrayOnly];

    /// Opening by itself wins, since it opens whatever the shortcut does.
    #[must_use]
    pub const fn from_settings(settings: &CopilotSettings) -> Self {
        match (settings.auto_start, settings.launch_from_dictation_hotkey) {
            (true, _) => Self::Automatically,
            (false, true) => Self::Shortcut,
            (false, false) => Self::TrayOnly,
        }
    }

    pub const fn apply(self, settings: &mut CopilotSettings) {
        let (auto_start, shortcut) = match self {
            Self::Shortcut => (false, true),
            Self::Automatically => (true, true),
            Self::TrayOnly => (false, false),
        };
        settings.auto_start = auto_start;
        settings.launch_from_dictation_hotkey = shortcut;
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Shortcut => "With my dictation shortcut in calls",
            Self::Automatically => "By itself when a call starts",
            Self::TrayOnly => "Only from the tray",
        }
    }

    /// The stable last part of the choice's selector.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Shortcut => "shortcut",
            Self::Automatically => "auto",
            Self::TrayOnly => "tray",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_the_copilot_opens_maps_onto_both_saved_switches() {
        let saved = |auto_start, launch_from_dictation_hotkey| CopilotSettings {
            auto_start,
            launch_from_dictation_hotkey,
            ..CopilotSettings::default()
        };
        assert_eq!(
            CopilotOpens::from_settings(&CopilotSettings::default()),
            CopilotOpens::Shortcut
        );
        assert_eq!(
            CopilotOpens::from_settings(&saved(false, true)),
            CopilotOpens::Shortcut
        );
        assert_eq!(
            CopilotOpens::from_settings(&saved(true, true)),
            CopilotOpens::Automatically
        );
        assert_eq!(
            CopilotOpens::from_settings(&saved(true, false)),
            CopilotOpens::Automatically
        );
        assert_eq!(
            CopilotOpens::from_settings(&saved(false, false)),
            CopilotOpens::TrayOnly
        );
        // Every saved combination keeps the choice it shows when re-chosen.
        for (auto_start, shortcut) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut settings = saved(auto_start, shortcut);
            let shown = CopilotOpens::from_settings(&settings);
            shown.apply(&mut settings);
            assert_eq!(CopilotOpens::from_settings(&settings), shown);
        }
        let mut settings = saved(false, false);
        CopilotOpens::Automatically.apply(&mut settings);
        assert!(settings.auto_start && settings.launch_from_dictation_hotkey);
        CopilotOpens::Shortcut.apply(&mut settings);
        assert!(!settings.auto_start && settings.launch_from_dictation_hotkey);
        CopilotOpens::TrayOnly.apply(&mut settings);
        assert!(!settings.auto_start && !settings.launch_from_dictation_hotkey);
    }

    fn model() -> CopilotViewModel {
        CopilotViewModel::new(CopilotSettings::default(), 0)
    }

    #[test]
    fn answers_stream_text_sources_and_final_status() {
        let mut view = model();
        view.apply(CopilotEvent::AnswerStarted {
            id: 7,
            title: "What should I say?".into(),
            used_screen: true,
            model: "gpt-6.1-sol".into(),
            automatic: false,
            spoken: true,
        });
        assert_eq!(
            view.latest_answer().unwrap().status_label().as_deref(),
            Some("Reading your screen and the conversation")
        );
        view.apply(CopilotEvent::AnswerStatus {
            id: 7,
            status: AnswerStatus::Searching("q3 revenue".into()),
        });
        assert_eq!(
            view.latest_answer().unwrap().status_label().as_deref(),
            Some("Searching \u{201c}q3 revenue\u{201d}")
        );
        view.apply(CopilotEvent::AnswerDelta {
            id: 7,
            text: "Say ".into(),
        });
        view.apply(CopilotEvent::AnswerDelta {
            id: 7,
            text: "this.".into(),
        });
        view.apply(CopilotEvent::AnswerStatus {
            id: 7,
            status: AnswerStatus::Searching("late".into()),
        });
        let source = AnswerSource {
            title: "Example".into(),
            url: "https://www.example.com/a".into(),
        };
        view.apply(CopilotEvent::AnswerSource {
            id: 7,
            source: source.clone(),
        });
        view.apply(CopilotEvent::AnswerSource { id: 7, source });
        view.apply(CopilotEvent::AnswerStatus {
            id: 7,
            status: AnswerStatus::Done,
        });
        let answer = view.latest_answer().unwrap();
        assert_eq!(answer.body, "Say this.");
        assert_eq!(answer.sources.len(), 1);
        assert_eq!(answer.status, AnswerStatus::Done);
        assert!(!view.answer_active());
    }

    #[test]
    fn instant_drafts_stream_beside_the_researched_answer() {
        let mut view = model();
        view.apply(CopilotEvent::AnswerStarted {
            id: 3,
            title: "Q".into(),
            used_screen: false,
            model: "gpt-6-sol".into(),
            automatic: true,
            spoken: true,
        });
        view.apply(CopilotEvent::InstantDelta {
            id: 3,
            text: "Quick ".into(),
        });
        view.apply(CopilotEvent::InstantDelta {
            id: 3,
            text: "line".into(),
        });
        let answer = view.latest_answer().unwrap();
        assert_eq!(answer.instant, "Quick line");
        assert!(answer.instant_active);
        assert_eq!(answer.status, AnswerStatus::Thinking);
        view.apply(CopilotEvent::InstantFinished { id: 3 });
        assert!(!view.latest_answer().unwrap().instant_active);
    }

    #[test]
    fn transcript_lines_insert_in_time_order() {
        let mut view = model();
        for (id, at_ms) in [(1, 5_000), (2, 1_000), (3, 3_000)] {
            assert_eq!(
                view.apply(CopilotEvent::Transcript(TranscriptLine {
                    id,
                    speaker: Speaker::Them,
                    text: format!("line {id}"),
                    at_ms,
                    voice: None,
                })),
                CopilotEffect::ScrollTranscript
            );
        }
        let order: Vec<u64> = view.transcript.iter().map(|line| line.id).collect();
        assert_eq!(order, vec![2, 3, 1]);
    }

    #[test]
    fn levels_keep_a_bounded_history_and_ignore_other_sources() {
        let mut view = model();
        for _ in 0..40 {
            view.apply(CopilotEvent::Levels {
                me: 0.5,
                them: -1.0,
            });
        }
        assert_eq!(view.levels_me.len(), LEVEL_HISTORY);
        assert!(view.levels_them.iter().all(|level| *level == 0.0));
    }

    #[test]
    fn visibility_and_exit_requests_become_effects() {
        let mut view = model();
        assert_eq!(
            view.apply(CopilotEvent::ToggleVisibility),
            CopilotEffect::ToggleVisibility
        );
        assert_eq!(view.apply(CopilotEvent::FocusAsk), CopilotEffect::FocusAsk);
        assert_eq!(view.apply(CopilotEvent::Exit), CopilotEffect::Exit);
    }

    #[test]
    fn provider_changes_reset_model_suggestions_until_the_catalog_loads() {
        let mut view = model();
        let settings = CopilotSettings {
            provider: agentdictate_core::CopilotProvider::AnthropicApi,
            ..CopilotSettings::default()
        };
        view.apply(CopilotEvent::Settings(Box::new(settings)));
        assert_eq!(view.model_label(), "Claude Sonnet 5.5");
        view.apply(CopilotEvent::Models(vec![ModelChoice::new(
            "claude-sonnet-5-5",
            "Sonnet",
        )]));
        assert_eq!(view.model_label(), "Sonnet");
    }

    #[test]
    fn source_hosts_drop_scheme_path_and_www() {
        assert_eq!(source_host("https://www.example.com/a?b"), "example.com");
        assert_eq!(source_host("blog.rust-lang.org/x"), "blog.rust-lang.org");
    }
}
