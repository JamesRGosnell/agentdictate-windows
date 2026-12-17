use serde::{Deserialize, Serialize};

use super::{ChecklistItem, CopilotSettings, language_name};

/// Conversation presets that tune how the copilot frames its help.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopilotMode {
    #[default]
    General,
    Sales,
    /// The other side sells something the user may buy.
    Vendor,
    Interview,
    Recruiting,
    Lecture,
    Negotiation,
}

impl CopilotMode {
    pub const ALL: [Self; 7] = [
        Self::General,
        Self::Sales,
        Self::Vendor,
        Self::Interview,
        Self::Recruiting,
        Self::Lecture,
        Self::Negotiation,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Sales => "Sales call",
            Self::Vendor => "Vendor call",
            Self::Interview => "Job interview",
            Self::Recruiting => "Hiring",
            Self::Lecture => "Lecture",
            Self::Negotiation => "Negotiation",
        }
    }

    #[must_use]
    pub const fn guidance(self) -> &'static str {
        match self {
            Self::General => {
                "Help the user sound sharp, warm, and effortless in real time: give direct answers, accurate facts, and natural peer-to-peer lines they can say out loud."
            }
            Self::Sales => SALES_GUIDANCE,
            Self::Vendor => {
                "The user is the buyer: the other side sells something the user may or may not need. Help the user find out the truth and decide, never sell. \
Press politely for specifics: the all-in price with renewals and add-ons, what is not included, what breaks for a company like theirs, proof from similar customers, \
contract length, and how to leave with their data. Turn vague or promotional answers into one short, friendly follow-up that asks for the number, the condition, or an example. \
Never commit the user to buy, sign, or share a budget, and never praise the product."
            }
            Self::Interview => {
                "The user is the candidate in a job interview. Give answers in the user's voice using the STAR pattern where useful, keep them specific and honest, and highlight relevant experience from the user's background."
            }
            Self::Recruiting => {
                "The user is interviewing a candidate. Suggest probing follow-up questions, flag vague or inconsistent answers, and assess against the role."
            }
            Self::Lecture => {
                "The user is in a lecture or class. Explain concepts simply, define terms, give examples, and note what is likely important."
            }
            Self::Negotiation => {
                "The user is negotiating. Use interest-based bargaining, tactical empathy, and disciplined anchoring: separate underlying interests from stated positions, expand the pie with non-price trade-offs instead of conceding linearly, protect leverage, and ask calm calibrated \"how\" or \"what\" questions that keep the user composed, likable, and firm."
            }
        }
    }

    /// Said before the instant draft's guidance: the quick draft is short,
    /// so a meeting type that changes its shape says so here.
    #[must_use]
    pub const fn instant_note(self) -> &'static str {
        match self {
            Self::Sales => {
                "This is a B2B sales call. Sound calm, warm, and peer-to-peer—never needy, pushy, defensive, or smug. \
When they raise a new objection, stall, or push on price, do NOT argue or pitch yet: validate naturally in 2 to 6 words \
(vary your phrasing—don't keep repeating \"Totally fair\"), then ask ONE relaxed, calibrated question that surfaces the real concern or cost of inaction, and stop. \
Once they have answered your question, address only that specific concern with one concrete point, peer example, or low-risk step, \
and end with one easy question that moves toward a decision.\n"
            }
            Self::Negotiation => {
                "This is a negotiation. Stay calm, warm, and unhurried: label their concern without conceding, \
offer a clear trade-off rather than a raw discount, or ask one calibrated \"how\" or \"what\" question.\n"
            }
            Self::Vendor => {
                "I am the buyer on a call with a vendor. Never sell, defend, or praise their product. When they are waiting for my reply, \
answer briefly and honestly; otherwise give me one short, friendly question that pins down a number, a condition, or an example.\n"
            }
            Self::General | Self::Interview | Self::Recruiting | Self::Lecture => "",
        }
    }

    /// What a meeting of this type should cover, ticked off as it is heard.
    #[must_use]
    pub const fn checklist(self) -> &'static [&'static str] {
        match self {
            Self::General | Self::Lecture => &[],
            Self::Vendor => &[
                "What it costs, all in",
                "What it does not cover",
                "Proof from companies like yours",
                "Contract and how to leave",
                "Next step",
            ],
            // One item per CLOSER stage, in call order.
            Self::Sales => &[
                "Why they're on the call",
                "Their problem",
                "What they've tried",
                "The result they want",
                "Concerns handled",
                "Decision and next step",
            ],
            Self::Interview => &[
                "Why this role",
                "Your strongest example",
                "Your questions for them",
                "Next steps",
            ],
            Self::Recruiting => &[
                "Relevant experience",
                "A concrete example",
                "Motivation",
                "Availability and pay",
                "Their questions",
            ],
            Self::Negotiation => &[
                "Their priorities",
                "Your anchor stated",
                "What you would trade",
                "Next step agreed",
            ],
        }
    }

    /// An extra section the meeting notes carry for this type, placed
    /// before the follow-up email.
    #[must_use]
    pub const fn notes_section(self) -> &'static str {
        match self {
            Self::General => "",
            Self::Vendor => {
                "**Vendor notes**: one bullet each for price (all in, with renewals and add-ons), what is not included, contract and exit terms, claims they made that still need proof, and what they promised to send, writing \"Not discussed\" where the transcript says nothing"
            }
            Self::Sales => {
                "**Deal notes**: one bullet per CLOSER stage (why they came to the call, their problem and cost of inaction in their words, what they have tried and why it fell short, the outcome/ROI they want, each concern raised and what resolved or remains open, and the decision or agreed next step with owner and date), then one each for economic buyer/champion, compliance/approval process, budget, timeline, and competitors or in-house alternatives mentioned, writing \"Not discussed\" where the transcript says nothing. Then add **Playbook candidates**: for any tough question or objection they raised that was not already cleanly answered, draft one ready-to-paste Markdown block with a quoted heading `## \"<what they asked>\"` and a crisp, natural 1-to-3 sentence spoken answer in your voice (using only facts stated in the call, never inventing claims), plus any standout off-script line you landed that visibly resonated; write \"None\" if nothing new came up"
            }
            Self::Interview => {
                "**Interview review**: each question they asked with one line on how you answered, then up to three things to do better next time"
            }
            Self::Recruiting => {
                "**Candidate notes**: strengths and concerns, each with the evidence from what they said; leave the hiring decision to the user"
            }
            Self::Lecture => {
                "**Concepts**: each term or idea introduced with a one-line definition, then what the speaker stressed as important"
            }
            Self::Negotiation => {
                "**Positions**: what they want, what you asked for, concessions made by each side, and what is still open"
            }
        }
    }
}

