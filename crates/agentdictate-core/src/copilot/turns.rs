use super::Situation;

pub(crate) const QUESTION_OPENERS: [&str; 24] = [
    "what", "why", "how", "when", "where", "who", "which", "can", "could", "would", "will",
    "should", "do", "does", "did", "is", "are", "was", "were", "have", "has", "tell", "explain",
    "walk",
];

const SMALL_TALK: [&str; 8] = [
    "how are you",
    "how's it going",
    "hows it going",
    "can you hear me",
    "can you see my screen",
    "you there",
    "how are things",
    "how have you been",
];

pub(crate) fn spoken_words(normalized: &str) -> Vec<&str> {
    normalized
        .split(|character: char| !character.is_alphanumeric() && character != '\'')
        .filter(|word| !word.is_empty())
        .collect()
}

/// True when a line from the other side says enough to judge whether the
/// user should respond: not a fragment, a greeting, or a connection check.
#[must_use]
pub fn worth_judging(text: &str) -> bool {
    let normalized = text.trim().to_lowercase();
    let words = spoken_words(&normalized);
    words.len() >= 4
        && !(SMALL_TALK.iter().any(|phrase| normalized.contains(phrase)) && words.len() < 9)
}

/// True when a line from the other side is very likely a substantive
/// question, worth drafting an answer to before the fast model confirms it.
#[must_use]
pub fn looks_like_question(text: &str) -> bool {
    if !worth_judging(text) {
        return false;
    }
    let normalized = text.trim().to_lowercase();
    let words = spoken_words(&normalized);
    let ends_with_question = normalized.trim_end().ends_with('?');
    let opener = words
        .first()
        .is_some_and(|first| QUESTION_OPENERS.contains(first));
    ends_with_question
        || (opener
            && words
                .first()
                .is_some_and(|first| matches!(*first, "tell" | "explain" | "walk")))
}

fn word_set(text: &str) -> std::collections::BTreeSet<String> {
    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| word.len() > 1)
        .map(str::to_owned)
        .collect()
}

/// Jaccard similarity of two utterances' word sets, used to drop microphone
/// lines that are speaker echo of the other side.
#[must_use]
pub fn utterance_similarity(left: &str, right: &str) -> f32 {
    let left = word_set(left);
    let right = word_set(right);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let shared = left.intersection(&right).count();
    let union = left.union(&right).count();
    shared as f32 / union as f32
}

/// Microphone lines this similar to a concurrent system-audio line are echo.
pub const ECHO_SIMILARITY: f32 = 0.55;

/// Microphone lines whose words mostly appear in what the other side just
/// said are echo fragments, however short.
pub const ECHO_CONTAINMENT: f32 = 0.6;

/// Share of a microphone line's words that also appear in `theirs`.
///
/// Speaker echo usually reaches the transcript as a fragment of a longer
/// system-audio line, which word-set similarity scores low because the
/// fragment is a small part of the union.
#[must_use]
pub fn echo_containment(mine: &str, theirs: &str) -> f32 {
    let mine = word_set(mine);
    if mine.is_empty() {
        return 0.0;
    }
    let theirs = word_set(theirs);
    mine.intersection(&theirs).count() as f32 / mine.len() as f32
}

/// True when a microphone line repeats what the other side said nearby.
#[must_use]
pub fn is_echo_of(mine: &str, theirs: &str) -> bool {
    echo_containment(mine, theirs) >= ECHO_CONTAINMENT
        || utterance_similarity(mine, theirs) >= ECHO_SIMILARITY
}

/// System prompt deciding whether the other side's latest line calls for the
/// user to respond now, with help.
#[must_use]
pub const fn turn_judge_system_prompt() -> &'static str {
    "During a live call, you decide whether to show the user (\"Me\") an AI answer to the latest line from \"Them\". Showing one interrupts Me, so answer true only when ALL of these hold: (1) the line is addressed to Me: not to someone else by name, not to an audience or a whole group (\"does anyone know...\", \"are we using...\") unless Me is clearly the one expected to answer, not a host asking a guest, and not part of a recording, podcast, or webinar Me is only watching. Me's microphone can also carry another person in the room with Me; when Them talks to or about that person (by another name, as \"she\" or \"he\", or about their life), it is not addressed to Me. (2) it asks Me for something Me must reply to now: a question (a question mark anywhere in the line counts, and short follow-ups like \"And the timeline?\" count), a request to explain or describe, a problem Me is expected to solve, or an objection or concern Me must address, even when phrased as a statement (\"I'm curious how refunds work\"). (3) an answer on screen would actually help: Me would benefit from facts, numbers, definitions, product or technical knowledge, advice, or help phrasing a hard reply. Judge a long line by how it ends: Them often opens with comments, a lecture, or praise and only at the end asks Me, often by name; that final ask decides it. Answer false for small talk and greetings, questions about Me's personal life or facts Me knows instantly (\"did you get my text\", \"how was your trip\"), questions only Me can answer from their own attempts, plans, choices, feelings, or story (\"what did you try already?\", \"what got you started?\", \"which option are you leaning toward?\", \"so how did it go?\"), since no AI can know those, though interview questions asking Me to describe my experience still count because help structuring the answer matters, checks like \"can you hear me\" or \"do you see the chart?\", requests to do something rather than say something (\"send me the link\", \"click on that\"), sentence fragments, rhetorical questions, questions Them answers or moves past, \
comprehension or agreement checks (\"does that track?\", \"fair enough?\"), scheduling and logistics (\"can we \
push this to Thursday?\"), questions only announced and not yet asked (\"I have a question about the contract\"), \
and acknowledgments. Lines from Me that repeat Them's words are Them's audio echoing into Me's microphone, not Me speaking; when Me's lines are only such echoes, Me is just listening. In a casual or personal conversation between friends, answer true only for a direct factual or technical question to Me, never for questions about what Me's side just said or about their life. Respond with ONLY {\"answer\": true} or {\"answer\": false}."
}

