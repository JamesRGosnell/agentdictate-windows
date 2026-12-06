use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Who spoke a transcript line. The microphone is the user; system audio is
/// everyone else on the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Me,
    Them,
}

impl Speaker {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Me => "Me",
            Self::Them => "Them",
        }
    }

    #[must_use]
    pub const fn display(self) -> &'static str {
        match self {
            Self::Me => "You",
            Self::Them => "Them",
        }
    }
}

/// A finalized utterance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptLine {
    pub id: u64,
    pub speaker: Speaker,
    pub text: String,
    /// Milliseconds since the session started, at speech onset.
    pub at_ms: u64,
    /// Which of the other side's voices spoke, when they are told apart.
    #[serde(default)]
    pub voice: Option<u8>,
}

/// Names of the other side's people, by voice.
pub type VoiceNames = BTreeMap<u8, String>;

/// How transcript lines name who spoke: "You" and "Them", "Them A" and
/// "Them B" once the other side's voices are told apart, and people's names
/// once they are known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpeakerLabels {
    several_voices: bool,
    /// The other side's voice, when exactly one was told apart.
    only_voice: Option<u8>,
    names: VoiceNames,
}

impl SpeakerLabels {
    #[must_use]
    pub fn new(lines: &[TranscriptLine], names: &VoiceNames) -> Self {
        let mut voices = lines
            .iter()
            .filter(|line| line.speaker == Speaker::Them)
            .filter_map(|line| line.voice);
        let only_voice = voices.next();
        let several_voices = only_voice.is_some_and(|first| voices.any(|voice| voice != first));
        Self {
            several_voices,
            only_voice: only_voice.filter(|_| !several_voices),
            names: names.clone(),
        }
    }

    /// Whether lines tell the other side's voices apart.
    #[must_use]
    pub const fn several_voices(&self) -> bool {
        self.several_voices
    }

    /// The voice a line is named by: its own, or the only voice when the
    /// other side is one person. `None` for the user's lines and for
    /// unassigned lines among several voices.
    #[must_use]
    pub fn voice_of(&self, line: &TranscriptLine) -> Option<u8> {
        match (line.speaker, line.voice) {
            (Speaker::Me, _) => None,
            (Speaker::Them, _) if !self.several_voices => Some(self.only_voice.unwrap_or(0)),
            (Speaker::Them, voice) => voice,
        }
    }

    /// The other side's voices, in the order they first spoke.
    #[must_use]
    pub fn voices(&self, lines: &[TranscriptLine]) -> Vec<u8> {
        let mut voices = Vec::new();
        for voice in lines.iter().filter_map(|line| self.voice_of(line)) {
            if !voices.contains(&voice) {
                voices.push(voice);
            }
        }
        voices
    }

    /// The person who spoke a line, when known.
    #[must_use]
    pub fn name(&self, line: &TranscriptLine) -> Option<&str> {
        self.voice_of(line).and_then(|voice| self.voice_name(voice))
    }

    /// A voice's person, when known.
    #[must_use]
    pub fn voice_name(&self, voice: u8) -> Option<&str> {
        self.names.get(&voice).map(String::as_str)
    }

    /// The speaker for prompts: "Me", "Them", "Them A", or with the
    /// person's name, "Them (Sam)" and "Them A (Sam)".
    #[must_use]
    pub fn label(&self, line: &TranscriptLine) -> String {
        match line.speaker {
            Speaker::Me => Speaker::Me.label().to_owned(),
            Speaker::Them => {
                let base = self.base(line);
                match self.name(line) {
                    Some(name) => format!("{base} ({name})"),
                    None => base,
                }
            }
        }
    }

    /// The speaker for people: "You", "Them", "Them A", or the person's name.
    #[must_use]
    pub fn display(&self, line: &TranscriptLine) -> String {
        match (line.speaker, self.name(line)) {
            (Speaker::Me, _) => Speaker::Me.display().to_owned(),
            (Speaker::Them, Some(name)) => name.to_owned(),
            (Speaker::Them, None) => self.base(line),
        }
    }