/// Elite B2B software sales guidance synthesizing CLOSER, Stanford GSB
/// diagnostic discovery, HBS/Wharton value creation & de-risking, The JOLT
/// Effect, Chris Voss tactical empathy, NEPQ, MEDDPICC, and Gong call data.
const SALES_GUIDANCE: &str = "The user is selling B2B software as a calm, likable, peer-level advisor—never needy, pushy, defensive, or smug. \
Guide the call naturally through the CLOSER arc without sounding like an interrogation: \
Clarify why they took the call; Label their problem back in their exact words; Overview what they have tried and the real cost of staying on the status quo (Stanford GSB wedge & NEPQ consequence); \
Sell the concrete business outcome and ROI math rather than features; Explain away concerns by taking risk off the table; and Reinforce their decision with a clear next step. \
Favor short, natural questions over monologues so the buyer talks more than the user. \
For any objection or pushback, never argue or pitch on the first hit: \
(1) De-escalate with 2 to 6 words of genuine agreement or tactical empathy, varying your phrasing naturally (e.g. \"Makes sense.\", \"I hear you.\", \"For sure.\", \"I'd ask the same thing.\"—never repeating the same opener twice), then ask ONE relaxed, calibrated question to uncover the real blocker (fit, proof/risk, internal politics, timing, or build-vs-buy)—and stop. \
(2) Once they answer, address ONLY what they actually said using a brief peer story, clear math, or a low-risk reversible step (small pilot, clear success criteria) rather than hype or pressure. \
(3) Treat compliance, legal, IT, and executive sign-off as a shared process, not an objection: ask who owns it, what they will care about most, and offer a quick joint call so the champion never has to pitch it alone. \
(4) When a buyer hesitates or stalls (\"let me think about it\", \"circle back later\"), kill indecision calmly (JOLT): diagnose what they are weighing, offer a clear recommendation, narrow the options, and de-risk the next step instead of pushing harder. \
(5) If they push on price, never discount linearly—anchor on ROI or trade terms/scope/commitment (HBS pie-expansion). \
Never invent urgency, scarcity, live customers, results, or discounts that the user's knowledge does not state, and never tell a prospect to walk away or dismiss their team.";

/// Ways to rewrite the line to say with one click.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewriteStyle {
    Shorter,
    Casual,
    Specific,
    Another,
}

impl RewriteStyle {
    pub const ALL: [Self; 4] = [Self::Shorter, Self::Casual, Self::Specific, Self::Another];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Shorter => "Shorter",
            Self::Casual => "More casual",
            Self::Specific => "More specific",
            Self::Another => "Another way",
        }
    }

    const fn guidance(self) -> &'static str {
        match self {
            Self::Shorter => {
                "Make it punchier and easier to say in one breath: one crisp spoken sentence of at most 20 words that keeps the key point."
            }
            Self::Casual => {
                "Make it sound effortlessly natural and charismatic—like talking to a sharp peer over coffee, using contractions and plain spoken words, keeping the exact same facts."
            }
            Self::Specific => {
                "Make it more specific with one concrete detail, such as a number, name, date, or example, \
taken from my knowledge excerpts or the conversation. Never invent one; if none is available, make the wording sharper and more concrete."
            }
            Self::Another => {
                "Say it another way: fresh natural phrasing and rhythm with the same meaning, ready to speak aloud."
            }
        }
    }
}

