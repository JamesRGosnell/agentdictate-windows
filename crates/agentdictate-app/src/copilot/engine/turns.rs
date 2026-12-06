use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use agentdictate_core::{
    CopilotEffort, CopilotProvider, ENDED_TURN_PAUSE_MS, HeardSpan, JUDGE_TRANSCRIPT_CHARS,
    TurnContext, asked_again, judge_transcript, kept_talking, only_listening, question_pause_ms,
    render_transcript, since_user_spoke_ms, turn_candidate, turn_judge_system_prompt,
    turn_judge_user_prompt, turn_likely_question, utterance_similarity,
};

use crate::copilot::providers::{AnswerRequest, judge_turn};
use crate::copilot::reveal::RevealGate;

use super::answers::AnswerKind;
use super::{Engine, EngineMsg};

const AUTO_ANSWER_COOLDOWN: Duration = Duration::from_secs(6);

/// Judgments asked for at once where requests are billed singly: most come
/// back in about a second but one in ten takes twice that, and the first
/// to arrive decides.
pub(super) const RACED_JUDGES: usize = 2;

pub(super) const IDLE_TICK: Duration = Duration::from_millis(250);

/// Turns still waiting this long, for example while sound keeps playing, are
/// dropped as stale.
const TURN_EXPIRY: Duration = Duration::from_secs(8);

/// Longest the fast model's judgment is awaited before deciding from the
/// wording alone.
pub(super) const TURN_VERDICT_WAIT: Duration = Duration::from_secs(3);

/// Longest a line worded like a question waits for the judgment when the
/// user is talking with one person. The judge mostly catches questions put
/// to someone else, which such a call rarely has, and it can take seconds.
const ONE_ON_ONE_VERDICT_WAIT: Duration = Duration::from_millis(1_500);

/// The user spoke this recently, so they are in the conversation.
const ONE_ON_ONE_RECENT_MS: u64 = 120_000;

/// Whether a final line asks what was judged from its partial words.
pub(super) fn same_question(partial: &str, line: &str) -> bool {
    let partial = partial.trim();
    // A line that goes on past the question asks something more.
    line.trim_end().ends_with(partial) || utterance_similarity(partial, line) >= 0.7
}

/// A line from the other side that may call for the user to respond.
pub(super) struct PendingTurn {
    pub(super) id: u64,
    pub(super) text: String,
    pub(super) end_ms: u64,
    /// The other side's voice that spoke the line, when told apart.
    pub(super) voice: Option<u8>,
    pub(super) verdict: Option<bool>,
    /// Worded like a question, so an answer is drafted before the verdict.
    pub(super) likely: bool,
    pub(super) draft: Option<Draft>,
    pub(super) heard: Instant,
    /// Started from words still being heard; waits for the line to be
    /// final before it can be shown, and is redone if the line changed.
    pub(super) awaiting_final: bool,
    /// The transcription service judged the turn complete from its words.
    pub(super) ended: bool,
}

impl PendingTurn {
    /// Quiet the other side must keep before the answer shows.
    pub(super) fn pause_ms(&self) -> u64 {
        if self.ended {
            ENDED_TURN_PAUSE_MS
        } else {
            question_pause_ms(&self.text)
        }
    }
}

/// An answer drafted ahead of the verdict, hidden until confirmed.
pub(super) struct Draft {
    pub(super) id: u64,
    pub(super) gate: Arc<RevealGate>,
    /// Title and text, when the draft finished while still hidden.
    pub(super) finished: Option<(String, String)>,
}

impl Engine {
    /// Judges whether a line from the other side calls for the user to
    /// respond. A line worded like a question gets its answer drafted at once,
    /// hidden until the judgment and a pause confirm it, so confirming adds no
    /// delay; other lines are answered once the judge asks for it.
    pub(super) fn consider_turn(&mut self, text: String, end_ms: u64, voice: Option<u8>) {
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
    pub(super) fn consider_partial_turn(&mut self, text: &str) {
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
    pub(super) fn consider_ended_turn(&mut self, text: &str) {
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
    pub(super) fn judges(&self) -> usize {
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
    pub(super) fn next_wait(&self) -> Duration {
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
    pub(super) fn evaluate_turn(&mut self) {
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
    pub(super) fn draft_confirmed_turn(&mut self) {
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
    pub(super) fn since_me_spoke_ms(&self) -> Option<u64> {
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
    pub(super) fn drop_turn(&mut self) {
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
    pub(super) fn may_auto_answer(&self, question: &str) -> bool {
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
}
