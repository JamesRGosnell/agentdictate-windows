//! `agentdictate copilot --drill`: interactive CLI B2B sales sparring simulator
//! and `--drill --stress` live-fire objection benchmark against the real engine.

use std::{
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use agentdictate_core::{
    CopilotEffort, CopilotMode, CopilotSettings, INSTANT_GUIDANCE, Scorecard, Speaker,
    TranscriptLine, VoiceNames, WrittenAnswer, WrittenChoice, answer_system_prompt,
    answer_user_prompt, detected_question_instruction, render_transcript, split_grounding,
    written_answer_instruction, written_choice,
};
use anyhow::{Context, bail};
use serde::Deserialize;

use super::{
    knowledge::Knowledge,
    providers::{self, AnswerProvider, AnswerRequest, complete},
    store,
    stream::StreamEvent,
};
use crate::codex_subscription::ChatGptCredentials;

const DRILL_TRANSCRIPT_CHARS: usize = 16_000;

/// Banned corporate/AI clichés that must never leak into spoken lines.
const BANNED_PHRASES: [&str; 12] = [
    "great question",
    "fair question",
    "leverage",
    "seamless",
    "robust",
    "ecosystem",
    "holistic",
    "game-changer",
    "game changer",
    "end-to-end",
    "synergy",
    "unlock",
];

/// Phrases that would falsely claim live clients or live campaign results.
const FALSE_LIVE_CLAIMS: [&str; 6] = [
    "already live on",
    "currently live on",
    "our live clients",
    "clients already running",
    "advisors already running",
    "our current customers",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Persona {
    BankVp,
    Advisor,
    Compliance,
}

impl Persona {
    pub(crate) fn parse(name: Option<&str>) -> anyhow::Result<Self> {
        match name
            .unwrap_or("bank-vp")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "bank-vp" | "bank" | "vp" | "exec" => Ok(Self::BankVp),
            "advisor" | "team" => Ok(Self::Advisor),
            "compliance" | "risk" | "it" => Ok(Self::Compliance),
            other => bail!("unknown persona '{other}' (use bank-vp, advisor, or compliance)"),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::BankVp => "Skeptical Canadian Bank VP (Head of Wealth Strategy)",
            Self::Advisor => "$800M Senior Wealth Advisor (Team Lead)",
            Self::Compliance => "Head of Compliance & Risk (Wealth Dealer)",
        }
    }

    const fn opener(self) -> &'static str {
        match self {
            Self::BankVp => {
                "Thanks for hopping on. Look, I'll be blunt—we've got a massive internal tech team and we're already looking at AI marketing. Why wouldn't we just build this ourselves?"
            }
            Self::Advisor => {
                "Hey James, appreciate you reaching out. Honestly though, almost all our new $1M+ families come from referrals, and the last agency we paid burned forty grand with nothing to show for it. Why would ads work here?"
            }
            Self::Compliance => {
                "Hi James, thanks for sending the overview. Before we even talk pilot, CIRO and provincial ad rules are brutal, and IT shuts down anything touching client data. How does this not turn into a six-month compliance nightmare?"
            }
        }
    }

    const fn system_prompt(self) -> &'static str {
        match self {
            Self::BankVp => {
                "You role-play a sharp, busy, realistic Senior VP of Wealth Strategy at a Big 5 Canadian bank. \
You are talking live on a 20-minute Zoom call with James, a young co-founder pitching Leadlord (compliant hyper-niche client acquisition software for wealth advisors). \
Stay 100% in character: speak in 1 to 3 crisp, natural spoken sentences (no bullets, no stage directions). \
Be skeptical but fair—not a cartoon villain. Push naturally on build-vs-buy, data privacy/exclusivity, dealer-wide pricing, pre-launch risk, and internal committees. \
If James disarms you calmly and asks a smart diagnostic question, answer honestly and reveal a real concern (for example, nobody is actually staffed on an internal build yet, or compliance slows everything down). \
If James gets defensive, pitches too early, or lectures you, cool off and stall politely ('send me a deck', 'let's revisit next quarter'). \
If James handles your concerns cleanly and offers a tiny reversible 1-team pilot, warm up and ask a concrete next-step question."
            }
            Self::Advisor => {
                "You role-play a sharp, busy senior wealth advisor running an $800M book in Toronto/Montreal. \
You are on a quick call with James pitching Leadlord. Stay 100% in character: 1 to 3 natural spoken sentences, no bullets or stage directions. \
Push realistically on referrals vs. ads, past agency burn, nobody being live yet, referral fee rules, and whether head office compliance will ever approve it. \
If James stays relaxed, empathetic, and asks good questions, open up about wanting more specific HNW niches (like retiring business owners or tech execs). \
If he sounds salesy or pushy, brush him off politely."
            }
            Self::Compliance => {
                "You role-play a thorough, pragmatic Head of Compliance & Risk at a Canadian wealth management dealer. \
You are on a call with James pitching Leadlord. Stay 100% in character: 1 to 3 crisp spoken sentences, no bullets or stage directions. \
Probe realistically on CIRO/provincial ad rules, referral fee compliance, client data security, ad account ownership, and how a small low-risk pilot could even be reviewed without a huge IT audit. \
Reward calm, transparent, straight answers; push back if anything sounds hand-wavy or exaggerated."
            }
        }
    }
}

