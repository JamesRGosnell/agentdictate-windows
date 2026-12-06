use super::speakers::parse_offset;
use super::{CopilotMode, Speaker, SpeakerLabels, TranscriptLine, VoiceNames, format_offset};

/// What a meeting's notes carry beyond the summary, answers, and transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotesExtras {
    /// Things the user promised during the meeting.
    pub promises: Vec<String>,
    /// What the user typed to keep, with its session offset.
    pub my_notes: Vec<(u64, String)>,
    /// How the user spoke, as Markdown bullets.
    pub scorecard: Option<String>,
    /// Who the calendar says was invited.
    pub invited: Vec<String>,
}

/// Builds the Markdown meeting notes file.
#[must_use]
pub fn meeting_notes_markdown(
    title: &str,
    started: &str,
    duration_ms: u64,
    summary: Option<&str>,
    transcript: &[TranscriptLine],
    names: &VoiceNames,
    answers: &[(String, String)],
) -> String {
    meeting_notes_with(
        title,
        started,
        duration_ms,
        summary,
        transcript,
        names,
        answers,
        &NotesExtras::default(),
    )
}

pub const PROMISES_HEADING: &str = "## Your commitments";
pub const MY_NOTES_HEADING: &str = "## Your notes";
pub const SCORECARD_HEADING: &str = "## Scorecard";

/// Builds the Markdown meeting notes file with its extra sections.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn meeting_notes_with(
    title: &str,
    started: &str,
    duration_ms: u64,
    summary: Option<&str>,
    transcript: &[TranscriptLine],
    names: &VoiceNames,
    answers: &[(String, String)],
    extras: &NotesExtras,
) -> String {
    let labels = SpeakerLabels::new(transcript, names);
    let mut notes = format!(
        "# {title}\n\n- **Started:** {started}\n- **Duration:** {}\n",
        format_offset(duration_ms)
    );
    let mut people: Vec<&str> = Vec::new();
    for voice in labels.voices(transcript) {
        if let Some(name) = labels
            .voice_name(voice)
            .filter(|name| !people.contains(name))
        {
            people.push(name);
        }
    }
    // People the calendar invited are listed even when their voice was
    // never matched to a name.
    for name in &extras.invited {
        if !people
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name.as_str()))
        {
            people.push(name);
        }
    }
    if !people.is_empty() {
        notes.push_str(&format!("- **With:** {}\n", people.join(", ")));
    }
    notes.push('\n');
    if let Some(summary) = summary.map(str::trim).filter(|summary| !summary.is_empty()) {
        notes.push_str("## Summary\n\n");
        notes.push_str(summary);
        notes.push_str("\n\n");
    }
    if !extras.promises.is_empty() {
        notes.push_str(PROMISES_HEADING);
        notes.push_str("\n\n");
        for promise in &extras.promises {
            notes.push_str(&format!("- [ ] {}\n", promise.trim()));
        }
        notes.push('\n');
    }
    if !extras.my_notes.is_empty() {
        notes.push_str(MY_NOTES_HEADING);
        notes.push_str("\n\n");
        for (at_ms, note) in &extras.my_notes {
            notes.push_str(&format!("- [{}] {}\n", format_offset(*at_ms), note.trim()));
        }
        notes.push('\n');
    }
    if let Some(scorecard) = extras
        .scorecard
        .as_deref()
        .map(str::trim)
        .filter(|scorecard| !scorecard.is_empty())
    {
        notes.push_str(SCORECARD_HEADING);
        notes.push_str("\n\n");
        notes.push_str(scorecard);
        notes.push_str("\n\n");
    }
    if !answers.is_empty() {
        notes.push_str("## Copilot answers\n\n");
        for (question, answer) in answers {
            notes.push_str("### ");
            notes.push_str(question.trim());
            notes.push_str("\n\n");
            notes.push_str(answer.trim());
            notes.push_str("\n\n");
        }
    }
    notes.push_str("## Transcript\n\n");
    if transcript.is_empty() {
        notes.push_str("_No speech was transcribed._\n");
    }
    for line in transcript {
        notes.push_str(&format!(
            "**[{}] {}:** {}\n\n",
            format_offset(line.at_ms),
            labels.display(line),
            line.text.trim()
        ));
    }
    notes
}

