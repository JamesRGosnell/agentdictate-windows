//! Writes the follow-up email of a meeting saved without one, from its notes
//! file, when the user asks for it on the Meetings page.

use std::sync::atomic::AtomicBool;

use agentdictate_core::{
    CopilotEffort, CopilotSettings, MeetingNotes, follow_up_system_prompt, follow_up_user_prompt,
    split_follow_up,
};

use super::providers::{AnswerProvider, AnswerRequest, DOCUMENT_MAX_TOKENS, complete_document};

/// As much of the transcript as the meeting's own summary is written from.
const TRANSCRIPT_CHARS: usize = 60_000;

/// Writes the email with the model that writes meeting notes.
pub(crate) fn write_from(
    provider: &dyn AnswerProvider,
    settings: &CopilotSettings,
    notes: &MeetingNotes,
) -> Result<String, String> {
    let request = AnswerRequest {
        system: follow_up_system_prompt(&settings.user_name),
        user: follow_up_user_prompt(notes, TRANSCRIPT_CHARS),
        image_jpeg: None,
        model: settings.fast_model(),
        effort: CopilotEffort::Low,
        web_search: false,
        max_output_tokens: DOCUMENT_MAX_TOKENS,
        cache_key: "agentdictate-follow-up".into(),
    };
    let text = complete_document(provider, &request, &AtomicBool::new(false))?;
    // A model that repeats the notes' heading means what follows it.
    let (whole, after_heading) = split_follow_up(&text);
    Ok(after_heading.unwrap_or(whole))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::super::stream::StreamEvent;
    use super::*;

    struct Scripted {
        reply: &'static str,
        requests: Mutex<Vec<AnswerRequest>>,
    }

    impl AnswerProvider for Scripted {
        fn stream(
            &self,
            request: &AnswerRequest,
            _cancel: &AtomicBool,
            sink: &mut dyn FnMut(StreamEvent),
        ) -> Result<(), String> {
            self.requests.lock().unwrap().push(request.clone());
            sink(StreamEvent::Text(self.reply.into()));
            sink(StreamEvent::Done);
            Ok(())
        }
    }

    #[test]
    fn the_email_is_written_from_the_saved_notes_and_signed() {
        let notes = MeetingNotes {
            title: "Pilot".into(),
            transcript: "**[0:00] Them:** Send me the deck.".into(),
            ..MeetingNotes::default()
        };
        let settings = CopilotSettings {
            user_name: "James".into(),
            ..CopilotSettings::default()
        };
        for reply in [
            "Subject: Deck\n\nHi Sam,",
            "**Follow-up email**\nSubject: Deck\n\nHi Sam,",
        ] {
            let provider = Scripted {
                reply,
                requests: Mutex::new(Vec::new()),
            };
            assert_eq!(
                write_from(&provider, &settings, &notes).unwrap(),
                "Subject: Deck\n\nHi Sam,"
            );
            let requests = provider.requests.lock().unwrap();
            assert!(requests[0].system.contains("Sign it as James."));
            assert!(requests[0].user.contains("Send me the deck."));
            assert_eq!(requests[0].model, settings.fast_model());
        }
    }
}