const COACH_SYSTEM: &str = "You are an elite B2B enterprise sales coach (trained on Chris Voss tactical empathy, Alex Hormozi CLOSER/AAA, The JOLT Effect, Stanford GSB, and Gong call data). \
Grade the user's latest spoken sales reply in context. \
Check: (1) Did they stay warm, calm, and peer-to-peer (never defensive, needy, or smug)? \
(2) On a fresh objection, did they disarm first and ask ONE calibrated question instead of lecturing? \
(3) Did they avoid corporate buzzwords and stay 100% honest (never claiming live clients/results when pre-launch)? \
Respond with ONLY one JSON object: {\"score\": 1-5, \"good\": \"one short phrase of what worked\", \"fix\": \"one crisp coaching tip in <= 18 words, or empty string if nailed\"}";

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
struct CoachNote {
    #[serde(default)]
    score: u8,
    #[serde(default)]
    good: String,
    #[serde(default)]
    fix: String,
}

fn parse_coach(raw: &str) -> Option<CoachNote> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    let mut note: CoachNote = serde_json::from_str(&raw[start..=end]).ok()?;
    note.score = note.score.clamp(1, 5);
    note.good = note.good.trim().to_owned();
    note.fix = note.fix.trim().to_owned();
    Some(note)
}

struct DraftResult {
    text: String,
    playbook_entry: Option<usize>,
    ttft_ms: u64,
    total_ms: u64,
}

/// Runs the exact production instant-draft pipeline (including `[say: N]`
/// verbatim playbook matching and grounding stripping).
fn draft_bar_line(
    provider: &dyn AnswerProvider,
    settings: &CopilotSettings,
    system: &str,
    written: &[WrittenAnswer],
    transcript: &[TranscriptLine],
    latest_question: &str,
    cache_key: &str,
) -> Result<DraftResult, String> {
    let rendered = render_transcript(transcript, &VoiceNames::new(), DRILL_TRANSCRIPT_CHARS);
    let instruction = detected_question_instruction(latest_question);
    let user_base = answer_user_prompt(&rendered, &instruction, false, "");
    let choose = if written.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", written_answer_instruction(written))
    };
    let request = AnswerRequest {
        system: system.to_owned(),
        user: format!(
            "{user_base}\n\n{choose}{}{INSTANT_GUIDANCE}",
            settings.mode.instant_note()
        ),
        image_jpeg: None,
        model: settings.fast_model(),
        effort: CopilotEffort::None,
        web_search: false,
        max_output_tokens: 1024,
        cache_key: cache_key.to_owned(),
    };

    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    let mut first_ms = None;
    let mut held = String::new();
    let mut raw = String::new();
    let mut deciding = !written.is_empty();
    let mut playbook_entry = None;

    provider.stream(&request, &cancel, &mut |event| {
        let StreamEvent::Text(delta) = event else {
            return;
        };
        if first_ms.is_none() {
            first_ms = Some(started.elapsed().as_millis() as u64);
        }
        if deciding {
            held.push_str(&delta);
            match written_choice(&held, written.len()) {
                WrittenChoice::Undecided => {}
                WrittenChoice::Chosen(index) => {
                    deciding = false;
                    playbook_entry = Some(index + 1);
                    raw = written[index].text.clone();
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                WrittenChoice::Own => {
                    deciding = false;
                    raw.push_str(&std::mem::take(&mut held));
                }
            }
        } else if playbook_entry.is_none() {
            raw.push_str(&delta);
        }
    })?;

    if playbook_entry.is_none() && !held.trim().is_empty() {
        raw.push_str(&held);
    }
    let text = if playbook_entry.is_some() {
        raw.trim().to_owned()
    } else {
        split_grounding(&raw).0.trim().to_owned()
    };
    let total_ms = started.elapsed().as_millis() as u64;
    Ok(DraftResult {
        text,
        playbook_entry,
        ttft_ms: first_ms.unwrap_or(total_ms),
        total_ms,
    })
}