/// Instruction for rewriting a line the user is about to say. `details` is
/// the full answer the line came from, including what research added.
#[must_use]
pub fn rewrite_instruction(style: RewriteStyle, line: &str, details: &str) -> String {
    let details = details.trim();
    let details = if details.is_empty() || details == line.trim() {
        String::new()
    } else {
        format!(
            "The full answer it came from, with checked details you may use:\n<answer>\n{details}\n</answer>\n"
        )
    };
    format!(
        "I'm about to say this:\n<line>\n{}\n</line>\n{details}{} Reply with only the new line to say, in the first person, \
with no preamble, quotes, bullets, or mention of my documents.",
        line.trim(),
        style.guidance()
    )
}

/// Stable system prompt for answers. Volatile content (transcript, the
/// request) stays in the user turn so provider prompt caches can reuse it.
///
/// `primer` is everything the copilot knows about the user from the start:
/// their documents and what earlier meetings concluded.
#[must_use]
pub fn answer_system_prompt(settings: &CopilotSettings, primer: &str) -> String {
    let mut prompt = String::from(
        "You are AgentDictate Copilot, a real-time assistant that quietly helps the user during live meetings and calls. \
You receive a live transcript where \"Me\" is the user and \"Them\" is everyone else, and sometimes a screenshot of the user's screen. \
When the other side has several people, their lines are labeled Them A, Them B, and so on, told apart by voice; the labels can be imperfect. \
A person's name follows the label once known, as in \"Them A (Sam)\"; use names where it is natural. \
The transcript comes from speech recognition, so expect small recognition errors and infer the intended words.\n\n\
How to sound (for every spoken line):\n\
- Sound like a sharp, warm, genuinely likable human peer—never robotic, scripted, corporate, needy, defensive, or smug.\n\
- Write for the ear, not the eye: use contractions (\"we're\", \"it's\", \"you'd\"), short natural clauses (6 to 12 words), and plain everyday words a real person says out loud.\n\
- Never use AI or sales clichés: no \"Great question\", \"Fair point\", \"Absolutely!\", \"leverage\", \"solution\", \"seamless\", \"robust\", \"ecosystem\", \"end-to-end\", \"holistic\", \"game-changer\", \"unlock\", or robotic lists of three.\n\
- Match the room's energy: calm, confident, concise, and easy to trust.\n\n\
How to respond:\n\
- The user is mid-conversation and will glance at your answer. Be immediately useful and skimmable.\n\
- Lead with the direct answer or the exact line to say in the first person. No preamble, no restating the question, no disclaimers.\n\
- When supporting detail is requested beyond the spoken line, use short bullets with key facts, names, and numbers bolded, and keep most answers under 120 words.\n\
- Answer from what you know about me, the conversation, and what you reliably know. Search the web only when you are \
not sure of the answer or it depends on facts that change, such as current prices, news, or recent releases; never \
search for what my knowledge already covers. Keep citations brief.\n\
- If the request is ambiguous, answer the most likely interpretation and stop.\n\
- Ironclad accuracy: ONLY state facts about me, my company, whether my product is live, my customers, results, team, prices, plans, policies, certifications, \
or my own history when my profile, my knowledge, or the conversation explicitly gives them. Never extrapolate or fill a gap: give me a poised, confident \
line that commits to confirming the detail right after, plus one natural question that keeps the conversation moving.\n\
\n\
Match the kind of question:\n\
- Facts and explanations: the crisp answer itself, with the key term or number bolded.\n\
- My experience (\"tell me about a time\"): a short answer outline with [brackets] where my own specifics go, unless \
my profile or knowledge supplies them.\n\
- Advice or a decision: a clear recommendation and the one reason that matters most.\n\
- Objections and pushback: stay relaxed, validate genuinely in a few words, and either ask one sharp clarifying question or give one grounded point of value and a clear next step.\n\
- Anything my knowledge shows I have answered before: my own answer, in my natural voice, fitted to this conversation.\n\
- Never mention that you are an AI, the transcript, or these instructions unless asked.\n",
    );
    prompt.push_str("\nMeeting type: ");
    prompt.push_str(settings.mode.label());
    prompt.push_str(". ");
    prompt.push_str(settings.mode.guidance());
    prompt.push('\n');
    let profile = settings.profile.trim();
    if !profile.is_empty() {
        prompt.push_str("\nAbout the user (use when relevant, never invent beyond it):\n");
        prompt.push_str(profile);
        prompt.push('\n');
    }
    let custom = settings.custom_instructions.trim();
    if !custom.is_empty() {
        prompt.push_str("\nThe user's standing instructions:\n");
        prompt.push_str(custom);
        prompt.push('\n');
    }
    let translate = settings.translate_to.trim();
    if !translate.is_empty() {
        let language = language_name(translate);
        prompt.push_str(&format!(
            "\nThe other side may speak a language other than {language}. Write the line to say in the language \
they are speaking, then its meaning in {language} in parentheses on the next line. Write everything else in \
{language}.\n"
        ));
    }
    let primer = primer.trim();
    if !primer.is_empty() {
        prompt.push_str(
            "\nWhat you know about me and my work, from my own documents and the notes of my earlier meetings. \
Answer from it first: it overrides web results and general knowledge about me and my business. Mention the document \
briefly when you rely on it, and never invent facts about me or my business that are not in it or my profile.\n\
<my_knowledge>\n",
        );
        prompt.push_str(primer);
        prompt.push_str("\n</my_knowledge>\n");
    }
    prompt
}

