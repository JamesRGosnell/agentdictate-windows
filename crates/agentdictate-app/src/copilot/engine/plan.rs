//! Following the meeting the user prepared: which questions the
//! conversation has answered, and when to bring up the next one.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use agentdictate_core::{
    CopilotEffort, CopilotEvent, CopilotMode, MeetingPlan, PlanReading, PlanSuggestion, Speaker,
    parse_plan_reading, plan_track_system_prompt, plan_track_user_prompt, render_transcript,
    utterance_similarity,
};

use crate::copilot::plan;
use crate::copilot::providers::{AnswerRequest, complete};

use super::{Engine, EngineMsg};

/// How much of the conversation each reading sees. What was learned earlier
/// is carried by the plan itself.
const TRANSCRIPT_CHARS: usize = 9_000;

/// Least time between two readings of the conversation, and while it is
/// about something other than the plan.
const READ_GAP: Duration = Duration::from_secs(6);
const UNRELATED_READ_GAP: Duration = Duration::from_secs(60);

/// New words that make another reading worthwhile.
const READ_MIN_WORDS: usize = 5;

/// A reading out this long is given up on and asked again.
const READ_GIVE_UP: Duration = Duration::from_secs(20);

/// Quiet needed on both sides before a question is put on the bar.
pub(super) const PROMPT_QUIET: Duration = Duration::from_millis(1_200);

/// A suggestion that found no pause in this long no longer fits the moment.
const SUGGESTION_TTL: Duration = Duration::from_secs(12);

/// Least time between two questions put on the bar.
const PROMPT_GAP: Duration = Duration::from_secs(20);

/// The same line is not brought up again within this long.
const REPEAT_GAP: Duration = Duration::from_secs(150);

/// Words said since a suggestion that still leave it fitting: a short
/// "right, okay" does not change the subject.
const STILL_FITS_WORDS: usize = 5;

/// Lines already suggested that the model is reminded of.
const REMEMBERED: usize = 6;

/// The prepared meeting as this session follows it.
#[derive(Default)]
pub(super) struct PlanTracker {
    pub(super) plan: Option<MeetingPlan>,
    /// Whether the conversation is the meeting prepared for, once known.
    pub(super) fits: Option<bool>,
    /// The meeting type the user had saved, while the plan's is in use.
    pub(super) saved_mode: Option<CopilotMode>,
    /// The reading in flight, by number, and the words said when it was asked.
    reading: Option<(u64, usize)>,
    next_reading: u64,
    read_at: Option<Instant>,
    words_read: usize,
    /// What to say next, the words said when it was judged, and when.
    suggestion: Option<(PlanSuggestion, usize, Instant)>,
    pub(super) suggested: Vec<(String, Instant)>,
    pub(super) prompted_at: Option<Instant>,
}

impl PlanTracker {
    /// The plan, unless the conversation is clearly about something else.
    pub(super) fn active(&self) -> Option<&MeetingPlan> {
        self.plan.as_ref().filter(|_| self.fits != Some(false))
    }

    #[cfg(test)]
    pub(super) fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// As if the last reading and prompt were long enough ago.
    #[cfg(test)]
    pub(super) fn forget_timing(&mut self) {
        self.read_at = None;
        self.prompted_at = None;
    }
}

impl Engine {
    /// Reads the plan the user prepared, at the start and whenever the main
    /// window changes it.
    pub(super) fn load_plan(&mut self) {
        let saved = plan::load(&self.plan_path())
            .filter(|plan| plan.is_current(chrono::Utc::now().timestamp()));
        let known = self.tracker.plan.as_ref().map(|plan| plan.id.as_str());
        if saved.as_ref().map(|plan| plan.id.as_str()) == known {
            return;
        }
        tracing::info!(
            questions = saved.as_ref().map_or(0, |plan| plan.questions.len()),
            "meeting plan loaded"
        );
        self.leave_plan_mode();
        self.tracker = PlanTracker {
            plan: saved,
            next_reading: self.tracker.next_reading,
            ..PlanTracker::default()
        };
        self.rebuild_checklist();
        self.publish_plan();
    }

    fn plan_path(&self) -> std::path::PathBuf {
        plan::plan_path(&self.services.settings_path)
    }

    fn publish_plan(&self) {
        (self.ui)(CopilotEvent::Plan(
            self.tracker.active().cloned().map(Box::new),
        ));
    }