/// A saved meeting-notes file read back into its parts, as written by
/// [`meeting_notes_markdown`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeetingNotes {
    pub title: String,
    pub started: String,
    pub duration: String,
    /// The other side's people, when they were named.
    pub with: String,
    /// Overview, key points, decisions, and action items, in Markdown.
    pub summary: String,
    pub follow_up: Option<String>,
    /// The copilot's answers during the meeting, in Markdown.
    pub answers: String,
    /// The transcript, in Markdown.
    pub transcript: String,
    /// What the user promised: the text and whether it is ticked off.
    pub promises: Vec<(String, bool)>,
    /// What the user typed during the meeting, in Markdown.
    pub my_notes: String,
    /// How the user spoke, in Markdown.
    pub scorecard: String,
}

impl MeetingNotes {
    /// The share of the words the user spoke, from the scorecard.
    #[must_use]
    pub fn talk_share(&self) -> Option<u8> {
        self.scorecard.lines().find_map(|line| {
            let rest = line.split("**You spoke:**").nth(1)?;
            rest.trim().split('%').next()?.trim().parse().ok()
        })
    }
}

/// A line of a saved transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpokenLine {
    pub at_ms: u64,
    /// As the notes name them: "You", "Them", "Them A", or a name.
    pub speaker: String,
    pub text: String,
}

impl MeetingNotes {
    /// The transcript's lines, as [`meeting_notes_with`] wrote them.
    #[must_use]
    pub fn spoken_lines(&self) -> Vec<SpokenLine> {
        let mut lines: Vec<SpokenLine> = Vec::new();
        for line in self.transcript.lines().map(str::trim) {
            let spoken = line.strip_prefix("**[").and_then(|rest| {
                let (at, rest) = rest.split_once("] ")?;
                let (speaker, text) = rest.split_once(":** ")?;
                Some(SpokenLine {
                    at_ms: parse_offset(at)?,
                    speaker: speaker.to_owned(),
                    text: text.to_owned(),
                })
            });
            match (spoken, lines.last_mut()) {
                (Some(spoken), _) => lines.push(spoken),
                // Text that ran over several lines.
                (None, Some(last)) if !line.is_empty() => {
                    last.text.push(' ');
                    last.text.push_str(line);
                }
                _ => {}
            }
        }
        lines
    }

    /// How long the meeting was.
    #[must_use]
    pub fn duration_ms(&self) -> Option<u64> {
        parse_offset(&self.duration)
    }

    /// The summary's opening sentence, for lists of meetings.
    #[must_use]
    pub fn overview(&self) -> String {
        let plain = |line: &str| line.replace("**", "").trim().to_owned();
        let lines = self
            .summary
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty());
        let mut bullets = None;
        for line in lines {
            if line.starts_with('#') || (line.starts_with("**") && line.ends_with("**")) {
                continue;
            }
            if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                bullets.get_or_insert_with(|| plain(item));
                continue;
            }
            return plain(line);
        }
        bullets.unwrap_or_default()
    }
}