    /// How a voice is labeled before it has a name: "Them", or "Them A"
    /// among several voices.
    #[must_use]
    pub fn voice_label(&self, voice: u8) -> String {
        if self.several_voices {
            format!("Them {}", voice_letter(voice))
        } else {
            Speaker::Them.label().to_owned()
        }
    }

    /// The voice a model-written label refers to, such as "Them B" or
    /// "Them B (Sam)".
    #[must_use]
    pub fn voice_for_label(&self, label: &str) -> Option<u8> {
        let label = label.split('(').next()?.trim();
        let rest = label
            .get(..4)
            .filter(|head| head.eq_ignore_ascii_case("them"))
            .and_then(|_| label.get(4..))?
            .trim();
        let mut letters = rest.chars();
        match (letters.next(), letters.next()) {
            (None, _) if !self.several_voices => Some(self.only_voice.unwrap_or(0)),
            (Some(letter), None) if letter.is_ascii_alphabetic() => {
                let voice = letter.to_ascii_uppercase() as u8 - b'A';
                if self.several_voices {
                    Some(voice)
                } else {
                    // A lone voice is plain "Them"; "Them A" can only mean it.
                    (voice == 0).then(|| self.only_voice.unwrap_or(0))
                }
            }
            _ => None,
        }
    }

    fn base(&self, line: &TranscriptLine) -> String {
        match line.voice {
            Some(voice) if self.several_voices => self.voice_label(voice),
            _ => Speaker::Them.label().to_owned(),
        }
    }
}

/// A person's given name, for tight labels.
#[must_use]
pub fn given_name(name: &str) -> &str {
    name.split_whitespace().next().unwrap_or(name)
}

/// Words a model may write where it does not know a name.
const NOT_NAMES: [&str; 26] = [
    "me",
    "you",
    "them",
    "us",
    "unknown",
    "null",
    "none",
    "n/a",
    "user",
    "host",
    "co-host",
    "guest",
    "speaker",
    "interviewer",
    "interviewee",
    "candidate",
    "presenter",
    "narrator",
    "moderator",
    "everyone",
    "participant",
    "customer",
    "client",
    "caller",
    "other",
    "someone",
];

/// A person's name written by a model, trimmed of decoration, or `None`
/// when it is not plausibly a name: placeholders, roles, or long phrases.
#[must_use]
pub fn clean_person_name(raw: &str) -> Option<String> {
    // Meeting apps decorate names: "Sam Lee (Guest)", "Sam Lee | Acme".
    let raw = raw.split(['(', '|', '[']).next().unwrap_or_default();
    let name = raw
        .trim_matches(|character: char| {
            character.is_whitespace() || matches!(character, '"' | '\'' | '*' | '.' | ',' | ':')
        })
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let first = name.chars().next()?;
    let plausible = first.is_alphabetic()
        && !first.is_lowercase()
        && name.chars().count() <= 40
        && name.split(' ').count() <= 4
        && !name.chars().any(|character| {
            character.is_ascii_digit()
                || matches!(
                    character,
                    '@' | '/' | '\\' | '<' | '>' | '{' | '}' | ']' | ')'
                )
        });
    let lower = name.to_lowercase();
    let placeholder = NOT_NAMES.contains(&lower.as_str())
        || lower.starts_with("them ")
        || lower.starts_with("speaker ");
    (plausible && !placeholder).then_some(name)
}

/// The letter naming one of the other side's voices: A, B, C...
#[must_use]
pub fn voice_letter(voice: u8) -> char {
    char::from(b'A' + voice.min(25))
}

/// Whether more than one of the other side's voices spoke, so lines name
/// them; with a single voice, "Them" stays plain.
#[must_use]
pub fn has_several_voices(lines: &[TranscriptLine]) -> bool {
    let mut first = None;
    lines
        .iter()
        .filter(|line| line.speaker == Speaker::Them)
        .filter_map(|line| line.voice)
        .any(|voice| *first.get_or_insert(voice) != voice)
}

/// Whether a line says the user's name as a word of its own.
#[must_use]
pub fn mentions_name(text: &str, name: &str) -> bool {
    let name = given_name(name.trim()).to_lowercase();
    if name.chars().count() < 2 {
        return false;
    }
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .any(|word| word == name)
}