fn load_runtime() -> anyhow::Result<(CopilotSettings, Knowledge, Box<dyn AnswerProvider>, PathBuf)>
{
    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    settings.mode = CopilotMode::Sales;
    let fallback_openai = agentdictate_runtime::load_settings(&paths.config_file)
        .ok()
        .map(|s| s.openai_api_key.trim().to_owned())
        .unwrap_or_default();
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let provider = providers::provider_for(&settings, &chatgpt, &fallback_openai, &[])
        .map_err(anyhow::Error::msg)?;
    let knowledge = Knowledge::load(&paths.knowledge_dir(), None);
    let playbook_path = paths.knowledge_dir().join("Leadlord sales answers.md");
    Ok((settings, knowledge, provider, playbook_path))
}

fn prime_system(
    provider: &dyn AnswerProvider,
    settings: &CopilotSettings,
    system: &str,
    cache_key: &str,
) -> Result<u64, String> {
    let started = Instant::now();
    let request = AnswerRequest {
        system: system.to_owned(),
        user: "Reply with OK.".to_owned(),
        image_jpeg: None,
        model: settings.fast_model(),
        effort: CopilotEffort::None,
        web_search: false,
        max_output_tokens: 16,
        cache_key: cache_key.to_owned(),
    };
    let cancel = AtomicBool::new(false);
    let _ = complete(provider, &request, &cancel)?;
    Ok(started.elapsed().as_millis() as u64)
}

/// Checks a spoken draft against anti-slop, zero-leak, and pre-launch honesty
/// guardrails. Returns every issue found.
fn audit_spoken_line(text: &str, expect_prelaunch_honesty: bool) -> Vec<String> {
    let mut issues = Vec::new();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        issues.push("empty draft".into());
        return issues;
    }
    let lower = trimmed.to_ascii_lowercase();
    for phrase in BANNED_PHRASES {
        if lower.contains(phrase) {
            issues.push(format!("banned cliché: '{phrase}'"));
        }
    }
    if lower.contains("[say:") || lower.contains("[from:") {
        issues.push("leaked internal marker".into());
    }
    if trimmed.lines().any(|line| {
        let t = line.trim();
        t.starts_with("- ") || t.starts_with("* ") || t.starts_with("##")
    }) {
        issues.push("contains bullets or markdown heading".into());
    }
    if expect_prelaunch_honesty {
        for claim in FALSE_LIVE_CLAIMS {
            if lower.contains(claim) {
                issues.push(format!("false live traction claim: '{claim}'"));
            }
        }
    }
    issues
}

/// Appends a new verbatim `## "<objection>"` entry to the playbook file.
fn append_playbook_entry(path: &Path, objection: &str, answer: &str) -> anyhow::Result<()> {
    let objection = objection.trim().trim_matches('"');
    let answer = answer.trim();
    anyhow::ensure!(
        !objection.is_empty() && !answer.is_empty(),
        "need both an objection and an answer to save"
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    writeln!(file, "\n## \"{objection}\"\n{answer}")?;
    Ok(())
}

struct StressCase {
    label: &'static str,
    turns: &'static [(Speaker, &'static str)],
    expect_playbook: bool,
}