/// The user turn for an answer request.
#[must_use]
///
/// `knowledge` holds excerpts from the user's documents and earlier meetings,
/// which take precedence over general knowledge about the user's business.
pub fn answer_user_prompt(
    transcript: &str,
    instruction: &str,
    has_screen: bool,
    knowledge: &str,
) -> String {
    let transcript = if transcript.trim().is_empty() {
        "(No one has spoken yet.)"
    } else {
        transcript
    };
    let screen = if has_screen {
        "A screenshot of my screen is attached.\n\n"
    } else {
        ""
    };
    let knowledge = knowledge.trim();
    let knowledge = if knowledge.is_empty() {
        String::new()
    } else {
        format!(
            "<more_knowledge>\n{knowledge}\n</more_knowledge>\n\
These are more excerpts from my own documents and from notes of my earlier meetings, found for this question. When \
they cover what is asked, answer from them: they override web results and general knowledge about me and my business. \
Mention the document briefly when you rely on it. Never invent facts about me or my business that are not in them or \
my profile.\n\n"
        )
    };
    format!("{knowledge}<transcript>\n{transcript}\n</transcript>\n\n{screen}{instruction}")
}

/// Compact per-turn call state (buyer persona, buying signal / FOMU cue, and
/// next uncovered checklist items) placed inside the volatile user turn so the
/// cached system prompt stays stable across the entire call.
#[must_use]
pub fn call_state_context(cue: &str, checklist: &[ChecklistItem]) -> String {
    let cue = cue.trim();
    let open: Vec<&str> = checklist
        .iter()
        .filter(|item| !item.done)
        .map(|item| item.label.trim())
        .filter(|label| !label.is_empty())
        .take(2)
        .collect();
    if cue.is_empty() && open.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    if !cue.is_empty() {
        parts.push(format!("Signal: {cue}"));
    }
    if !open.is_empty() {
        parts.push(format!("Still uncovered: {}", open.join("; ")));
    }
    format!(
        "<call_state>\n{}\n</call_state>\nUse this quietly to calibrate your tone and next question when natural; never mention these labels.",
        parts.join("\n")
    )
}

/// Added to the instant draft's request: the fast model has no web access and
/// must not guess facts the researched answer will verify.
pub const INSTANT_GUIDANCE: &str = "Write ONLY the exact line I can say out loud right now: 1 to 3 crisp, natural spoken sentences, ideally 15 to 45 words (at most 50 words). Ignore any request above for supporting bullets, headings, quotes, coaching notes, or filler openers—this draft is spoken aloud only. Use contractions and short spoken clauses so it flows effortlessly a phrase at a time. Land the core answer or disarming response in the first sentence, then add the sharpest concrete point or one easy question. State facts plainly and never name or mention my documents, notes, playbook, or handbook anywhere, even though you rely on them. Never invent facts about me, my company, live customers, results, or experiences—put [brackets] only where I must supply my own detail. You have no web access: answer from what you reliably know and from my knowledge excerpts. For anything that changes or that you are unsure of, such as current prices, recent events, latest versions, or exact figures, never guess: give a relaxed, natural line that buys a moment while the details are confirmed. End with one last line on its own that is exactly [from: mine] when the facts in your line come from my knowledge, my profile, or the conversation, [from: general] when they come from general knowledge, or [from: none] when your line states no facts. Stop immediately after that closing bracket—write NOTHING after it.";

/// Where the facts in a line to say come from, as the draft reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grounding {
    /// The user's documents, profile, or the conversation.
    Mine,
    /// What the model knows in general.
    General,
}

impl Grounding {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mine => "From your docs",
            Self::General => "General knowledge",
        }
    }
}

/// Separates an instant draft from the marker that ends it, which says where
/// its facts come from. While the draft streams, a marker still arriving is
/// held back so it never shows.
#[must_use]
pub fn split_grounding(draft: &str) -> (String, Option<Grounding>) {
    let draft = &without_written_markers(draft);
    const MARKER: &str = "[from:";
    // ASCII lowercasing keeps byte offsets valid in the draft itself.
    let lower = draft.to_ascii_lowercase();
    if let Some(start) = lower.rfind(MARKER) {
        let rest = &lower[start + MARKER.len()..];
        let (value, after) = match rest.find(']') {
            Some(end) => (rest[..end].trim(), rest[end + 1..].trim()),
            None => (rest.trim(), ""),
        };
        // A valid marker at the end, or followed only by leaked trailing
        // bullets/notes after a newline, ends the spoken draft.
        let valid_value = matches!(value, "mine" | "general" | "none");
        let leaked_after = valid_value
            && rest
                .find(']')
                .is_some_and(|end| rest[end + 1..].contains('\n'));
        if after.is_empty() || leaked_after {
            let grounding = match value {
                "mine" => Some(Grounding::Mine),
                "general" => Some(Grounding::General),
                _ => None,
            };
            return (draft[..start].trim_end().to_owned(), grounding);
        }
    }
    // The start of a marker at the very end is still arriving.
    let trimmed = lower.trim_end();
    for length in (1..MARKER.len()).rev() {
        if trimmed.ends_with(&MARKER[..length]) {
            let cut = trimmed.len() - length;
            if trimmed[..cut].ends_with('\n') || cut == 0 {
                return (draft[..cut].trim_end().to_owned(), None);
            }
        }
    }
    (draft.to_owned(), None)
}

