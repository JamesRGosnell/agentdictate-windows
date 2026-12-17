//! Hints: one short line on the bar that the user can check at a glance,
//! shown without being asked for. The model decides in context whether one
//! would help; most of the time it says nothing.

use super::{Grounding, split_grounding};

/// What a hint is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HintKind {
    /// What a term the other side used means in this conversation.
    Term,
    /// A fact from the user's own material that matters right now.
    Fact,
    /// The point to make, as a note to self rather than words to say.
    Point,
    /// Something that needs the user's eye, such as their name being said.
    Alert,
}

/// One line for the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopilotHint {
    pub kind: HintKind,
    /// The term explained, or a few words naming an alert; empty otherwise.
    pub label: String,
    pub text: String,
    /// Where a fact or point comes from, when the model said.
    pub grounding: Option<Grounding>,
}

impl CopilotHint {
    /// What identifies the hint, so the same one is not shown twice.
    #[must_use]
    pub fn key(&self) -> String {
        let named = if self.label.is_empty() {
            &self.text
        } else {
            &self.label
        };
        named.trim().to_lowercase()
    }
}

/// A hint longer than this is not a glance; the model was told to be
/// shorter, so a long reply is treated as no hint.
const HINT_MAX_WORDS: usize = 16;
/// A term's name is a word or a short phrase.
const TERM_MAX_WORDS: usize = 5;

/// Ends the request for a hint. The model's whole reply is one line, or NONE.
pub const HINT_GUIDANCE: &str = "Do not write a line for me to say. I am in the middle of this call and can only glance at one short line, \
so decide whether one glance would help me right now, and reply in exactly one of these forms:\n\
[term] <the term>: <what it means here, in at most 10 words>\n\
[fact] <the fact, in at most 10 words>\n\
[point] <the point to make, in at most 8 words>\n\
NONE\n\
Use [term] when they just used a term, an acronym, or a product or company name that someone with my background may \
not know. Explain what it means in this conversation, not as a dictionary would. Never explain a term I used myself, \
an everyday business word, or anything my profile, my knowledge, or what I said shows I already know.\n\
Use [fact] when my knowledge or this conversation holds a specific fact I need for what they just said: a number, a \
name, a date, or what was agreed. Never state a figure about me or my business that my knowledge does not give.\n\
Use [point] when they asked me something, pushed back, or are waiting on me: the point to make, as a note to myself \
in a few plain words, never a sentence to say and never a question to ask them.\n\
Reply NONE whenever you are not sure a hint would help; most of the time NONE is right. When more than one form \
fits, a [term] comes before a [fact], and a [fact] before a [point]. No quotes, no full stop, and nothing before or \
after the line, except that a [fact] or a [point] is followed by one last line that is exactly [from: mine] when it \
rests on my knowledge, my profile, or the conversation, or [from: general] when it does not.";

/// The request for a hint about what the other side just said. `shown` is
/// what this meeting's hints already covered.
#[must_use]
pub fn hint_instruction(shown: &[String], only_listening: bool) -> String {
    let mut instruction = String::new();
    if only_listening {
        instruction.push_str(
            "I am only listening to this, not taking part, so the only hint that can help is a [term].\n",
        );
    }
    if !shown.is_empty() {
        instruction.push_str(&format!(
            "Hints already shown in this meeting, never to be repeated: {}.\n",
            shown.join("; ")
        ));
    }
    instruction.push_str(HINT_GUIDANCE);
    instruction
}

/// Added to a request for the line to say when a hint's point is on the bar,
/// so the line makes that point rather than another.
#[must_use]
pub fn point_instruction(point: &str) -> String {
    format!(
        "The point I want to make is: {}. Write the line that makes it.",
        point.trim().trim_end_matches('.')
    )
}

