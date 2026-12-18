//! `agentdictate copilot --hints <meeting.md | call.txt> [--model=<id>] [--limit=<n>] [--no-brain]`:
//! replays a conversation's text through the live instant model and prints
//! the hints the bar would have shown, each under the line that raised it.
//!
//! The file is a saved meeting's notes or a script of `Me:` and `Them:`
//! lines. Every request is built as a session builds it, from the saved
//! settings, the knowledge folder, and the selected brain. Earlier meetings
//! are left out of the knowledge, since a replayed meeting's own notes would
//! tell the model what is about to be said. Nothing is saved.

use std::path::Path;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Instant;

use agentdictate_core::{
    BrainSource, CopilotHint, HintKind, Speaker, TranscriptLine, VoiceNames, answer_user_prompt,
    hint_instruction, hint_repeats, parse_hint, render_transcript,
};
use anyhow::{Context, anyhow};

use super::engine::{HINT_GAP, HINT_TRANSCRIPT_CHARS, hint_candidate, hint_request};
use super::knowledge::Knowledge;
use super::providers::{complete, provider_for};
use super::{brain, store};
use crate::codex_subscription::ChatGptCredentials;

/// How long a word takes to say, for placing a script's lines in time.
const WORD_MS: u64 = 400;

/// A conversation read from a file: its lines, and the other side's names.
struct Call {
    lines: Vec<TranscriptLine>,
    names: VoiceNames,
}

/// Reads a `[m:ss]` or `[h:mm:ss]` offset as milliseconds.
fn offset_ms(stamp: &str) -> Option<u64> {
    let mut seconds = 0_u64;
    for part in stamp.split(':') {
        seconds = seconds * 60 + part.trim().parse::<u64>().ok()?;
    }
    Some(seconds * 1_000)
}

/// Reads a saved meeting's transcript, `**[0:04] Dana Ruiz:** ...`, or a
/// script of `Me:` and `Them:` lines.
fn read_call(text: &str) -> Call {
    let mut lines = Vec::new();
    let mut names = VoiceNames::new();
    let mut voices: Vec<String> = Vec::new();
    let transcript = text
        .split_once("## Transcript")
        .map_or(text, |(_, transcript)| transcript);
    let mut script_ms = 0;
    for line in transcript.lines() {
        let line = line.trim();
        let (speaker, voice, at_ms, said) = if let Some(rest) = line.strip_prefix("**[") {
            let Some((stamp, rest)) = rest.split_once("] ") else {
                continue;
            };
            let Some((who, said)) = rest.split_once(":**") else {
                continue;
            };
            let Some(at_ms) = offset_ms(stamp) else {
                continue;
            };
            let who = who.trim();
            if matches!(who, "You" | "Me") {
                (Speaker::Me, None, at_ms, said)
            } else {
                let voice = voices
                    .iter()
                    .position(|known| known == who)
                    .unwrap_or_else(|| {
                        voices.push(who.to_owned());
                        voices.len() - 1
                    }) as u8;
                // "Them" and "Them B" are labels, not names.
                if !who.starts_with("Them") {
                    names.insert(voice, who.to_owned());
                }
                (Speaker::Them, Some(voice), at_ms, said)
            }
        } else if let Some(said) = line.strip_prefix("Me:") {
            (Speaker::Me, None, script_ms, said)
        } else if let Some(said) = line.strip_prefix("Them:") {
            (Speaker::Them, None, script_ms, said)
        } else {
            continue;
        };
        let said = said.trim();
        if said.is_empty() {
            continue;
        }
        script_ms = at_ms + said.split_whitespace().count() as u64 * WORD_MS + 800;
        lines.push(TranscriptLine {
            id: lines.len() as u64 + 1,
            speaker,
            text: said.to_owned(),
            at_ms,
            voice,
        });
    }
    Call { lines, names }
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    let cut: String = text.chars().take(chars).collect();
    format!("{cut}\u{2026}")
}

