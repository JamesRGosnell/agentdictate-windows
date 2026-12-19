//! Saved meetings, as listed and opened in the Meetings page.

use agentdictate_core::MeetingNotes;

/// A saved meeting in the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeetingNoteViewModel {
    /// The notes file name, which identifies the meeting.
    pub id: String,
    pub title: String,
    pub started: String,
    pub duration: String,
    /// The summary's opening sentence.
    pub overview: String,
    /// The other side's people, when they were named.
    pub with: String,
    /// The whole notes in lower case, for search.
    pub search_text: String,
    /// What the user promised in the meeting, and whether each is done.
    pub promises: Vec<(String, bool)>,
    /// The share of the words the user spoke, in percent.
    pub talk_share: Option<u8>,
}

/// Someone the user has met, across saved meetings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonViewModel {
    pub name: String,
    pub meetings: usize,
    /// The date of the latest meeting with them.
    pub last: String,
    /// What the user still owes after meetings with them.
    pub open: usize,
}

/// Something the user promised in a meeting and has not ticked off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPromiseViewModel {
    pub meeting_id: String,
    pub meeting: String,
    /// The promise's place in its meeting's list.
    pub index: usize,
    pub text: String,
}

/// An answer to a question asked across all meetings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingsAnswer {
    pub question: String,
    /// Markdown.
    pub answer: String,
}

impl MeetingNoteViewModel {
    #[must_use]
    pub fn from_notes(id: impl Into<String>, notes: &MeetingNotes) -> Self {
        Self {
            id: id.into(),
            title: notes.title.clone(),
            started: notes.started.clone(),
            duration: notes.duration.clone(),
            overview: notes.overview(),
            with: notes.with.clone(),
            search_text: String::new(),
            promises: notes.promises.clone(),
            talk_share: notes.talk_share(),
        }
    }

    /// The people this meeting was with.
    #[must_use]
    pub fn people(&self) -> Vec<&str> {
        self.with
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect()
    }

    /// The meeting's date, without its time.
    #[must_use]
    pub fn date(&self) -> &str {
        self.started.split(' ').next().unwrap_or_default()
    }

    /// The notes' text searched for this meeting; set when the notes are
    /// read.
    #[must_use]
    pub fn with_search_text(mut self, markdown: &str) -> Self {
        self.search_text = markdown.to_lowercase();
        self
    }

    /// Whether every word of a query appears in the meeting's notes.
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        let fallback;
        let text = if self.search_text.is_empty() {
            fallback = format!(
                "{} {} {} {}",
                self.title, self.overview, self.with, self.started
            )
            .to_lowercase();
            &fallback
        } else {
            &self.search_text
        };
        query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }

    /// "2026-10-13 09:00 · 11:33", leaving out what is unknown.
    #[must_use]
    pub fn metadata(&self) -> String {
        metadata(&self.started, &self.duration)
    }

    /// When the meeting was and how long, as a person would say it.
    #[must_use]
    pub fn when(&self) -> String {
        friendly_when(&self.started, &self.duration)
    }
}

/// An opened meeting: its notes in Markdown sections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeetingDetailViewModel {
    pub id: String,
    pub title: String,
    pub started: String,
    pub duration: String,
    /// The other side's people, when they were named.
    pub with: String,
    pub summary: String,
    pub follow_up: Option<String>,
    pub answers: String,
    pub transcript: String,
    /// What the user promised, and whether each is done.
    pub promises: Vec<(String, bool)>,
    /// What the user typed during the meeting, in Markdown.
    pub my_notes: String,
    /// How the user spoke, in Markdown.
    pub scorecard: String,
    /// Leadlord is set up, so this meeting can be sent to it.
    pub leadlord_ready: bool,
    /// The meeting has just ended: its summary and email are being written
    /// and will appear here.
    pub summary_pending: bool,
}

impl MeetingDetailViewModel {
    #[must_use]
    pub fn from_notes(id: impl Into<String>, notes: MeetingNotes) -> Self {
        Self {
            id: id.into(),
            title: notes.title,
            started: notes.started,
            duration: notes.duration,
            with: notes.with,
            summary: notes.summary,
            follow_up: notes.follow_up,
            answers: notes.answers,
            transcript: notes.transcript,
            promises: notes.promises,
            my_notes: notes.my_notes,
            scorecard: notes.scorecard,
            leadlord_ready: false,
            summary_pending: false,
        }
    }

