use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdictate_core::{
    AnswerStatus, BrainSource, CopilotEffort, CopilotEvent, CopilotHint, CopilotProvider,
    CopilotSettings, Grounding, HintKind, INSTANT_GUIDANCE, QuickAction, READ_INSTANT_GUIDANCE,
    RewriteEngine, RewriteStyle, Speaker, WrittenChoice, answer_system_prompt, answer_user_prompt,
    call_state_context, combined_answer, detected_question_instruction, hint_instruction,
    hint_repeats, hint_system_prompt, only_listening, parse_hint, plan_context, point_instruction,
    render_transcript, researched_guidance, rewrite_instruction, split_grounding, turn_candidate,
    turn_likely_question, typed_question_instruction, written_answer_instruction, written_choice,
};

use crate::copilot::providers::{AnswerRequest, complete};
use crate::copilot::reveal::RevealGate;
use crate::copilot::stream::StreamEvent;

use super::turns::same_question;
use super::{Engine, EngineMsg};

const ANSWER_TRANSCRIPT_CHARS: usize = 24_000;

/// Connections opened when a session starts: the judge, the instant draft,
/// and the researched answer run at the same time.
const WARM_CONNECTIONS: usize = 3;

/// Longest the researched answer waits for the instant draft it continues.
const INSTANT_WAIT: Duration = Duration::from_secs(8);

const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(25);

/// Primers shorter than this are cheap to read cold; longer ones are sent
/// once at the start so the first answer reuses them.
const PRIME_MIN_CHARS: usize = 4_000;

/// How long a silent ghost pre-draft stays fresh for an instant `Ctrl+Enter`
/// reveal while `auto_answer` is off.
pub(super) const GHOST_TTL: Duration = Duration::from_secs(20);

/// Substantive non-question lines of at least this many words (such as
/// objections) are also worth a hint on billed API providers.
const GHOST_MIN_WORDS: usize = 6;

/// How much of the conversation a hint reads: what was just said matters,
/// and a short request comes back sooner.
pub(in crate::copilot) const HINT_TRANSCRIPT_CHARS: usize = 6_000;

/// A hint gets most of its time on the bar before another may replace it.
pub(in crate::copilot) const HINT_GAP: Duration = Duration::from_secs(8);

/// How many shown hints the model is reminded of.
const HINTS_REMEMBERED: usize = 40;

/// The Claude model that rewrites through the claude CLI.
const CLAUDE_REWRITE_MODEL: &str = "sonnet";

/// Claude Sonnet on the Anthropic API, used for rewrites when its key is
/// saved: it starts a line in under a second, the CLI in about five.
const CLAUDE_API_REWRITE_MODEL: &str = "claude-sonnet-5-5";

/// Answers left streaming while a newer one takes the top of the panel.
pub(super) const MAX_BACKGROUND_ANSWERS: usize = 2;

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

/// The request that asks the instant model for a hint, without its user
/// turn, and the settings to send it with. A session and the `--hints`
/// check ask the same way.
pub(in crate::copilot) fn hint_request(
    settings: &CopilotSettings,
    primer: &str,
    session_key: &str,
) -> (CopilotSettings, AnswerRequest) {
    let mut fast = settings.clone();
    fast.set_answer_model(settings.fast_model());
    let request = AnswerRequest {
        system: hint_system_prompt(settings, primer),
        user: String::new(),
        image_jpeg: None,
        model: fast.answer_model(),
        effort: CopilotEffort::None,
        web_search: false,
        max_output_tokens: 80,
        cache_key: format!("{session_key}-hint"),
    };
    (fast, request)
}

/// Whether a line from the other side is worth asking for a hint about.
pub(in crate::copilot) fn hint_candidate(text: &str) -> bool {
    turn_candidate(text) || text.split_whitespace().count() >= GHOST_MIN_WORDS
}

pub(super) struct ActiveAnswer {
    pub(super) id: u64,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) gate: Arc<RevealGate>,
}

/// A hidden instant draft pre-computed while `auto_answer` is off so pressing
/// `Ctrl+Enter` reveals a smart answer at 0 ms without waiting.
pub(super) struct GhostDraft {
    pub(super) id: u64,
    pub(super) question: String,
    pub(super) started: Instant,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) gate: Arc<RevealGate>,
    /// Signals the worker to run researched follow-up once revealed.
    pub(super) reveal_tx: Option<Sender<bool>>,
    /// Saved if the instant draft finished before the user revealed it.
    pub(super) finished: Option<(String, String)>,
    /// Set when promoted to `active_answer` so dropping does not cancel it.
    pub(super) promoted: bool,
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

pub(super) enum AnswerKind {
    Quick(QuickAction),
    Typed(String),
    Detected { question: String, automatic: bool },
}