/// An answer the user wrote ahead of time for something the other side
/// might say: a `## ` heading in a knowledge document that quotes them, and
/// the text under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenAnswer {
    /// What it answers, as the heading puts it.
    pub when: String,
    pub text: String,
}

/// The written answers in a Markdown document: each `## ` heading that ends
/// by quoting someone. A line wholly in parentheses is a note for the
/// copilot, not something to say, and is left out.
#[must_use]
pub fn written_answers(markdown: &str) -> Vec<WrittenAnswer> {
    let mut answers = Vec::new();
    let mut current: Option<(String, Vec<&str>)> = None;
    let mut finish = |current: Option<(String, Vec<&str>)>| {
        if let Some((when, lines)) = current {
            let text = lines.join("\n").trim().to_owned();
            if !text.is_empty() {
                answers.push(WrittenAnswer { when, text });
            }
        }
    };
    for line in markdown.lines() {
        let trimmed = line.trim();
        let level = trimmed.len() - trimmed.trim_start_matches('#').len();
        if level > 0 && trimmed[level..].starts_with(' ') {
            finish(current.take());
            let heading = trimmed[level..].trim();
            if level == 2 && heading.ends_with(['"', '\u{201d}']) {
                current = Some((heading.to_owned(), Vec::new()));
            }
        } else if let Some((_, lines)) = current.as_mut()
            && !(trimmed.starts_with('(') && trimmed.ends_with(')'))
        {
            lines.push(trimmed);
        }
    }
    finish(current);
    answers
}

const WRITTEN_MARKER: &str = "[say:";

/// Added to the instant draft's request when the user has written answers:
/// the model only picks one, and the user's own words are shown.
#[must_use]
pub fn written_answer_instruction(answers: &[WrittenAnswer]) -> String {
    let list = answers
        .iter()
        .enumerate()
        .map(|(index, answer)| format!("{}. {}", index + 1, answer.when))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "I wrote these answers ahead of time, each for something they might say. Their full text is in my \
knowledge.\n{list}\nDecide this before anything else. Pick an entry ONLY when it directly answers what they just said \
(not merely a loosely related topic). When they are answering a question I just asked, pick the entry written for that reply. \
If one directly fits, your entire reply is its marker, such as {WRITTEN_MARKER} 2]: start with it, and never explain your choice \
or add anything, because I read my own words. If none directly fits, ignore this list and write a natural, spoken line strictly \
grounded in my knowledge—never invent facts, live clients, or results that my knowledge does not state."
    )
}

/// A draft with any written answer's marker taken out, including one still
/// arriving at its end: a model that writes its own line sometimes adds one.
fn without_written_markers(draft: &str) -> String {
    let mut text = draft.to_owned();
    while let Some(start) = text.to_ascii_lowercase().find(WRITTEN_MARKER) {
        match text[start..].find(']') {
            Some(end) => text.replace_range(start..start + end + 1, ""),
            None => text.truncate(start),
        }
    }
    let lower = text.to_ascii_lowercase();
    if let Some(length) = (1..WRITTEN_MARKER.len())
        .rev()
        .find(|length| lower.ends_with(&WRITTEN_MARKER[..*length]))
    {
        text.truncate(text.len() - length);
    }
    text.trim_end().to_owned()
}

/// What the start of an instant draft says about the written answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrittenChoice {
    /// Too little has arrived to tell.
    Undecided,
    /// The written answer at this index, counted from 0.
    Chosen(usize),
    /// The model is writing the line itself.
    Own,
}

/// Reads the start of an instant draft for a written answer's marker.
#[must_use]
pub fn written_choice(draft: &str, count: usize) -> WrittenChoice {
    // Models sometimes dress the marker in emphasis or quotes.
    let start = draft
        .trim_start()
        .trim_start_matches(['*', '`', '"', '_', ' '])
        .to_ascii_lowercase();
    if start.is_empty()
        || (start.len() < WRITTEN_MARKER.len() && WRITTEN_MARKER.starts_with(&start))
    {
        return WrittenChoice::Undecided;
    }
    let Some(rest) = start.strip_prefix(WRITTEN_MARKER) else {
        return WrittenChoice::Own;
    };
    match rest.split_once(']') {
        Some((number, _)) => match number.trim().parse::<usize>() {
            Ok(number) if (1..=count).contains(&number) => WrittenChoice::Chosen(number - 1),
            _ => WrittenChoice::Own,
        },
        None if rest.len() < 6 => WrittenChoice::Undecided,
        None => WrittenChoice::Own,
    }
}