/// Formats a session offset as `m:ss` or `h:mm:ss`.
#[must_use]
pub fn format_offset(at_ms: u64) -> String {
    let seconds = at_ms / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, (seconds / 60) % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Reads a time [`format_offset`] wrote, to the second.
pub(super) fn parse_offset(text: &str) -> Option<u64> {
    text.trim()
        .split(':')
        .try_fold(0u64, |seconds, part| {
            seconds.checked_mul(60)?.checked_add(part.parse().ok()?)
        })?
        .checked_mul(1_000)
}

/// Renders the most recent transcript within `max_chars`, oldest first.
#[must_use]
pub fn render_transcript(lines: &[TranscriptLine], names: &VoiceNames, max_chars: usize) -> String {
    let labels = SpeakerLabels::new(lines, names);
    let mut rendered = Vec::new();
    let mut used = 0;
    for line in lines.iter().rev() {
        let entry = format!(
            "[{}] {}: {}",
            format_offset(line.at_ms),
            labels.label(line),
            line.text.trim()
        );
        if used + entry.len() + 1 > max_chars && !rendered.is_empty() {
            break;
        }
        used += entry.len() + 1;
        rendered.push(entry);
    }
    rendered.reverse();
    rendered.join("\n")
}

#[cfg(test)]
mod tests {
    use super::super::{
        insights_system_prompt, meeting_notes_markdown, parse_insights, parse_meeting_notes,
    };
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
    fn transcript_keeps_the_most_recent_lines_within_budget() {
        let lines = vec![
            line(1, Speaker::Them, "first line that is fairly long", 1_000),
            line(2, Speaker::Me, "second", 65_000),
            line(3, Speaker::Them, "third?", 3_725_000),
        ];
        let all = render_transcript(&lines, &VoiceNames::new(), 10_000);
        assert_eq!(
            all,
            "[0:01] Them: first line that is fairly long\n[1:05] Me: second\n[1:02:05] Them: third?"
        );
        let recent = render_transcript(&lines, &VoiceNames::new(), 45);
        assert_eq!(recent, "[1:05] Me: second\n[1:02:05] Them: third?");
    }

    #[test]
    fn the_other_sides_voices_are_named_only_when_there_are_several() {
        let mut lines = vec![
            line(1, Speaker::Them, "Welcome to the show.", 0),
            line(2, Speaker::Me, "Thanks for having me.", 2_000),
        ];
        lines[0].voice = Some(0);
        assert!(!has_several_voices(&lines));
        assert_eq!(
            render_transcript(&lines, &VoiceNames::new(), 1_000),
            "[0:00] Them: Welcome to the show.\n[0:02] Me: Thanks for having me."
        );
        let mut guest = line(3, Speaker::Them, "Happy to be here.", 4_000);
        guest.voice = Some(1);
        lines.push(guest);
        assert!(has_several_voices(&lines));
        let rendered = render_transcript(&lines, &VoiceNames::new(), 1_000);
        assert!(rendered.contains("[0:00] Them A: Welcome"));
        assert!(rendered.contains("[0:04] Them B: Happy"));
        assert!(rendered.contains("[0:02] Me: Thanks"));
        let notes = meeting_notes_markdown(
            "Show",
            "2026-10-13 09:00",
            5_000,
            None,
            &lines,
            &VoiceNames::new(),
            &[],
        );
        assert!(notes.contains("**[0:04] Them B:** Happy to be here."));
        assert!(notes.contains("**[0:02] You:** Thanks"));
        assert!(!notes.contains("**With:**"));
    }

    #[test]
    fn named_voices_are_labeled_by_name_everywhere() {
        let mut lines = vec![
            line(1, Speaker::Them, "I'm Sam, I run the show.", 0),
            line(2, Speaker::Me, "Thanks, Sam.", 2_000),
            line(3, Speaker::Them, "And I'm Joey.", 4_000),
            line(4, Speaker::Them, "Mm.", 5_000),
        ];
        lines[0].voice = Some(0);
        lines[2].voice = Some(1);
        let names = VoiceNames::from([(0, "Sam Lee".to_owned())]);
        let labels = SpeakerLabels::new(&lines, &names);
        assert_eq!(labels.display(&lines[0]), "Sam Lee");
        assert_eq!(labels.display(&lines[2]), "Them B");
        assert_eq!(labels.display(&lines[1]), "You");
        // A line without a voice among several voices stays unnamed.
        assert_eq!(labels.display(&lines[3]), "Them");
        assert_eq!(labels.voice_of(&lines[3]), None);
        assert_eq!(labels.label(&lines[0]), "Them A (Sam Lee)");
        assert_eq!(labels.voices(&lines), vec![0, 1]);
        let rendered = render_transcript(&lines, &names, 1_000);
        assert!(rendered.contains("[0:00] Them A (Sam Lee): I'm Sam"));
        assert!(rendered.contains("[0:04] Them B: And I'm Joey."));
        let notes =
            meeting_notes_markdown("Show", "2026-10-13 09:00", 6_000, None, &lines, &names, &[]);
        assert!(notes.contains("- **With:** Sam Lee\n"));
        assert!(notes.contains("**[0:00] Sam Lee:** I'm Sam"));
        assert_eq!(parse_meeting_notes(&notes).with, "Sam Lee");
        assert_eq!(given_name("Sam Lee"), "Sam");

        // Model-written labels map back to voices.
        assert_eq!(labels.voice_for_label("Them B"), Some(1));
        assert_eq!(labels.voice_for_label("them a (Sam Lee)"), Some(0));
        assert_eq!(labels.voice_for_label("Them"), None);
        assert_eq!(labels.voice_for_label("Me"), None);
        assert_eq!(labels.voice_for_label("Them AB"), None);

        // With one voice, every line from the other side is that person.
        let mut one = vec![
            line(1, Speaker::Them, "Hi there.", 0),
            line(2, Speaker::Them, "Yes.", 1_000),
        ];
        one[0].voice = Some(2);
        let names = VoiceNames::from([(2, "Ana".to_owned())]);
        let labels = SpeakerLabels::new(&one, &names);
        assert!(!labels.several_voices());
        assert_eq!(labels.display(&one[1]), "Ana");
        assert_eq!(labels.label(&one[1]), "Them (Ana)");
        assert_eq!(labels.voice_for_label("Them"), Some(2));
        assert_eq!(labels.voice_for_label("Them A"), Some(2));
        assert_eq!(labels.voice_label(2), "Them");
    }

    #[test]
    fn only_plausible_names_are_taken_from_models() {
        assert_eq!(clean_person_name(" Sam Lee "), Some("Sam Lee".into()));
        assert_eq!(clean_person_name("\"Sam\"."), Some("Sam".into()));
        assert_eq!(clean_person_name("Sam Lee (Guest)"), Some("Sam Lee".into()));
        assert_eq!(clean_person_name("Sam Lee | Acme"), Some("Sam Lee".into()));
        assert_eq!(
            clean_person_name("José Álvarez"),
            Some("José Álvarez".into())
        );
        for bad in [
            "",
            "null",
            "Unknown",
            "Host",
            "Them A",
            "Speaker 2",
            "the interviewer",
            "sam@acme.com",
            "User 1234",
            "A very long phrase that is not a name",
        ] {
            assert_eq!(clean_person_name(bad), None, "{bad}");
        }
        let insights = parse_insights(
            "{\"topic\":\"Intro\",\"speakers\":{\"Them A\":\"Sam\",\"Them B\":null,\"Them C\":\"Unknown\"}}",
        )
        .unwrap();
        assert_eq!(
            insights.speakers,
            BTreeMap::from([("Them A".to_owned(), "Sam".to_owned())])
        );
        let odd = parse_insights("{\"topic\":\"Intro\",\"speakers\":[\"Sam\"]}").unwrap();
        assert!(odd.speakers.is_empty());
        assert!(insights_system_prompt().contains("\"speakers\""));
    }

    #[test]
    fn a_name_is_heard_only_as_a_word_of_its_own() {
        assert!(mentions_name(
            "James, can you take that one?",
            "James Gosnell"
        ));
        assert!(mentions_name("what does james think", "James"));
        assert!(!mentions_name("That was the Jameson account.", "James"));
        assert!(!mentions_name("Anything else?", ""));
        assert!(!mentions_name("A plan B", "A"));
    }
}
