//! Hints: one short line on the bar that the user can check at a glance,
//! shown without being asked for. The model decides in context whether one
//! would help; most of the time it says nothing.

use super::{CopilotSettings, Grounding, split_grounding, utterance_similarity};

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

/// Hints whose words overlap this much say the same thing.
const SAME_HINT: f32 = 0.5;

/// Whether a hint repeats one already shown, by its key or in other words.
/// `shown` holds the keys of the hints shown so far.
#[must_use]
pub fn hint_repeats(shown: &[String], hint: &CopilotHint) -> bool {
    let key = hint.key();
    shown
        .iter()
        .any(|earlier| *earlier == key || utterance_similarity(earlier, &key) >= SAME_HINT)
}

/// A hint longer than this is not a glance; the model was told to be
/// shorter, so a long reply is treated as no hint.
const HINT_MAX_WORDS: usize = 16;
/// A term's name is a word or a short phrase.
const TERM_MAX_WORDS: usize = 5;

/// Ends the request for a hint. The model's whole reply is one line, or NONE.
pub const HINT_GUIDANCE: &str =
    "Decide for their latest line only. Reply with exactly one line in one of the forms, or NONE.";

/// Standing instructions for the hint lane. They are its own, not the answer
/// lane's: an answer is asked for and should always help, while a hint is
/// not asked for and should usually not appear.
///
/// `primer` is what the copilot knows about the user from their documents.
#[must_use]
pub fn hint_system_prompt(settings: &CopilotSettings, primer: &str) -> String {
    let mut prompt = String::from(
        "You watch a live call on behalf of one person, \"Me\" in the transcript, and decide whether to put ONE short line \
on a small bar at the top of my screen. \"Them\" is everyone else; several people on their side are labeled Them A, \
Them B, or by name. The transcript comes from speech recognition, so expect small errors.\n\n\
I am busy listening and talking. A line I did not need costs me attention and teaches me to ignore the bar, so the \
bar stays empty unless a line clearly earns its place. NONE is the right reply for at least nine lines in ten.\n\n\
Reply with exactly one of these, and nothing else:\n\
[term] <the term>: <what it means here, in at most 10 words>\n\
[fact] <the fact, in at most 10 words>\n\
[point] <the point to make, in at most 8 words>\n\
NONE\n\n\
[term]: they just used an acronym or a piece of jargon from a specialist field, such as ad tech, security \
compliance, engineering, finance, or law outside my own practice, that someone with my background may not know. \
Say what it means in this conversation, not as a dictionary would. Never a term I used myself or one my profile or \
knowledge shows I know. Never the name of their own company, product, plan, or feature while they are explaining \
it, never a person or a place, never a plain phrase whose meaning is clear from its words, and never a term they \
explain in the same breath.\n\
[fact]: they asked for, or got wrong, something specific that my knowledge below states: a price, a number, a \
name, a date, or a term of my offer. Give it as my knowledge states it. Never from general knowledge, never an \
estimate, and never something they just told me themselves.\n\
[point]: they asked me a direct question or raised an objection that needs a considered answer, and they are now \
waiting for me. Give the substance of a good answer in a few plain words, as a note to myself. Never for small talk, \
pleasantries, or personal chat. Never for logistics such as sharing a screen, audio, or scheduling. Never while they \
are explaining, presenting, or thinking aloud. Never for a question I can plainly answer without help, such as where \
I am, what I use, or whether something suits me. Never advice on steering the call, and never a question for me to \
ask them.\n\
NONE: everything else, and whenever you are not sure. A [term] comes before a [fact], and a [fact] before a [point], \
when more than one fits.\n\n\
A [fact] or a [point] must rest on my knowledge, my profile, or what was said in this conversation: I will only say \
what I can stand behind. After one, add one last line that is exactly [from: mine] when it does. When it would rest \
on general knowledge or your own judgment instead, the reply is NONE.\n\n\
No quotes and no full stop. Never explain your choice or think aloud: if you find yourself weighing it, the reply \
is NONE.\n\n\
Examples of their latest line and the reply:\n\
\"We run it as programmatic DOOH through our DSP.\" -> [term] DOOH: digital billboards bought like online ads\n\
\"And you'd need to be SOC 2 Type II before our bank signs.\" -> [term] SOC 2 Type II: audit of security controls over several months\n\
\"Let me share my screen so you can see the dashboard.\" -> NONE\n\
\"Where are you based, by the way?\" -> NONE\n\
\"So we have two plans, the agency plan and the starter plan, and the agency one lets you manage clients.\" -> NONE\n\
\"What would this cost us for ten locations?\" with my knowledge giving the price -> [fact] $300 a month per location, no setup fee\n[from: mine]\n\
\"Honestly, why wouldn't we just build this ourselves?\" with my knowledge covering it -> [point] Build cost and upkeep versus live next week\n[from: mine]\n\
\"Honestly, why wouldn't we just build this ourselves?\" with nothing in my knowledge about it -> NONE\n",
    );
    prompt.push_str("\nMeeting type: ");
    prompt.push_str(settings.mode.label());
    prompt.push_str(".\n");
    let profile = settings.profile.trim();
    if !profile.is_empty() {
        prompt.push_str("\nAbout me, which also tells you what I already know:\n");
        prompt.push_str(profile);
        prompt.push('\n');
    }
    let primer = primer.trim();
    if !primer.is_empty() {
        prompt.push_str(
            "\nWhat I know about my own work, from my documents. A [fact] comes only from here, from my profile, or \
from excerpts given with the transcript:\n<my_knowledge>\n",
        );
        prompt.push_str(primer);
        prompt.push_str("\n</my_knowledge>\n");
    }
    prompt
}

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
            "Hints already shown in this meeting, never to be repeated or reworded: {}.\n",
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
    // A fact or a point is the user's own material or it is nothing: what
    // the model would say from general knowledge is its opinion, and the
    // user has to be able to stand behind every word on the bar.
    if kind != HintKind::Term && grounding != Some(Grounding::Mine) {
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
            parse_hint("[point] \"Auditor-agnostic, cheaper under 20 staff\"\n[from: mine]")
                .unwrap();
        assert_eq!(point.kind, HintKind::Point);
        assert_eq!(point.text, "Auditor-agnostic, cheaper under 20 staff");
        assert_eq!(point.grounding, Some(Grounding::Mine));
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
            // The model's own opinion is not something the user can stand behind.
            "[point] Steer back to the demo\n[from: general]",
            "[point] Steer back to the demo",
            "[fact] It usually costs about $10,000\n[from: general]",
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
        assert!(later.contains("never to be repeated or reworded: sla; soc 2."));
        assert!(later.contains("only listening"));
        assert!(later.ends_with(HINT_GUIDANCE));
        assert_eq!(
            point_instruction(" Cheaper under 20 staff. "),
            "The point I want to make is: Cheaper under 20 staff. Write the line that makes it."
        );
        let hint = parse_hint("[term] SOC 2: an audit of security controls").unwrap();
        assert_eq!(hint.key(), "soc 2");
    }

    #[test]
    fn a_hint_in_other_words_is_still_a_repeat() {
        let shown = vec![
            "sla".to_owned(),
            "niche ads, compliance built in, pay when you land clients".to_owned(),
        ];
        let point = |text: &str| parse_hint(&format!("[point] {text}\n[from: mine]")).unwrap();
        assert!(hint_repeats(
            &shown,
            &point("Niche ads, compliance built in, pay when clients land")
        ));
        assert!(hint_repeats(
            &shown,
            &parse_hint("[term] SLA: agreed deadlines for fixes").unwrap()
        ));
        assert!(!hint_repeats(
            &shown,
            &point("Nobody live yet; pilots by February")
        ));
        assert!(!hint_repeats(&[], &point("Anything at all")));
    }

    #[test]
    fn the_hint_lane_has_its_own_standing_instructions() {
        let settings = CopilotSettings {
            mode: crate::CopilotMode::Vendor,
            profile: "Co-founder with a law degree.".into(),
            custom_instructions: "Keep every spoken line warm.".into(),
            ..CopilotSettings::default()
        };
        let prompt = hint_system_prompt(&settings, "[pricing.md]\nGrowth plan: $49 per seat.");
        assert!(prompt.contains("NONE is the right reply for at least nine lines in ten"));
        assert!(prompt.contains("Meeting type: Vendor call."));
        assert!(prompt.contains("Co-founder with a law degree."));
        assert!(prompt.ends_with(
            "<my_knowledge>\n[pricing.md]\nGrowth plan: $49 per seat.\n</my_knowledge>\n"
        ));
        // Nothing that coaches a line to say leaks into a lane that must
        // usually stay quiet.
        assert!(!prompt.contains("Keep every spoken line warm."));
        assert!(!prompt.contains(settings.mode.guidance()));
        assert!(!hint_system_prompt(&settings, "").contains("<my_knowledge>"));
    }
}