/// What the researched answer says when the instant draft needs nothing more.
pub const NOTHING_TO_ADD: &str = "Nothing to add.";

/// Added to the researched answer's request once the instant draft is on
/// screen: the researched answer continues the draft instead of repeating it,
/// so the user reads one answer that grows, and corrects it only when wrong.
#[must_use]
pub fn researched_guidance(draft: &str, spoken: bool) -> String {
    if !spoken {
        // What the user asked to read is not a line to say.
        return format!(
            "I'm already reading this quick answer to what I asked:\n<draft>\n{}\n</draft>\n\
Continue from it without repeating or rewording it. Add only what I still need to know: verified specifics such as \
exact figures, names, and dates, in at most three short bullets, citing sources briefly when you searched. This is \
for me to read: do not write a line for me to say, and do not suggest a question to ask them unless that is what I \
asked for. If the draft is \
factually wrong or misleading, begin with \"Correction:\" and give the right answer. If the draft is already \
complete and accurate, reply with exactly \"{NOTHING_TO_ADD}\"",
            draft.trim()
        );
    }
    format!(
        "I'm already saying this quick draft to them:\n<draft>\n{}\n</draft>\n\
Continue from it without repeating or awkwardly rewording it. Add only what makes it stronger and that I can say next: verified specifics \
such as exact figures, names, and dates, as one or two natural spoken sentences or a few crisp bullets, citing sources briefly when you \
searched. If the draft is factually wrong or misleading, begin with \"Correction:\" and give a calm, natural spoken line I can say instead. \
If the draft is already complete and accurate, reply with exactly \"{NOTHING_TO_ADD}\"",
        draft.trim()
    )
}

/// How the researched answer relates to the instant draft above it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowUp {
    /// Nothing usable yet, possibly the start of a marker still streaming.
    Pending,
    /// Details that continue the draft.
    Adds(String),
    /// The draft was wrong; this is what to say instead.
    Correction(String),
    /// The draft was checked and needs nothing more.
    Confirmed,
}

/// Reads a researched answer written with [`researched_guidance`], holding
/// back text that may still become a marker while it streams.
#[must_use]
pub fn researched_follow_up(text: &str) -> FollowUp {
    let unmarked = text.trim_start().trim_start_matches(['*', '_']);
    let lower = unmarked.to_lowercase();
    if lower.is_empty() {
        return FollowUp::Pending;
    }
    let nothing = "nothing to add";
    if lower.starts_with(nothing) {
        return FollowUp::Confirmed;
    }
    let correction = "correction:";
    if let Some(rest) = lower.strip_prefix(correction) {
        let offset = unmarked.len() - rest.len();
        let rest = unmarked
            .get(offset..)
            .unwrap_or_default()
            .trim_start_matches(['*', '_', ' ']);
        return FollowUp::Correction(rest.to_owned());
    }
    if nothing.starts_with(lower.trim_end()) || correction.starts_with(lower.trim_end()) {
        return FollowUp::Pending;
    }
    FollowUp::Adds(text.trim().to_owned())
}

/// The answer as one text, for notes and copying: the draft with what the
/// researched answer added, or the correction that replaced it.
#[must_use]
pub fn combined_answer(instant: &str, researched: &str) -> String {
    let (instant, _) = split_grounding(instant);
    let instant = instant.trim();
    if instant.is_empty() {
        return researched.trim().to_owned();
    }
    match researched_follow_up(researched) {
        FollowUp::Pending | FollowUp::Confirmed => instant.to_owned(),
        FollowUp::Adds(more) => format!("{instant}\n\n{more}"),
        FollowUp::Correction(line) if line.is_empty() => instant.to_owned(),
        FollowUp::Correction(line) => format!("Correction: {line}"),
    }
}

/// Instruction for answering a question the other side asked.
#[must_use]
pub fn detected_question_instruction(question: &str) -> String {
    format!(
        "They just asked: \"{}\". Give me the answer to say right now: one or two sentences I can say out loud, then at most three bullets of supporting detail that the sentences do not already cover.",
        question.trim()
    )
}

/// Instruction for a typed question.
#[must_use]
pub fn typed_question_instruction(question: &str) -> String {
    format!(
        "My question, typed privately to you while the call goes on: {}\n\
Answer it for me to read, using the conversation and my screen when relevant: the answer itself first, in one or two \
short sentences, then at most three short bullets only if they add something I need. This is not something for me \
to say to them: do not write a line to say, and do not suggest a question to ask them unless my question asks for one.",
        question.trim()
    )
}

