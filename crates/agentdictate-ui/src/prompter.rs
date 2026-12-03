//! Follows the user's voice through the line to say, so the bar can show the
//! words they need next and nothing else.
//!
//! Transcribed words say for certain where the user is, but arrive a few at a
//! time, up to a second and a half late. The microphone's level is immediate. So the position moves
//! with the voice as it is heard, and the words confirm or correct it: it
//! never runs more than a few words past the last one confirmed, and it waits
//! when the user says something that is not in the line.

use std::ops::Range;

/// The longest phrase shown at once; fits the bar's width.
const PHRASE_CHARS: usize = 52;
/// A phrase ends with its sentence or at a comma once it is this long.
const SHORT_PHRASE_CHARS: usize = 20;
/// How fast people read a line aloud.
const WORDS_PER_SECOND: f32 = 3.0;
/// How far the voice alone may move past the last word confirmed.
const LEAD_WORDS: f32 = 3.0;
/// A pause this long ends a stretch of speech.
const PAUSE_SECS: f32 = 0.6;
/// Speaking this long with no words arriving means nothing is transcribing
/// the microphone as it happens, so the voice alone sets the pace.
const UNHEARD_SECS: f32 = 2.5;
/// A word this close is simply the next one; farther is a jump, which a
/// second word must confirm.
const NEAR_WORDS: usize = 4;
const JUMP_WORDS: usize = 24;
/// How soon after a jump its confirming word must come.
const JUMP_CONFIRM_WORDS: usize = 4;
/// Silence after the last word before the line leaves.
const FINISHED_SECS: f32 = 1.2;
/// How long a line may go without a word of it being said.
const UNUSED_SECS: f32 = 30.0;
/// The other side replying with this many words takes the conversation on.
const REPLY_WORDS: usize = 4;

/// Longer words too common to say where in the line the user is.
const COMMON_WORDS: [&str; 24] = [
    "about", "also", "been", "dont", "from", "have", "into", "just", "like", "more", "really",
    "some", "that", "thats", "them", "then", "they", "this", "what", "when", "will", "with",
    "would", "your",
];

#[derive(Clone, Debug)]
struct Word {
    text: String,
    /// What the word sounds like in a transcript; "30-day" has two.
    keys: Vec<String>,
}

impl Word {
    fn is(&self, spoken: &str) -> bool {
        self.keys.iter().any(|key| {
            let (short, long) = if key.len() < spoken.len() {
                (key.as_str(), spoken)
            } else {
                (spoken, key.as_str())
            };
            // "month" and "months" are the same word here.
            short == long
                || (short.len() >= 4 && long.len() - short.len() <= 2 && long.starts_with(short))
        })
    }
}

/// Words as a transcript would have them: lowercase, without punctuation.
fn keys(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace(['\'', '\u{2019}', ','], "")
        .split(|character: char| !character.is_alphanumeric())
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a word says where in the line the user is.
fn telling(word: &str) -> bool {
    word.chars().any(|character| character.is_ascii_digit())
        || (word.chars().count() >= 4 && !COMMON_WORDS.contains(&word))
}

/// A line of an answer without its markdown.
fn plain(line: &str) -> String {
    let line = line.replace("**", "").replace('`', "");
    line.trim()
        .trim_start_matches(['-', '*', '\u{2022}', '#', '>'])
        .trim()
        .trim_matches(['"', '\u{201c}', '\u{201d}'])
        .to_owned()
}

/// What the bar shows: the phrase being said and the one after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    /// Which phrase of the line this is.
    pub index: usize,
    pub phrase: String,
    /// How many bytes of `phrase` have been said.
    pub said: usize,
    pub next: String,
}

#[derive(Clone, Debug, Default)]
pub struct Prompter {
    line: String,
    words: Vec<Word>,
    phrases: Vec<Range<usize>>,
    /// Words of the line the transcript says were said.
    matched: usize,
    /// Words of the line said so far, as far as the voice tells.
    position: f32,
    /// `matched` when the utterance in progress began.
    utterance_from: usize,
    /// Words of that utterance said before the line was there to read.
    utterance_skip: usize,
    utterance_words: usize,
    /// Words arrive while the user speaks, so finished lines add nothing.
    streaming: bool,
    /// Seconds spoken since the last words arrived.
    unheard: f32,
    /// Seconds since the user last spoke.
    silence: f32,
    /// Seconds since the line was written or a word of it was said.
    unused: f32,
    moved_on: bool,
}

