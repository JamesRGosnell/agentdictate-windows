use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use agentdictate_core::{
    CopilotAction, CopilotEffort, CopilotEvent, EmailDraft, MeetingPlan, NotesExtras, Scorecard,
    SpeakerLabels, meeting_notes_with, notes_prompt, parse_meeting_notes, plan_notes_instruction,
    render_transcript, split_follow_up,
};

use crate::copilot::journal;
use crate::copilot::providers::{AnswerRequest, DOCUMENT_MAX_TOKENS, complete_document};

use super::{AudioMsg, Engine, EngineMsg};

/// How long the wrap-up stays open when the user leaves it alone.
const WRAP_UP_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Longest the notes' summary is waited for, a second attempt included. The
/// transcript is already saved by then, and a service that goes quiet is
/// given up on sooner.
const NOTES_WAIT: Duration = Duration::from_secs(120);

/// How long the notes-ready bar stays after the user ended the meeting.
pub(super) const NOTES_READY_WAIT: Duration = Duration::from_secs(25);

impl Engine {
    /// Ends the session: drains audio and transcription, then writes notes.
    /// When the user ended it, the bar is already gone, so the notes are
    /// written out of sight and land on the Meetings page; a session that
    /// ended on its own shows the wrap-up instead.
    pub(super) fn finish(mut self, incoming: &Receiver<EngineMsg>, user_ended: bool) {
        self.ending = true;
        self.cancel_answer();
        for answer in std::mem::take(&mut self.background) {
            self.stop(answer);
        }
        self.stop_audio();
        // The goal was for this meeting only.
        if !self.settings.meeting_goal.trim().is_empty() {
            let mut settings = self.settings.clone();
            settings.meeting_goal.clear();
            self.update_settings(settings);
        }
        // A new session may start from here on, while this one finishes;
        // the settings are saved first so it reads them as left.
        if let Some(release) = self.on_stop_listening.take() {
            release();
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut close_requested = false;
        loop {
            // Flushed utterances arrive as audio messages; transcripts follow.
            match incoming.recv_timeout(Duration::from_millis(100)) {
                // The last stretch of speech is streamed so its utterance can
                // be committed rather than uploaded again.
                Ok(EngineMsg::Audio(AudioMsg::Speech {
                    speaker,
                    start_sample,
                    samples,
                })) => self.stream_speech(speaker, start_sample, samples),
                Ok(EngineMsg::Audio(AudioMsg::Utterance { speaker, utterance })) => {
                    self.queue_utterance(speaker, utterance);
                }
                Ok(EngineMsg::Transcribed {
                    speaker,
                    start_ms,
                    end_ms,
                    text,
                }) => self.handle_transcribed(speaker, start_ms, end_ms, text),
                Ok(EngineMsg::EarlyTranscribed { id, text }) => {
                    self.handle_early_transcribed(id, text);
                }
                Ok(EngineMsg::Live { speaker, event }) => self.handle_live(speaker, event),
                Ok(EngineMsg::AnswerFinished { id, title, text }) => {
                    self.handle_answer_finished(id, title, text);
                }
                // Ending again while notes are written skips the wrap-up.
                Ok(EngineMsg::Action(CopilotAction::End)) => close_requested = true,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.in_flight.load(Ordering::Acquire) == 0 || Instant::now() >= deadline {
                break;
            }
        }
        self.resolve_pending_mine(true);
        drop(self.jobs.take());
        if !self.settings.save_notes || self.transcript.is_empty() {
            self.journal.remove();
            (self.ui)(CopilotEvent::Exit);
            return;
        }
        if !user_ended {
            (self.ui)(CopilotEvent::Ending);
        }
        // The notes are saved before the summary is asked for, which can
        // take a minute: closing the copilot meanwhile loses nothing.
        let saved = self.save_notes(None);
        // The finished meeting opens on the Meetings page at once, with its
        // transcript. Its summary and email follow onto that page when they
        // are written, so nothing appears over the user's work a minute
        // after they hung up. A marker beside the notes says they are on
        // their way.
        let marker = saved
            .as_ref()
            .ok()
            .filter(|_| !close_requested)
            .map(|path| crate::meetings::summary_marker(path));
        let opened = match (&saved, &marker) {
            (Ok(path), Some(marker)) => {
                let _ = std::fs::write(marker, b"");
                path.file_name().is_some_and(|name| {
                    self.services.platform.open_meeting(&name.to_string_lossy())
                })
            }
            _ => false,
        };
        if opened {
            (self.ui)(CopilotEvent::NotesOpened);
        }
        let summary = self.summarize();
        let saved = if summary.is_some() || saved.is_err() {
            self.save_notes(summary.as_deref())
        } else {
            saved
        };
        if let Some(marker) = &marker {
            let _ = std::fs::remove_file(marker);
        }
        match saved {
            Ok(path) => {
                tracing::info!(path = %path.display(), summary = summary.is_some(), "meeting notes saved");
                let (summary, follow_up) = summary
                    .as_deref()
                    .map(split_follow_up)
                    .map_or((None, None), |(notes, email)| {
                        ((!notes.is_empty()).then_some(notes), email)
                    });
                self.follow_up_email = follow_up
                    .as_deref()
                    .map(|email| EmailDraft::from_follow_up(email, &self.notes_title()));
                self.send_webhook(&path, summary.as_deref(), follow_up.as_deref());
                // On the Meetings page its notes, its email, and sending it
                // on are one click away.
                if opened {
                    self.notes_path = Some(path);
                } else {
                    // Where that page cannot be opened, a meeting ended by
                    // hand closes at once and its notes are announced on a
                    // small bar that goes away by itself.
                    (self.ui)(CopilotEvent::NotesSaved {
                        path: path.to_string_lossy().into_owned(),
                        summary,
                        follow_up,
                        quiet: user_ended,
                    });
                    self.notes_path = Some(path);
                    if !close_requested {
                        self.wrap_up(incoming, user_ended);
                    }
                }
            }
            Err(error) => tracing::error!(%error, "could not save meeting notes"),
        }
        (self.ui)(CopilotEvent::Exit);
        // The process ends with this: a meeting on its way out goes first.
        if let Some(sending) = self.sending.take() {
            let _ = sending.join();
        }
    }

    /// Sends the saved meeting to Leadlord HQ, once at a time.
    pub(super) fn send_to_leadlord(&mut self) {
        if self
            .sending
            .as_ref()
            .is_some_and(|sending| !sending.is_finished())
        {
            return;
        }
        let Some(path) = &self.notes_path else {
            return;
        };
        let (Some(id), Ok(markdown)) = (
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            std::fs::read_to_string(path),
        ) else {
            (self.ui)(CopilotEvent::Notice("The notes could not be read".into()));
            return;
        };
        (self.ui)(CopilotEvent::Notice("Sending to Leadlord\u{2026}".into()));
        let send = Arc::clone(&self.services.leadlord);
        let settings = self.settings.clone();
        let ui = Arc::clone(&self.ui);
        self.sending = std::thread::Builder::new()
            .name("copilot-leadlord".into())
            .spawn(move || {
                let result = send(&settings, &id, &parse_meeting_notes(&markdown));
                ui(CopilotEvent::Notice(match result {
                    Ok(()) => "Sent to Leadlord. Its recap follows in HQ".into(),
                    Err(error) => error,
                }));
            })
            .ok();
    }

    /// Keeps the wrap-up open for copying the follow-up and opening the
    /// notes, until the user is done with it.
    fn wrap_up(&mut self, incoming: &Receiver<EngineMsg>, quiet: bool) {
        // The notes-ready bar leaves on its own unless the user uses it.
        let mut deadline = Instant::now()
            + if quiet {
                self.notes_ready_wait
            } else {
                WRAP_UP_TIMEOUT
            };
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match incoming.recv_timeout(left) {
                Ok(EngineMsg::Action(CopilotAction::End)) => return,
                Ok(EngineMsg::Action(
                    action @ (CopilotAction::CopyText(_)
                    | CopilotAction::DraftEmail
                    | CopilotAction::SendToLeadlord
                    | CopilotAction::OpenNotes
                    | CopilotAction::OpenNotesFolder
                    | CopilotAction::KeepOpen
                    | CopilotAction::OpenUrl(_)),
                )) => {
                    deadline = Instant::now() + WRAP_UP_TIMEOUT;
                    self.handle_action(action);
                }
                Ok(EngineMsg::ShowRequested | EngineMsg::Hotkey(_)) => {
                    deadline = Instant::now() + WRAP_UP_TIMEOUT;
                    (self.ui)(CopilotEvent::Show);
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }

    /// The plan, when this was the meeting it was made for.
    fn plan_for_notes(&self) -> Option<&MeetingPlan> {
        self.tracker
            .plan
            .as_ref()
            .filter(|_| self.tracker.fits == Some(true))
    }

    fn summarize(&self) -> Option<String> {
        if self.transcript.len() < 3 {
            return None;
        }
        let mut settings = self.settings.clone();
        settings.set_answer_model(self.settings.fast_model());
        let mut user = format!(
            "<transcript>\n{}\n</transcript>",
            render_transcript(&self.transcript, &self.roster.names(), 60_000)
        );
        if !self.my_notes.is_empty() {
            user.push_str("\n\n<my_notes>\n");
            for (at_ms, note) in &self.my_notes {
                user.push_str(&format!(
                    "[{}] {}\n",
                    agentdictate_core::format_offset(*at_ms),
                    note.trim()
                ));
            }
            user.push_str("</my_notes>");
        }
        if let Some(plan) = self.plan_for_notes() {
            user.push_str(&format!("\n\n{}", plan_notes_instruction(plan)));
        }
        let name = self.user_name();
        if !name.is_empty() {
            user.push_str(&format!(
                "

My name is {name}. Sign the follow-up email with it."
            ));
        }
        let request = AnswerRequest {
            system: notes_prompt(self.settings.mode),
            user,
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: DOCUMENT_MAX_TOKENS,
            cache_key: format!("{}-notes", self.session_key),
        };
        let providers = Arc::clone(&self.services.providers);
        let (sender, receiver) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("copilot-notes".into())
            .spawn(move || {
                let cancel = AtomicBool::new(false);
                let result = providers(&settings)
                    .and_then(|provider| complete_document(provider.as_ref(), &request, &cancel));
                let _ = sender.send(result);
            });
        match receiver.recv_timeout(NOTES_WAIT) {
            Ok(Ok(summary)) => Some(summary),
            Ok(Err(error)) => {
                tracing::warn!(%error, "meeting summary failed");
                None
            }
            Err(_) => {
                tracing::warn!("meeting summary took too long");
                None
            }
        }
    }

    /// The meeting's title: what the calendar calls it, or the topic
    /// insights last named.
    pub(super) fn notes_title(&self) -> String {
        let calendar = self
            .calendar
            .as_ref()
            .map(|event| event.title.trim())
            .unwrap_or_default();
        let topic = self.insights.topic.trim();
        if !calendar.is_empty() {
            calendar.to_owned()
        } else if topic.is_empty() {
            "Meeting notes".to_owned()
        } else {
            topic.to_owned()
        }
    }

    /// Sends the finished meeting to the user's webhook, if one is set.
    fn send_webhook(&self, path: &std::path::Path, summary: Option<&str>, follow_up: Option<&str>) {
        let url = self.settings.webhook_url.trim().to_owned();
        if url.is_empty() {
            return;
        }
        let labels = SpeakerLabels::new(&self.transcript, &self.roster.names());
        let body = serde_json::json!({
            "title": self.notes_title(),
            "started": (chrono::Local::now()
                - chrono::Duration::milliseconds(self.started.elapsed().as_millis() as i64))
            .to_rfc3339(),
            "duration_seconds": self.elapsed_ms() / 1_000,
            "people": self.people(),
            "summary": summary,
            "follow_up_email": follow_up,
            "commitments": self.promises,
            "notes": self.my_notes.iter().map(|(_, note)| note).collect::<Vec<_>>(),
            "transcript": self.transcript.iter().map(|line| serde_json::json!({
                "at_seconds": line.at_ms / 1_000,
                "speaker": labels.display(line),
                "text": line.text,
            })).collect::<Vec<_>>(),
            "file": path.to_string_lossy(),
        })
        .to_string();
        let post = Arc::clone(&self.services.post);
        let _ = std::thread::Builder::new()
            .name("copilot-webhook".into())
            .spawn(move || match post(&url, &body) {
                Ok(()) => tracing::info!("meeting sent to the webhook"),
                Err(error) => tracing::warn!(%error, "the webhook did not accept the meeting"),
            });
    }

    /// Writes the notes, to the same file each time, and drops the record
    /// they now make unnecessary.
    fn save_notes(&mut self, summary: Option<&str>) -> std::io::Result<PathBuf> {
        let result = self.write_notes(summary);
        match &result {
            Ok(path) => {
                self.notes_path = Some(path.clone());
                self.journal.remove();
            }
            Err(error) => tracing::warn!(%error, "meeting notes could not be written"),
        }
        result
    }

    pub(super) fn write_notes(&self, summary: Option<&str>) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(&self.services.notes_dir)?;
        let started = self.started_at;
        let title = self.notes_title();
        let path = self.notes_path.clone().unwrap_or_else(|| {
            self.services
                .notes_dir
                .join(format!("{}.md", journal::notes_file_stem(&started, &title)))
        });
        // A rewritten line the user kept follows the answer it came from.
        let answers: Vec<(String, String)> = self
            .answers
            .iter()
            .map(|(id, title, text)| {
                let text = match self.kept.get(id) {
                    Some(kept) => format!("{text}\n\n**Said instead:** {kept}"),
                    None => text.clone(),
                };
                (title.clone(), text)
            })
            .collect();
        let extras = NotesExtras {
            promises: self.promises.clone(),
            my_notes: self.my_notes.clone(),
            scorecard: Scorecard::measure(&self.transcript).markdown(),
            invited: self.people(),
        };
        // Without a summary, what was learned live stands in for it.
        let questions = self.plan_for_notes().map(MeetingPlan::markdown);
        let markdown = meeting_notes_with(
            &title,
            &started.format("%Y-%m-%d %H:%M").to_string(),
            self.elapsed_ms(),
            summary.or(questions.as_deref()),
            &self.transcript,
            &self.roster.names(),
            &answers,
            &extras,
        );
        journal::write_atomically(&path, &markdown)?;
        Ok(path)
    }
}
