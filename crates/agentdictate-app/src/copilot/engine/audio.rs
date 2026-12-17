use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdictate_core::{CopilotEvent, Speaker, TranscriptLine, is_echo_of, utterance_similarity};

use crate::copilot::journal::{self, Entry};
use crate::copilot::live::{LiveCommand, LiveEvent, LiveStream};
use crate::copilot::vad::{Utterance, wav_bytes};
use crate::copilot::voices::voice_print;

use super::{AudioMsg, Engine, EngineMsg};

const TRANSCRIPTION_WORKERS: usize = 3;

/// Provisional utterances whose early transcripts are kept at once; a few
/// cover two playback devices carrying the same call.
const MAX_EARLY_TRANSCRIPTS: usize = 4;

const ECHO_WAIT: Duration = Duration::from_secs(4);

/// Longest a microphone line waits for the other side to finish speaking;
/// covers the longest system-audio utterance (18 s) plus its transcription.
const ECHO_WAIT_WHILE_SPEAKING: Duration = Duration::from_secs(30);

/// System-audio speech within this much of a microphone line can be its
/// source. Echo is heard while they speak, so this only absorbs timing drift
/// between the two captures; a reply that starts after they finish is kept.
const ECHO_WINDOW_MS: u64 = 500;

/// How long the user talks with nothing heard from the other side before
/// the bar says so.
pub(super) const DEAF_AFTER: Duration = Duration::from_secs(90);

const DEAF_MIN_MY_LINES: usize = 3;

/// The user spoke this recently, so they are still talking.
const STILL_TALKING: Duration = Duration::from_secs(20);

/// A level from the other side's audio at or above this (about -48 dBFS)
/// is sound, even if not speech; below it is the near silence of audio
/// that no longer reaches the copilot.
const THEM_SOUND_LEVEL: f32 = 0.15;

/// A line from the other side transcribed this long after it was said is
/// not judged or answered.
const LATE_LINE: Duration = Duration::from_secs(20);

pub(super) const HEARING_PROBLEM: &str = "Can't hear the other side. Check that the call plays through your default speakers or headset.";

pub(super) const HEARING_LOST_PROBLEM: &str = "Can't hear the other side any more. Check that the call still plays through your default speakers or headset.";

pub(super) struct TranscriptionJob {
    pub(super) speaker: Speaker,
    pub(super) start_ms: u64,
    pub(super) end_ms: u64,
    pub(super) wav: Vec<u8>,
    /// Set for a provisional utterance, whose transcript is used only if
    /// the utterance ends as it stood.
    pub(super) early: Option<u64>,
    pub(super) queued_at: Instant,
}

/// Fewer new samples than this (100 ms) are not committed on their own:
/// the service needs at least that much audio to transcribe.
const MIN_COMMIT_SAMPLES: usize = 1_600;

/// After a stream fails, its side uploads speech for this long before
/// streaming is tried again.
const LIVE_RETRY_AFTER: Duration = Duration::from_secs(120);

/// One side's streaming transcription.
#[derive(Default)]
pub(super) struct LiveLane {
    pub(super) stream: Option<LiveStream>,
    /// The stream failed; this side is transcribed by upload until then.
    pub(super) failed_until: Option<Instant>,
    /// The utterance being streamed, by its first sample.
    pub(super) utterance: Option<u64>,
    /// Samples of that utterance appended, and of those, committed.
    pub(super) appended: usize,
    pub(super) committed: usize,
    /// Commits of that utterance, in order.
    pub(super) tags: Vec<u64>,
    /// Finished text by commit.
    pub(super) texts: HashMap<u64, String>,
    /// Transcriptions waiting on commits, kept whole so a failed stream can
    /// hand them to the upload path.
    pub(super) waiting: Vec<LiveWaiting>,
    /// Text heard so far of speech not yet transcribed in full.
    pub(super) partial: String,
}

pub(super) struct LiveWaiting {
    pub(super) job: TranscriptionJob,
    pub(super) tags: Vec<u64>,
}

impl LiveLane {
    pub(super) fn failed(&self) -> bool {
        self.failed_until
            .is_some_and(|until| Instant::now() < until)
    }
}

pub(super) const fn lane_index(speaker: Speaker) -> usize {
    match speaker {
        Speaker::Me => 0,
        Speaker::Them => 1,
    }
}

/// A provisional utterance being transcribed ahead of its end.
pub(super) struct EarlyTranscript {
    pub(super) id: u64,
    pub(super) speaker: Speaker,
    pub(super) start_sample: u64,
    pub(super) samples: usize,
    pub(super) text: Option<Result<String, String>>,
    /// The finished utterance's times, once it turned out to be this one.
    pub(super) adopted: Option<(u64, u64)>,
}

pub(super) struct ThemSpan {
    pub(super) start_ms: u64,
    pub(super) end_ms: u64,
    pub(super) text: Option<String>,
    /// The other side's voice that spoke, when told apart.
    pub(super) voice: Option<u8>,
}

pub(super) struct PendingMine {
    pub(super) line: TranscriptLine,
    pub(super) end_ms: u64,
    pub(super) deadline: Instant,
}

/// Speech models sometimes invent stock phrases from noise or silence.
pub(super) fn is_noise_transcript(text: &str, duration_ms: u64) -> bool {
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

impl Engine {
    pub(super) fn start_transcription_workers(&mut self) {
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

    pub(super) fn handle_audio(&mut self, message: AudioMsg) {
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
                self.last_speech = Instant::now();
                if speaker == Speaker::Me {
                    self.me_speaking = active;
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
    pub(super) fn handle_early_transcribed(&mut self, id: u64, text: Result<String, String>) {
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

    pub(super) fn queue_utterance(&mut self, speaker: Speaker, utterance: Utterance) {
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
    pub(super) fn stream_speech(&mut self, speaker: Speaker, start_sample: u64, samples: Vec<i16>) {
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

    pub(super) fn handle_live(&mut self, speaker: Speaker, event: LiveEvent) {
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
    pub(super) fn unfinished_words(&self, speaker: Speaker) -> String {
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

    pub(super) fn handle_transcribed(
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
                    self.consider_hint(&text);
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
    pub(super) fn resolve_pending_mine(&mut self, force: bool) {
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

    pub(super) fn publish(&mut self, line: TranscriptLine) {
        self.insert_line(&line);
        match line.speaker {
            Speaker::Them => self.translate(&line),
            Speaker::Me => {
                // Once the user speaks a substantive reply on their own, the
                // point to make and the line drafted behind it are stale.
                if line.text.split_whitespace().count() >= 4 {
                    self.user_answered();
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

    /// Says so on the bar when the user has been talking for a while and
    /// nothing has been heard from the other side: the call's sound is
    /// probably going somewhere the copilot does not listen.
    /// The same once the other side has gone silent for that long while
    /// the user kept talking: the call's sound has moved somewhere else.
    pub(super) fn check_hearing(&mut self) {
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
}