/// Reads a meeting-notes file. Sections are found by the headings the
/// writer uses, so headings inside the model-written summary stay in it.
#[must_use]
pub fn parse_meeting_notes(markdown: &str) -> MeetingNotes {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut notes = MeetingNotes::default();
    for line in &lines {
        let line = line.trim();
        if notes.title.is_empty()
            && let Some(title) = line.strip_prefix("# ")
        {
            notes.title = title.trim().to_owned();
        } else if let Some(started) = line.strip_prefix("- **Started:**") {
            notes.started = started.trim().to_owned();
        } else if let Some(duration) = line.strip_prefix("- **Duration:**") {
            notes.duration = duration.trim().to_owned();
        } else if let Some(with) = line.strip_prefix("- **With:**") {
            notes.with = with.trim().to_owned();
        }
    }
    let heading = |name: &str| lines.iter().position(|line| line.trim() == name);
    let summary = heading("## Summary");
    let promises = heading(PROMISES_HEADING);
    let my_notes = heading(MY_NOTES_HEADING);
    let scorecard = heading(SCORECARD_HEADING);
    let answers = heading("## Copilot answers");
    let transcript = heading("## Transcript");
    let section = |start: Option<usize>, ends: &[Option<usize>]| -> String {
        let Some(start) = start else {
            return String::new();
        };
        let end = ends
            .iter()
            .flatten()
            .copied()
            .filter(|&end| end > start)
            .min()
            .unwrap_or(lines.len());
        lines[start + 1..end].join("\n").trim().to_owned()
    };
    let after_summary = [promises, my_notes, scorecard, answers, transcript];
    let (summary, follow_up) = split_follow_up(&section(summary, &after_summary));
    notes.summary = summary;
    notes.follow_up = follow_up;
    notes.promises = section(promises, &after_summary)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (done, text) = if let Some(text) = line.strip_prefix("- [ ]") {
                (false, text)
            } else if let Some(text) = line
                .strip_prefix("- [x]")
                .or_else(|| line.strip_prefix("- [X]"))
            {
                (true, text)
            } else {
                return None;
            };
            let text = text.trim();
            (!text.is_empty()).then(|| (text.to_owned(), done))
        })
        .collect();
    notes.my_notes = section(my_notes, &after_summary);
    notes.scorecard = section(scorecard, &after_summary);
    notes.answers = section(answers, &[transcript]);
    notes.transcript = section(transcript, &[]);
    notes
}

/// System prompt for end-of-meeting notes.
#[must_use]
pub const fn notes_system_prompt() -> &'static str {
    "You write concise meeting notes from a transcript where \"Me\" is the user and \"Them\" is everyone else. \
Address the user as \"you\" / \"your\" in notes and action owners, never \"Me\" or \"Me/team\". Preserve conditional offers and distinguish them from explicit commitments; do not turn an invitation to email into an assigned task. \
Use Markdown with these sections: a one-sentence overview, **Key points** (bullets), **Decisions** (bullets, or \"None\"), \
and **Action items** (bullets with an owner when known, or \"None\"). If Me took part in a conversation with Them, \
finish with **Follow-up email**: a line \"Subject: ...\", then a short, ready-to-send email from Me to Them, in Me's voice, \
that greets them by name when known, thanks them, recaps what was agreed, and lists next steps; omit it for presentations \
or recordings Me only listened to. \
Be factual and brief; do not invent details."
}

/// System prompt for end-of-meeting notes of one meeting type.
#[must_use]
pub fn notes_prompt(mode: CopilotMode) -> String {
    let extra = mode.notes_section();
    let mut prompt = notes_system_prompt().to_owned();
    prompt.push_str(
        " After **Action items**, add **Open questions**: questions they asked that you did not answer, \
or \"None\".",
    );
    if !extra.is_empty() {
        prompt.push_str(" Then add ");
        prompt.push_str(extra);
        prompt.push('.');
    }
    if mode == CopilotMode::Sales {
        prompt.push_str(
            " For the **Follow-up email**, write like a sharp, warm peer-level founder—zero corporate fluff \
(\"I hope this finds you well\", \"Per our conversation\"): mirror their exact words for the problem, \
include any concrete ROI numbers or internal stakeholders named, and close with a crisp, low-risk next step \
or 2-to-3 step pilot path with clear owners and dates (preserving any conditions or uncertainty).",
        );
    }
    prompt.push_str(
        " The follow-up email, when there is one, always comes last. Notes the user typed during the meeting, \
when given, are things the user wanted kept: work them into the notes.",
    );
    prompt
}

/// How the user spoke in a meeting, measured from the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scorecard {
    pub my_words: usize,
    pub total_words: usize,
    /// The most words the user said without the other side speaking.
    pub longest_run_words: usize,
    pub my_questions: usize,
    pub their_questions: usize,
    pub fillers: usize,
}