/// Reads the model's reply to [`hint_instruction`]. Anything that is not one
/// short line in a known form is no hint: a model that is unsure, or that
/// ignores the form, says nothing on the bar.
#[must_use]
pub fn parse_hint(reply: &str) -> Option<CopilotHint> {
    let (text, grounding) = split_grounding(reply);
    let line = text
        .lines()
        .map(|line| line.trim().trim_matches(['*', '`', '"', '_']).trim())
        .find(|line| !line.is_empty())?;
    let lower = line.to_ascii_lowercase();
    let (kind, marker) = [
        (HintKind::Term, "[term]"),
        (HintKind::Fact, "[fact]"),
        (HintKind::Point, "[point]"),
    ]
    .into_iter()
    .find(|(_, marker)| lower.starts_with(marker))?;
    let tidy = |text: &str| {
        text.trim()
            .trim_matches(['"', '\u{201c}', '\u{201d}', '*', '`'])
            .trim()
            .trim_end_matches('.')
            .trim()
            .to_owned()
    };
    let rest = tidy(&line[marker.len()..]);
    let (label, text) = match kind {
        HintKind::Term => {
            let (label, meaning) = rest.split_once(':')?;
            (tidy(label), tidy(meaning))
        }
        _ => (String::new(), rest),
    };
    let words = text.split_whitespace().count();
    if text.is_empty() || words > HINT_MAX_WORDS || text.eq_ignore_ascii_case("none") {
        return None;
    }
    if kind == HintKind::Term
        && (label.is_empty() || label.split_whitespace().count() > TERM_MAX_WORDS)
    {
        return None;
    }
    Some(CopilotHint {
        kind,
        label,
        text,
        // What a term means is not a claim about the user's business.
        grounding: grounding.filter(|_| kind != HintKind::Term),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_is_one_short_line_in_a_known_form() {
        assert_eq!(
            parse_hint("[term] SLA: the uptime they guarantee, with penalties"),
            Some(CopilotHint {
                kind: HintKind::Term,
                label: "SLA".into(),
                text: "the uptime they guarantee, with penalties".into(),
                grounding: None,
            })
        );
        assert_eq!(
            parse_hint("**[Fact]** Growth plan is $49 per seat.\n[from: mine]"),
            Some(CopilotHint {
                kind: HintKind::Fact,
                label: String::new(),
                text: "Growth plan is $49 per seat".into(),
                grounding: Some(Grounding::Mine),
            })
        );
        let point =
            parse_hint("[point] \"Auditor-agnostic, cheaper under 20 staff\"\n[from: general]")
                .unwrap();
        assert_eq!(point.kind, HintKind::Point);
        assert_eq!(point.text, "Auditor-agnostic, cheaper under 20 staff");
        assert_eq!(point.grounding, Some(Grounding::General));
        // What a term means carries no source mark.
        assert_eq!(
            parse_hint("[term] DOOH: ads on public screens\n[from: general]")
                .unwrap()
                .grounding,
            None
        );
    }

    #[test]
    fn anything_else_is_no_hint() {
        for reply in [
            "",
            "NONE",
            "none.",
            "[point] NONE",
            "Say: it's $20 per seat.",
            "[term] SLA",
            "[term] : no name",
            "[term] a very long name that is not a term at all: something",
            "[point] this goes on and on for far more words than anyone could take in at a single glance during a call",
        ] {
            assert_eq!(parse_hint(reply), None, "{reply}");
        }
    }

    #[test]
    fn the_request_names_what_was_shown_and_who_is_only_listening() {
        let plain = hint_instruction(&[], false);
        assert!(plain.ends_with(HINT_GUIDANCE));
        assert!(!plain.contains("already shown"));
        let later = hint_instruction(&["sla".into(), "soc 2".into()], true);
        assert!(later.contains("never to be repeated: sla; soc 2."));
        assert!(later.contains("only listening"));
        assert!(later.ends_with(HINT_GUIDANCE));
        assert_eq!(
            point_instruction(" Cheaper under 20 staff. "),
            "The point I want to make is: Cheaper under 20 staff. Write the line that makes it."
        );
        let hint = parse_hint("[term] SOC 2: an audit of security controls").unwrap();
        assert_eq!(hint.key(), "soc 2");
    }
}