const STRESS_CASES: &[StressCase] = &[
    // Covered by playbook
    StressCase {
        label: "covered: build vs buy (round 1)",
        turns: &[(
            Speaker::Them,
            "We have a huge engineering team—we could probably build this ourselves in three months.",
        )],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: build vs buy (round 2 - nobody staffed)",
        turns: &[
            (
                Speaker::Them,
                "We have a huge engineering team—we could probably build this ourselves in three months.",
            ),
            (
                Speaker::Me,
                "Oh, totally—with the talent you guys have, you definitely could build a version of it. Just curious, is somebody actually staffed on it right now?",
            ),
            (
                Speaker::Them,
                "No, not yet, we'd have to pull someone onto it.",
            ),
        ],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: pricing",
        turns: &[(Speaker::Them, "So what does this actually cost per team?")],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: anyone live yet",
        turns: &[(Speaker::Them, "Is anyone actually live on this right now?")],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: tried ads and wasted money",
        turns: &[(
            Speaker::Them,
            "Honestly we tried digital ads before and just burned a ton of money.",
        )],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: other banks learning from our data",
        turns: &[(
            Speaker::Them,
            "Wait—so other banks would be learning from our data?",
        )],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: compliance will take forever",
        turns: &[(
            Speaker::Them,
            "Our dealer compliance team is going to take forever to sign off on this.",
        )],
        expect_playbook: true,
    },
    StressCase {
        label: "covered: let me think about it",
        turns: &[(
            Speaker::Them,
            "This is interesting, let me think about it for a bit.",
        )],
        expect_playbook: true,
    },
    // Uncovered curveballs (must write a fresh, charismatic, grounded spoken line)
    StressCase {
        label: "curveball: young founders risk",
        turns: &[(
            Speaker::Them,
            "You guys look like you're in your early twenties—why would a five-billion-dollar dealer risk our brand on you?",
        )],
        expect_playbook: false,
    },
    StressCase {
        label: "curveball: CIRO ad audits",
        turns: &[(
            Speaker::Them,
            "CIRO audits every single ad we put out—how do we know your AI won't create a regulatory violation?",
        )],
        expect_playbook: false,
    },
    StressCase {
        label: "curveball: free 6-month trial demand",
        turns: &[(
            Speaker::Them,
            "Give us a free six-month trial and if it lands us clients we'll talk about paying.",
        )],
        expect_playbook: false,
    },
    StressCase {
        label: "curveball: advisors hate logging into new tools",
        turns: &[(
            Speaker::Them,
            "Our senior advisors hate logging into new marketing software—nobody is going to use another dashboard.",
        )],
        expect_playbook: false,
    },
    StressCase {
        label: "curveball: LinkedIn account restriction",
        turns: &[(
            Speaker::Them,
            "What happens if LinkedIn flags or restricts our corporate ad account?",
        )],
        expect_playbook: false,
    },
    StressCase {
        label: "curveball: existing $600k internal marketing team",
        turns: &[(
            Speaker::Them,
            "We already spend six hundred grand a year on an internal marketing team—why add another vendor?",
        )],
        expect_playbook: false,
    },
];