impl Scorecard {
    #[must_use]
    pub fn measure(transcript: &[TranscriptLine]) -> Self {
        const FILLERS: [&str; 6] = ["um", "uh", "erm", "like", "basically", "actually"];
        const PHRASES: [&str; 3] = ["you know", "sort of", "kind of"];
        let mut card = Self::default();
        let mut run = 0;
        for line in transcript {
            let words = line.text.split_whitespace().count();
            card.total_words += words;
            let question = line.text.contains('?');
            match line.speaker {
                Speaker::Me => {
                    card.my_words += words;
                    run += words;
                    card.longest_run_words = card.longest_run_words.max(run);
                    card.my_questions += usize::from(question);
                    let lower = line.text.to_lowercase();
                    card.fillers += lower
                        .split(|character: char| !character.is_alphanumeric())
                        .filter(|word| FILLERS.contains(word))
                        .count();
                    card.fillers += PHRASES
                        .iter()
                        .map(|phrase| lower.matches(phrase).count())
                        .sum::<usize>();
                }
                Speaker::Them => {
                    run = 0;
                    card.their_questions += usize::from(question);
                }
            }
        }
        card
    }

    /// The user's share of the words spoken, in percent.
    #[must_use]
    pub fn talk_share(&self) -> u8 {
        if self.total_words == 0 {
            return 0;
        }
        ((self.my_words * 100 + self.total_words / 2) / self.total_words) as u8
    }

    /// Markdown bullets, or `None` when the user barely spoke.
    #[must_use]
    pub fn markdown(&self) -> Option<String> {
        if self.my_words < 20 || self.total_words == self.my_words {
            return None;
        }
        // Conversational speech runs at about 150 words a minute.
        let seconds = self.longest_run_words * 60 / 150;
        let stretch = if seconds >= 60 {
            format!("about {} min {} s", seconds / 60, seconds % 60 / 10 * 10)
        } else {
            format!("about {} s", (seconds / 5 * 5).max(5))
        };
        Some(format!(
            "- **You spoke:** {}% of the words ({} of {})\n\
- **Longest stretch without them speaking:** {stretch}\n\
- **Questions you asked:** {}\n\
- **Questions they asked:** {}\n\
- **Filler words:** {:.1} per 100 words",
            self.talk_share(),
            self.my_words,
            self.total_words,
            self.my_questions,
            self.their_questions,
            self.fillers as f32 * 100.0 / self.my_words as f32,
        ))
    }
}

/// A follow-up email ready for the user's mail app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmailDraft {
    pub subject: String,
    pub body: String,
}

/// Longest `mailto:` link handed to a mail app; mail apps cut longer links,
/// so a longer email opens with its subject and is pasted in.
pub const MAILTO_MAX_CHARS: usize = 2_000;

impl EmailDraft {
    /// Reads a follow-up email from meeting notes: its "Subject:" line when it
    /// has one, otherwise a subject from the meeting's title.
    #[must_use]
    pub fn from_follow_up(email: &str, title: &str) -> Self {
        let plain = email.replace("**", "").replace("\r\n", "\n");
        let mut lines = plain
            .lines()
            .skip_while(|line| line.trim().is_empty())
            .peekable();
        let subject = lines.peek().and_then(|line| {
            let line = line.trim();
            line.get(..8)
                .filter(|label| label.eq_ignore_ascii_case("subject:"))
                .and_then(|_| line.get(8..))
                .map(|subject| subject.trim().to_owned())
        });
        if subject.is_some() {
            lines.next();
        }
        let body = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
        let title = title.trim();
        let subject = subject
            .filter(|subject| !subject.is_empty())
            .unwrap_or_else(|| {
                if title.is_empty() || title == "Meeting notes" {
                    "Follow-up".to_owned()
                } else {
                    format!("Follow-up: {title}")
                }
            });
        Self { subject, body }
    }

