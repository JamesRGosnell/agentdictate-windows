//! `agentdictate copilot --check`: verifies every copilot dependency without
//! opening the overlay. Optionally replays a speech recording as the other
//! side of a call to exercise segmentation, transcription, and answering.

use std::{
    path::Path,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::{Duration, Instant},
};

use agentdictate_core::{
    CopilotEffort, CopilotSettings, QuickAction, Situation, Speaker, TranscriptLine, TurnContext,
    VoiceNames, answer_system_prompt, answer_user_prompt, detected_question_instruction,
    insights_system_prompt, insights_user_prompt, looks_like_question, parse_insights,
    parse_turn_verdict, render_transcript, turn_judge_system_prompt, turn_judge_user_prompt,
};

use super::{
    engine::{AudioMsg, Platform},
    providers::{self, AnswerRequest},
    store,
    stream::StreamEvent,
    vad::{SegmentEvent, Segmenter, SegmenterConfig, wav_bytes},
    win::{self, replay::read_speech},
};
use crate::codex_subscription::{ChatGptCredentials, transcribe_wav_with_chatgpt};

struct Report {
    failures: usize,
}

impl Report {
    fn pass(&self, step: &str, detail: impl AsRef<str>) {
        println!("PASS  {step}: {}", detail.as_ref());
    }

    fn fail(&mut self, step: &str, detail: impl AsRef<str>) {
        self.failures += 1;
        println!("FAIL  {step}: {}", detail.as_ref());
    }

    fn info(&self, detail: impl AsRef<str>) {
        println!("      {}", detail.as_ref());
    }
}

