//! `agentdictate copilot --plan prep.txt [call.txt] [--engine=claude:sonnet]`: prepares a meeting
//! from a text file with the live model and, given a scripted call of `Me:`
//! and `Them:` lines, shows what would be tracked and prompted after each.

use std::path::Path;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Instant;

use agentdictate_core::{
    CopilotEffort, CopilotProvider, MeetingPlan, Speaker, TranscriptLine, VoiceNames,
    parse_plan_reading, plan_track_system_prompt, plan_track_user_prompt, render_transcript,
};
use anyhow::{Context, anyhow};

use super::providers::{AnswerRequest, complete, provider_for};
use super::{plan, store};
use crate::codex_subscription::ChatGptCredentials;

/// How long a line takes to say, for the session clock.
const WORD_MS: u64 = 400;

fn read_call(text: &str) -> Vec<TranscriptLine> {
    let mut at_ms = 0;
    text.lines()
        .filter_map(|line| {
            let (who, said) = line.split_once(':')?;
            let speaker = match who.trim() {
                "Me" => Speaker::Me,
                "Them" => Speaker::Them,
                _ => return None,
            };
            Some((speaker, said.trim().to_owned()))
        })
        .enumerate()
        .map(|(index, (speaker, text))| {
            let line = TranscriptLine {
                id: index as u64 + 1,
                speaker,
                at_ms,
                voice: None,
                text,
            };
            at_ms += line.text.split_whitespace().count() as u64 * WORD_MS + 800;
            line
        })
        .collect()
}

fn print_plan(plan: &MeetingPlan) {
    println!(
        "{} ({})\n{}\n",
        plan.title,
        plan.kind.label(),
        plan.background
    );
    for (index, question) in plan.questions.iter().enumerate() {
        println!("{}. {}\n   \"{}\"", index + 1, question.label, question.ask);
        for need in &question.needs {
            println!("   - {need}");
        }
    }
}

/// Returns the number of replies that could not be read.
pub(crate) fn run(
    prep: &Path,
    call: Option<&Path>,
    subscription: Option<&str>,
) -> anyhow::Result<usize> {
    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    if let Some(choice) = subscription {
        let (engine, model) = choice
            .split_once(':')
            .context("name the engine and model, such as claude:sonnet")?;
        settings.provider = match engine {
            "claude" => CopilotProvider::ClaudeCode,
            "chatgpt" => CopilotProvider::ChatgptSubscription,
            other => anyhow::bail!("unknown engine '{other}' (use claude or chatgpt)"),
        };
        settings.set_fast_model(model);
    }
    settings.set_answer_model(settings.fast_model());
    let dictation_key = agentdictate_runtime::load_settings(&paths.config_file)
        .map(|dictation| dictation.openai_api_key.trim().to_owned())
        .unwrap_or_default();
    let credentials = Arc::new(ChatGptCredentials::discover());
    let provider = provider_for(&settings, &credentials, &dictation_key, &[])
        .map_err(|error| anyhow!(error))?;
    let source =
        std::fs::read_to_string(prep).with_context(|| format!("reading {}", prep.display()))?;
    println!("Model: {}\n", settings.answer_model());
    let started = Instant::now();
    let mut plan =
        plan::prepare(provider.as_ref(), &settings, &source).map_err(|error| anyhow!(error))?;
    print_plan(&plan);
    println!("\nPrepared in {:.1} s", started.elapsed().as_secs_f32());
    let Some(call) = call else {
        return Ok(0);
    };
    let lines = read_call(
        &std::fs::read_to_string(call).with_context(|| format!("reading {}", call.display()))?,
    );
    let mut failures = 0;
    let mut suggested: Vec<(String, u64)> = Vec::new();
    for end in 1..=lines.len() {
        let line = &lines[end - 1];
        let name = if line.speaker == Speaker::Me {
            "Me"
        } else {
            "Them"
        };
        println!("\n{name}: {}", line.text);
        // A real session reads after their pauses; Me's lines ride along.
        if line.speaker == Speaker::Me || end < 2 {
            continue;
        }
        let now = line.at_ms + line.text.split_whitespace().count() as u64 * WORD_MS;
        let ago: Vec<(String, u64)> = suggested
            .iter()
            .map(|(line, at)| (line.clone(), now.saturating_sub(*at) / 1_000))
            .collect();
        let request = AnswerRequest {
            system: plan_track_system_prompt().to_owned(),
            user: plan_track_user_prompt(
                &plan,
                &ago,
                now,
                &render_transcript(&lines[..end], &VoiceNames::new(), 9_000),
            ),
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::None,
            web_search: false,
            max_output_tokens: 1_200,
            cache_key: "agentdictate-plan-check".into(),
        };
        let started = Instant::now();
        let reply = complete(provider.as_ref(), &request, &AtomicBool::new(false))
            .map_err(|error| anyhow!(error))?;
        let elapsed = started.elapsed().as_secs_f32();
        let Some(reading) = parse_plan_reading(&reply, &plan) else {
            failures += 1;
            println!("  [{elapsed:.1} s] could not be read: {reply}");
            continue;
        };
        println!("  [{elapsed:.1} s] this meeting: {:?}", reading.fits);
        for update in &reading.updates {
            println!(
                "  {}. {:?}: {} | missing: {}",
                update.n, update.state, update.learned, update.missing
            );
        }
        plan.apply(&reading.updates);
        match reading.next {
            Some(next) => {
                println!(
                    "  >> {} {}: \"{}\"",
                    if next.follow_up {
                        "follow up on"
                    } else {
                        "ask"
                    },
                    next.index + 1,
                    next.line
                );
                suggested.push((next.line, now));
            }
            None => println!("  >> (stay quiet)"),
        }
    }
    println!("\n{}", plan.markdown());
    Ok(failures)
}