fn describe(hint: &CopilotHint) -> String {
    let kind = match hint.kind {
        HintKind::Term => "term",
        HintKind::Fact => "fact",
        HintKind::Point => "point",
        HintKind::Alert => "alert",
    };
    let source = hint
        .grounding
        .map(|grounding| format!("  ({})", grounding.label()))
        .unwrap_or_default();
    if hint.label.is_empty() {
        format!("[{kind}] {}{source}", hint.text)
    } else {
        format!("[{kind}] {}: {}{source}", hint.label, hint.text)
    }
}

fn percentile(sorted: &[u64], share: f32) -> u64 {
    sorted
        .get(((sorted.len() as f32 * share) as usize).min(sorted.len().saturating_sub(1)))
        .copied()
        .unwrap_or_default()
}

/// Returns the number of replies that were neither a hint nor NONE.
pub(crate) fn run(
    call: &Path,
    model: Option<&str>,
    limit: Option<usize>,
    use_brain: bool,
) -> anyhow::Result<usize> {
    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    if let Some(model) = model {
        settings.set_fast_model(model);
    }
    let dictation_key = agentdictate_runtime::load_settings(&paths.config_file)
        .map(|dictation| dictation.openai_api_key.trim().to_owned())
        .unwrap_or_default();
    let credentials = Arc::new(ChatGptCredentials::discover());
    let knowledge = Knowledge::load(&paths.knowledge_dir(), None);
    let (fast, mut request) = hint_request(&settings, knowledge.primer(), "agentdictate-hints");
    let provider =
        provider_for(&fast, &credentials, &dictation_key, &[]).map_err(|error| anyhow!(error))?;
    let Call { lines, names } = read_call(
        &std::fs::read_to_string(call).with_context(|| format!("reading {}", call.display()))?,
    );
    anyhow::ensure!(
        lines.iter().any(|line| line.speaker == Speaker::Them),
        "{} has no lines from the other side",
        call.display()
    );
    // A session reads only a brain that answers in milliseconds.
    let use_brain = use_brain && settings.brain_source == BrainSource::PersonalHq;
    println!(
        "Model: {} on {}; brain: {}; standing instructions and knowledge: {} characters\n",
        request.model,
        settings.provider.label(),
        if use_brain {
            settings.brain_source.label()
        } else {
            "not read"
        },
        request.system.chars().count()
    );
    let mut shown: Vec<String> = Vec::new();
    let mut last_shown_ms: Option<u64> = None;
    let (mut judged, mut unreadable, mut too_soon, mut sent_chars) = (0, 0, 0, 0);
    let (mut repeats, mut brain_hits, mut failed_in_a_row) = (0, 0, 0);
    let mut counts = [0_usize; 3];
    let (mut model_ms, mut brain_ms) = (Vec::new(), Vec::new());
    for end in 1..=lines.len() {
        let line = &lines[end - 1];
        if line.speaker != Speaker::Them || !hint_candidate(&line.text) {
            continue;
        }
        if limit.is_some_and(|limit| judged >= limit) {
            break;
        }
        judged += 1;
        let recent = lines[end.saturating_sub(6)..end]
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let mut excerpts = knowledge.excerpts_with_documents(&line.text, &recent, true);
        if use_brain {
            let started = Instant::now();
            match brain::context(&settings, &line.text) {
                Ok(context) if context.contains("<source ") => {
                    brain_hits += 1;
                    excerpts = format!("{context}\n{excerpts}");
                }
                Ok(_) => {}
                Err(error) => println!("  (brain: {error})"),
            }
            brain_ms.push(started.elapsed().as_millis() as u64);
        }
        request.user = answer_user_prompt(
            &render_transcript(&lines[..end], &names, HINT_TRANSCRIPT_CHARS),
            &hint_instruction(&shown, false),
            false,
            &excerpts,
        );
        sent_chars += request.user.chars().count();
        let started = Instant::now();
        // A session shows nothing for a reply that fails or runs long; a
        // model that cannot be reached at all ends the replay.
        let reply = match complete(provider.as_ref(), &request, &AtomicBool::new(false)) {
            Ok(reply) => {
                failed_in_a_row = 0;
                reply
            }
            Err(error) => {
                failed_in_a_row += 1;
                anyhow::ensure!(failed_in_a_row < 3, "the model is not answering: {error}");
                format!("({error})")
            }
        };
        model_ms.push(started.elapsed().as_millis() as u64);
        let said_ms = line.at_ms + line.text.split_whitespace().count() as u64 * WORD_MS;
        let Some(hint) = parse_hint(&reply) else {
            if !reply.trim().to_ascii_lowercase().starts_with("none") {
                unreadable += 1;
                println!(
                    "[{}] {}\n    ?? {}",
                    agentdictate_core::format_offset(line.at_ms),
                    clip(&line.text, 110),
                    clip(reply.trim(), 160)
                );
            }
            continue;
        };
        if hint_repeats(&shown, &hint) {
            repeats += 1;
            continue;
        }
        if last_shown_ms.is_some_and(|last| said_ms < last + HINT_GAP.as_millis() as u64) {
            too_soon += 1;
            continue;
        }
        shown.push(hint.key());
        last_shown_ms = Some(said_ms);
        counts[match hint.kind {
            HintKind::Term => 0,
            HintKind::Fact => 1,
            HintKind::Point | HintKind::Alert => 2,
        }] += 1;
        println!(
            "[{}] {}\n    >> {}",
            agentdictate_core::format_offset(line.at_ms),
            clip(&line.text, 110),
            describe(&hint)
        );
    }
    model_ms.sort_unstable();
    brain_ms.sort_unstable();
    println!(
        "\n{judged} lines judged: {} hints ({} terms, {} facts, {} points), {repeats} dropped as repeats, {too_soon} as too soon after another, {unreadable} replies not in the form. A session also drops a point that arrives while you are already answering.",
        counts.iter().sum::<usize>(),
        counts[0],
        counts[1],
        counts[2],
    );
    println!(
        "Model reply: {} ms median, {} ms at the 90th percentile. Sent per line: about {} characters, after the cached standing instructions.",
        percentile(&model_ms, 0.5),
        percentile(&model_ms, 0.9),
        sent_chars / judged.max(1)
    );
    if !brain_ms.is_empty() {
        println!(
            "Brain read: {} ms median, {} ms at the 90th percentile; it had pages for {brain_hits} of {judged} lines.",
            percentile(&brain_ms, 0.5),
            percentile(&brain_ms, 0.9)
        );
    }
    Ok(unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_meeting_and_a_script_are_both_read_as_a_call() {
        let notes = "# Pricing\n\n## Summary\nThem: not a line.\n\n## Transcript\n\n\
**[0:04] Dana Ruiz:** Thanks for making time.\n\n**[0:11] You:** Happy to.\n\n\
**[1:02:05] Them B:** What does it cost?\n\n**[1:02:09] Dana Ruiz:** Per seat, I mean.\n";
        let call = read_call(notes);
        assert_eq!(call.lines.len(), 4);
        assert_eq!(call.lines[0].speaker, Speaker::Them);
        assert_eq!(call.lines[0].voice, Some(0));
        assert_eq!(call.lines[0].at_ms, 4_000);
        assert_eq!(call.lines[1].speaker, Speaker::Me);
        assert_eq!(call.lines[2].voice, Some(1));
        assert_eq!(call.lines[2].at_ms, 3_725_000);
        assert_eq!(call.lines[3].voice, Some(0));
        assert_eq!(call.names.get(&0).map(String::as_str), Some("Dana Ruiz"));
        assert!(!call.names.contains_key(&1), "a label is not a name");

        let script = read_call("Them: What's your SLA?\nnoise\nMe: Ninety-nine nine.\nThem:\n");
        assert_eq!(script.lines.len(), 2);
        assert_eq!(script.lines[1].speaker, Speaker::Me);
        assert!(script.lines[1].at_ms > script.lines[0].at_ms);
        assert!(script.names.is_empty());
    }
}