/// Runs the checks and returns the number of failures.
pub(crate) fn run(speech: Option<&Path>, latency: bool) -> anyhow::Result<usize> {
    let mut report = Report { failures: 0 };
    let paths = crate::AppPaths::from_environment()?;
    let settings = store::load(&store::settings_path(&paths.config_file));
    println!(
        "AgentDictate copilot check \u{2014} answers: {} ({}), insights: {}",
        settings.provider.label(),
        settings.answer_model(),
        settings.fast_model()
    );
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let started = Instant::now();
    match chatgpt.bearer(false) {
        Ok(_) => report.pass(
            "ChatGPT sign-in",
            format!("available in {} ms", started.elapsed().as_millis()),
        ),
        Err(error) => report.fail("ChatGPT sign-in", error),
    }
    let mut catalog = Vec::new();
    match chatgpt.list_models() {
        Ok(models) => {
            catalog = models.iter().map(|(id, _)| id.clone()).collect();
            report.pass("ChatGPT models", catalog.join(", "));
        }
        Err(error) => report.fail("ChatGPT models", error),
    }

    let client = providers::http_client();
    let mut transcript: Vec<TranscriptLine> = Vec::new();
    if let Some(path) = speech {
        match read_speech(path) {
            Ok(samples) => {
                let mut segmenter = Segmenter::new(SegmenterConfig::system_audio());
                let mut events = Vec::new();
                for chunk in samples.chunks(480) {
                    events.extend(segmenter.push(chunk));
                }
                events.extend(segmenter.push_silence(16_000));
                let utterances: Vec<_> = events
                    .into_iter()
                    .filter_map(|event| match event {
                        SegmentEvent::Utterance(utterance) => Some(utterance),
                        _ => None,
                    })
                    .collect();
                if utterances.is_empty() {
                    report.fail("Speech segmentation", "no utterances were detected");
                } else {
                    report.pass(
                        "Speech segmentation",
                        format!(
                            "{} utterance(s) from {:.1}s of audio",
                            utterances.len(),
                            samples.len() as f32 / 16_000.0
                        ),
                    );
                }
                for (index, utterance) in utterances.into_iter().enumerate() {
                    let started = Instant::now();
                    match transcribe_wav_with_chatgpt(
                        &client,
                        &chatgpt,
                        &wav_bytes(&utterance.samples),
                        &settings.language,
                    ) {
                        Ok(text) => {
                            report.pass(
                                "Transcription",
                                format!(
                                    "{} ms for {} ms of speech: \u{201c}{text}\u{201d}",
                                    started.elapsed().as_millis(),
                                    utterance.duration_ms()
                                ),
                            );
                            transcript.push(TranscriptLine {
                                id: index as u64 + 1,
                                speaker: Speaker::Them,
                                text,
                                at_ms: utterance.start_ms(),
                                voice: None,
                            });
                        }
                        Err(error) => report.fail("Transcription", error),
                    }
                }
            }
            Err(error) => report.fail("Speech file", error),
        }
    }

    let question = transcript
        .iter()
        .rev()
        .find(|line| looks_like_question(&line.text))
        .map(|line| line.text.clone());
    if speech.is_some() {
        match &question {
            Some(question) => report.pass("Question detection", question),
            None => report.fail("Question detection", "no question was recognized"),
        }
    }
    let instruction = question.as_deref().map_or_else(
        || QuickAction::WhatToSay.instruction().to_owned(),
        detected_question_instruction,
    );
    let fallbacks: Vec<String> = catalog.iter().take(2).cloned().collect();
    let answer =
        |settings: &CopilotSettings, request: &AnswerRequest, label: &str, report: &mut Report| {
            let provider = match providers::provider_for(settings, &chatgpt, "", &fallbacks) {
                Ok(provider) => provider,
                Err(error) => {
                    report.fail(label, error);
                    return None;
                }
            };
            let started = Instant::now();
            let first_text = Mutex::new(None);
            let searches = Mutex::new(Vec::new());
            let sources = Mutex::new(Vec::new());
            let mut text = String::new();
            let mut cut_off = false;
            let cancel = AtomicBool::new(false);
            let result = provider.stream(request, &cancel, &mut |event| match event {
                StreamEvent::Text(delta) => {
                    first_text
                        .lock()
                        .unwrap()
                        .get_or_insert(started.elapsed().as_millis());
                    text.push_str(&delta);
                }
                StreamEvent::Searching(query) => searches.lock().unwrap().push(query),
                StreamEvent::Source(source) => sources.lock().unwrap().push(source.url),
                StreamEvent::CutOff => cut_off = true,
                StreamEvent::Done | StreamEvent::Error(_) => {}
            });
            match result {
                Ok(()) if cut_off => {
                    report.fail(label, "the answer was cut off");
                    None
                }
                Ok(()) if !text.trim().is_empty() => {
                    report.pass(
                        label,
                        format!(
                            "first text {} ms, complete {} ms, {} chars, searches {:?}, sources {}",
                            first_text.lock().unwrap().unwrap_or_default(),
                            started.elapsed().as_millis(),
                            text.len(),
                            searches.lock().unwrap(),
                            sources.lock().unwrap().len()
                        ),
                    );
                    Some(text)
                }
                Ok(()) => {
                    report.fail(label, "empty answer");
                    None
                }
                Err(error) => {
                    report.fail(label, error);
                    None
                }
            }
        };
    let transcript_text = render_transcript(&transcript, &VoiceNames::new(), 24_000);
    let request = AnswerRequest {
        system: answer_system_prompt(&settings, ""),
        user: answer_user_prompt(&transcript_text, &instruction, false, ""),
        image_jpeg: None,
        model: settings.answer_model(),
        effort: settings.effort,
        web_search: settings.web_search,
        max_output_tokens: 4096,
        cache_key: uuid::Uuid::new_v4().to_string(),
    };
    if let Some(text) = answer(
        &settings,
        &request,
        "Answer (answer model, web search)",
        &mut report,
    ) {
        for line in text.lines().filter(|line| !line.trim().is_empty()).take(8) {
            report.info(line);
        }
    }
    let mut fast = settings.clone();
    fast.set_answer_model(settings.fast_model());
    if latency {
        for (model_settings, model_label) in [(&settings, "answer model"), (&fast, "fast model")] {
            for web_search in [false, true] {
                let mut timed = request.clone();
                timed.model = model_settings.answer_model();
                timed.web_search = web_search;
                timed.cache_key = uuid::Uuid::new_v4().to_string();
                let label = format!(
                    "Latency {} ({}), web search {}",
                    model_label,
                    timed.model,
                    if web_search { "on" } else { "off" }
                );
                let _ = answer(model_settings, &timed, &label, &mut report);
            }
        }
        // Instant drafts trade world knowledge against speed: time the same
        // knowledge question, asked as an instant draft, on each model.
        let probe = [TranscriptLine {
            id: 1,
            speaker: Speaker::Them,
            text: "Quick one: what's the difference between SOC 2 Type I and Type II, and how long does a Type II audit usually take?".into(),
            at_ms: 1_000,
            voice: None,
        }];
        let probe_user = answer_user_prompt(
            &render_transcript(&probe, &VoiceNames::new(), 24_000),
            &detected_question_instruction(&probe[0].text),
            false,
            "",
        );
        let candidates = [
            "gpt-6-luna",
            "gpt-6-sol",
            "gpt-6-astra",
            "gpt-6.1-sol",
            "gpt-5.6-luna",
            "gpt-5.6-sol",
        ];
        for round in 1..=2 {
            for model in candidates
                .iter()
                .filter(|model| catalog.iter().any(|known| known == *model))
            {
                let mut model_settings = settings.clone();
                model_settings.set_answer_model(*model);
                let timed = AnswerRequest {
                    system: answer_system_prompt(&settings, ""),
                    user: format!("{probe_user}\n\n{}", agentdictate_core::INSTANT_GUIDANCE),
                    image_jpeg: None,
                    model: (*model).to_owned(),
                    effort: CopilotEffort::Low,
                    web_search: false,
                    max_output_tokens: 1024,
                    cache_key: uuid::Uuid::new_v4().to_string(),
                };
                let label = format!("Instant draft {model}, round {round}");
                if let Some(text) = answer(&model_settings, &timed, &label, &mut report)
                    && round == 1
                {
                    report.info(
                        text.split_whitespace()
                            .take(45)
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                }
            }
        }
        // A question is shown only once the turn judge agrees, so the judge
        // is timed to its complete verdict.
        let conversation = [
            TranscriptLine {
                id: 1,
                speaker: Speaker::Me,
                text: "Happy to walk you through how we handle security reviews.".into(),
                at_ms: 1_000,
                voice: None,
            },
            TranscriptLine {
                at_ms: 5_000,
                ..probe[0].clone()
            },
        ];
        let judge_user = turn_judge_user_prompt(
            &render_transcript(&conversation, &VoiceNames::new(), 8_000),
            &probe[0].text,
            TurnContext {
                situation: Situation::Conversation,
                me_last_spoke_secs: Some(4),
            },
        );
        for round in 1..=3 {
            for model in ["gpt-6-luna", "gpt-5.6-luna", "gpt-6-sol", "gpt-5.6-sol"]
                .iter()
                .filter(|model| catalog.iter().any(|known| known == *model))
            {
                let mut model_settings = settings.clone();
                model_settings.set_answer_model(*model);
                let timed = AnswerRequest {
                    system: turn_judge_system_prompt().to_owned(),
                    user: judge_user.clone(),
                    image_jpeg: None,
                    model: (*model).to_owned(),
                    effort: CopilotEffort::Low,
                    web_search: false,
                    max_output_tokens: 200,
                    cache_key: uuid::Uuid::new_v4().to_string(),
                };
                let label = format!("Turn judge {model}, round {round}");
                if let Some(text) = answer(&model_settings, &timed, &label, &mut report)
                    && parse_turn_verdict(&text) != Some(true)
                {
                    report.fail(&label, format!("expected to answer, got {text:?}"));
                }
            }
        }
    }
    if !transcript.is_empty() {
        let insights_request = AnswerRequest {
            system: insights_system_prompt().to_owned(),
            user: insights_user_prompt(&transcript_text),
            image_jpeg: None,
            model: fast.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 800,
            cache_key: uuid::Uuid::new_v4().to_string(),
        };
        let notes_request = AnswerRequest {
            system: agentdictate_core::notes_system_prompt().to_owned(),
            user: format!("<transcript>\n{transcript_text}\n</transcript>"),
            image_jpeg: None,
            model: fast.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 2048,
            cache_key: uuid::Uuid::new_v4().to_string(),
        };
        if let Some(text) = answer(&fast, &notes_request, "Meeting notes summary", &mut report)
            && let Some(first) = text.lines().find(|line| !line.trim().is_empty())
        {
            report.info(first);
        }
        if let Some(text) = answer(
            &fast,
            &insights_request,
            "Live insights (fast model)",
            &mut report,
        ) {
            match parse_insights(&text) {
                Some(insights) => report.info(format!(
                    "topic \u{201c}{}\u{201d}, question {:?}, suggestions {:?}",
                    insights.topic, insights.question, insights.suggestions
                )),
                None => report.fail("Live insights", "response was not valid JSON"),
            }
        }
    }

    let platform = win::WindowsPlatform;
    let started = Instant::now();
    match platform.capture_screen() {
        Ok(jpeg) => report.pass(
            "Screen capture",
            format!(
                "{} KB JPEG in {} ms",
                jpeg.len() / 1024,
                started.elapsed().as_millis()
            ),
        ),
        Err(error) => report.fail("Screen capture", error),
    }
    report.pass("Audio devices", win::audio::describe_devices());
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sink_messages = Arc::clone(&messages);
    match platform.start_audio(
        settings.capture_microphone,
        settings.capture_system_audio,
        Arc::new(move |message| sink_messages.lock().unwrap().push(message)),
    ) {
        Ok(audio) => {
            std::thread::sleep(Duration::from_secs(2));
            // While capturing, this process itself is a microphone user, which
            // exercises the same registry the meeting detector reads.
            let active = win::signals::active_microphone_apps();
            let titles = win::signals::window_titles();
            let signal = super::meeting::classify(&active, &titles);
            let names: Vec<String> = active
                .iter()
                .map(|app| app.rsplit(['#', '\\']).next().unwrap_or(app).to_owned())
                .collect();
            if names
                .iter()
                .any(|name| name.to_lowercase().starts_with("agentdictate"))
            {
                report.pass(
                    "Meeting detection",
                    format!(
                        "microphone users {names:?}; {}",
                        if signal.in_meeting {
                            format!("meeting detected ({})", signal.reason)
                        } else {
                            "no meeting detected".to_owned()
                        }
                    ),
                );
            } else {
                report.fail(
                    "Meeting detection",
                    format!("this process was not listed as a microphone user: {names:?}"),
                );
            }
            audio.stop();
            let messages = messages.lock().unwrap();
            let levels = |speaker: Speaker| {
                messages
                    .iter()
                    .filter(|message| matches!(message, AudioMsg::Level { speaker: source, .. } if *source == speaker))
                    .count()
            };
            let problems: Vec<_> = messages
                .iter()
                .filter_map(|message| match message {
                    AudioMsg::Problem(problem) => Some(problem.clone()),
                    _ => None,
                })
                .collect();
            report.pass(
                "Audio capture",
                format!(
                    "microphone meter updates {}, system audio {}",
                    levels(Speaker::Me),
                    match levels(Speaker::Them) {
                        // WASAPI loopback delivers no packets during silence.
                        0 => "connected (nothing is playing)".to_owned(),
                        updates => format!("meter updates {updates}"),
                    }
                ),
            );
            for problem in problems {
                report.info(format!("audio note: {problem}"));
            }
            for status in messages.iter().filter_map(|message| match message {
                AudioMsg::Status(status) => Some(status.clone()),
                _ => None,
            }) {
                if status.contains("echo cancellation") {
                    report.pass("Echo cancellation", status);
                } else {
                    report.info(format!(
                        "{status} (the copilot's own echo gate removes speaker echo)"
                    ));
                }
            }
        }
        Err(error) => report.fail("Audio capture", error),
    }
    println!(
        "{} \u{2014} {} failure(s)",
        if report.failures == 0 {
            "Copilot ready"
        } else {
            "Copilot needs attention"
        },
        report.failures
    );
    Ok(report.failures)
}

/// Plays `speech` through the default speakers while the copilot captures,
/// then reports whether any of it leaked into the microphone as "You".
/// Run it in a quiet room without speaking. Returns the number of failures.
pub(crate) fn echo_test(speech: &Path) -> anyhow::Result<usize> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let samples = read_speech(speech).map_err(anyhow::Error::msg)?;
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("no playback device"))?;
    let config: cpal::StreamConfig = device.default_output_config()?.into();
    let channels = usize::from(config.channels.max(1));
    let step = 16_000.0 / config.sample_rate.0 as f64;
    let position = Arc::new(Mutex::new(0.0_f64));
    let playing = Arc::clone(&position);
    let source = Arc::new(samples);
    let played = Arc::clone(&source);
    let messages = Arc::new(Mutex::new(Vec::new()));
    let sink_messages = Arc::clone(&messages);
    let platform = win::WindowsPlatform;
    let audio = platform
        .start_audio(
            true,
            true,
            Arc::new(move |message| sink_messages.lock().unwrap().push(message)),
        )
        .map_err(anyhow::Error::msg)?;
    // Let echo cancellation and the echo gate start before the call audio.
    std::thread::sleep(Duration::from_millis(1_500));
    let stream = device.build_output_stream(
        &config,
        move |data: &mut [f32], _| {
            let mut position = playing.lock().unwrap();
            for frame in data.chunks_mut(channels) {
                let index = *position as usize;
                let sample = played.get(index).copied().unwrap_or(0.0) * 0.8;
                frame.fill(sample);
                *position += step;
            }
        },
        |error| eprintln!("playback error: {error}"),
        None,
    )?;
    println!(
        "Playing {:.1}s of speech through the speakers. Stay quiet.",
        source.len() as f32 / 16_000.0
    );
    stream.play()?;
    std::thread::sleep(Duration::from_secs_f32(
        source.len() as f32 / 16_000.0 + 2.5,
    ));
    drop(stream);
    audio.stop();
    let messages = messages.lock().unwrap();
    let utterances = |speaker: Speaker| {
        messages
            .iter()
            .filter_map(|message| match message {
                AudioMsg::Utterance {
                    speaker: source,
                    utterance,
                } if *source == speaker => Some(utterance.duration_ms()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for status in messages.iter().filter_map(|message| match message {
        AudioMsg::Status(status) => Some(status),
        _ => None,
    }) {
        println!("      {status}");
    }
    let them = utterances(Speaker::Them);
    let mine = utterances(Speaker::Me);
    println!(
        "      system audio heard {} utterance(s): {them:?} ms",
        them.len()
    );
    let mut failures = 0;
    if them.is_empty() {
        failures += 1;
        println!("FAIL  Echo test: the speakers' audio was not captured as \u{201c}Them\u{201d}");
    }
    if mine.is_empty() {
        println!("PASS  Echo test: nothing leaked into \u{201c}You\u{201d}");
    } else {
        failures += 1;
        println!(
            "FAIL  Echo test: {} microphone utterance(s) {mine:?} ms (speaker echo or room noise)",
            mine.len()
        );
    }
    Ok(failures)
}

/// Prints how the copilot tells voices apart in recordings: each file's
/// voice print, the distances between files, and the voice each utterance
/// is assigned as it would be live. Used to tune speaker separation.
pub(crate) fn voices(paths: &[std::path::PathBuf]) -> anyhow::Result<usize> {
    use super::voices::{VoiceTracker, distance, voice_print};
    let mut prints = Vec::new();
    let mut tracker = VoiceTracker::default();
    for path in paths {
        let speech = read_speech(path).map_err(anyhow::Error::msg)?;
        let samples: Vec<i16> = speech
            .iter()
            .map(|sample| (sample.clamp(-1.0, 1.0) * 32_767.0) as i16)
            .collect();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let print = voice_print(&samples);
        match &print {
            Some(print) => println!(
                "{name}: pitch {} Hz, voiced {:.1} s, timbre {:?}",
                print
                    .log_pitch
                    .map_or_else(|| "?".to_owned(), |pitch| format!("{:.0}", pitch.exp())),
                print.voiced_seconds,
                print
                    .timbre
                    .iter()
                    .map(|value| (value * 10.0).round() / 10.0)
                    .collect::<Vec<_>>()
            ),
            None => println!("{name}: too little voiced audio"),
        }
        // Live, the segmenter cuts the stream into utterances first.
        let mut segmenter = Segmenter::new(SegmenterConfig::system_audio());
        let mut events = segmenter.push(&speech);
        events.extend(segmenter.push_silence(16_000));
        for event in events {
            if let SegmentEvent::Utterance(utterance) = event {
                let voice = tracker.assign(voice_print(&utterance.samples));
                println!(
                    "      utterance at {:.1} s, {:.1} s long: voice {}",
                    utterance.start_ms() as f32 / 1000.0,
                    utterance.duration_ms() as f32 / 1000.0,
                    voice.map_or_else(
                        || "-".to_owned(),
                        |voice| char::from(b'A' + voice).to_string()
                    )
                );
            }
        }
        prints.push((name, print));
    }
    println!();
    for (index, (left_name, left)) in prints.iter().enumerate() {
        for (right_name, right) in prints.iter().skip(index + 1) {
            if let (Some(left), Some(right)) = (left, right) {
                println!("{left_name} ~ {right_name}: {:.2}", distance(left, right));
            }
        }
    }
    Ok(0)
}

/// Runs scripted calls through the live insights model and reports whether
/// it names the right people and nobody else, as live naming would.
pub(crate) fn names() -> anyhow::Result<usize> {
    use agentdictate_core::SpeakerLabels;

    type Case = (
        &'static str,
        &'static [(Option<u8>, &'static str)],
        &'static [(u8, &'static str)],
    );
    let mut report = Report { failures: 0 };
    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    settings.set_answer_model(settings.provider.default_fast_model());
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let provider =
        providers::provider_for(&settings, &chatgpt, "", &[]).map_err(anyhow::Error::msg)?;
    println!("Naming check with {}", settings.answer_model());
    // Lines are (voice, text); `None` is the user.
    let cases: [Case; 5] = [
        (
            "Interview, one interviewer",
            &[
                (
                    Some(0),
                    "Hi, thanks for making time. I'm Priya, I lead the platform team here.",
                ),
                (None, "Thanks Priya, great to meet you."),
                (Some(0), "So tell me about your experience with Rust."),
            ],
            &[(0, "Priya")],
        ),
        (
            "Sales call, two people introduce themselves",
            &[
                (
                    Some(0),
                    "Okay, we're all here. I'm Dana, I run operations at Northwind.",
                ),
                (None, "Great to meet you, Dana."),
                (Some(1), "And I'm Marcus, I handle the IT side."),
                (
                    None,
                    "Thanks Marcus. What does your current setup look like?",
                ),
                (Some(1), "We're on a mix of Teams and Zoom right now."),
            ],
            &[(0, "Dana"), (1, "Marcus")],
        ),
        (
            "Someone addressed by name answers",
            &[
                (Some(0), "Let's get started, we have a lot to cover."),
                (
                    None,
                    "Sure. Kevin, do you want to kick off with the numbers?",
                ),
                (
                    Some(1),
                    "Yeah, so revenue was up twelve percent last quarter.",
                ),
                (Some(0), "That's great. Can you also share the churn data?"),
            ],
            &[(1, "Kevin")],
        ),
        (
            "Only people who are not on the call are mentioned",
            &[
                (
                    Some(0),
                    "Have you spoken to Mike in finance about the budget?",
                ),
                (None, "Not yet, I'll reach out to him this week."),
                (
                    Some(0),
                    "Great. Sarah from legal also wants to review the contract.",
                ),
            ],
            &[],
        ),
        (
            "The other side uses the user's name",
            &[
                (Some(0), "Hey James, how was your weekend?"),
                (None, "Good, thanks! Ready to dive in?"),
                (Some(0), "Absolutely, let's go through the roadmap."),
            ],
            &[],
        ),
    ];
    for (label, script, expected) in cases {
        let lines: Vec<TranscriptLine> = script
            .iter()
            .enumerate()
            .map(|(index, (voice, text))| TranscriptLine {
                id: index as u64 + 1,
                speaker: if voice.is_some() {
                    Speaker::Them
                } else {
                    Speaker::Me
                },
                text: (*text).to_owned(),
                at_ms: index as u64 * 4_000,
                voice: *voice,
            })
            .collect();
        let request = AnswerRequest {
            system: insights_system_prompt().to_owned(),
            user: insights_user_prompt(&render_transcript(&lines, &VoiceNames::new(), 8_000)),
            image_jpeg: None,
            model: settings.answer_model(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 800,
            cache_key: uuid::Uuid::new_v4().to_string(),
        };
        let started = Instant::now();
        let cancel = AtomicBool::new(false);
        let insights = providers::complete(provider.as_ref(), &request, &cancel)
            .map_err(anyhow::Error::msg)
            .and_then(|text| {
                parse_insights(&text).ok_or_else(|| anyhow::anyhow!("unreadable reply: {text}"))
            });
        let insights = match insights {
            Ok(insights) => insights,
            Err(error) => {
                report.fail(label, error.to_string());
                continue;
            }
        };
        let labels = SpeakerLabels::new(&lines, &VoiceNames::new());
        let named: VoiceNames = insights
            .speakers
            .iter()
            .filter_map(|(label, name)| Some((labels.voice_for_label(label)?, name.clone())))
            .collect();
        let wanted: VoiceNames = expected
            .iter()
            .map(|(voice, name)| (*voice, (*name).to_owned()))
            .collect();
        let detail = format!(
            "{} ms, named {:?}",
            started.elapsed().as_millis(),
            insights.speakers
        );
        if named == wanted {
            report.pass(label, detail);
        } else {
            report.fail(label, format!("{detail}, wanted {wanted:?}"));
        }
    }
    Ok(report.failures)
}