impl Engine {
    /// Signs in and opens connections before the first question, one per
    /// lane that runs at once (judge, instant draft, researched answer), so
    /// the first answer is as quick as later ones.
    pub(super) fn warm_up(&self) {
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
    pub(super) fn prime_answer_lanes(&mut self) {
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

    pub(super) fn handle_answer_finished(&mut self, id: u64, title: String, text: String) {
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

    /// Silently pre-drafts the line behind a hint's point while `auto_answer`
    /// is off on billed API providers, so `Ctrl+Enter` reveals it at 0 ms.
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

    /// Asks the instant model whether one glance would help with what the
    /// other side just said: what a term means, a fact from the user's own
    /// material, or the point to make. Its answer is usually nothing.
    pub(super) fn consider_hint(&mut self, text: &str) {
        let text = text.trim();
        if !self.settings.hints
            || self.ending
            || !matches!(
                self.settings.provider,
                CopilotProvider::AnthropicApi | CopilotProvider::OpenaiApi
            )
            || !hint_candidate(text)
        {
            return;
        }
        if self
            .hint_asked
            .as_ref()
            .is_some_and(|(asked, at)| at.elapsed() <= GHOST_TTL && same_question(asked, text))
        {
            return;
        }
        // Only the newest thing said is worth a glance.
        if let Some(cancel) = self.hint_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.hint_seq += 1;
        let seq = self.hint_seq;
        self.hint_asked = Some((text.to_owned(), Instant::now()));
        self.hint_answered = false;
        let listening = !self.insights.situation.user_takes_part()
            || only_listening(&self.transcript, self.elapsed_ms());
        let mut transcript = render_transcript(
            &self.transcript,
            &self.roster.names(),
            HINT_TRANSCRIPT_CHARS,
        );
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
        let knowledge = self.knowledge_for(&AnswerKind::Detected {
            question: text.to_owned(),
            automatic: true,
        });
        let instruction = hint_instruction(&self.hints_shown, listening);
        let (settings, mut request) =
            hint_request(&self.settings, self.knowledge.primer(), &self.session_key);
        if self.settings.provider == CopilotProvider::AnthropicApi {
            self.last_cache_touch = Some(Instant::now());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.hint_cancel = Some(Arc::clone(&cancel));
        self.hints_in_flight += 1;
        let providers = Arc::clone(&self.services.providers);
        let brain = Arc::clone(&self.services.brain);
        let brain_settings = self.settings.clone();
        let messages = self.messages.clone();
        let question = text.to_owned();
        let failed = messages.clone();
        let spawned = std::thread::Builder::new()
            .name("copilot-hint".into())
            .spawn(move || {
                let started = Instant::now();
                // What the selected brain knows about what they just said
                // is where a fact worth a glance most often comes from. A
                // brain that cannot be read costs the hint only that: the
                // answer the user asks for is where its failure is reported.
                // Only a brain that answers in milliseconds is read for every
                // line; one reached through a command line would make the
                // hint late and start a process per line.
                let knowledge = match (brain_settings.brain_source == BrainSource::PersonalHq)
                    .then(|| brain(&brain_settings, &question))
                {
                    // Pages it found, not a note that it found none.
                    Some(Ok(context)) if !context.contains("<source ") => knowledge,
                    Some(Ok(context)) => format!("{context}\n{knowledge}"),
                    Some(Err(error)) => {
                        tracing::warn!(%error, "the brain could not be read for a hint");
                        knowledge
                    }
                    None => knowledge,
                };
                let brain_ms = started.elapsed().as_millis() as u64;
                request.user = answer_user_prompt(&transcript, &instruction, false, &knowledge);
                let hint = providers(&settings)
                    .and_then(|provider| complete(provider.as_ref(), &request, &cancel))
                    .map_err(|error| {
                        if !cancel.load(Ordering::Relaxed) {
                            tracing::warn!(%error, "copilot hint failed");
                        }
                    })
                    .ok()
                    .and_then(|reply| parse_hint(&reply));
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    brain_ms,
                    hint = hint.is_some(),
                    "copilot hint judged"
                );
                let _ = messages.send(EngineMsg::HintRead {
                    seq,
                    question,
                    hint,
                    only_listening: listening,
                });
            });
        if spawned.is_err() {
            let _ = failed.send(EngineMsg::HintRead {
                seq,
                question: String::new(),
                hint: None,
                only_listening: listening,
            });
        }
    }

    /// Shows a hint the model found worth a glance, unless the moment has
    /// passed. A point also gets its line drafted out of sight.
    pub(super) fn handle_hint_read(
        &mut self,
        seq: u64,
        question: &str,
        hint: Option<CopilotHint>,
        only_listening: bool,
    ) {
        self.hints_in_flight = self.hints_in_flight.saturating_sub(1);
        let Some(hint) = hint else {
            return;
        };
        let key = hint.key();
        if seq != self.hint_seq
            || self.ending
            || hint_repeats(&self.hints_shown, &hint)
            || (only_listening && hint.kind != HintKind::Term)
            // The user has answered, or is answering: a point would only
            // pull their eyes off what they are saying. One shows when
            // they have not started, which is when they need it.
            || ((self.hint_answered || self.me_speaking) && hint.kind == HintKind::Point)
            || self
                .last_hint_at
                .is_some_and(|at| at.elapsed() < HINT_GAP)
        {
            return;
        }
        self.hints_shown.push(key);
        if self.hints_shown.len() > HINTS_REMEMBERED {
            self.hints_shown.remove(0);
        }
        self.last_hint_at = Some(Instant::now());
        tracing::info!(kind = ?hint.kind, "copilot hint shown");
        let point = (hint.kind == HintKind::Point).then(|| hint.text.clone());
        // Hints go into the notes with the answers, so what the bar showed
        // can be checked after the call.
        let id = self.next_answer;
        self.next_answer += 1;
        let title = match (hint.kind, hint.label.is_empty()) {
            (HintKind::Term, false) => format!("Hint: {}", hint.label),
            (HintKind::Fact, _) => "Hint: a fact".to_owned(),
            _ => "Hint: the point to make".to_owned(),
        };
        self.keep_answer(id, title, hint.text.clone());
        (self.ui)(CopilotEvent::Hint(hint));
        self.hint_point = point.map(|point| (point, Instant::now()));
        if self.hint_point.is_some() {
            self.consider_ghost_turn(question);
        }
    }

    /// The point a hint put on the bar, while it is still what the line to
    /// say should make.
    fn fresh_point(&self) -> Option<&str> {
        self.hint_point
            .as_ref()
            .filter(|(_, at)| at.elapsed() <= GHOST_TTL)
            .map(|(point, _)| point.as_str())
    }

    /// The user answered on their own: a point not yet shown has been made,
    /// and the line behind one is stale.
    pub(super) fn user_answered(&mut self) {
        self.hint_answered = true;
        self.hint_point = None;
        self.drop_ghost();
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

    pub(super) fn drop_ghost(&mut self) {
        if let Some(ghost) = self.ghost.take() {
            self.discard_ghost(ghost);
        }
    }

    /// Reveals a fresh ghost pre-draft at 0 ms when `Ctrl+Enter` is pressed,
    /// or starts a fresh spoken answer when none is ready.
    pub(super) fn assist(&mut self) {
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

    pub(super) fn cancel_answer(&mut self) {
        self.drop_ghost();
        if let Some(active) = self.active_answer.take() {
            self.stop(active);
        }
    }

    pub(super) fn stop(&mut self, active: ActiveAnswer) {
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
    pub(super) fn supersede_answer(&mut self) {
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

    pub(super) fn answer(&mut self, kind: AnswerKind) {
        self.drop_ghost();
        self.answer_with(kind, false);
    }

    /// Starts an answer, shown at once or held hidden for [`RevealGate::reveal`].
    pub(super) fn answer_with(
        &mut self,
        kind: AnswerKind,
        hidden: bool,
    ) -> Option<(u64, Arc<RevealGate>)> {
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
                match self
                    .fresh_point()
                    .filter(|_| *action == QuickAction::WhatToSay)
                {
                    // The line makes the point the bar is showing.
                    Some(point) => {
                        format!("{} {}", point_instruction(point), action.instruction())
                    }
                    None => action.instruction().to_owned(),
                },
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
        // A line to say, as against something the user asked to read.
        let spoken = matches!(
            kind,
            AnswerKind::Quick(QuickAction::WhatToSay) | AnswerKind::Detected { .. }
        );
        gate.send(CopilotEvent::AnswerStarted {
            id,
            title: title.clone(),
            used_screen: use_screen,
            model: model.clone(),
            automatic,
            spoken,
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
        let call_state = if matches!(kind, AnswerKind::Typed(_)) {
            // A typed question knows the plan, but is not coached on tone:
            // its answer is read, not said.
            self.tracker.active().map(plan_context).unwrap_or_default()
        } else if matches!(
            kind,
            AnswerKind::Quick(QuickAction::WhatToSay | QuickAction::FollowUps)
                | AnswerKind::Detected { .. }
        ) {
            let state = call_state_context(&self.insights.cue, &self.checklist);
            match self.tracker.active() {
                Some(plan) if state.is_empty() => plan_context(plan),
                Some(plan) => format!("{}\n\n{state}", plan_context(plan)),
                None => state,
            }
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
        // recap, a fact-check, or a typed question is never replaced by one.
        let written = Arc::new(if spoken {
            self.knowledge.written_answers().to_vec()
        } else {
            Vec::new()
        });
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
                        user: if spoken {
                            format!(
                                "{user}\n\n{choose}{}{INSTANT_GUIDANCE}",
                                settings.mode.instant_note()
                            )
                        } else {
                            // What the user asked to read is never drafted
                            // as a line to say to the other side.
                            format!("{user}\n\n{READ_INSTANT_GUIDANCE}")
                        },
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
                        format!("{user}\n\n{}", researched_guidance(&draft, spoken))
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
    pub(super) fn rewrite(&mut self, id: u64, style: RewriteStyle, line: &str) {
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
}