    /// Whether this meeting can be sent to Leadlord: it is set up, and
    /// something was said.
    #[must_use]
    pub fn can_send_to_leadlord(&self) -> bool {
        // It is sent whole, so not before its summary is written.
        self.leadlord_ready && !self.summary_pending && self.transcript.contains("**[")
    }

    /// Whether an email can be written for this meeting: it has none yet,
    /// and something was said in it.
    #[must_use]
    pub fn can_write_email(&self) -> bool {
        self.follow_up.is_none() && !self.summary_pending && self.transcript.contains("**[")
    }

    /// The meeting without its transcript, as Markdown to paste into a
    /// document, a CRM, or a chat.
    #[must_use]
    pub fn export_markdown(&self) -> String {
        let mut text = format!("# {}\n\n{}\n", self.title, self.metadata());
        if !self.with.trim().is_empty() {
            text.push_str(&format!("With {}\n", self.with.trim()));
        }
        if !self.summary.trim().is_empty() {
            text.push_str(&format!("\n{}\n", self.summary.trim()));
        }
        if !self.promises.is_empty() {
            text.push_str("\n**Your commitments**\n");
            for (promise, done) in &self.promises {
                text.push_str(&format!(
                    "- [{}] {promise}\n",
                    if *done { 'x' } else { ' ' }
                ));
            }
        }
        if !self.my_notes.trim().is_empty() {
            text.push_str(&format!("\n**Your notes**\n{}\n", self.my_notes.trim()));
        }
        if let Some(email) = &self.follow_up {
            text.push_str(&format!("\n**Follow-up email**\n{}\n", email.trim()));
        }
        text
    }

    #[must_use]
    pub fn metadata(&self) -> String {
        metadata(&self.started, &self.duration)
    }

    /// When the meeting was and how long, as a person would say it.
    #[must_use]
    pub fn when(&self) -> String {
        friendly_when(&self.started, &self.duration)
    }

    /// The summary as its opening and the headed parts after it.
    #[must_use]
    pub fn summary_sections(&self) -> Vec<NotesSection> {
        notes_sections(&self.summary)
    }

    /// The transcript line by line, or nothing when it is not in the shape
    /// the copilot saves.
    #[must_use]
    pub fn transcript_rows(&self) -> Vec<TranscriptRow> {
        transcript_rows(&self.transcript)
    }
}

/// A part of a meeting's summary: what comes under one heading, or the
/// opening before the first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotesSection {
    pub heading: Option<String>,
    /// Markdown.
    pub body: String,
}

/// One saved transcript line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptRow {
    /// "4:07", into the meeting.
    pub time: String,
    pub speaker: String,
    pub text: String,
    /// The user said it.
    pub mine: bool,
}

/// Splits notes at their headings: a `#` heading, or a line that is bold
/// from end to end, which is how the summary is written.
fn notes_sections(markdown: &str) -> Vec<NotesSection> {
    let heading = |line: &str| -> Option<String> {
        let line = line.trim();
        let title = if let Some(rest) = line.strip_prefix('#') {
            rest.trim_start_matches('#').trim()
        } else {
            let inner = line.strip_prefix("**")?.strip_suffix("**")?;
            if inner.contains("**") {
                return None;
            }
            inner.trim().trim_end_matches(':')
        };
        (!title.is_empty()).then(|| title.to_owned())
    };
    let mut sections: Vec<NotesSection> = Vec::new();
    let mut current = NotesSection {
        heading: None,
        body: String::new(),
    };
    for line in markdown.lines() {
        if let Some(title) = heading(line) {
            if current.heading.is_some() || !current.body.trim().is_empty() {
                sections.push(current);
            }
            current = NotesSection {
                heading: Some(title),
                body: String::new(),
            };
        } else {
            current.body.push_str(line);
            current.body.push('\n');
        }
    }
    if current.heading.is_some() || !current.body.trim().is_empty() {
        sections.push(current);
    }
    for section in &mut sections {
        section.body = section.body.trim().to_owned();
    }
    sections
}