/// Captures the meeting window as live naming does, or reads a saved
/// screenshot, and reports who the model sees speaking. Sends the image to
/// the fast model.
pub(crate) fn window(image: Option<&Path>) -> anyhow::Result<usize> {
    use agentdictate_core::{call_view_system_prompt, call_view_user_prompt, parse_call_view};

    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    settings.set_answer_model(settings.provider.default_fast_model());
    let shot = match image {
        Some(path) => super::engine::CallShot {
            title: None,
            jpeg: Arc::new(std::fs::read(path)?),
        },
        None => {
            let shot = win::desktop::capture_call_window().map_err(anyhow::Error::msg)?;
            let saved = std::env::temp_dir().join("agentdictate-meeting-window.jpg");
            std::fs::write(&saved, shot.jpeg.as_slice())?;
            println!(
                "Captured {} ({} KB), saved to {}",
                shot.title.as_deref().unwrap_or("the primary monitor"),
                shot.jpeg.len() / 1024,
                saved.display()
            );
            shot
        }
    };
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let provider =
        providers::provider_for(&settings, &chatgpt, "", &[]).map_err(anyhow::Error::msg)?;
    let request = AnswerRequest {
        system: call_view_system_prompt().to_owned(),
        user: call_view_user_prompt(shot.title.as_deref(), &settings.profile),
        image_jpeg: Some(shot.jpeg),
        model: settings.answer_model(),
        effort: CopilotEffort::Low,
        web_search: false,
        max_output_tokens: 300,
        cache_key: uuid::Uuid::new_v4().to_string(),
    };
    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    let text =
        providers::complete(provider.as_ref(), &request, &cancel).map_err(anyhow::Error::msg)?;
    println!("{} ms: {}", started.elapsed().as_millis(), text.trim());
    match parse_call_view(&text) {
        Some(view) => {
            println!(
                "call {}, speaking {:?}, others {:?}, you {:?}",
                view.call, view.speaking, view.participants, view.me
            );
            Ok(0)
        }
        None => {
            println!("FAIL  the reply could not be read");
            Ok(1)
        }
    }
}