impl Prompter {
    /// A line not yet written, for a user who may be speaking already.
    #[must_use]
    pub fn new(speaking_now: &str) -> Self {
        let words = keys(speaking_now).len();
        Self {
            utterance_skip: words,
            utterance_words: words,
            ..Self::default()
        }
    }

    /// The line so far. What the user has already said stays said as it
    /// grows; a correction goes back to the first word it changed.
    pub fn set_line(&mut self, line: &str) {
        if line == self.line {
            return;
        }
        line.clone_into(&mut self.line);
        let mut words: Vec<Word> = Vec::new();
        let mut phrases = Vec::new();
        for line in line.lines().map(plain) {
            let from = words.len();
            words.extend(line.split_whitespace().map(|text| Word {
                text: text.to_owned(),
                keys: keys(text),
            }));
            phrases.extend(split_phrases(&words, from));
        }
        let kept = self
            .words
            .iter()
            .zip(&words)
            .take_while(|(old, new)| old.keys == new.keys)
            .count();
        if kept < self.matched {
            self.matched = kept;
            self.utterance_skip = self.utterance_words;
        }
        self.position = self.position.min(kept as f32);
        self.utterance_from = self.utterance_from.min(self.matched);
        self.words = words;
        self.phrases = phrases;
        self.silence = 0.0;
        self.unused = 0.0;
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// The user's words so far in the utterance in progress; empty once its
    /// line is final.
    pub fn hear(&mut self, partial: &str) {
        let spoken = keys(partial);
        if spoken.is_empty() {
            self.utterance_skip = 0;
            self.utterance_words = 0;
            self.unheard = 0.0;
            self.utterance_from = self.matched;
            // All of it is transcribed now: words only the voice suggested
            // were not from the line. The phrase shown never goes back.
            if let Some(phrase) = self.phrase_index() {
                self.position = (self.matched as f32).max(self.phrases[phrase].start as f32);
            }
            return;
        }
        self.streaming = true;
        self.follow(&spoken);
    }

    /// A finished line of the user's, for when words do not arrive live.
    pub fn hear_line(&mut self, line: &str) {
        if !self.streaming {
            self.follow(&keys(line));
            self.hear("");
        }
    }

    fn follow(&mut self, spoken: &[String]) {
        self.utterance_words = spoken.len();
        self.unheard = 0.0;
        let matched = self.align(spoken.get(self.utterance_skip..).unwrap_or_default());
        if matched > self.matched {
            self.matched = matched;
            self.unused = 0.0;
            self.move_to(matched as f32);
        }
    }

    /// The other side finished a line.
    pub fn hear_them(&mut self, line: &str) {
        let answered = self.matched * 2 >= self.words.len().max(1);
        if answered && self.silence >= PAUSE_SECS && keys(line).len() >= REPLY_WORDS {
            self.moved_on = true;
        }
    }

    /// Moves with the voice for `secs` seconds.
    pub fn advance(&mut self, secs: f32, speaking: bool) {
        self.unused += secs;
        if !speaking {
            self.silence += secs;
            if self.silence >= PAUSE_SECS {
                self.unheard = 0.0;
            }
            return;
        }
        self.silence = 0.0;
        self.unheard += secs;
        let limit = if self.unheard >= UNHEARD_SECS {
            f32::INFINITY
        } else {
            self.matched as f32 + LEAD_WORDS
        };
        self.move_to((self.position + secs * WORDS_PER_SECOND).min(limit));
    }

    /// The position only moves forward, and not past the line.
    fn move_to(&mut self, position: f32) {
        self.position = position.min(self.words.len() as f32).max(self.position);
    }

    /// Whether the line has been said, give or take a last word misheard.
    #[must_use]
    pub fn is_said(&self) -> bool {
        !self.words.is_empty() && self.position >= self.words.len().saturating_sub(2).max(1) as f32
    }

    fn phrase_index(&self) -> Option<usize> {
        let said = self.position as usize;
        self.phrases
            .iter()
            .position(|phrase| said < phrase.end)
            .or_else(|| self.phrases.len().checked_sub(1))
    }

    /// Whether the line has done its job. `written` is whether all of it has
    /// arrived.
    #[must_use]
    pub fn is_over(&self, written: bool) -> bool {
        written
            && (self.moved_on
                || (self.is_said() && self.silence >= FINISHED_SECS)
                || self.unused >= UNUSED_SECS)
    }

    #[must_use]
    pub fn cue(&self) -> Option<Cue> {
        let said = self.position as usize;
        let index = self.phrase_index()?;
        let range = self.phrases[index].clone();
        let text = |words: &[Word]| {
            words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        Some(Cue {
            index,
            said: text(&self.words[range.start..said.clamp(range.start, range.end)]).len(),
            phrase: text(&self.words[range]),
            next: self
                .phrases
                .get(index + 1)
                .map(|next| text(&self.words[next.clone()]))
                .unwrap_or_default(),
        })
    }

    /// How many words of the line have been said once `spoken` is, whether
    /// read out or put in the user's own words.
    fn align(&self, spoken: &[String]) -> usize {
        let find = |from: usize, within: usize, word: &str| {
            self.words[from..]
                .iter()
                .take(within)
                .position(|candidate| candidate.is(word))
                .map(|step| from + step + 1)
        };
        let mut at = self.utterance_from;
        let mut jump: Option<(usize, usize)> = None;
        for (index, word) in spoken.iter().enumerate() {
            let telling = telling(word);
            if let Some(next) = find(at, if telling { NEAR_WORDS } else { 1 }, word) {
                at = next;
                continue;
            }
            if !telling {
                continue;
            }
            if let Some((landing, since)) = jump
                && index - since <= JUMP_CONFIRM_WORDS
                && let Some(next) = find(landing, NEAR_WORDS, word)
            {
                at = next;
                jump = None;
                continue;
            }
            jump = find(at, JUMP_WORDS, word).map(|landing| (landing, index));
        }
        at
    }
}

/// Splits `words[from..]` where a reader would breathe.
fn split_phrases(words: &[Word], from: usize) -> Vec<Range<usize>> {
    let mut phrases = Vec::new();
    let mut start = from;
    while start < words.len() {
        let mut end = start;
        let mut chars = 0;
        let mut pause = None;
        while let Some(word) = words.get(end) {
            let length = word.text.chars().count() + usize::from(end > start);
            if end > start && chars + length > PHRASE_CHARS {
                end = pause.unwrap_or(end);
                break;
            }
            chars += length;
            end += 1;
            if chars < SHORT_PHRASE_CHARS {
                continue;
            }
            let text = word.text.trim_end_matches(['"', '\u{201d}', ')']);
            if text.ends_with(['.', '?', '!']) {
                break;
            }
            if text.ends_with([',', ';', ':', '\u{2014}', '\u{2013}']) {
                pause = Some(end);
            }
        }
        phrases.push(start..end);
        start = end;
    }
    phrases
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "It's **$200 a month** per location, with no setup fee, and you can cancel \
any time. Most teams your size start with one location, then add the rest after the first month.";

    fn prompter() -> Prompter {
        let mut prompter = Prompter::new("");
        prompter.set_line(LINE);
        prompter
    }

    fn phrase(prompter: &Prompter) -> String {
        prompter.cue().expect("a phrase").phrase
    }

    /// Speaks `text` at a reading pace with its words arriving late, as live
    /// transcription delivers them.
    fn say(prompter: &mut Prompter, text: &str) {
        let words: Vec<&str> = text.split_whitespace().collect();
        for tick in 0..=(words.len() as f32 / WORDS_PER_SECOND / 0.05) as usize {
            prompter.advance(0.05, true);
            let heard = (tick as f32 * 0.05 - 0.6) * WORDS_PER_SECOND;
            if heard >= 1.0 {
                prompter.hear(&words[..(heard as usize).min(words.len())].join(" "));
            }
        }
        prompter.advance(0.05, false);
        prompter.hear(text);
        prompter.hear("");
    }

    #[test]
    fn a_line_is_shown_in_phrases_that_break_where_a_reader_breathes() {
        let prompter = prompter();
        let cue = prompter.cue().unwrap();
        assert_eq!(
            cue.phrase,
            "It's $200 a month per location, with no setup fee,"
        );
        assert_eq!(cue.next, "and you can cancel any time.");
        assert_eq!(cue.said, 0);
        for phrase in &prompter.phrases {
            let text: Vec<&str> = prompter.words[phrase.clone()]
                .iter()
                .map(|word| word.text.as_str())
                .collect();
            assert!(text.join(" ").chars().count() <= PHRASE_CHARS);
        }
    }

    #[test]
    fn bullets_are_phrases_of_their_own_without_their_marks() {
        let mut prompter = Prompter::new("");
        prompter.set_line("\u{201c}Yes, it does.\u{201d}\n\n- **SSO** is included");
        let cue = prompter.cue().unwrap();
        assert_eq!(cue.phrase, "Yes, it does.");
        assert_eq!(cue.next, "SSO is included");
    }

    #[test]
    fn the_position_moves_with_the_voice_before_any_word_arrives() {
        let mut prompter = prompter();
        for _ in 0..10 {
            prompter.advance(0.05, true);
        }
        assert_eq!(prompter.cue().unwrap().said, "It's".len());
    }

    #[test]
    fn reading_the_line_goes_through_every_phrase_and_then_it_leaves() {
        let mut prompter = prompter();
        say(
            &mut prompter,
            "It's $200 a month per location with no setup fee",
        );
        assert_eq!(phrase(&prompter), "and you can cancel any time.");
        assert!(!prompter.is_over(true));
        say(
            &mut prompter,
            "and you can cancel any time. Most teams your size start with one location, then add the rest after the first month.",
        );
        assert!(!prompter.is_over(true));
        prompter.advance(1.3, false);
        assert!(!prompter.is_over(false), "the rest may still be coming");
        assert!(prompter.is_over(true));
    }

    #[test]
    fn the_users_own_wording_moves_to_where_they_are_and_never_back() {
        let mut prompter = prompter();
        say(
            &mut prompter,
            "Yeah so honestly most people your size just start with a single location",
        );
        assert_eq!(
            phrase(&prompter),
            "then add the rest after the first month."
        );
        say(&mut prompter, "it's two hundred a month by the way");
        assert_eq!(
            phrase(&prompter),
            "then add the rest after the first month."
        );
    }

    #[test]
    fn saying_something_else_keeps_the_first_phrase_up() {
        let mut prompter = prompter();
        say(
            &mut prompter,
            "That's a really good question, let me think about how we handle it for people like you",
        );
        assert_eq!(
            phrase(&prompter),
            "It's $200 a month per location, with no setup fee,"
        );
        assert_eq!(prompter.cue().unwrap().said, 0, "none of it was said");
    }

    #[test]
    fn one_shared_word_far_ahead_is_not_a_jump() {
        let mut prompter = prompter();
        say(&mut prompter, "So for the first");
        assert_eq!(prompter.matched, 0);
    }

    #[test]
    fn without_live_words_the_voice_sets_the_pace() {
        let mut prompter = prompter();
        for _ in 0..100 {
            prompter.advance(0.05, true);
        }
        assert_eq!(phrase(&prompter), "and you can cancel any time.");
    }

    #[test]
    fn words_said_before_the_line_arrived_do_not_count() {
        let mut prompter = Prompter::new("Is it $200 a month");
        prompter.set_line(LINE);
        prompter.hear("Is it $200 a month");
        assert_eq!(prompter.matched, 0);
        prompter.hear("Is it $200 a month yeah it's $200");
        assert_eq!(prompter.matched, 2);
    }

    #[test]
    fn a_growing_line_keeps_its_place_and_a_correction_returns_to_what_changed() {
        let mut prompter = Prompter::new("");
        prompter.set_line("It's $200 a month per loc");
        prompter.hear("It's $200 a month");
        prompter.set_line("It's $200 a month per location");
        assert_eq!(prompter.matched, 4);
        prompter.set_line("It's $300 a month per location");
        assert_eq!((prompter.matched, prompter.position), (1, 1.0));
    }

    #[test]
    fn the_line_leaves_when_the_conversation_moves_on_or_nobody_uses_it() {
        let mut prompter = prompter();
        prompter.hear_them("And how long is the contract for that?");
        assert!(!prompter.is_over(true), "they are still asking");
        say(
            &mut prompter,
            "That's a really good question, let me pull that up for you right now",
        );
        prompter.hear_them("Sure, take your time with it.");
        assert!(!prompter.is_over(true), "they are waiting for it");
        prompter.advance(31.0, true);
        assert!(prompter.is_over(true), "talking about something else");

        let mut prompter = super::tests::prompter();
        say(
            &mut prompter,
            "It's $200 a month, no setup fee, cancel any time, and most teams your size start with one",
        );
        prompter.hear_them("Oh okay, that's great.");
        assert!(!prompter.is_over(true), "the user is still going");
        prompter.advance(0.7, false);
        prompter.hear_them("Great, that works for us.");
        assert!(prompter.is_over(true), "they took it from there");
    }

    #[test]
    fn sounds_without_words_do_not_carry_the_line_away() {
        let mut prompter = prompter();
        for _ in 0..8 {
            prompter.advance(1.5, true);
            prompter.advance(0.7, false);
        }
        assert!(prompter.cue().unwrap().index == 0);
    }

    /// The line read aloud through the real session: when each word began,
    /// and the words AssemblyAI had returned by when, in milliseconds.
    #[test]
    fn a_real_reading_is_followed_within_a_word_or_so() {
        const BEGAN: [u64; 32] = [
            100, 315, 1_395, 1_455, 1_770, 1_960, 3_035, 3_255, 3_455, 3_825, 4_505, 4_665, 4_790,
            4_980, 5_410, 5_640, 6_920, 7_235, 7_560, 7_715, 8_080, 8_425, 8_600, 8_840, 9_895,
            10_085, 10_295, 10_410, 10_705, 11_065, 11_155, 11_530,
        ];
        const SILENT: [(u64, u64); 4] = [
            (2_600, 3_000),
            (4_200, 4_480),
            (6_050, 6_900),
            (9_400, 9_880),
        ];
        const HEARD: [(u64, &str); 12] = [
            (905, "It's"),
            (2_083, "It's $200 a month per"),
            (3_200, "It's $200 a month per location."),
            (3_577, "It's $200 a month per location. With no"),
            (4_780, "It's $200 a month per location. With no setup fee,"),
            (
                6_023,
                "It's $200 a month per location. With no setup fee, and you can cancel anytime.",
            ),
            (6_917, ""),
            (7_286, "We"),
            (8_599, "Most teams your size start"),
            (10_053, "Most teams your size start with one location,"),
            (
                11_253,
                "Most teams your size start with one location, then add the rest after",
            ),
            (12_640, ""),
        ];
        let mut prompter = prompter();
        let mut errors = Vec::new();
        let mut heard = HEARD.iter().peekable();
        for now in (0..12_000).step_by(33) {
            while let Some((_, words)) = heard.next_if(|(at, _)| *at <= now) {
                prompter.hear(words);
            }
            let silent = SILENT.iter().any(|(from, to)| (*from..*to).contains(&now));
            prompter.advance(0.033, now >= 140 && !silent);
            let said = BEGAN.iter().skip(1).filter(|began| **began <= now).count();
            errors.push((prompter.position as usize).abs_diff(said));
        }
        let mean = errors.iter().sum::<usize>() as f32 / errors.len() as f32;
        let worst = errors.iter().max().unwrap();
        assert!(mean < 1.4 && *worst <= 4, "mean {mean}, worst {worst}");
        // The last words come with the final line, and then it is over.
        prompter.hear("Most teams your size start with one location, then add the rest after the first month.");
        prompter.hear("");
        assert_eq!(prompter.matched, prompter.words.len());
        prompter.advance(1.3, false);
        assert!(prompter.is_over(true));
    }
}