    /// A `mailto:` link that opens this draft, and whether the body fits in
    /// it; when it does not, the link carries only the subject.
    #[must_use]
    pub fn mailto(&self) -> (String, bool) {
        let subject = format!("mailto:?subject={}", percent_encode(&self.subject));
        let full = format!(
            "{subject}&body={}",
            percent_encode(&self.body.replace('\n', "\r\n"))
        );
        if full.len() <= MAILTO_MAX_CHARS {
            (full, true)
        } else {
            (subject, false)
        }
    }
}

/// Percent-encodes everything but unreserved characters (RFC 3986), as
/// `mailto:` fields require.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// System prompt for writing the follow-up email of a meeting already saved
/// without one. `user_name` signs it, when known.
#[must_use]
pub fn follow_up_system_prompt(user_name: &str) -> String {
    let user_name = user_name.trim();
    let sign_off = if user_name.is_empty() {
        "End with a sign-off and no name, never a placeholder such as [Your name].".to_owned()
    } else {
        format!("Sign it as {user_name}.")
    };
    format!(
        "You write the follow-up email the user sends after a meeting, from its notes and transcript, in which \"You\" is \
the user and \"Them\" is everyone else. Reply with the email alone: a line \"Subject: ...\", a blank line, then a short, \
ready-to-send email in a sharp, warm, peer-to-peer founder voice—zero corporate clichés (\"I hope this email finds you well\", \
\"Per our conversation\", \"Please don't hesitate\"). Greet them by name when known, mirror their own words for what mattered most, \
recap any concrete numbers, stakeholders, or agreements, and end with a crisp, low-risk next step with owners and dates when discussed. \
{sign_off} The transcript comes from speech recognition, so names in it may be misheard. Preserve conditional \
offers and distinguish them from explicit commitments. Use only what the notes and transcript say; do not invent details."
    )
}

/// The request for a saved meeting's follow-up email: what its notes hold,
/// with at most the last `max_chars` characters of the transcript.
#[must_use]
pub fn follow_up_user_prompt(notes: &MeetingNotes, max_chars: usize) -> String {
    let mut prompt = format!("Meeting: {}\nStarted: {}\n", notes.title, notes.started);
    if !notes.with.is_empty() {
        prompt.push_str(&format!("With: {}\n", notes.with));
    }
    let promises = notes
        .promises
        .iter()
        .map(|(promise, _)| format!("- {promise}"))
        .collect::<Vec<_>>()
        .join("\n");
    let skipped = notes.transcript.chars().count().saturating_sub(max_chars);
    let transcript: String = notes.transcript.chars().skip(skipped).collect();
    for (tag, text) in [
        ("notes", notes.summary.as_str()),
        ("user_promised", promises.as_str()),
        ("user_typed", notes.my_notes.as_str()),
        ("transcript", transcript.as_str()),
    ] {
        if !text.trim().is_empty() {
            prompt.push_str(&format!("\n<{tag}>\n{}\n</{tag}>\n", text.trim()));
        }
    }
    prompt
}

/// A meeting-notes file with `email` added as its follow-up, where
/// [`parse_meeting_notes`] reads it: at the end of the summary.
#[must_use]
pub fn with_follow_up(markdown: &str, email: &str) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    let heading = |name: &str| lines.iter().position(|line| line.trim() == name);
    let summary = heading("## Summary");
    let end = [
        PROMISES_HEADING,
        MY_NOTES_HEADING,
        SCORECARD_HEADING,
        "## Copilot answers",
        "## Transcript",
    ]
    .into_iter()
    .filter_map(heading)
    .filter(|&end| summary.is_none_or(|start| end > start))
    .min()
    .unwrap_or(lines.len());
    let mut notes = lines[..end].join("\n").trim_end().to_owned();
    if summary.is_none() {
        notes.push_str("\n\n## Summary");
    }
    notes.push_str(&format!("\n\n**Follow-up email**\n{}\n", email.trim()));
    if end < lines.len() {
        notes.push_str(&format!("\n{}\n", lines[end..].join("\n").trim_end()));
    }
    notes
}