/// Rewrites a scripted line in every style with the live instant model and
/// reports each result, checking the length, the wording, and that specifics
/// come from the user's knowledge.
pub(crate) fn rewrites(model: Option<&str>) -> anyhow::Result<usize> {
    use agentdictate_core::{RewriteStyle, rewrite_instruction};

    let mut report = Report { failures: 0 };
    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    // "claude:sonnet" rewrites through the Claude Code CLI.
    let model = match model.and_then(|model| model.strip_prefix("claude:")) {
        Some(model) => {
            settings.provider = agentdictate_core::CopilotProvider::ClaudeCode;
            Some(model)
        }
        None => model,
    };
    let model = model.map_or_else(
        || settings.provider.default_fast_model().to_owned(),
        str::to_owned,
    );
    settings.set_answer_model(model.clone());
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let provider =
        providers::provider_for(&settings, &chatgpt, "", &[]).map_err(anyhow::Error::msg)?;
    println!("Rewrite check with {} {model}", settings.provider.label());
    let lines: Vec<TranscriptLine> = [
        (
            Speaker::Them,
            "We're looking at rolling this out to about forty people.",
        ),
        (
            Speaker::Me,
            "Great, that's a good size for the growth plan.",
        ),
        (Speaker::Them, "What would that cost us per year?"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (speaker, text))| TranscriptLine {
        id: index as u64 + 1,
        speaker,
        text: text.to_owned(),
        at_ms: index as u64 * 4_000,
        voice: None,
    })
    .collect();
    let transcript = render_transcript(&lines, &VoiceNames::new(), 8_000);
    let knowledge = "[Pricing.md] Growth plan: $49 per seat per month, or $470 per seat per year \
when billed annually. Teams over 25 seats get onboarding included.";
    let line = "For forty seats on the growth plan, it comes to about twenty thousand a year, \
and annual billing saves you a fair bit compared with paying monthly.";
    for style in RewriteStyle::ALL {
        let knowledge = if style == RewriteStyle::Specific {
            knowledge
        } else {
            ""
        };
        let request = AnswerRequest {
            system: answer_system_prompt(&settings, ""),
            user: answer_user_prompt(
                &transcript,
                &rewrite_instruction(style, line, ""),
                false,
                knowledge,
            ),
            image_jpeg: None,
            model: model.clone(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: 400,
            cache_key: uuid::Uuid::new_v4().to_string(),
        };
        let started = Instant::now();
        let cancel = AtomicBool::new(false);
        let text = match providers::complete(provider.as_ref(), &request, &cancel) {
            Ok(text) => text.trim().to_owned(),
            Err(error) => {
                report.fail(style.label(), error);
                continue;
            }
        };
        let words = text.split_whitespace().count();
        let mut problems = Vec::new();
        if text.is_empty() {
            problems.push("empty");
        }
        if text.starts_with(['"', '\u{201c}', '-', '*']) || text.contains('\n') {
            problems.push("not a single plain line");
        }
        match style {
            RewriteStyle::Shorter if words > 22 => problems.push("too long"),
            RewriteStyle::Specific if !text.contains("470") && !text.contains("18,800") => {
                problems.push("no figure from the knowledge")
            }
            _ => {}
        }
        let detail = format!(
            "{} ms, {words} words: {text}",
            started.elapsed().as_millis()
        );
        if problems.is_empty() {
            report.pass(style.label(), detail);
        } else {
            report.fail(style.label(), format!("{} ({detail})", problems.join(", ")));
        }
    }
    // A draft that bought time becomes specific from what research found.
    let draft = "Great question. For forty seats you'd be on our growth plan. \
Let me give you the exact number.";
    let researched = format!(
        "{draft}\n\nFor 40 seats on annual billing it's $18 per seat per month, about $8,640 a year."
    );
    let request = AnswerRequest {
        system: answer_system_prompt(&settings, ""),
        user: answer_user_prompt(
            &transcript,
            &rewrite_instruction(RewriteStyle::Specific, draft, &researched),
            false,
            "",
        ),
        image_jpeg: None,
        model: model.clone(),
        effort: CopilotEffort::Low,
        web_search: false,
        max_output_tokens: 400,
        cache_key: uuid::Uuid::new_v4().to_string(),
    };
    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    match providers::complete(provider.as_ref(), &request, &cancel) {
        Ok(text) if text.contains("18") || text.contains("8,640") => report.pass(
            "More specific from research",
            format!("{} ms: {}", started.elapsed().as_millis(), text.trim()),
        ),
        Ok(text) => report.fail(
            "More specific from research",
            format!("the researched figure is missing: {}", text.trim()),
        ),
        Err(error) => report.fail("More specific from research", error),
    }
    Ok(report.failures)
}

/// Measures what priming buys with the live models: a large synthetic
/// handbook goes into the standing instructions, then questions check that
/// answers come from it without a web search, that current facts still get
/// searched, and how quickly a primed lane starts compared with a cold one.
pub(crate) fn primer(instant: Option<&str>) -> anyhow::Result<usize> {
    use agentdictate_core::answer_user_prompt;

    let mut report = Report { failures: 0 };
    let paths = crate::AppPaths::from_environment()?;
    let settings = store::load(&store::settings_path(&paths.config_file));
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    // About 60,000 characters of company facts, one of which is asked about.
    let mut handbook = String::from("[handbook.md]\n# Northwind Sales Handbook\n\n");
    for index in 0..120 {
        handbook.push_str(&format!(
            "## Product note {index}\nThe Northwind module {index} syncs inventory every {} minutes, supports {} warehouses, \
and is included in the Growth and Enterprise plans. Customers in retail and logistics use it to cut stockouts.\n\n",
            5 + index % 10,
            2 + index % 7
        ));
    }
    handbook.push_str("## Enterprise SLA\nThe Enterprise plan guarantees 99.95% monthly uptime, with service credits of 10% per 0.1% below it.\n");
    let system = answer_system_prompt(&settings, &handbook);
    println!(
        "Primer check: {} characters of knowledge; instant {}, researched {}",
        handbook.len(),
        settings.fast_model(),
        settings.answer_model()
    );
    let transcript = "[0:03] Them: Before we sign, I need to know about reliability.";
    let ask = |model: &str,
               web_search: bool,
               cache_key: &str,
               question: &str|
     -> Result<(u128, u128, Vec<String>, String), String> {
        let mut lane = settings.clone();
        lane.set_answer_model(model.to_owned());
        let provider = providers::provider_for(&lane, &chatgpt, "", &[])?;
        let request = AnswerRequest {
            system: system.clone(),
            user: answer_user_prompt(
                transcript,
                &detected_question_instruction(question),
                false,
                "",
            ),
            image_jpeg: None,
            model: model.to_owned(),
            effort: CopilotEffort::Low,
            web_search,
            max_output_tokens: 1024,
            cache_key: cache_key.to_owned(),
        };
        let started = Instant::now();
        let cancel = AtomicBool::new(false);
        let mut first = None;
        let mut searches = Vec::new();
        let mut text = String::new();
        provider.stream(&request, &cancel, &mut |event| match event {
            StreamEvent::Text(delta) => {
                first.get_or_insert_with(|| started.elapsed().as_millis());
                text.push_str(&delta);
            }
            StreamEvent::Searching(query) => searches.push(query),
            _ => {}
        })?;
        Ok((
            first.unwrap_or_default(),
            started.elapsed().as_millis(),
            searches,
            text,
        ))
    };
    let session = uuid::Uuid::new_v4().to_string();
    // The instant lane, cold and then primed under the same cache key.
    let instant = instant.map_or_else(|| settings.fast_model(), str::to_owned);
    let key = format!("{session}-instant");
    for (label, question) in [
        ("Instant lane, cold", "What uptime do you guarantee?"),
        ("Instant lane, primed", "And what if you miss it?"),
    ] {
        match ask(&instant, false, &key, question) {
            Ok((first, total, _, text)) => report.pass(
                label,
                format!(
                    "first text {first} ms, done {total} ms: {}",
                    one_line(&text)
                ),
            ),
            Err(error) => report.fail(label, error),
        }
    }
    // The researched lane answers from the handbook without searching, and
    // still searches for facts that change.
    let researched = settings.answer_model();
    for (label, question, wants_search, expected) in [
        (
            "Known fact, no search",
            "What uptime does your Enterprise plan guarantee?",
            false,
            "99.95",
        ),
        (
            "Current fact, searched",
            "What is the latest stable version of the Rust compiler?",
            true,
            "",
        ),
    ] {
        match ask(&researched, settings.web_search, &session, question) {
            Ok((first, total, searches, text)) => {
                let searched = !searches.is_empty();
                let detail = format!(
                    "first text {first} ms, done {total} ms, searches {searches:?}: {}",
                    one_line(&text)
                );
                if searched == wants_search && text.contains(expected) {
                    report.pass(label, detail);
                } else {
                    report.fail(label, detail);
                }
            }
            Err(error) => report.fail(label, error),
        }
    }
    Ok(report.failures)
}

fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(140).collect()
}