    /// Records progress, unless the main window has since replaced or
    /// cleared the plan.
    fn save_plan(&mut self) {
        let path = self.plan_path();
        let Some(plan) = &mut self.tracker.plan else {
            return;
        };
        if plan::load(&path).is_none_or(|saved| saved.id != plan.id) {
            return;
        }
        plan.used_at = Some(chrono::Utc::now().timestamp());
        if let Err(error) = plan::save(&path, plan) {
            tracing::warn!(%error, "the meeting plan's progress could not be saved");
        }
    }

    /// The user ticked or unticked a question.
    pub(super) fn tick_planned(&mut self, index: usize, done: bool) {
        if self
            .tracker
            .plan
            .as_mut()
            .is_some_and(|plan| plan.tick(index, done))
        {
            self.tracker.suggestion = None;
            self.save_plan();
            self.publish_plan();
        }
    }

    /// The user picked a question to ask now.
    pub(super) fn ask_planned(&mut self, index: usize) {
        let Some((follow_up, line)) = self
            .tracker
            .plan
            .as_ref()
            .and_then(|plan| plan.questions.get(index))
            .map(|question| (question.line() != question.ask, question.line().to_owned()))
        else {
            return;
        };
        self.prompt_planned(
            PlanSuggestion {
                index,
                follow_up,
                line,
            },
            true,
        );
    }

    fn words_said(&self) -> usize {
        self.transcript
            .iter()
            .map(|line| line.text.split_whitespace().count())
            .sum()
    }