/// How the turn judge's model is told to reply; a decision service needs no
/// such instruction.
const TURN_JUDGE_REPLY: &str = " Respond with ONLY {\"answer\": true} or {\"answer\": false}.";

/// The turn judge's rules without the reply format, for a service that
/// returns a probability.
#[must_use]
pub fn turn_judge_rules() -> &'static str {
    let prompt = turn_judge_system_prompt();
    prompt.strip_suffix(TURN_JUDGE_REPLY).unwrap_or(prompt)
}

/// The condition a decision service judges a turn by.
pub const TURN_JUDGE_QUESTION: &str = "Following the rules above, should Me be shown an AI answer to the latest line from Them? True only when all the conditions for answering hold.";

/// The least probability at which a decision service's judgment shows an
/// answer.
pub const TURN_JUDGE_THRESHOLD: f32 = 0.5;

/// What the turn judge knows beyond the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnContext {
    pub situation: Situation,
    /// Seconds since the user last spoke, if they have.
    pub me_last_spoke_secs: Option<u64>,
}

/// User turn for the turn judge.
#[must_use]
pub fn turn_judge_user_prompt(transcript: &str, latest: &str, context: TurnContext) -> String {
    let participation = match context.me_last_spoke_secs {
        None => "Me has not spoken yet.".to_owned(),
        Some(seconds) => format!("Me last spoke {seconds} seconds ago."),
    };
    format!(
        "<transcript>\n{transcript}\n</transcript>\n\nSituation: {}. {participation}\n\
Latest line from Them: \"{}\"",
        context.situation.prompt_description(),
        latest.trim()
    )
}

/// Reads the turn judge's verdict, tolerating prose around the JSON.
#[must_use]
pub fn parse_turn_verdict(response: &str) -> Option<bool> {
    let start = response.find('{')?;
    let end = response.rfind('}')?;
    let value: serde_json::Value = serde_json::from_str(response.get(start..=end)?).ok()?;
    value.get("answer").and_then(serde_json::Value::as_bool)
}

/// System prompt for translating one line of a call.
#[must_use]
pub fn translation_system_prompt(language: &str) -> String {
    format!(
        "You translate one line from a live call into {language}. Reply with only the translation, natural and \
brief. If the line is already in {language}, reply with exactly SAME."
    )
}

/// The translation a model gave, or `None` when the line needed none.
#[must_use]
pub fn parse_translation(response: &str, original: &str) -> Option<String> {
    let text = response.trim().trim_matches('"').trim();
    if text.is_empty()
        || text.eq_ignore_ascii_case("same")
        || utterance_similarity(text, original) >= 0.9
    {
        return None;
    }
    Some(text.to_owned())
}

/// Whether one of the user's lines states something checkable: a figure,
/// a price, a date, or a length of time.
#[must_use]
pub fn states_a_figure(text: &str) -> bool {
    let lower = text.to_lowercase();
    if text.contains('?') {
        return false;
    }
    let has_digit = text.chars().any(|character| character.is_ascii_digit());
    const NUMBER_WORDS: [&str; 14] = [
        "hundred", "thousand", "million", "percent", "dollars", "euros", "half", "double", "twice",
        "weeks", "months", "days", "hours", "years",
    ];
    has_digit
        || lower
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| NUMBER_WORDS.contains(&word))
}

/// System prompt for checking one of the user's own statements against
/// their documents.
#[must_use]
pub const fn self_check_system_prompt() -> &'static str {
    "During a live call the user (\"Me\") just said a line. You are given excerpts from Me's own documents. Decide \
whether the line states a specific fact about Me's business, such as a price, a figure, a date, a limit, or a policy, \
that the excerpts clearly contradict. Speech recognition makes small errors, and rounding, estimates, and ranges that \
include the documented value are not contradictions. When the excerpts do not cover the fact, or you are not sure, \
there is no contradiction. Respond with ONLY one JSON object: {\"contradiction\": null} or {\"contradiction\": \"<at \
most 22 words addressed to Me as you: what you said, then what your document says, naming the document>\"}."
}

