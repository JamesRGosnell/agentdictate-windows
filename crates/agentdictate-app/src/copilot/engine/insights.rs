use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use agentdictate_core::{
    AlertKind, CallView, ChecklistItem, CopilotAlert, CopilotEffort, CopilotEvent, CopilotInsights,
    CopilotMode, CopilotProvider, SpeakerLabels, TranscriptLine, answer_system_prompt,
    call_view_system_prompt, call_view_user_prompt, insights_system_prompt,
    insights_user_prompt_with, language_name, meeting_checklist, mentions_name, only_listening,
    parse_call_view, parse_insights, parse_self_check, parse_translation, render_transcript,
    self_check_system_prompt, self_check_user_prompt, states_a_figure, translation_system_prompt,
    utterance_similarity,
};

use crate::copilot::journal::Entry;
use crate::copilot::names::Clue;
use crate::copilot::providers::{AnswerRequest, complete};

use super::{CallShot, Engine, EngineMsg};

const INSIGHTS_TRANSCRIPT_CHARS: usize = 8_000;

const INSIGHTS_INTERVAL: Duration = Duration::from_secs(20);

/// New transcript lines required before insights are refreshed.
const INSIGHTS_MIN_NEW_LINES: usize = 2;

/// How long the other side must have been speaking before the meeting
/// window is read for who it shows speaking: apps highlight the speaker
/// after a moment.
pub(super) const LOOK_AFTER: Duration = Duration::from_millis(1_200);

/// Least time between two captures of the meeting window.
const LOOK_INTERVAL: Duration = Duration::from_secs(4);

/// Meeting-window readings per session, so a call nobody can be named in
/// costs little.
const MAX_WINDOW_READINGS: usize = 40;

/// Readings in a row without a call in view before the window is left alone
/// for [`LOOK_PAUSE`].
pub(super) const MISSES_BEFORE_PAUSE: u8 = 3;

const LOOK_PAUSE: Duration = Duration::from_secs(180);

/// Captures not matched to a voice within this time are dropped.
const SHOT_TTL: Duration = Duration::from_secs(30);

/// Slack when matching a capture to the speech it was taken during.
const SHOT_SLACK_MS: u64 = 300;

/// Keep Anthropic's 5-minute ephemeral prompt cache warm during active calls.
pub(super) const ANTHROPIC_CACHE_KEEPALIVE: Duration = Duration::from_secs(260);

/// Only send cache keep-warm pings while someone spoke this recently.
const CACHE_KEEPALIVE_ACTIVE_CALL: Duration = Duration::from_secs(5 * 60);

/// Names seen in the meeting window kept for the user to pick from.
const MAX_SEEN_NAMES: usize = 16;

/// An insights request out this long is given up on and asked again.
pub(super) const INSIGHTS_GIVE_UP: Duration = Duration::from_secs(60);

/// Insights failures in a row before the bar says so.
const INSIGHTS_FAILURES_SHOWN: u8 = 3;

/// The least time between two alerts that the user was mentioned.
const MENTION_COOLDOWN: Duration = Duration::from_secs(30);

/// How much conversation a mention alert shows before the mention.
const MENTION_CONTEXT_MS: u64 = 30_000;

/// The least time between two checks of the user's own statements.
const SELF_CHECK_GAP: Duration = Duration::from_secs(8);

/// Reading names from the meeting app's window while the other side speaks.
#[derive(Default)]
pub(super) struct WindowLooks {
    /// When the other side's current speech began.
    pub(super) speech_started: Option<Instant>,
    /// The current speech was captured already.
    pub(super) captured: bool,
    /// A capture or reading is under way.
    pub(super) busy: bool,
    pub(super) last_capture: Option<Instant>,
    /// Captures waiting for the voice that was speaking.
    pub(super) shots: Vec<(u64, Instant, CallShot)>,
    pub(super) readings: usize,
    pub(super) misses: u8,
    pub(super) resume_at: Option<Instant>,
}

impl Engine {
    /// Alerts the user when the other side says their name while they are
    /// only listening, with what was said just before.
    pub(super) fn alert_if_mentioned(&mut self, text: &str, at_ms: u64) {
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

    /// Translates one of the other side's lines when the user asked for it.
    pub(super) fn translate(&self, line: &TranscriptLine) {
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
    pub(super) fn check_my_statement(&mut self, line: &str) {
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

    /// The checklist for this meeting's type and goal, keeping what is
    /// already ticked.
    pub(super) fn rebuild_checklist(&mut self) {
        let done: HashSet<String> = self
            .checklist
            .iter()
            .filter(|item| item.done)
            .map(|item| item.label.clone())
            .collect();
        // The user's own questions take the place of the type's checklist.
        let mode = if self.tracker.active().is_some() {
            CopilotMode::General
        } else {
            self.settings.mode
        };
        self.checklist = meeting_checklist(mode, &self.settings.meeting_goal)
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
    pub(super) fn read_calendar(&self) {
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
                    Ok(feed) => crate::copilot::calendar::current_event(&feed, chrono::Utc::now()),
                    Err(error) => {
                        tracing::warn!(%error, "the calendar could not be read");
                        None
                    }
                };
                let _ = messages.send(EngineMsg::Calendar(event));
            });
    }

    pub(super) fn handle_calendar(
        &mut self,
        event: Option<crate::copilot::calendar::CalendarEvent>,
    ) {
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
    pub(super) fn people(&self) -> Vec<String> {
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
    pub(super) fn maybe_brief(&mut self) {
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
                let brief = crate::copilot::people::brief(&folder, &people);
                let _ = messages.send(EngineMsg::BriefReady(brief));
            });
    }

    /// Keeps Anthropic's 5-minute ephemeral prompt cache hot during active calls
    /// so questions after quiet stretches hit cached TTFT.
    pub(super) fn maybe_keep_cache_warm(&mut self) {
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

    pub(super) fn publish_speakers(&self) {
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
    pub(super) fn maybe_look_at_window(&mut self) {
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
    pub(super) fn match_shots(&mut self) {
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

    pub(super) fn handle_window_read(&mut self, voice: u8, view: Result<Option<CallView>, String>) {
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

    pub(super) fn maybe_request_insights(&mut self) {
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

    pub(super) fn handle_insights(
        &mut self,
        id: u64,
        result: Result<Option<CopilotInsights>, String>,
    ) {
        if id != self.insights_request || !self.insights_in_flight {
            tracing::info!("ignored insights from a request given up on");
            return;
        }
        self.apply_insights(result);
    }

    pub(super) fn apply_insights(&mut self, result: Result<Option<CopilotInsights>, String>) {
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
}