/// Reads `**[4:07] Name:** what they said` lines. Anything else means the
/// transcript is not the copilot's, and is left to be shown as written.
fn transcript_rows(markdown: &str) -> Vec<TranscriptRow> {
    let mut rows: Vec<TranscriptRow> = Vec::new();
    for line in markdown
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let parsed = line.strip_prefix("**[").and_then(|rest| {
            let (time, rest) = rest.split_once("] ")?;
            let (speaker, text) = rest.split_once(":**")?;
            Some((time, speaker, text))
        });
        match parsed {
            Some((time, speaker, text)) => {
                let speaker = speaker.trim();
                rows.push(TranscriptRow {
                    time: time.trim().to_owned(),
                    speaker: speaker.to_owned(),
                    text: text.trim().to_owned(),
                    mine: speaker.eq_ignore_ascii_case("you") || speaker.eq_ignore_ascii_case("me"),
                });
            }
            // A line that wrapped belongs to the one before it.
            None => match rows.last_mut() {
                Some(row) => {
                    row.text.push(' ');
                    row.text.push_str(line);
                }
                None => return Vec::new(),
            },
        }
    }
    rows
}

/// "Tue, Oct 13 · 9:00 AM · 32 min" from "2026-10-13 09:00" and "32:14".
/// What cannot be read is shown as it was written.
fn friendly_when(started: &str, duration: &str) -> String {
    let date = friendly_date(started.trim()).unwrap_or_else(|| started.trim().to_owned());
    let length = friendly_duration(duration.trim()).unwrap_or_else(|| duration.trim().to_owned());
    [date, length]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{00b7} ")
}

fn friendly_date(started: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (date, time) = match started.split_once(' ') {
        Some((date, time)) => (date, Some(time.trim())),
        None => (started, None),
    };
    let mut parts = date.split('-').map(|part| part.parse::<u32>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Sakamoto's day of the week.
    const OFFSETS: [u32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let weekday = (y + y / 4 - y / 100 + y / 400 + OFFSETS[month as usize - 1] + day) % 7;
    let mut text = format!(
        "{}, {} {day}",
        DAYS[weekday as usize],
        MONTHS[month as usize - 1]
    );
    if let Some((hour, minute)) = time.and_then(|time| time.split_once(':'))
        && let (Ok(hour), Ok(minute)) = (hour.parse::<u32>(), minute.parse::<u32>())
        && hour < 24
        && minute < 60
    {
        let half = if hour < 12 { "AM" } else { "PM" };
        let hour = match hour % 12 {
            0 => 12,
            hour => hour,
        };
        text.push_str(&format!(" \u{00b7} {hour}:{minute:02} {half}"));
    }
    Some(text)
}

/// "32 min" from "32:14", "1 h 5 min" from "1:05:10".
fn friendly_duration(duration: &str) -> Option<String> {
    let parts = duration
        .split(':')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let seconds = match parts.as_slice() {
        [minutes, seconds] => minutes * 60 + seconds,
        [hours, minutes, seconds] => hours * 3_600 + minutes * 60 + seconds,
        _ => return None,
    };
    let minutes = (seconds + 30) / 60;
    Some(match (minutes / 60, minutes % 60) {
        (0, 0) => "under a minute".to_owned(),
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    })
}

/// The Meetings page: saved meetings newest first, and the one opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeetingsViewModel {
    pub notes: Vec<MeetingNoteViewModel>,
    pub selected: Option<MeetingDetailViewModel>,
    /// The latest answer to a question asked across the meetings.
    pub answer: Option<MeetingsAnswer>,
    /// The meeting the user prepared, with how far its questions got.
    pub plan: Option<agentdictate_core::MeetingPlan>,
}

impl MeetingsViewModel {
    /// The people met most recently, each with how often and what is still
    /// owed to them.
    #[must_use]
    pub fn people(&self) -> Vec<PersonViewModel> {
        let mut people: Vec<PersonViewModel> = Vec::new();
        // Notes are newest first, so the first sighting is the latest.
        for note in &self.notes {
            let open = note.promises.iter().filter(|(_, done)| !done).count();
            for name in note.people() {
                match people
                    .iter_mut()
                    .find(|person| person.name.eq_ignore_ascii_case(name))
                {
                    Some(person) => {
                        person.meetings += 1;
                        person.open += open;
                    }
                    None => people.push(PersonViewModel {
                        name: name.to_owned(),
                        meetings: 1,
                        last: note.date().to_owned(),
                        open,
                    }),
                }
            }
        }
        people
    }

    /// Everything the user still owes, newest meeting first.
    #[must_use]
    pub fn open_promises(&self) -> Vec<OpenPromiseViewModel> {
        self.notes
            .iter()
            .flat_map(|note| {
                note.promises
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, done))| !done)
                    .map(|(index, (text, _))| OpenPromiseViewModel {
                        meeting_id: note.id.clone(),
                        meeting: match note.date() {
                            "" => note.title.clone(),
                            date => format!("{} \u{00b7} {date}", note.title),
                        },
                        index,
                        text: text.clone(),
                    })
            })
            .collect()
    }

    /// How much of the talking the user did lately: the latest meeting's
    /// share and the average over the last few, when at least two are known.
    #[must_use]
    pub fn talk_trend(&self) -> Option<String> {
        let shares: Vec<u8> = self
            .notes
            .iter()
            .filter_map(|note| note.talk_share)
            .take(5)
            .collect();
        let latest = *shares.first()?;
        if shares.len() < 2 {
            return None;
        }
        let average =
            shares.iter().map(|share| u32::from(*share)).sum::<u32>() / shares.len() as u32;
        Some(format!(
            "You spoke {latest}% of the words in your latest meeting; {average}% on average over the last {}.",
            shares.len()
        ))
    }

    /// The saved meetings matching a search, newest first.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<MeetingNoteViewModel> {
        self.notes
            .iter()
            .filter(|note| note.matches(query))
            .cloned()
            .collect()
    }
}