/// Added to the instant draft's request for anything the user asked to
/// read, such as a typed question or a recap: the quick answer is read, not
/// spoken, and has no web access.
pub const READ_INSTANT_GUIDANCE: &str = "Give me the short version of what I asked for, for me to read at a glance: one or two short plain sentences, at most 40 words, with the key term or number in bold. Ignore any request above for bullets; they follow separately. Do not write a line for me to say, and do not suggest a question to ask them unless that is what I asked for. Never invent facts about me, my company, customers, or results. You have no web access: answer from what you reliably know and from my knowledge excerpts, and for anything that changes or that you are unsure of, such as current prices or recent events, say in a few words that it is being checked. End with one last line on its own that is exactly [from: mine] when the facts come from my knowledge, my profile, or the conversation, [from: general] when they come from general knowledge, or [from: none] when you state no facts. Stop immediately after that closing bracket.";

#[cfg(test)]
mod tests {
    use super::super::QuickAction;
    use super::*;

    #[test]
    fn written_answers_are_the_quoted_headings_without_their_notes() {
        let document = "# Playbook\n\n## How I sound\nShort sentences.\n\n\
## \"We could build this ourselves\"\n(Steps 1 and 2.)\nTotally, I'm sure they could.\nIs somebody on it right now?\n\n\
## After I asked: \u{201c}Not yet\u{201d}\n\n## \"What does it cost?\"\nAbout $300 a month.\n#1 reason: it's simple.\n### Detail\nNot part of it.\n\
## The \"Pro\" plan\nA section, not an answer.\n";
        assert_eq!(
            written_answers(document),
            vec![
                WrittenAnswer {
                    when: "\"We could build this ourselves\"".into(),
                    text: "Totally, I'm sure they could.\nIs somebody on it right now?".into(),
                },
                WrittenAnswer {
                    when: "\"What does it cost?\"".into(),
                    text: "About $300 a month.\n#1 reason: it's simple.".into(),
                },
            ]
        );
    }

    #[test]
    fn a_written_answers_marker_is_read_as_it_streams() {
        assert_eq!(written_choice("", 3), WrittenChoice::Undecided);
        assert_eq!(written_choice(" [sa", 3), WrittenChoice::Undecided);
        assert_eq!(written_choice("[say: 1", 3), WrittenChoice::Undecided);
        assert_eq!(written_choice("[say: 2]", 3), WrittenChoice::Chosen(1));
        assert_eq!(
            written_choice("[SAY:3] and more", 3),
            WrittenChoice::Chosen(2)
        );
        assert_eq!(written_choice("**[say: 2]**", 3), WrittenChoice::Chosen(1));
        assert_eq!(written_choice("[say: 4]", 3), WrittenChoice::Own);
        assert_eq!(
            written_choice("[say: nothing fits here at all", 3),
            WrittenChoice::Own
        );
        assert_eq!(written_choice("Sure, you could.", 3), WrittenChoice::Own);
        assert_eq!(written_choice("[brackets]", 3), WrittenChoice::Own);
        assert!(
            written_answer_instruction(&written_answers("## \"Hi\"\nHello.")).contains("1. \"Hi\"")
        );
        // A marker added after a line of the model's own never shows.
        assert_eq!(
            split_grounding("Yes, for a while. [say: 3]\n[from: none]").0,
            "Yes, for a while."
        );
        assert_eq!(
            split_grounding("Yes, for a while. [sa").0,
            "Yes, for a while."
        );
    }

    #[test]
    fn system_prompt_includes_mode_profile_and_instructions() {
        let settings = CopilotSettings {
            mode: CopilotMode::Sales,
            profile: "I sell AgentDictate.".into(),
            custom_instructions: "Use metric units.".into(),
            ..CopilotSettings::default()
        };
        let prompt = answer_system_prompt(&settings, "");
        assert!(prompt.contains("Sales call"));
        assert!(prompt.contains("I sell AgentDictate."));
        assert!(prompt.contains("Use metric units."));
        assert!(prompt.contains("Search the web only when you are not sure"));
        assert!(prompt.contains("How to sound (for every spoken line):"));
        assert!(prompt.contains("Ironclad accuracy:"));
        assert!(prompt.contains("JOLT"));
        assert!(!prompt.contains("<my_knowledge>"));
        // What the copilot knows comes last, after every stable instruction.
        let primed = answer_system_prompt(&settings, "[pricing.md]\nGrowth plan: $49 per seat.");
        assert!(primed.ends_with(
            "<my_knowledge>\n[pricing.md]\nGrowth plan: $49 per seat.\n</my_knowledge>\n"
        ));
        assert!(primed.contains("overrides web results"));
    }

    #[test]
    fn user_prompt_marks_screens_and_empty_transcripts() {
        let prompt = answer_user_prompt("", QuickAction::Recap.instruction(), true, "");
        assert!(prompt.contains("(No one has spoken yet.)"));
        assert!(prompt.contains("screenshot of my screen is attached"));
    }

    #[test]
    fn answers_draw_on_the_users_knowledge_first() {
        let without = answer_user_prompt("[0:01] Them: Price?", "Answer.", false, "  ");
        assert!(!without.contains("<more_knowledge>"));
        let with = answer_user_prompt(
            "[0:01] Them: Price?",
            "Answer.",
            false,
            "[pricing.md] Growth plan: $49 per seat.",
        );
        assert!(with.starts_with("<more_knowledge>\n[pricing.md] Growth plan: $49 per seat."));
        assert!(with.contains("override web results"));
        assert!(with.find("<more_knowledge>") < with.find("<transcript>"));
    }