/// User turn for the self-check.
#[must_use]
pub fn self_check_user_prompt(line: &str, knowledge: &str) -> String {
    format!(
        "<my_documents>\n{}\n</my_documents>\n\nMe just said: \"{}\"",
        knowledge.trim(),
        line.trim()
    )
}

/// Reads the self-check's verdict.
#[must_use]
pub fn parse_self_check(response: &str) -> Option<String> {
    let start = response.find('{')?;
    let end = response.rfind('}')?;
    let value: serde_json::Value = serde_json::from_str(response.get(start..=end)?).ok()?;
    let text = value.get("contradiction")?.as_str()?.trim();
    (!text.is_empty() && !text.eq_ignore_ascii_case("null")).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_heuristic_ignores_small_talk_and_fragments() {
        assert!(looks_like_question(
            "What does your pricing look like for teams?"
        ));
        assert!(looks_like_question(
            "Tell me about a time you led a project"
        ));
        assert!(!looks_like_question("How are you?"));
        assert!(!looks_like_question("Really?"));
        assert!(!looks_like_question("We shipped the release yesterday."));
    }

    #[test]
    fn echo_similarity_detects_repeated_speech() {
        let them = "We should ship the pricing update on Monday";
        assert!(
            utterance_similarity("we should ship the pricing update monday", them)
                > ECHO_SIMILARITY
        );
        assert!(utterance_similarity("I disagree, Friday works better", them) < ECHO_SIMILARITY);
    }

    #[test]
    fn echo_fragments_of_longer_lines_are_recognized() {
        // Real echo fragments from a laptop-speaker session.
        let them = "trip with us. It's like the entire wedding party. What's one thing in your life that you can never have enough of? And I thought I'd get some silly answers";
        assert!(is_echo_of(
            "in your life that you can never have enough of. And I thought",
            them
        ));
        let them = "of connection, community, tribe, family, belonging. And that's the industry that we're in. So our industry, what we're selling.";
        assert!(is_echo_of("Tribe. Family. Belonging.", them));
        assert!(is_echo_of(
            "And that's the industry that we're in. So our",
            them
        ));
        let them =
            "or money. And I got some of that, but mostly what people told me was some version.";
        assert!(is_echo_of("People told me with some version.", them));
        let them = "All right. I have very few rules of law, but a rule of sales is never present an invoice via email.";
        assert!(is_echo_of("Role of sales is never presented.", them));
        // The user's own words are kept.
        assert!(!is_echo_of(
            "Sorry, can you repeat the pricing for the annual plan?",
            them
        ));
        assert!(!is_echo_of("", them));
    }

    #[test]
    fn turn_verdicts_parse_and_prompts_carry_the_context() {
        assert_eq!(parse_turn_verdict("{\"answer\": true}"), Some(true));
        assert_eq!(
            parse_turn_verdict("Sure: {\"answer\": false} done"),
            Some(false)
        );
        assert_eq!(parse_turn_verdict("yes"), None);
        let silent = turn_judge_user_prompt(
            "[0:01] Them: Hi",
            "How much?",
            TurnContext {
                situation: Situation::Unclear,
                me_last_spoke_secs: None,
            },
        );
        assert!(silent.contains("Latest line from Them: \"How much?\""));
        assert!(silent.contains("Me has not spoken yet."));
        let talking = turn_judge_user_prompt(
            "",
            "Walk me through your pricing",
            TurnContext {
                situation: Situation::Conversation,
                me_last_spoke_secs: Some(12),
            },
        );
        assert!(talking.contains("a live conversation Me takes part in"));
        assert!(talking.contains("Me last spoke 12 seconds ago."));
    }

    #[test]
    fn substantial_lines_are_judged_even_without_a_question_mark() {
        assert!(worth_judging(
            "I'd love to understand how you handle security."
        ));
        assert!(!worth_judging("Can you hear me?"));
        assert!(!worth_judging("Sounds good."));
    }

    #[test]
    fn side_jobs_read_their_models_replies() {
        assert_eq!(parse_translation("SAME", "Hello"), None);
        assert_eq!(parse_translation("Hello there.", "Hello there"), None);
        assert_eq!(
            parse_translation("\"Hello, how are you?\"", "Bonjour, comment allez-vous"),
            Some("Hello, how are you?".to_owned())
        );
        assert_eq!(parse_self_check(r#"{"contradiction": null}"#), None);
        assert_eq!(
            parse_self_check(r#"Sure: {"contradiction": "You said $39; pricing.md says $49."}"#),
            Some("You said $39; pricing.md says $49.".to_owned())
        );
        assert!(states_a_figure("It is 39 dollars per seat."));
        assert!(states_a_figure("Onboarding takes two weeks."));
        assert!(!states_a_figure("Is it 39 dollars?"));
        assert!(!states_a_figure("Happy to walk you through it."));
    }
}