fn metadata(started: &str, duration: &str) -> String {
    [started.trim(), duration.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{00b7} ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_meeting_says_when_it_was_the_way_a_person_would() {
        assert_eq!(
            friendly_when("2026-10-13 09:00", "32:14"),
            "Tue, Oct 13 \u{00b7} 9:00 AM \u{00b7} 32 min"
        );
        assert_eq!(
            friendly_when("2026-12-18 15:05", "1:05:40"),
            "Fri, Dec 18 \u{00b7} 3:05 PM \u{00b7} 1 h 6 min"
        );
        assert_eq!(
            friendly_when("2026-01-01 00:30", "0:20"),
            "Thu, Jan 1 \u{00b7} 12:30 AM \u{00b7} under a minute"
        );
        // What is not a date is left as written.
        assert_eq!(friendly_when("last week", ""), "last week");
        assert_eq!(friendly_when("", ""), "");
    }

    #[test]
    fn a_summary_splits_at_its_bold_headings() {
        let sections = notes_sections(
            "Acme wants pricing.\n\n**Key points**\n- 200 seats: **$18**\n\n**Decisions:**\n- Pilot first\n\n## Next\nSend it.",
        );
        let shape: Vec<(Option<&str>, &str)> = sections
            .iter()
            .map(|section| (section.heading.as_deref(), section.body.as_str()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (None, "Acme wants pricing."),
                (Some("Key points"), "- 200 seats: **$18**"),
                (Some("Decisions"), "- Pilot first"),
                (Some("Next"), "Send it."),
            ]
        );
        // A line with bold words in it is not a heading.
        assert_eq!(notes_sections("**Dana** said **yes**").len(), 1);
        assert_eq!(notes_sections("**Dana** said **yes**")[0].heading, None);
    }

    #[test]
    fn a_saved_transcript_is_read_line_by_line() {
        let rows = transcript_rows(
            "**[0:04] Dana Ruiz:** Thanks for making time.\n\n**[0:11] You:** Happy to.\nLet me start.",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (
                rows[0].time.as_str(),
                rows[0].speaker.as_str(),
                rows[0].mine
            ),
            ("0:04", "Dana Ruiz", false)
        );
        assert_eq!(rows[1].text, "Happy to. Let me start.");
        assert!(rows[1].mine);
        // Something else is shown as written.
        assert!(transcript_rows("Just some notes.").is_empty());
    }

    #[test]
    fn meetings_are_found_by_every_word_of_a_search() {
        let note = |title: &str, notes: &str| {
            MeetingNoteViewModel {
                id: format!("{title}.md"),
                title: title.to_owned(),
                ..MeetingNoteViewModel::default()
            }
            .with_search_text(notes)
        };
        let meetings = MeetingsViewModel {
            notes: vec![
                note(
                    "Pilot planning",
                    "# Pilot planning\n- **With:** Sam Lee\nA 25-seat pilot.",
                ),
                note("Budget review", "# Budget review\nQ3 budget approved."),
            ],
            ..MeetingsViewModel::default()
        };
        let titles = |query: &str| {
            meetings
                .search(query)
                .into_iter()
                .map(|note| note.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(""), ["Pilot planning", "Budget review"]);
        assert_eq!(titles("sam PILOT"), ["Pilot planning"]);
        assert_eq!(titles("budget"), ["Budget review"]);
        assert!(titles("sam budget").is_empty());
        // Without the notes' text, the listed fields are searched.
        let listed = MeetingNoteViewModel {
            title: "Kickoff".into(),
            with: "Ana".into(),
            ..MeetingNoteViewModel::default()
        };
        assert!(listed.matches("ana kickoff"));
    }

    #[test]
    fn people_commitments_and_talk_share_are_gathered_across_meetings() {
        let note = |id: &str, with: &str, promises: &[(&str, bool)], share: Option<u8>| {
            MeetingNoteViewModel {
                id: format!("{id}.md"),
                title: id.to_owned(),
                started: "2026-11-03 09:00".into(),
                with: with.to_owned(),
                promises: promises
                    .iter()
                    .map(|(text, done)| ((*text).to_owned(), *done))
                    .collect(),
                talk_share: share,
                ..MeetingNoteViewModel::default()
            }
        };
        let meetings = MeetingsViewModel {
            notes: vec![
                note(
                    "Renewal",
                    "Sam Lee, Joey Tran",
                    &[("Send the contract", false), ("Share the deck", true)],
                    Some(40),
                ),
                note("Intro", "Sam Lee", &[("Send pricing", false)], Some(60)),
                note("Solo review", "", &[], None),
            ],
            ..MeetingsViewModel::default()
        };
        let people = meetings.people();
        assert_eq!(people.len(), 2);
        assert_eq!(
            people[0],
            PersonViewModel {
                name: "Sam Lee".into(),
                meetings: 2,
                last: "2026-11-03".into(),
                open: 2,
            }
        );
        assert_eq!(people[1].meetings, 1);
        let open = meetings.open_promises();
        assert_eq!(open.len(), 2);
        assert_eq!(open[0].text, "Send the contract");
        assert_eq!(
            (open[0].meeting_id.as_str(), open[0].index),
            ("Renewal.md", 0)
        );
        assert_eq!(open[1].text, "Send pricing");
        let trend = meetings.talk_trend().unwrap();
        assert!(trend.contains("40%") && trend.contains("50% on average over the last 2"));
        assert!(MeetingsViewModel::default().talk_trend().is_none());
    }

    #[test]
    fn a_meeting_exports_without_its_transcript() {
        let detail = MeetingDetailViewModel {
            title: "Renewal".into(),
            started: "2026-11-03 09:00".into(),
            with: "Sam Lee".into(),
            summary: "They will renew.".into(),
            promises: vec![("Send the contract".into(), false)],
            transcript: "SECRET TRANSCRIPT".into(),
            ..MeetingDetailViewModel::default()
        };
        let text = detail.export_markdown();
        assert!(text.starts_with("# Renewal\n"));
        assert!(text.contains("With Sam Lee"));
        assert!(text.contains("- [ ] Send the contract"));
        assert!(!text.contains("SECRET"));
    }
}