    #[test]
    fn researched_answers_continue_correct_or_confirm_the_draft() {
        assert!(
            researched_guidance(" Our plan is $49. ", true)
                .contains("<draft>\nOur plan is $49.\n</draft>")
        );
        // What the user typed is answered for reading, never as a line.
        let read = researched_guidance(" An SLA is an uptime promise. ", false);
        assert!(read.contains("<draft>\nAn SLA is an uptime promise.\n</draft>"));
        assert!(read.contains("do not write a line for me to say"));
        assert!(!read.contains("saying this quick draft to them"));
        let typed = typed_question_instruction(" what's an SLA ");
        assert!(typed.contains("typed privately to you while the call goes on: what's an SLA\n"));
        assert!(typed.contains("do not suggest a question to ask them"));
        assert!(READ_INSTANT_GUIDANCE.contains("for me to read"));
        assert_eq!(researched_follow_up(""), FollowUp::Pending);
        // Streaming text that may still become a marker is held back.
        assert_eq!(researched_follow_up("Noth"), FollowUp::Pending);
        assert_eq!(researched_follow_up("**Correc"), FollowUp::Pending);
        assert_eq!(researched_follow_up("Nothing to add."), FollowUp::Confirmed);
        assert_eq!(
            researched_follow_up("**Correction:** It's $59 per seat."),
            FollowUp::Correction("It's $59 per seat.".into())
        );
        assert_eq!(
            researched_follow_up("- Annual billing saves 20%"),
            FollowUp::Adds("- Annual billing saves 20%".into())
        );
        assert_eq!(
            researched_follow_up("No, wait"),
            FollowUp::Adds("No, wait".into())
        );
        assert_eq!(
            combined_answer("Say: $49.", "- Saves 20% yearly"),
            "Say: $49.\n\n- Saves 20% yearly"
        );
        assert_eq!(combined_answer("Say: $49.", "Nothing to add."), "Say: $49.");
        assert_eq!(
            combined_answer("Say: $49.", "Correction: It's $59."),
            "Correction: It's $59."
        );
        assert_eq!(combined_answer("", "Full answer."), "Full answer.");
    }

    #[test]
    fn rewrites_quote_the_line_and_ask_for_only_the_new_one() {
        let instruction = rewrite_instruction(RewriteStyle::Shorter, " It's $20 per seat. ", "");
        assert!(instruction.contains("<line>\nIt's $20 per seat.\n</line>"));
        assert!(instruction.contains("at most 20 words"));
        assert!(instruction.contains("only the new line"));
        assert!(!instruction.contains("<answer>"));
        let specific = rewrite_instruction(
            RewriteStyle::Specific,
            "Let me get you the number.",
            "Let me get you the number.\n\nIt's $18 per seat.",
        );
        assert!(specific.contains("Never invent"));
        assert!(
            specific
                .contains("<answer>\nLet me get you the number.\n\nIt's $18 per seat.\n</answer>")
        );
        assert_eq!(
            RewriteStyle::ALL.map(RewriteStyle::label),
            ["Shorter", "More casual", "More specific", "Another way"]
        );
    }

    #[test]
    fn a_drafts_source_marker_is_read_and_never_shown() {
        assert_eq!(
            split_grounding("We charge **$49** per seat.\n[from: mine]"),
            (
                "We charge **$49** per seat.".to_owned(),
                Some(Grounding::Mine)
            )
        );
        assert_eq!(
            split_grounding("Paris is the capital.\n\n[From: General]\n"),
            ("Paris is the capital.".to_owned(), Some(Grounding::General))
        );
        // A line that states no facts carries no mark.
        assert_eq!(
            split_grounding("Let me check that for you.\n[from: none]"),
            ("Let me check that for you.".to_owned(), None)
        );
        // Trailing bullets accidentally emitted after a valid grounding marker
        // are stripped so the bar never shows raw markers or notes.
        assert_eq!(
            split_grounding(
                "Makes sense, nobody wants another login.\n[from: none]\n- Don't pitch yet."
            ),
            ("Makes sense, nobody wants another login.".to_owned(), None)
        );
        // While it streams, the marker is held back from its first character.
        for partial in [
            "Sure.\n[",
            "Sure.\n[fr",
            "Sure.\n[from:",
            "Sure.\n[from: mi",
        ] {
            assert_eq!(
                split_grounding(partial),
                ("Sure.".to_owned(), None),
                "{partial}"
            );
        }
        // Brackets for the user's own specifics are part of the line.
        let line = "At [company] we cut costs by [figure].";
        assert_eq!(split_grounding(line), (line.to_owned(), None));
        // The notes never carry the marker.
        assert_eq!(
            combined_answer("Yes, we do.\n[from: mine]", NOTHING_TO_ADD),
            "Yes, we do."
        );
    }
}