/// Separates the follow-up email from the rest of a notes summary.
#[must_use]
pub fn split_follow_up(summary: &str) -> (String, Option<String>) {
    let lines: Vec<&str> = summary.lines().collect();
    let heading = lines.iter().position(|line| {
        let label: String = line
            .chars()
            .filter(|character| character.is_alphanumeric() || character.is_whitespace())
            .collect::<String>()
            .to_lowercase();
        let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
        matches!(label.as_str(), "followup email" | "follow up email")
    });
    let Some(heading) = heading else {
        return (summary.trim().to_owned(), None);
    };
    let before = lines[..heading].join("\n").trim().to_owned();
    let email = lines[heading + 1..].join("\n").trim().to_owned();
    (before, (!email.is_empty()).then_some(email))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: u64, speaker: Speaker, text: &str, at_ms: u64) -> TranscriptLine {
        TranscriptLine {
            id,
            speaker,
            text: text.into(),
            at_ms,
            voice: None,
        }
    }

    #[test]
    fn a_saved_transcript_reads_back_line_by_line() {
        let line = |id, speaker, at_ms, text: &str| TranscriptLine {
            id,
            speaker,
            text: text.into(),
            at_ms,
            voice: None,
        };
        let markdown = meeting_notes_markdown(
            "Pilot",
            "2026-12-02 16:00",
            3_725_900,
            None,
            &[
                line(1, Speaker::Them, 400, "Two things:\nprice, and timing."),
                line(2, Speaker::Me, 3_725_000, "Agreed: **January** it is."),
            ],
            &VoiceNames::new(),
            &[],
        );
        let notes = parse_meeting_notes(&markdown);
        assert_eq!(notes.duration_ms(), Some(3_725_000));
        assert_eq!(
            notes.spoken_lines(),
            [
                SpokenLine {
                    at_ms: 0,
                    speaker: "Them".into(),
                    text: "Two things: price, and timing.".into(),
                },
                SpokenLine {
                    at_ms: 3_725_000,
                    speaker: "You".into(),
                    text: "Agreed: **January** it is.".into(),
                },
            ]
        );
        assert!(MeetingNotes::default().spoken_lines().is_empty());
        assert_eq!(MeetingNotes::default().duration_ms(), None);
    }

    #[test]
    fn saved_notes_read_back_into_their_parts() {
        let markdown = meeting_notes_markdown(
            "Pilot planning",
            "2026-10-13 09:00",
            693_000,
            Some(
                "Agreed on a pilot.\n\n## Key points\n- 25 seats\n\n**Follow-up email**\nHi Sam,\n\nThanks.",
            ),
            &[TranscriptLine {
                id: 1,
                speaker: Speaker::Them,
                text: "Can we start small?".into(),
                at_ms: 2_000,
                voice: None,
            }],
            &VoiceNames::new(),
            &[(
                "Can we start small?".into(),
                "Offer a 25-seat pilot.".into(),
            )],
        );
        let notes = parse_meeting_notes(&markdown);
        assert_eq!(notes.title, "Pilot planning");
        assert_eq!(notes.started, "2026-10-13 09:00");
        assert_eq!(notes.duration, "11:33");
        // A heading inside the summary stays in the summary.
        assert_eq!(
            notes.summary,
            "Agreed on a pilot.\n\n## Key points\n- 25 seats"
        );
        assert_eq!(notes.follow_up.as_deref(), Some("Hi Sam,\n\nThanks."));
        assert!(notes.answers.starts_with("### Can we start small?"));
        assert!(notes.transcript.contains("Can we start small?"));
        assert_eq!(notes.overview(), "Agreed on a pilot.");
        let bare =
            parse_meeting_notes("# Untitled\n\n## Transcript\n\n_No speech was transcribed._\n");
        assert_eq!((bare.summary.as_str(), bare.overview().as_str()), ("", ""));
        let bullets = MeetingNotes {
            summary: "**Key points**\n- **Budget** approved".into(),
            ..MeetingNotes::default()
        };
        assert_eq!(bullets.overview(), "Budget approved");
    }

    #[test]
    fn follow_up_emails_open_as_drafts_with_their_subject() {
        let draft = EmailDraft::from_follow_up(
            "**Subject:** Pilot next steps\n\nHi Sam,\n\nThanks for today & see you soon.",
            "Pilot planning",
        );
        assert_eq!(draft.subject, "Pilot next steps");
        assert_eq!(draft.body, "Hi Sam,\n\nThanks for today & see you soon.");
        let (link, complete) = draft.mailto();
        assert!(complete);
        assert_eq!(
            link,
            "mailto:?subject=Pilot%20next%20steps&body=Hi%20Sam%2C%0D%0A%0D%0AThanks%20for%20today%20%26%20see%20you%20soon."
        );
        // Without a subject line, the meeting's title makes one.
        let untitled = EmailDraft::from_follow_up("Hi Ana,\n\nThanks.", "Budget review");
        assert_eq!(untitled.subject, "Follow-up: Budget review");
        assert_eq!(untitled.body, "Hi Ana,\n\nThanks.");
        assert_eq!(
            EmailDraft::from_follow_up("Hi.", "Meeting notes").subject,
            "Follow-up"
        );
        // A long email opens with its subject alone, to be pasted in.
        let long = EmailDraft {
            subject: "Recap".into(),
            body: "word ".repeat(600),
        };
        assert_eq!(long.mailto(), ("mailto:?subject=Recap".to_owned(), false));
        assert!(notes_system_prompt().contains("Subject:"));
    }

    #[test]
    fn follow_up_emails_are_split_from_the_notes() {
        let summary = "Overview.\n\n**Action items**\n- Send deck\n\n**Follow-up email**\nHi Sam,\n\nThanks for today.";
        let (notes, email) = split_follow_up(summary);
        assert_eq!(notes, "Overview.\n\n**Action items**\n- Send deck");
        assert_eq!(email.as_deref(), Some("Hi Sam,\n\nThanks for today."));
        let (notes, email) = split_follow_up("## Follow up email:\n");
        assert_eq!((notes.as_str(), email), ("", None));
        assert_eq!(split_follow_up("Just notes.").1, None);
    }

    #[test]
    fn a_follow_up_is_added_to_saved_notes_without_touching_the_rest() {
        let extras = NotesExtras {
            promises: vec!["Send the deck".into()],
            ..NotesExtras::default()
        };
        let transcript = [line(1, Speaker::Them, "Send me the deck.", 0)];
        let email = "Subject: Deck\n\nHi Sam,\n\nThanks.";
        for summary in [
            Some("Agreed on a pilot.\n\n**Key points**\n- 25 seats"),
            None,
        ] {
            let saved = meeting_notes_with(
                "Pilot",
                "2026-12-02 16:00",
                60_000,
                summary,
                &transcript,
                &VoiceNames::new(),
                &[],
                &extras,
            );
            let after = parse_meeting_notes(&with_follow_up(&saved, email));
            assert_eq!(after.follow_up.as_deref(), Some(email));
            assert_eq!(
                MeetingNotes {
                    follow_up: None,
                    ..after
                },
                parse_meeting_notes(&saved)
            );
        }
    }

    #[test]
    fn a_follow_up_is_asked_for_from_the_notes_and_the_end_of_the_transcript() {
        let notes = MeetingNotes {
            title: "Pilot".into(),
            with: "Sam Lee".into(),
            summary: "Agreed on a pilot.".into(),
            transcript: "The start. The end \u{00e9}.".into(),
            promises: vec![("Send the deck".into(), false)],
            ..MeetingNotes::default()
        };
        let prompt = follow_up_user_prompt(&notes, 10);
        assert!(prompt.contains("With: Sam Lee"));
        assert!(prompt.contains("Agreed on a pilot."));
        assert!(prompt.contains("- Send the deck"));
        assert!(prompt.contains("The end \u{00e9}.") && !prompt.contains("The start."));
        assert!(!prompt.contains("user_typed"));
        assert!(follow_up_system_prompt(" James ").contains("Sign it as James."));
        assert!(follow_up_system_prompt("").contains("no name"));
    }

    #[test]
    fn notes_include_summary_answers_and_transcript() {
        let notes = meeting_notes_markdown(
            "Meeting notes",
            "2026-10-13 09:00",
            125_000,
            Some("Overview"),
            &[line(1, Speaker::Them, "Hi", 0)],
            &VoiceNames::new(),
            &[("What should I say?".into(), "Say hello.".into())],
        );
        assert!(notes.contains("**Duration:** 2:05"));
        assert!(notes.contains("## Summary\n\nOverview"));
        assert!(notes.contains("### What should I say?"));
        assert!(notes.contains("**[0:00] Them:** Hi"));
    }

    #[test]
    fn the_scorecard_measures_how_the_user_spoke() {
        let lines = [
            line(1, Speaker::Them, "How does pricing work?", 0),
            line(
                2,
                Speaker::Me,
                "So um basically it is forty nine dollars per seat you know and it scales down as you add seats to the plan.",
                2_000,
            ),
            line(3, Speaker::Me, "Does that fit your budget?", 9_000),
            line(
                4,
                Speaker::Them,
                "It might, we need to check with finance first.",
                12_000,
            ),
        ];
        let card = Scorecard::measure(&lines);
        assert_eq!(card.my_questions, 1);
        assert_eq!(card.their_questions, 1);
        assert_eq!(card.fillers, 3);
        assert_eq!(card.longest_run_words, card.my_words);
        let markdown = card.markdown().unwrap();
        assert!(markdown.contains(&format!("**You spoke:** {}%", card.talk_share())));
        // A meeting the user only listened to has no scorecard.
        assert!(Scorecard::measure(&lines[..1]).markdown().is_none());
    }

    #[test]
    fn notes_keep_promises_typed_notes_and_the_scorecard_apart_from_the_email() {
        let extras = NotesExtras {
            promises: vec!["Send the pricing sheet by Friday".into()],
            my_notes: vec![(65_000, "they renew in March".into())],
            scorecard: Some("- **You spoke:** 42% of the words (420 of 1000)".into()),
            invited: vec!["Sam Lee".into()],
        };
        let markdown = meeting_notes_with(
            "Pricing",
            "2026-11-10 09:00",
            60_000,
            Some("Overview.\n\n**Follow-up email**\nSubject: Thanks\n\nHi Sam, thanks."),
            &[line(1, Speaker::Them, "Hi", 0)],
            &VoiceNames::new(),
            &[],
            &extras,
        );
        let notes = parse_meeting_notes(&markdown);
        assert_eq!(notes.with, "Sam Lee");
        assert_eq!(notes.summary, "Overview.");
        assert_eq!(
            notes.follow_up.as_deref(),
            Some("Subject: Thanks\n\nHi Sam, thanks.")
        );
        assert_eq!(
            notes.promises,
            [("Send the pricing sheet by Friday".to_owned(), false)]
        );
        assert!(notes.my_notes.contains("[1:05] they renew in March"));
        assert_eq!(notes.talk_share(), Some(42));
        assert!(notes.transcript.contains("Hi"));
        // A promise ticked off in the file reads as done.
        let ticked = parse_meeting_notes(&markdown.replace("- [ ] Send", "- [x] Send"));
        assert!(ticked.promises[0].1);
    }

    #[test]
    fn notes_prompts_add_the_meeting_types_section_before_the_email() {
        let sales = notes_prompt(CopilotMode::Sales);
        assert!(sales.starts_with(notes_system_prompt()));
        assert!(sales.contains("**Deal notes**"));
        assert!(sales.contains("**Playbook candidates**"));
        assert!(sales.contains("CLOSER"));
        assert!(sales.contains("**Open questions**"));
        assert!(!notes_prompt(CopilotMode::General).contains("**Deal notes**"));
    }
}