    /// Asks where the questions stand once someone has paused with
    /// something new said.
    pub(super) fn maybe_read_plan(&mut self) {
        if self.ending || self.paused || self.them_speaking {
            return;
        }
        let Some(plan) = self.tracker.plan.as_ref() else {
            return;
        };
        if plan.all_answered() {
            return;
        }
        if self.tracker.reading.is_some() {
            if self
                .tracker
                .read_at
                .is_some_and(|at| at.elapsed() < READ_GIVE_UP)
            {
                return;
            }
            tracing::warn!("a reading of the meeting plan never finished; asking again");
            self.tracker.reading = None;
        }
        let gap = if self.tracker.fits == Some(false) {
            UNRELATED_READ_GAP
        } else {
            READ_GAP
        };
        let words = self.words_said();
        if self.transcript.len() < 2
            || words < self.tracker.words_read + READ_MIN_WORDS
            || self.tracker.read_at.is_some_and(|at| at.elapsed() < gap)
        {
            return;
        }
        let suggested: Vec<(String, u64)> = self
            .tracker
            .suggested
            .iter()
            .rev()
            .take(REMEMBERED)
            .rev()
            .map(|(line, at)| (line.clone(), at.elapsed().as_secs()))
            .collect();
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.fast_model());
        let request = AnswerRequest {
            system: plan_track_system_prompt().to_owned(),
            user: plan_track_user_prompt(
                plan,
                &suggested,
                self.elapsed_ms(),
                &render_transcript(&self.transcript, &self.roster.names(), TRANSCRIPT_CHARS),
            ),
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 1_200,
            cache_key: format!("{}-plan", self.session_key),
        };
        self.tracker.next_reading += 1;
        let id = self.tracker.next_reading;
        self.tracker.reading = Some((id, words));
        self.tracker.read_at = Some(Instant::now());
        self.tracker.words_read = words;
        let plan = plan.clone();
        let providers = Arc::clone(&self.services.providers);
        let messages = self.messages.clone();
        let spawned = std::thread::Builder::new()
            .name("copilot-plan".into())
            .spawn(move || {
                let started = Instant::now();
                let cancel = AtomicBool::new(false);
                let reading = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                    .map_err(|error| tracing::warn!(%error, "reading the meeting plan failed"))
                    .ok()
                    .and_then(|reply| parse_plan_reading(&reply, &plan));
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    fits = ?reading.as_ref().and_then(|reading| reading.fits),
                    suggests = reading.as_ref().is_some_and(|reading| reading.next.is_some()),
                    "meeting plan read"
                );
                let _ = messages.send(EngineMsg::PlanRead {
                    id,
                    plan: plan.id,
                    reading,
                });
            });
        if spawned.is_err() {
            self.tracker.reading = None;
        }
    }

    pub(super) fn handle_plan_read(&mut self, id: u64, of: &str, reading: Option<PlanReading>) {
        let Some((_, words)) = self.tracker.reading.take_if(|(reading, _)| *reading == id) else {
            return;
        };
        let (Some(reading), Some(plan)) = (
            reading,
            self.tracker.plan.as_mut().filter(|plan| plan.id == of),
        ) else {
            return;
        };
        let was_answered = plan.all_answered();
        // Once it is the meeting prepared for, small talk does not undo it.
        let fits = match (self.tracker.fits, reading.fits) {
            (Some(true), _) => Some(true),
            (known, None) => known,
            (_, judged) => judged,
        };
        let progressed = fits == Some(true) && plan.apply(&reading.updates);
        let finished = !was_answered && plan.all_answered();
        let changed_fit = self.tracker.fits != fits;
        self.tracker.fits = fits;
        if changed_fit {
            tracing::info!(?fits, "whether this is the meeting prepared for");
            if fits == Some(true) {
                self.use_plan_mode();
            }
            self.rebuild_checklist();
        }
        if progressed {
            self.save_plan();
        }
        if progressed || changed_fit {
            self.publish_plan();
        }
        if finished {
            (self.ui)(CopilotEvent::Notice(
                "All your questions are answered".into(),
            ));
        }
        self.tracker.suggestion = reading
            .next
            .filter(|_| fits == Some(true))
            .map(|next| (next, words, Instant::now()));
        self.maybe_prompt_plan();
    }

    /// Puts the suggested line on the bar once both sides are quiet and
    /// nothing has been said that overtakes it.
    pub(super) fn maybe_prompt_plan(&mut self) {
        let Some((suggestion, words, at)) = &self.tracker.suggestion else {
            return;
        };
        let asked_already = self
            .transcript
            .last()
            .is_some_and(|line| line.speaker == Speaker::Me && line.text.contains('?'));
        let repeated = self.tracker.suggested.iter().any(|(line, at)| {
            at.elapsed() < REPEAT_GAP && utterance_similarity(line, &suggestion.line) >= 0.6
        });
        if at.elapsed() >= SUGGESTION_TTL
            || self.ending
            || asked_already
            || repeated
            || self.words_said() > words + STILL_FITS_WORDS
        {
            self.tracker.suggestion = None;
            return;
        }
        let talking = self.them_speaking
            || self.me_speaking
            || self.last_speech.elapsed() < PROMPT_QUIET
            || !self.unfinished_words(Speaker::Them).is_empty();
        let busy = self.active_answer.is_some() || self.pending_turn.is_some() || self.paused;
        let recent = self
            .tracker
            .prompted_at
            .is_some_and(|at| at.elapsed() < PROMPT_GAP);
        if talking || busy || recent {
            return;
        }
        if let Some((suggestion, _, _)) = self.tracker.suggestion.take() {
            self.prompt_planned(suggestion, false);
        }
    }

    fn prompt_planned(&mut self, suggestion: PlanSuggestion, requested: bool) {
        let Some(question) = self
            .tracker
            .plan
            .as_ref()
            .and_then(|plan| plan.questions.get(suggestion.index))
        else {
            return;
        };
        let label = question.label.clone();
        let id = self.next_answer;
        self.next_answer += 1;
        tracing::info!(
            question = suggestion.index + 1,
            follow_up = suggestion.follow_up,
            requested,
            "prompting a prepared question"
        );
        self.tracker.suggestion = None;
        self.tracker.prompted_at = Some(Instant::now());
        self.tracker
            .suggested
            .push((suggestion.line.clone(), Instant::now()));
        (self.ui)(CopilotEvent::PlanPrompt {
            id,
            label,
            follow_up: suggestion.follow_up,
            line: suggestion.line,
            requested,
        });
    }

    /// Switches to the plan's meeting type for this meeting only: someone
    /// who mostly sells should not be coached to sell to their vendor.
    fn use_plan_mode(&mut self) {
        let Some(kind) = self
            .tracker
            .plan
            .as_ref()
            .map(|plan| plan.kind)
            .filter(|kind| *kind != self.settings.mode)
        else {
            return;
        };
        tracing::info!(?kind, "using the meeting type prepared for");
        self.tracker.saved_mode = Some(self.settings.mode);
        self.settings.mode = kind;
        self.settle_mode();
    }

    fn leave_plan_mode(&mut self) {
        if let Some(saved) = self.tracker.saved_mode.take() {
            self.settings.mode = saved;
            self.settle_mode();
        }
    }

    fn settle_mode(&mut self) {
        (self.ui)(CopilotEvent::Settings(Box::new(self.settings.clone())));
        self.drop_ghost();
        self.prime_answer_lanes();
    }
}