/// One timed model run.
struct Timed {
    first_ms: Option<u128>,
    total_ms: u128,
    searches: usize,
    text: String,
}

fn timed(
    provider: &dyn providers::AnswerProvider,
    request: &AnswerRequest,
) -> Result<Timed, String> {
    let started = Instant::now();
    let cancel = AtomicBool::new(false);
    let mut first = None;
    let mut searches = 0;
    let mut text = String::new();
    let mut cut_off = false;
    provider.stream(request, &cancel, &mut |event| match event {
        StreamEvent::Text(delta) => {
            first.get_or_insert_with(|| started.elapsed().as_millis());
            text.push_str(&delta);
        }
        StreamEvent::Searching(_) => searches += 1,
        StreamEvent::CutOff => cut_off = true,
        _ => {}
    })?;
    if cut_off {
        return Err("the reply was cut off".to_owned());
    }
    Ok(Timed {
        first_ms: first,
        total_ms: started.elapsed().as_millis(),
        searches,
        text,
    })
}

/// Results for one model in one role.
#[derive(Default)]
struct Tally {
    firsts: Vec<u128>,
    totals: Vec<u128>,
    passed: usize,
    runs: usize,
}

fn median(values: &[u128]) -> String {
    if values.is_empty() {
        return "-".to_owned();
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    format!("{:.1} s", sorted[sorted.len() / 2] as f64 / 1000.0)
}

/// Compares models role by role on one realistic sales call: the turn judge,
/// the instant line, rewrites, and research. Every model gets the same
/// prompts; each run is timed to first text and completion and its facts are
/// checked. `claude:<model>` runs through the Claude Code CLI,
/// `anthropic:<model>` on the Anthropic API key, and `chatgpt:<model>` on the
/// ChatGPT sign-in.
pub(crate) fn bakeoff(rounds: usize, models: &[String]) -> anyhow::Result<usize> {
    use std::collections::BTreeMap;

    use agentdictate_core::{CopilotProvider, Grounding, RewriteStyle, rewrite_instruction};

    let mut report = Report { failures: 0 };
    let paths = crate::AppPaths::from_environment()?;
    let mut settings = store::load(&store::settings_path(&paths.config_file));
    // "--mode=sales" tries a meeting type other than the saved one.
    let (modes, models): (Vec<String>, Vec<String>) = models
        .iter()
        .cloned()
        .partition(|arg| arg.starts_with("--mode="));
    if let Some(mode) = modes.last() {
        let name = mode.trim_start_matches("--mode=");
        settings.mode = serde_json::from_value(serde_json::Value::String(name.to_owned()))
            .map_err(|_| anyhow::anyhow!("unknown meeting type: {name}"))?;
        println!("Meeting type: {}", settings.mode.label());
    }
    let models = models.as_slice();
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let quick: Vec<String> = if models.is_empty() {
        [
            "gpt-6-luna",
            "gpt-5.6-luna",
            "gpt-6-sol",
            "gpt-6-astra",
            "claude:haiku",
            "claude:sonnet",
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        models.to_vec()
    };
    let researchers: Vec<String> = if models.is_empty() {
        ["gpt-6-luna", "gpt-6-sol", "gpt-6.1-sol", "claude:sonnet"]
            .map(str::to_owned)
            .to_vec()
    } else {
        models.to_vec()
    };
    // "gpt-6-sol@none" drafts instant answers with that reasoning effort.
    let instant_effort = |model: &str| {
        model
            .split_once('@')
            .and_then(|(_, effort)| CopilotEffort::named(effort))
            .unwrap_or(CopilotEffort::Low)
    };
    let lane = |model: &str| -> Result<(Box<dyn providers::AnswerProvider>, String), String> {
        let model = model.split_once('@').map_or(model, |(model, _)| model);
        // "openrouter:qwen/qwen3.8-27b" runs a model on OpenRouter with the
        // OpenRouter key saved in the AssemblyAI field.
        if let Some(model) = model.strip_prefix("openrouter:") {
            let key = settings.assemblyai_api_key.trim();
            if !key.starts_with(providers::OPENROUTER_KEY_PREFIX) {
                return Err("no OpenRouter key is saved".to_owned());
            }
            return Ok((providers::openrouter_provider(key), model.to_owned()));
        }
        let mut lane = settings.clone();
        let model = if let Some(model) = model.strip_prefix("claude:") {
            lane.provider = CopilotProvider::ClaudeCode;
            model
        } else if let Some(model) = model.strip_prefix("anthropic:") {
            lane.provider = CopilotProvider::AnthropicApi;
            model
        } else if let Some(model) = model.strip_prefix("chatgpt:") {
            lane.provider = CopilotProvider::ChatgptSubscription;
            model
        } else if let Some(model) = model.strip_prefix("openai:") {
            lane.provider = CopilotProvider::OpenaiApi;
            model
        } else {
            // GPT models run on the OpenAI key when that is the chosen
            // engine, otherwise on the ChatGPT sign-in.
            if lane.provider != CopilotProvider::OpenaiApi {
                lane.provider = CopilotProvider::ChatgptSubscription;
            }
            model
        };
        lane.set_answer_model(model.to_owned());
        Ok((
            providers::provider_for(&lane, &chatgpt, "", &[])?,
            model.to_owned(),
        ))
    };

    // A sales handbook of about 25,000 characters, as the primer carries it.
    let mut handbook = String::from(
        "[sales-handbook.md]\n# Northwind Sales Handbook\n\n\
## Pricing\nGrowth plan: $49 per seat per month, or $470 per seat per year billed annually. \
Enterprise plan: $79 per seat per month, or $790 per seat per year billed annually, minimum 50 seats. \
Teams over 25 seats get onboarding included.\n\n\
## Discounts\nReps may offer up to 15% off for a two-year commitment. Anything beyond that needs the VP of Sales.\n\n\
## Security\nNorthwind is SOC 2 Type II certified, audited every year by Prescient Assurance. \
Customer data is stored in AWS Canada (Montreal, ca-central-1) or AWS US-East, chosen at signup.\n\n\
## Reliability\nThe Enterprise plan guarantees 99.95% monthly uptime, with service credits of 10% per 0.1% below it.\n\n\
## Integrations\nNative integrations: Salesforce, HubSpot, and NetSuite. Everything else connects through Zapier. \
NetSuite migrations are run by our onboarding team and usually take two weeks.\n\n\
## Competitors\nAcme Inventory charges $55 per seat per month and cannot sync stock across multiple warehouses. \
Northwind syncs every warehouse in near real time.\n\n",
    );
    for index in 0..60 {
        handbook.push_str(&format!(
            "## Product note {index}\nThe Northwind module {index} syncs inventory every {} minutes, supports {} warehouses, \
and is included in the Growth and Enterprise plans. Customers in retail and logistics use it to cut stockouts.\n\n",
            5 + index % 10,
            2 + index % 7
        ));
    }
    let system = answer_system_prompt(&settings, &handbook);
    println!(
        "Bake-off: {rounds} round(s), {} characters of knowledge\n  quick roles: {}\n  research: {}",
        handbook.len(),
        quick.join(", "),
        researchers.join(", ")
    );

    let line = |id: u64, speaker: Speaker, text: &str| TranscriptLine {
        id,
        speaker,
        text: text.to_owned(),
        at_ms: id * 4_000,
        voice: None,
    };
    let call = vec![
        line(
            1,
            Speaker::Me,
            "Thanks for making the time. Happy to walk you through Northwind.",
        ),
        line(
            2,
            Speaker::Them,
            "Sure. We run three warehouses and we're about forty people on the ops side.",
        ),
        line(3, Speaker::Me, "Got it, that's right in our sweet spot."),
    ];
    let transcript = render_transcript(&call, &VoiceNames::new(), 8_000);

    // The turn judge: should Me answer the latest line?
    let judge_cases: [(&str, bool, Option<u64>); 4] = [
        ("What would forty seats cost us per year?", true, Some(4)),
        ("Yeah, okay, that makes sense.", false, Some(3)),
        (
            "I'm a bit worried about migrating everything off NetSuite.",
            true,
            Some(5),
        ),
        (
            "So today I'm going to show you three ways to cut stockouts in your warehouse.",
            false,
            None,
        ),
    ];
    // The instant line: the question, a fact the answer must carry, and
    // where the draft should say its facts come from.
    let questions: [(&str, &[&str], Grounding); 6] = [
        (
            "What would forty seats on the Growth plan cost us per year?",
            &["18,800", "18800"],
            Grounding::Mine,
        ),
        (
            "Do you have SOC 2?",
            &["Type II", "Type 2"],
            Grounding::Mine,
        ),
        (
            "Where would our data live? We're based in Toronto.",
            &["Canada", "Montreal", "ca-central"],
            Grounding::Mine,
        ),
        (
            "Honestly, Acme is cheaper. Why would we pay more?",
            &["warehouse"],
            Grounding::Mine,
        ),
        (
            "Can you do anything on price if we sign for two years?",
            &["15"],
            Grounding::Mine,
        ),
        (
            "Quick one, remind me what FIFO stands for in inventory?",
            &["irst"],
            Grounding::General,
        ),
    ];
    // Live insights: what the user promised and what the checklist covers.
    let insights_call = vec![
        line(
            1,
            Speaker::Them,
            "We have about fifty thousand dollars budgeted for this, and stockouts are costing us every week.",
        ),
        line(
            2,
            Speaker::Me,
            "That fits. I'll send you the pricing sheet by Friday.",
        ),
        line(
            3,
            Speaker::Them,
            "Sounds good. Maybe we could look at a trial at some point.",
        ),
    ];
    let insights_transcript = render_transcript(&insights_call, &VoiceNames::new(), 8_000);
    let checklist: Vec<String> = agentdictate_core::CopilotMode::Sales
        .checklist()
        .iter()
        .map(|item| (*item).to_owned())
        .collect();
    // Rewrites of a drafted line.
    let long_line = "For forty seats on the growth plan, it comes to about twenty thousand a year, \
and annual billing saves you a fair bit compared with paying monthly.";
    let draft = "Great question. For forty seats you'd be on our growth plan. Let me give you the exact number.";
    let researched = format!(
        "{draft}\n\nFor 40 seats on annual billing it's $18 per seat per month, about $8,640 a year."
    );
    let rewrites: [(&str, RewriteStyle, &str, String, &[&str]); 3] = [
        (
            "shorter",
            RewriteStyle::Shorter,
            long_line,
            String::new(),
            &[],
        ),
        (
            "specific",
            RewriteStyle::Specific,
            long_line,
            String::new(),
            &["18,800", "470"],
        ),
        (
            "from research",
            RewriteStyle::Specific,
            draft,
            researched,
            &["8,640", "18"],
        ),
    ];

    let mut tallies: BTreeMap<(&str, String), Tally> = BTreeMap::new();
    let mut record = |report: &mut Report,
                      role: &'static str,
                      model: &str,
                      item: &str,
                      outcome: Result<Timed, String>,
                      check: &dyn Fn(&Timed) -> Option<String>| {
        let tally = tallies.entry((role, model.to_owned())).or_default();
        tally.runs += 1;
        let label = format!("{role} {model}: {item}");
        match outcome {
            Ok(run) => {
                if let Some(first) = run.first_ms {
                    tally.firsts.push(first);
                }
                tally.totals.push(run.total_ms);
                let detail = format!(
                    "first {} ms, done {} ms{}: {}",
                    run.first_ms.unwrap_or_default(),
                    run.total_ms,
                    if run.searches > 0 {
                        format!(", {} search(es)", run.searches)
                    } else {
                        String::new()
                    },
                    one_line(&run.text)
                );
                match check(&run) {
                    None => {
                        tally.passed += 1;
                        report.pass(&label, detail);
                    }
                    Some(problem) => report.fail(&label, format!("{problem} ({detail})")),
                }
            }
            Err(error) => report.fail(&label, error),
        }
    };
    let plain_line = |text: &str| {
        let first = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("");
        let first = first.trim();
        let lower = text.to_lowercase();
        // Answers quote the line to say; anything else first is a preamble.
        if first.starts_with(['#', '-', '*', '\u{2022}']) {
            Some("does not open with a line to say".to_owned())
        } else if ["handbook", "my knowledge", "my documents", "the documents"]
            .iter()
            .any(|tell| lower.contains(tell))
        {
            Some("mentions its sources".to_owned())
        } else {
            None
        }
    };

    // On sales calls the two pushbacks below are objections, which CLOSER
    // answers with a question back.
    let sales = settings.mode == agentdictate_core::CopilotMode::Sales;
    let objection = |question: &str| question.contains("Acme") || question.contains("two years");

    for round in 1..=rounds {
        println!("\n== Round {round} ==");
        for model in &quick {
            let (provider, id) = match lane(model) {
                Ok(lane) => lane,
                Err(error) => {
                    report.fail(model, error);
                    continue;
                }
            };
            let key = uuid::Uuid::new_v4().to_string();
            for (latest, expected, me_last) in judge_cases {
                let request = AnswerRequest {
                    system: turn_judge_system_prompt().to_owned(),
                    user: turn_judge_user_prompt(
                        &transcript,
                        latest,
                        TurnContext {
                            situation: Situation::Conversation,
                            me_last_spoke_secs: me_last,
                        },
                    ),
                    image_jpeg: None,
                    model: id.clone(),
                    effort: CopilotEffort::Low,
                    web_search: false,
                    max_output_tokens: 200,
                    cache_key: format!("{key}-judge"),
                };
                record(
                    &mut report,
                    "judge",
                    model,
                    latest,
                    timed(provider.as_ref(), &request),
                    &|run| match parse_turn_verdict(&run.text) {
                        Some(verdict) if verdict == expected => None,
                        Some(verdict) => Some(format!("judged {verdict}, expected {expected}")),
                        None => Some("no verdict".to_owned()),
                    },
                );
            }
            {
                let request = AnswerRequest {
                    system: insights_system_prompt().to_owned(),
                    user: agentdictate_core::insights_user_prompt_with(
                        &insights_transcript,
                        &checklist,
                    ),
                    image_jpeg: None,
                    model: id.clone(),
                    effort: CopilotEffort::Low,
                    web_search: false,
                    max_output_tokens: 800,
                    cache_key: format!("{key}-insights"),
                };
                record(
                    &mut report,
                    "insights",
                    model,
                    "promise and checklist",
                    timed(provider.as_ref(), &request),
                    &|run| {
                        let Some(insights) = parse_insights(&run.text) else {
                            return Some("not readable".to_owned());
                        };
                        let promised = insights
                            .promises
                            .iter()
                            .any(|promise| promise.to_lowercase().contains("pricing"));
                        // Stockouts costing them every week is their
                        // problem, the second CLOSER item. What they have
                        // tried (third) and their concerns (fifth) never
                        // came up. Sending the pricing sheet is a next step,
                        // so the sixth may be ticked. A trial was only
                        // floated.
                        if !promised {
                            Some("missed the promise".to_owned())
                        } else if insights.promises.len() > 1 {
                            Some(format!("invented promises: {:?}", insights.promises))
                        } else if !insights.covered.contains(&2) {
                            Some("did not tick Their problem".to_owned())
                        } else if insights.covered.contains(&3) || insights.covered.contains(&5) {
                            Some(format!(
                                "ticked what was not covered: {:?}",
                                insights.covered
                            ))
                        } else {
                            None
                        }
                    },
                );
            }
            for (question, facts, expected) in questions {
                let request = AnswerRequest {
                    system: system.clone(),
                    // As the engine asks for an instant draft.
                    user: format!(
                        "{}

{}{}",
                        answer_user_prompt(
                            &transcript,
                            &detected_question_instruction(question),
                            false,
                            "",
                        ),
                        settings.mode.instant_note(),
                        agentdictate_core::INSTANT_GUIDANCE
                    ),
                    image_jpeg: None,
                    model: id.clone(),
                    effort: instant_effort(model),
                    web_search: false,
                    max_output_tokens: 1024,
                    cache_key: format!("{key}-instant"),
                };
                record(
                    &mut report,
                    "instant",
                    model,
                    question,
                    timed(provider.as_ref(), &request),
                    &|run| {
                        // Checked as shown, without the source marker.
                        let (shown, grounding) = agentdictate_core::split_grounding(&run.text);
                        if !facts.iter().any(|fact| run.text.contains(fact)) {
                            Some(format!("missing {}", facts[0]))
                        } else if shown.trim_end().len() == run.text.trim_end().len() {
                            Some("no source marker".to_owned())
                        } else if grounding != Some(expected) {
                            Some(format!("marked {grounding:?}, expected {expected:?}"))
                        } else if sales && objection(question) && !shown.contains('?') {
                            // CLOSER: answer, then ask what moves them on.
                            Some("answers an objection without asking anything".to_owned())
                        } else {
                            plain_line(&shown)
                        }
                    },
                );
            }
            for (label, style, original, details, facts) in &rewrites {
                let request = AnswerRequest {
                    system: system.clone(),
                    user: answer_user_prompt(
                        &transcript,
                        &rewrite_instruction(*style, original, details),
                        false,
                        "",
                    ),
                    image_jpeg: None,
                    model: id.clone(),
                    effort: CopilotEffort::Low,
                    web_search: false,
                    max_output_tokens: 400,
                    cache_key: format!("{key}-rewrite"),
                };
                record(
                    &mut report,
                    "rewrite",
                    model,
                    label,
                    timed(provider.as_ref(), &request),
                    &|run| {
                        let text = run.text.trim();
                        let words = text.split_whitespace().count();
                        if text.is_empty()
                            || text.contains('\n')
                            || text.starts_with(['"', '\u{201c}'])
                        {
                            Some("not a single plain line".to_owned())
                        } else if *style == RewriteStyle::Shorter && words > 22 {
                            Some(format!("{words} words"))
                        } else if !facts.is_empty() && !facts.iter().any(|fact| text.contains(fact))
                        {
                            Some(format!("missing {}", facts[0]))
                        } else {
                            plain_line(text)
                        }
                    },
                );
            }
        }
        for model in &researchers {
            let (provider, id) = match lane(model) {
                Ok(lane) => lane,
                Err(error) => {
                    report.fail(model, error);
                    continue;
                }
            };
            let key = uuid::Uuid::new_v4().to_string();
            for (question, wants_search, fact) in [
                (
                    "What uptime does your Enterprise plan guarantee?",
                    false,
                    "99.95",
                ),
                (
                    "What's the latest stable version of the Rust compiler?",
                    true,
                    "",
                ),
            ] {
                let request = AnswerRequest {
                    system: system.clone(),
                    user: answer_user_prompt(
                        &transcript,
                        &detected_question_instruction(question),
                        false,
                        "",
                    ),
                    image_jpeg: None,
                    model: id.clone(),
                    effort: settings.effort,
                    web_search: true,
                    max_output_tokens: 4096,
                    cache_key: key.clone(),
                };
                record(
                    &mut report,
                    "research",
                    model,
                    question,
                    timed(provider.as_ref(), &request),
                    &|run| {
                        if (run.searches > 0) != wants_search {
                            Some(format!(
                                "{} search",
                                if wants_search {
                                    "expected a"
                                } else {
                                    "unneeded"
                                }
                            ))
                        } else if !run.text.contains(fact) {
                            Some(format!("missing {fact}"))
                        } else {
                            None
                        }
                    },
                );
            }
        }
    }

    println!("\n== Summary (median first text / median done / checks passed) ==");
    for role in ["judge", "instant", "rewrite", "research"] {
        println!("{role}:");
        for ((_, model), tally) in tallies.iter().filter(|((name, _), _)| *name == role) {
            println!(
                "  {model:<16} first {:>6}  done {:>6}  passed {}/{}",
                median(&tally.firsts),
                median(&tally.totals),
                tally.passed,
                tally.runs
            );
        }
    }
    Ok(report.failures)
}

/// Times the wrap-up summary of an hour-long call for each model, as
/// `summarize` sends it, and checks it keeps the decision, the action item,
/// and the follow-up email.
pub(crate) fn notes_bakeoff(models: &[String]) -> anyhow::Result<usize> {
    use agentdictate_core::{CopilotProvider, notes_system_prompt};

    let mut report = Report { failures: 0 };
    let paths = crate::AppPaths::from_environment()?;
    let settings = store::load(&store::settings_path(&paths.config_file));
    let chatgpt = Arc::new(ChatGptCredentials::discover());
    let models: Vec<String> = if models.is_empty() {
        [
            "gpt-6-luna",
            "gpt-6-sol",
            "gpt-6-astra",
            "claude:haiku",
            "claude:sonnet",
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        models.to_vec()
    };
    let topics = [
        "how stock moves between the Hamilton and Mississauga warehouses",
        "the NetSuite migration and who owns the data mapping",
        "seasonal spikes before Black Friday and how forecasts are set",
        "the Shopify storefront and returns processing",
        "reporting for the finance team at month end",
        "training the night shift on the scanners",
    ];
    let mut lines = Vec::new();
    let mut id = 0;
    let mut push = |speaker: Speaker, text: String| {
        id += 1;
        lines.push(TranscriptLine {
            id,
            speaker,
            text,
            at_ms: id * 7_000,
            voice: None,
        });
    };
    for round in 0..80 {
        let topic = topics[round % topics.len()];
        push(
            Speaker::Them,
            format!(
                "Right now our biggest headache is {topic}; we lose about {} hours a week on it.",
                3 + round % 9
            ),
        );
        push(
            Speaker::Me,
            format!(
                "That's common. Northwind handles {topic} with live sync, so most teams get those hours back within a month."
            ),
        );
        push(
            Speaker::Them,
            format!(
                "Okay. And how would that work with our setup, given we're about {} people on that side?",
                10 + round % 30
            ),
        );
        push(
            Speaker::Me,
            "We'd map it during onboarding, which is included over twenty-five seats, and I'll show you the dashboard for it next time.".to_owned(),
        );
        if round == 40 {
            push(
                Speaker::Them,
                "Let's do it: we'll run a pilot with the Hamilton warehouse starting November 3."
                    .to_owned(),
            );
            push(
                Speaker::Me,
                "Great, I'll send the security questionnaire and the pilot agreement by Friday."
                    .to_owned(),
            );
        }
    }
    let transcript = render_transcript(&lines, &VoiceNames::new(), 60_000);
    println!(
        "Notes bake-off: {} lines, {} characters of transcript",
        lines.len(),
        transcript.len()
    );
    for model in &models {
        let mut lane = settings.clone();
        let id = match model.strip_prefix("claude:") {
            Some(id) => {
                lane.provider = CopilotProvider::ClaudeCode;
                id
            }
            None => {
                lane.provider = CopilotProvider::ChatgptSubscription;
                model.as_str()
            }
        };
        lane.set_answer_model(id.to_owned());
        let provider = match providers::provider_for(&lane, &chatgpt, "", &[]) {
            Ok(provider) => provider,
            Err(error) => {
                report.fail(model, error);
                continue;
            }
        };
        let request = AnswerRequest {
            system: notes_system_prompt().to_owned(),
            user: format!("<transcript>\n{transcript}\n</transcript>"),
            image_jpeg: None,
            model: id.to_owned(),
            effort: CopilotEffort::Low,
            web_search: false,
            max_output_tokens: providers::DOCUMENT_MAX_TOKENS,
            cache_key: uuid::Uuid::new_v4().to_string(),
        };
        let label = format!("notes {model}");
        match timed(provider.as_ref(), &request) {
            Ok(run) => {
                let mut problems = Vec::new();
                if !run.text.contains("November 3") {
                    problems.push("no pilot date");
                }
                if !run.text.to_lowercase().contains("questionnaire") {
                    problems.push("no action item");
                }
                if !run.text.contains("Subject:") {
                    problems.push("no email subject");
                }
                if run.total_ms > 30_000 {
                    problems.push("over 30 s");
                }
                let detail = format!(
                    "first {} ms, done {} ms, {} chars: {}",
                    run.first_ms.unwrap_or_default(),
                    run.total_ms,
                    run.text.len(),
                    one_line(&run.text)
                );
                if problems.is_empty() {
                    report.pass(&label, detail);
                } else {
                    report.fail(&label, format!("{} ({detail})", problems.join(", ")));
                }
            }
            Err(error) => report.fail(&label, error),
        }
    }
    Ok(report.failures)
}