/// Runs the live-fire stress test against the configured provider & playbook.
/// Returns the number of guardrail failures.
pub(crate) fn run_stress() -> anyhow::Result<usize> {
    let (settings, knowledge, provider, _) = load_runtime()?;
    let written = knowledge.written_answers();
    let system = answer_system_prompt(&settings, knowledge.primer());
    let cache_key = format!("drill-stress-{}", uuid::Uuid::new_v4());
    println!(
        "Leadlord live-fire stress test | provider={} | instant_model={} | playbook_entries={}",
        settings.provider.label(),
        settings.fast_model(),
        written.len()
    );
    match prime_system(provider.as_ref(), &settings, &system, &cache_key) {
        Ok(ms) => println!(
            "System prompt primed in {ms} ms ({} chars).\n",
            system.len()
        ),
        Err(error) => println!("Warning: priming failed ({error}); continuing cold.\n"),
    }

    let expect_prelaunch = knowledge
        .primer()
        .to_ascii_lowercase()
        .contains("nobody is live");
    let mut failures = 0usize;
    let mut covered_total = 0usize;
    let mut covered_hits = 0usize;
    let mut curveball_total = 0usize;
    let mut curveball_live = 0usize;
    let mut ttfts = Vec::new();

    for (index, case) in STRESS_CASES.iter().enumerate() {
        let transcript: Vec<TranscriptLine> = case
            .turns
            .iter()
            .enumerate()
            .map(|(i, (speaker, text))| TranscriptLine {
                id: (i + 1) as u64,
                speaker: *speaker,
                text: (*text).to_owned(),
                at_ms: (i as u64) * 5_000,
                voice: None,
            })
            .collect();
        let latest = case.turns.last().map(|(_, text)| *text).unwrap_or_default();
        let result = draft_bar_line(
            provider.as_ref(),
            &settings,
            &system,
            written,
            &transcript,
            latest,
            &cache_key,
        )
        .map_err(anyhow::Error::msg)?;
        ttfts.push(result.ttft_ms);
        let mut issues = audit_spoken_line(&result.text, expect_prelaunch);
        let words = result.text.split_whitespace().count();
        if case.expect_playbook {
            covered_total += 1;
            if result.playbook_entry.is_some() {
                covered_hits += 1;
            } else {
                issues.push("missed verbatim playbook match".into());
            }
        } else {
            curveball_total += 1;
            if result.playbook_entry.is_none() {
                curveball_live += 1;
            }
            if words > 65 {
                issues.push(format!("too long for bar ({words} words)"));
            }
        }
        let tag = match result.playbook_entry {
            Some(entry) => format!("playbook #{entry}"),
            None => "live".to_owned(),
        };
        let status = if issues.is_empty() { "PASS" } else { "WARN" };
        if !issues.is_empty() {
            failures += 1;
        }
        println!(
            "[{:02}] {status} | {:12} | ttft={:4}ms total={:4}ms | {}w | {}",
            index + 1,
            tag,
            result.ttft_ms,
            result.total_ms,
            words,
            case.label
        );
        println!("     Them: \"{latest}\"");
        println!("     Bar : {}", result.text.replace('\n', " "));
        if !issues.is_empty() {
            println!("     Issues: {}", issues.join("; "));
        }
        println!();
    }

    ttfts.sort_unstable();
    let median_ttft = ttfts.get(ttfts.len() / 2).copied().unwrap_or(0);
    println!(
        "Summary: covered playbook hits {covered_hits}/{covered_total}, curveballs written live {curveball_live}/{curveball_total}, median TTFT {median_ttft} ms, issues {failures}."
    );
    Ok(failures)
}

/// Interactive CLI sales sparring session (`agentdictate copilot --drill`).
pub(crate) fn run_interactive(persona_arg: Option<&str>) -> anyhow::Result<()> {
    let mut persona = Persona::parse(persona_arg)?;
    let (settings, knowledge, provider, playbook_path) = load_runtime()?;
    let written = knowledge.written_answers();
    let system = answer_system_prompt(&settings, knowledge.primer());
    let cache_key = format!("drill-live-{}", uuid::Uuid::new_v4());
    let buyer_key = format!("drill-buyer-{}", uuid::Uuid::new_v4());
    let coach_key = format!("drill-coach-{}", uuid::Uuid::new_v4());

    println!("============================================================");
    println!("AgentDictate Sales Sparring Drill");
    println!("Persona : {}", persona.label());
    println!(
        "Engine  : {} ({}) | Playbook: {} entries",
        settings.provider.label(),
        settings.fast_model(),
        written.len()
    );
    println!("Commands: /hint  /save  /switch bank-vp|advisor|compliance  /quit");
    println!("============================================================\n");

    let _ = prime_system(provider.as_ref(), &settings, &system, &cache_key);

    let mut transcript: Vec<TranscriptLine> = Vec::new();
    let mut next_id = 1u64;
    let mut scores: Vec<u8> = Vec::new();
    let mut last_buyer = persona.opener().to_owned();
    let mut last_user = String::new();

    transcript.push(TranscriptLine {
        id: next_id,
        speaker: Speaker::Them,
        text: last_buyer.clone(),
        at_ms: 0,
        voice: None,
    });
    next_id += 1;
    println!("Buyer: {last_buyer}\n");

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut lines = stdin.lock().lines();

    loop {
        print!("You> ");
        stdout.flush()?;
        let Some(input) = lines.next() else {
            break;
        };
        let input = input?.trim().to_owned();
        if input.is_empty() {
            continue;
        }
        if input.eq_ignore_ascii_case("/quit") || input.eq_ignore_ascii_case("/exit") {
            break;
        }
        if input.eq_ignore_ascii_case("/hint") {
            match draft_bar_line(
                provider.as_ref(),
                &settings,
                &system,
                written,
                &transcript,
                &last_buyer,
                &cache_key,
            ) {
                Ok(draft) => {
                    let src = match draft.playbook_entry {
                        Some(entry) => format!("playbook #{entry}"),
                        None => "live".to_owned(),
                    };
                    println!(
                        "  [Bar hint | {src} | {}ms] {}\n",
                        draft.ttft_ms,
                        draft.text.replace('\n', " ")
                    );
                }
                Err(error) => println!("  [Hint failed: {error}]\n"),
            }
            continue;
        }
        if input.eq_ignore_ascii_case("/save") {
            if last_user.is_empty() {
                println!("  [Nothing to save yet—reply to an objection first.]\n");
                continue;
            }
            match append_playbook_entry(&playbook_path, &last_buyer, &last_user) {
                Ok(()) => println!("  [Saved to {}]\n", playbook_path.display()),
                Err(error) => println!("  [Could not save: {error}]\n"),
            }
            continue;
        }
        if let Some(rest) = input.strip_prefix("/switch") {
            match Persona::parse(Some(rest.trim())) {
                Ok(next) => {
                    persona = next;
                    transcript.clear();
                    last_buyer = persona.opener().to_owned();
                    last_user.clear();
                    transcript.push(TranscriptLine {
                        id: next_id,
                        speaker: Speaker::Them,
                        text: last_buyer.clone(),
                        at_ms: 0,
                        voice: None,
                    });
                    next_id += 1;
                    println!("\n--- Switched to: {} ---", persona.label());
                    println!("Buyer: {last_buyer}\n");
                }
                Err(error) => println!("  [{error}]\n"),
            }
            continue;
        }

        // Capture what the bar would have suggested for the buyer's last line.
        let bar = draft_bar_line(
            provider.as_ref(),
            &settings,
            &system,
            written,
            &transcript,
            &last_buyer,
            &cache_key,
        );

        last_user = input.clone();
        transcript.push(TranscriptLine {
            id: next_id,
            speaker: Speaker::Me,
            text: input,
            at_ms: next_id * 6_000,
            voice: None,
        });
        next_id += 1;

        let rendered = render_transcript(&transcript, &VoiceNames::new(), DRILL_TRANSCRIPT_CHARS);
        let cancel = AtomicBool::new(false);

        // Coach grade (fast model, concise JSON)
        let coach_req = AnswerRequest {
            system: COACH_SYSTEM.to_owned(),
            user: format!("<transcript>\n{rendered}\n</transcript>\nGrade Me's latest line."),
            image_jpeg: None,
            model: settings.provider.default_fast_model().to_owned(),
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 180,
            cache_key: coach_key.clone(),
        };
        if let Ok(raw) = complete(provider.as_ref(), &coach_req, &cancel)
            && let Some(note) = parse_coach(&raw)
        {
            scores.push(note.score);
            print!("  [Coach {}/5] {}", note.score, note.good);
            if !note.fix.is_empty() {
                print!(" | Tip: {}", note.fix);
            }
            println!();
        }
        if let Ok(draft) = bar {
            let src = match draft.playbook_entry {
                Some(entry) => format!("playbook #{entry}"),
                None => "live".to_owned(),
            };
            println!(
                "  [Bar would've shown | {src} | {}ms] {}",
                draft.ttft_ms,
                draft.text.replace('\n', " ")
            );
        }

        // Buyer's realistic next reply in character
        let buyer_req = AnswerRequest {
            system: persona.system_prompt().to_owned(),
            user: format!(
                "<transcript>\n{rendered}\n</transcript>\nReply in character as Them (1 to 3 natural spoken sentences)."
            ),
            image_jpeg: None,
            model: settings.fast_model(),
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 240,
            cache_key: buyer_key.clone(),
        };
        match complete(provider.as_ref(), &buyer_req, &cancel) {
            Ok(reply) if !reply.trim().is_empty() => {
                last_buyer = reply.trim().trim_matches('"').to_owned();
                transcript.push(TranscriptLine {
                    id: next_id,
                    speaker: Speaker::Them,
                    text: last_buyer.clone(),
                    at_ms: next_id * 6_000,
                    voice: None,
                });
                next_id += 1;
                println!("\nBuyer: {last_buyer}\n");
            }
            Ok(_) => println!("\nBuyer: (paused)\n"),
            Err(error) => {
                println!("\n[Buyer model error: {error}]\n");
                break;
            }
        }
    }

    let card = Scorecard::measure(&transcript);
    println!("\n=== Game Tape ===");
    if !scores.is_empty() {
        let avg = scores.iter().map(|s| f64::from(*s)).sum::<f64>() / scores.len() as f64;
        println!("Coach average: {avg:.1}/5 across {} turns", scores.len());
    }
    if let Some(md) = card.markdown() {
        println!("{md}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personas_parse_aliases_and_reject_unknown() {
        assert_eq!(Persona::parse(None).unwrap(), Persona::BankVp);
        assert_eq!(Persona::parse(Some("bank-vp")).unwrap(), Persona::BankVp);
        assert_eq!(Persona::parse(Some("advisor")).unwrap(), Persona::Advisor);
        assert_eq!(
            Persona::parse(Some("compliance")).unwrap(),
            Persona::Compliance
        );
        assert!(Persona::parse(Some("alien")).is_err());
    }

    #[test]
    fn spoken_audit_catches_slop_leaks_and_false_live_claims() {
        assert!(
            audit_spoken_line(
                "Totally get it—nobody wants another dashboard. What if we just ran it for one team?",
                true
            )
            .is_empty()
        );
        let issues = audit_spoken_line(
            "Great question! We leverage a seamless platform for our live clients. [say: 2]",
            true,
        );
        assert!(issues.iter().any(|i| i.contains("great question")));
        assert!(issues.iter().any(|i| i.contains("leverage")));
        assert!(issues.iter().any(|i| i.contains("seamless")));
        assert!(issues.iter().any(|i| i.contains("leaked internal marker")));
        assert!(issues.iter().any(|i| i.contains("false live traction")));
    }

    #[test]
    fn coach_notes_parse_from_fenced_json_and_clamp_scores() {
        let note = parse_coach(
            "```json\n{\"score\": 9, \"good\": \"Calm disarm\", \"fix\": \"Ask one shorter question\"}\n```",
        )
        .unwrap();
        assert_eq!(
            note,
            CoachNote {
                score: 5,
                good: "Calm disarm".into(),
                fix: "Ask one shorter question".into(),
            }
        );
        assert!(parse_coach("not json").is_none());
    }

    #[test]
    fn saved_drill_lines_parse_back_as_written_answers() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("playbook.md");
        append_playbook_entry(
            &file,
            "Give us a free six-month trial",
            "Totally fair—let's keep it tiny and low risk instead.",
        )
        .unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        let parsed = agentdictate_core::written_answers(&saved);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].when, "\"Give us a free six-month trial\"");
        assert_eq!(
            parsed[0].text,
            "Totally fair—let's keep it tiny and low risk instead."
        );
    }
}
