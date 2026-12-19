//! Native copilot rendering probe. Run only through test-windows-copilot.ps1,
//! which places the window on an isolated, inactive Windows desktop and
//! captures it for inspection.
#[cfg(all(windows, feature = "desktop"))]
fn main() {
    use agentdictate_core::{
        AnswerSource, AnswerStatus, CopilotEvent, CopilotInsights, CopilotSettings,
        KnowledgeSummary, ListenState, Situation, Speaker, TranscriptLine,
    };
    use agentdictate_ui::{
        AgentDictateAssets, COPILOT_BAR_HEIGHT, COPILOT_PANEL_GAP, COPILOT_PANEL_HEIGHT,
        COPILOT_TOP_MARGIN, COPILOT_WIDTH, CopilotViewModel, CopilotWindow, CopilotWindowHost,
    };
    use gpui::{
        Application, Bounds, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
        point, prelude::*, px, size,
    };
    use gpui_component::Root;
    use std::{rc::Rc, sync::Arc, time::Duration};

    struct FixtureHost;
    impl CopilotWindowHost for FixtureHost {
        fn resize(&self, _width: f32, _height: f32) {}
        fn set_visible(&self, _visible: bool) {}
        fn begin_typing(&self) {}
        fn end_typing(&self, _restore_focus: bool) {}
        fn set_capture_excluded(&self, _excluded: bool) {}
    }

    let mut args = std::env::args().skip(1);
    assert_eq!(args.next().as_deref(), Some("--isolated-desktop"));
    let state = args.next().unwrap_or_else(|| "live".to_owned());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // The "welcome" state shows the first-run welcome; others are past it.
    let settings = CopilotSettings {
        onboarded: state != "welcome",
        // The wrap-up is at its fullest with Leadlord set up.
        leadlord_brain_cli: if state == "wrapup" {
            "C:/leadlord/index.ts".to_owned()
        } else {
            String::new()
        },
        ..CopilotSettings::default()
    };
    let mut model = CopilotViewModel::new(settings, now - 754_000);
    let mut feed = |event| {
        model.apply(event);
    };
    if state != "empty" && state != "welcome" {
        feed(CopilotEvent::Knowledge(KnowledgeSummary {
            documents: 3,
            meetings: 4,
            words: 5_240,
            unreadable: vec!["Sales deck.pdf".into()],
        }));
        feed(CopilotEvent::Listen(ListenState::Listening));
        for (index, level) in [
            0.1, 0.3, 0.55, 0.8, 0.6, 0.35, 0.7, 0.9, 0.5, 0.25, 0.4, 0.65, 0.3, 0.15,
        ]
        .into_iter()
        .enumerate()
        {
            // The user spoke first, then the other side.
            let mine = index < 5;
            feed(CopilotEvent::Levels {
                me: if mine { level } else { level * 0.2 },
                them: if mine { level * 0.2 } else { level },
            });
        }
        let lines = [
            (
                Speaker::Them,
                "Thanks for making time. We're evaluating dictation tools for about two hundred engineers.",
                4_000,
            ),
            (
                Speaker::Me,
                "Great, happy to walk you through it. What matters most for your team?",
                11_000,
            ),
            (
                Speaker::Them,
                "Accuracy with technical vocabulary, and it has to work with our terminals and IDEs.",
                17_500,
            ),
            (
                Speaker::Me,
                "That's exactly where AgentDictate shines, replacements and vocabulary are built in.",
                26_000,
            ),
            (
                Speaker::Them,
                "What's the price for two hundred seats on the annual plan?",
                34_000,
            ),
        ];
        for (index, (speaker, text, at_ms)) in lines.into_iter().enumerate() {
            // Two people on the other side: the buyer and their engineer.
            let voice = (speaker == Speaker::Them).then_some(u8::from(index == 2));
            feed(CopilotEvent::Transcript(TranscriptLine {
                id: index as u64 + 1,
                speaker,
                text: text.to_owned(),
                at_ms,
                voice,
            }));
        }
        feed(CopilotEvent::Insights(CopilotInsights {
            topic: "Enterprise pricing for 200 engineers".into(),
            summary: vec![
                "Prospect needs strong technical vocabulary support".into(),
                "Must work in terminals and IDEs".into(),
                "Now asking about annual pricing for 200 seats".into(),
            ],
            question: None,
            suggestions: vec![
                "Suggest a discount framing".into(),
                "Compare to competitors".into(),
                "Ask about rollout timeline".into(),
            ],
            situation: Situation::Conversation,
            ..CopilotInsights::default()
        }));
        // The buyer introduced herself; the engineer has no name yet.
        feed(CopilotEvent::Speakers {
            names: [(0, "Dana Ruiz".to_owned())].into(),
            seen: vec!["Dana Ruiz".into(), "Priya Shah".into()],
        });
        feed(CopilotEvent::AnswerStarted {
            id: 1,
            title: "Recap so far".into(),
            used_screen: false,
            model: "gpt-6.1-sol".into(),
            automatic: false,
            spoken: true,
        });
        feed(CopilotEvent::AnswerDelta {
            id: 1,
            text: "- Evaluating for **~200 engineers**\n- Needs technical vocabulary and terminal support".into(),
        });
        feed(CopilotEvent::AnswerStatus {
            id: 1,
            status: AnswerStatus::Done,
        });
        feed(CopilotEvent::AnswerStarted {
            id: 2,
            title: "What's the price for two hundred seats on the annual plan?".into(),
            used_screen: false,
            model: "gpt-6.1-sol".into(),
            automatic: true,
            spoken: true,
        });
        feed(CopilotEvent::InstantDelta {
            id: 2,
            text: "\u{201c}Great question. For a team your size you'd be on our annual volume tier, which brings the per-seat price down meaningfully. Let me give you the exact number.\u{201d}".into(),
        });
        feed(CopilotEvent::InstantFinished { id: 2 });
        if state == "streaming" {
            feed(CopilotEvent::AnswerStatus {
                id: 2,
                status: AnswerStatus::Searching("AgentDictate team plan annual pricing".into()),
            });
        } else {
            feed(CopilotEvent::AnswerDelta {
                id: 2,
                text: "\u{201c}For 200 seats on annual billing it's **$18 per seat per month**, about **$43,200 a year**, with SSO and priority support included.\u{201d}\n\n- Annual billing saves **20%** versus monthly ($22.50)\n- Volume tier starts at 150 seats, so they already qualify\n- Offer a **30-day pilot** with 25 seats to de-risk the rollout".into(),
            });
            feed(CopilotEvent::AnswerSource {
                id: 2,
                source: AnswerSource {
                    title: "Pricing".into(),
                    url: "https://www.agentdictate.example/pricing".into(),
                },
            });
            feed(CopilotEvent::AnswerSource {
                id: 2,
                source: AnswerSource {
                    title: "Volume discounts".into(),
                    url: "https://docs.agentdictate.example/billing/volume".into(),
                },
            });
            feed(CopilotEvent::AnswerStatus {
                id: 2,
                status: AnswerStatus::Done,
            });
        }
    }
    if state == "wrapup" {
        feed(CopilotEvent::Ending);
        feed(CopilotEvent::NotesSaved {
            path: "C:/Users/me/AppData/Local/AgentDictate/meetings/2026-10-13 0900 Enterprise pricing.md".into(),
            summary: Some("Acme is evaluating dictation for about 200 engineers and asked for annual pricing.\n\n**Key points**\n- Needs strong technical vocabulary and terminal support\n- 200 seats on annual billing: **$18 per seat per month**\n\n**Decisions**\n- Start with a 30-day pilot for 25 engineers\n\n**Action items**\n- Me: send the pilot agreement and pricing by Friday\n- Them: name a pilot lead".into()),
            follow_up: Some("Hi Sam,\n\nThanks for the time today. As discussed, we'll start with a **30-day pilot for 25 engineers**, then move to annual billing at $18 per seat per month.\n\nNext steps:\n- I'll send the pilot agreement and pricing by Friday\n- You'll name a pilot lead\n\nBest,\nJames".into()),
            quiet: false,
        });
    }
    if matches!(state.as_str(), "plan" | "planprompt") {
        model.apply(CopilotEvent::Plan(Some(Box::new(vendor_plan()))));
        model.clear_answers();
    }
    if state == "hints" {
        model.clear_answers();
        model.apply(CopilotEvent::Insights(CopilotInsights::default()));
    }
    if matches!(
        state.as_str(),
        "overview" | "meetings" | "justended" | "prepared"
    ) {
        // The Settings window's Overview card that starts the copilot, or its
        // Meetings page with one meeting open.
        use agentdictate_core::{WorkflowPhase, WorkflowSnapshot};
        use agentdictate_ui::{
            AgentDictateWindowFrame, MeetingDetailViewModel, MeetingNoteViewModel,
            MeetingsViewModel, Route, SettingsShell, ShellViewModel, WorkspaceViewModel,
        };
        // "justended" is the meeting as it opens when the call ends: its
        // transcript is there and its summary is on its way.
        let just_ended = state == "justended";
        let meetings = state == "meetings" || just_ended;
        let prepared = state == "prepared";
        Application::new()
            .with_assets(AgentDictateAssets)
            .run(move |cx| {
                gpui_component::init(cx);
                gpui_component::Theme::change(gpui_component::ThemeMode::Dark, None, cx);
                let mut model = ShellViewModel::from_snapshot(
                    if meetings || prepared {
                        Route::Meetings
                    } else {
                        Route::Overview
                    },
                    WorkflowSnapshot {
                        phase: WorkflowPhase::Ready,
                    },
                );
                {
                    let note = MeetingNoteViewModel {
                        id: "2026-10-13 0900 Enterprise pricing.md".into(),
                        title: "Enterprise pricing for 200 engineers".into(),
                        started: "2026-10-13 09:00".into(),
                        duration: "32:14".into(),
                        overview: "Acme is evaluating dictation for about 200 engineers.".into(),
                        with: "Dana Ruiz, Priya Shah".into(),
                        search_text: String::new(),
                        promises: vec![("Send the pilot agreement by Friday".into(), false)],
                        talk_share: Some(44),
                    };
                    let earlier = [
                        ("2026-10-12 1500 Hiring sync.md", "Hiring sync", "2026-10-12 15:00", "24:02", "Two backend roles open; offers by Friday.", "Marcus Webb"),
                        ("2026-10-10 1000 Budget review.md", "Q4 budget review", "2026-10-10 10:00", "41:37", "Q4 budget approved with a 10% buffer.", ""),
                    ]
                    .map(|(id, title, started, duration, overview, with)| MeetingNoteViewModel {
                        id: id.into(),
                        title: title.into(),
                        started: started.into(),
                        duration: duration.into(),
                        overview: overview.into(),
                        with: with.into(),
                        search_text: String::new(),
                        promises: Vec::new(),
                        talk_share: None,
                    });
                    let mut notes = vec![note.clone()];
                    notes.extend(earlier);
                    model = model.with_workspace(WorkspaceViewModel {
                        meetings: MeetingsViewModel {
                            selected: meetings.then(|| MeetingDetailViewModel {
                                id: note.id.clone(),
                                title: note.title.clone(),
                                started: note.started.clone(),
                                duration: note.duration.clone(),
                                with: note.with.clone(),
                                summary: if just_ended {
                                    String::new()
                                } else {
                                    "Acme is evaluating dictation for about 200 engineers and asked for annual pricing.\n\n**Key points**\n- Needs strong technical vocabulary and terminal support\n- 200 seats on annual billing: **$18 per seat per month**\n\n**Decisions**\n- Start with a 30-day pilot for 25 engineers\n\n**Action items**\n- Me: send the pilot agreement by Friday\n- Them: name a pilot lead".into()
                                },
                                follow_up: if just_ended {
                                    None
                                } else {
                                    Some("Hi Sam,\n\nThanks for the time today. As discussed, we'll start with a **30-day pilot for 25 engineers**.\n\nBest,\nJames".into())
                                },
                                answers: String::new(),
                                promises: note.promises.clone(),
                                my_notes: String::new(),
                                scorecard: "- **You spoke:** 44% of the words (880 of 2000)".into(),
                                transcript: "**[0:04] Dana Ruiz:** Thanks for making time. We're evaluating dictation tools for about two hundred engineers.\n\n**[0:11] You:** Great, happy to walk you through it.".into(),
                                leadlord_ready: true,
                                summary_pending: just_ended,
                            }),
                            notes,
                            answer: None,
                            plan: prepared.then(vendor_plan),
                        },
                        ..WorkspaceViewModel::default()
                    });
                }
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(40.), px(40.)),
                            size(px(1_100.), px(760.)),
                        ))),
                        // The frame the real window has: its own title bar.
                        titlebar: Some(gpui_component::TitleBar::title_bar_options()),
                        window_decorations: Some(gpui::WindowDecorations::Client),
                        focus: false,
                        ..Default::default()
                    },
                    move |window, cx| {
                        let shell = cx.new(|cx| {
                            SettingsShell::connected(
                                model,
                                agentdictate_core::Settings::default(),
                                false,
                                Arc::new(|_| Ok(())),
                                window,
                                cx,
                            )
                        });
                        let frame = cx.new(|_| AgentDictateWindowFrame::new(shell));
                        cx.new(|cx| Root::new(frame, window, cx))
                    },
                )
                .expect("overview fixture opens");
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(2_000))
                        .await;
                    println!("READY");
                    cx.background_executor()
                        .timer(Duration::from_secs(20))
                        .await;
                    cx.update(|cx| cx.quit())
                })
                .detach();
            });
        return;
    }
    let collapsed = matches!(
        state.as_str(),
        "collapsed" | "caption" | "ending" | "hint" | "hintfact" | "hintpoint" | "hintalert"
    );
    let height = COPILOT_TOP_MARGIN
        + COPILOT_BAR_HEIGHT
        + if collapsed {
            0.
        } else {
            COPILOT_PANEL_GAP + COPILOT_PANEL_HEIGHT
        }
        + 14.;
    Application::new()
        .with_assets(AgentDictateAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            gpui_component::Theme::change(gpui_component::ThemeMode::Dark, None, cx);
            // Match the production copilot: transparent around the bar.
            gpui_component::Theme::global_mut(cx).background = gpui::transparent_black();
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(40.), px(40.)),
                            size(px(COPILOT_WIDTH), px(height)),
                        ))),
                        titlebar: None,
                        focus: false,
                        show: true,
                        kind: WindowKind::PopUp,
                        is_movable: true,
                        window_background: WindowBackgroundAppearance::Transparent,
                        ..Default::default()
                    },
                    move |window, cx| {
                        let view = cx.new(|cx| {
                            CopilotWindow::new(
                                model,
                                Arc::new(|_| {}),
                                Rc::new(FixtureHost),
                                window,
                                cx,
                            )
                        });
                        view.update(cx, |view, cx| match state.as_str() {
                            // The bar with a line the user is partway through.
                            "prompting" => {
                                let events = [
                                    CopilotEvent::AnswerStarted {
                                        id: 9,
                                        title: "What should I say?".into(),
                                        used_screen: true,
                                        model: "claude-sonnet-5-5".into(),
                                        automatic: false,
                                        spoken: true,
                                    },
                                    CopilotEvent::InstantDelta {
                                        id: 9,
                                        text: "It's **$18 a seat each month** for a team your size, and the 30-day pilot is free. Most teams start with 25 people and add the rest once they see the time saved.
[from: mine]".into(),
                                    },
                                    CopilotEvent::InstantFinished { id: 9 },
                                    CopilotEvent::PartialTranscript {
                                        speaker: Speaker::Me,
                                        text: "It's $18 a seat each month".into(),
                                    },
                                ];
                                for event in events {
                                    view.apply(event, window, cx);
                                }
                            }
                            "planprompt" => view.apply(
                                CopilotEvent::PlanPrompt {
                                    id: 9,
                                    label: "Vanta vs. no platform".into(),
                                    follow_up: true,
                                    line: "What does the promo actually take off that ten thousand, and does the price go up at renewal in year two?".into(),
                                    requested: false,
                                },
                                window,
                                cx,
                            ),
                            // One short line on the bar, shown by itself.
                            "hint" | "hintfact" | "hintpoint" | "hintalert" => {
                                use agentdictate_core::{
                                    AlertKind, CopilotAlert, CopilotHint, Grounding, HintKind,
                                };
                                view.set_panel_open(false, cx);
                                let event = match state.as_str() {
                                    "hint" => CopilotEvent::Hint(CopilotHint {
                                        kind: HintKind::Term,
                                        label: "SOC 2 Type II".into(),
                                        text: "an audit of your controls over several months".into(),
                                        grounding: None,
                                    }),
                                    "hintfact" => CopilotEvent::Hint(CopilotHint {
                                        kind: HintKind::Fact,
                                        label: String::new(),
                                        text: "Annual plan is $18 a seat from 150 seats".into(),
                                        grounding: Some(Grounding::Mine),
                                    }),
                                    "hintpoint" => CopilotEvent::Hint(CopilotHint {
                                        kind: HintKind::Point,
                                        label: String::new(),
                                        text: "Volume tier applies; offer the 25-seat pilot".into(),
                                        grounding: Some(Grounding::Mine),
                                    }),
                                    _ => CopilotEvent::Alert(CopilotAlert {
                                        kind: AlertKind::Mention,
                                        text: "James, can you speak to the renewal numbers?".into(),
                                        context: String::new(),
                                    }),
                                };
                                view.apply(event, window, cx);
                            }
                            // A typed question, answered to be read.
                            "typed" => {
                                let events = [
                                    CopilotEvent::AnswerStarted {
                                        id: 9,
                                        title: "what's an SLA".into(),
                                        used_screen: false,
                                        model: "claude-sonnet-5-5".into(),
                                        automatic: false,
                                        spoken: false,
                                    },
                                    CopilotEvent::InstantDelta {
                                        id: 9,
                                        text: "A **service level agreement**: the uptime and response times a vendor commits to, usually with credits if they miss.\n[from: general]".into(),
                                    },
                                    CopilotEvent::InstantFinished { id: 9 },
                                    CopilotEvent::AnswerDelta {
                                        id: 9,
                                        text: "- Ask what uptime they commit to, such as **99.9%**\n- Ask what you get back if they miss it".into(),
                                    },
                                    CopilotEvent::AnswerStatus {
                                        id: 9,
                                        status: AnswerStatus::Done,
                                    },
                                ];
                                for event in events {
                                    view.apply(event, window, cx);
                                }
                            }
                            "settings" => view.show_settings(window, cx),
                            "transcript" => view.show_transcript(cx),
                            "naming" => {
                                view.show_transcript(cx);
                                view.begin_naming(1, window, cx);
                            }
                            "collapsed" => view.set_panel_open(false, cx),
                            // The bar with the mouse on its line-to-say button.
                            "caption" => {
                                view.set_panel_open(false, cx);
                                view.show_assist_caption(cx);
                            }
                            // The meeting was just ended by hand.
                            "ending" => view.apply(CopilotEvent::Ending, window, cx),
                            // Nothing asked yet: what the bar has shown.
                            "hints" => {
                                use agentdictate_core::{CopilotHint, Grounding, HintKind};
                                for (kind, label, text, grounding) in [
                                    (
                                        HintKind::Term,
                                        "SOC 2 Type II",
                                        "an audit of your controls over several months",
                                        None,
                                    ),
                                    (
                                        HintKind::Fact,
                                        "",
                                        "Annual plan is $18 a seat from 150 seats",
                                        Some(Grounding::Mine),
                                    ),
                                    (
                                        HintKind::Point,
                                        "",
                                        "Volume tier applies; offer the 25-seat pilot",
                                        Some(Grounding::Mine),
                                    ),
                                ] {
                                    view.apply(
                                        CopilotEvent::Hint(CopilotHint {
                                            kind,
                                            label: label.into(),
                                            text: text.into(),
                                            grounding,
                                        }),
                                        window,
                                        cx,
                                    );
                                }
                                view.set_panel_open(true, cx);
                            }
                            _ => view.set_panel_open(true, cx),
                        });
                        cx.new(|cx| Root::new(view, window, cx))
                    },
                )
                .expect("copilot fixture opens");
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1_500))
                    .await;
                let _ = window.update(cx, |_, window, _| window.refresh());
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                println!("READY");
                cx.background_executor()
                    .timer(Duration::from_secs(20))
                    .await;
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
}

/// A vendor call partway through the questions prepared for it.
#[cfg(all(windows, feature = "desktop"))]
fn vendor_plan() -> agentdictate_core::MeetingPlan {
    use agentdictate_core::{CopilotMode, MeetingPlan, PlannedQuestion, PlannedState};
    let question = |label: &str, ask: &str, state, learned: &str, missing: &str| PlannedQuestion {
        label: label.into(),
        ask: ask.into(),
        needs: vec!["Year 1 and year 2 totals".into(), "Founder hours".into()],
        state,
        learned: learned.into(),
        missing: missing.into(),
        ..PlannedQuestion::default()
    };
    MeetingPlan {
        id: "fixture".into(),
        title: "Vanta SOC 2 call".into(),
        kind: CopilotMode::Vendor,
        questions: vec![
            question(
                "What the auditor needs",
                "For two founders, what exactly must the CPA see for a Type I and a Type II?",
                PlannedState::Answered,
                "Policies, access reviews, training, vendor reviews, and a risk assessment; Type II samples them over 3 to 12 months.",
                "",
            ),
            question(
                "Vanta vs. no platform",
                "With and without Vanta, what are the cash, time, and founder hours?",
                PlannedState::Partial,
                "Platform about $10,000 a year; audit $5,000 to $8,000 on top.",
                "year 2 price, pen test cost, founder hours",
            ),
            question(
                "Does it change trust",
                "When a Canadian bank reviews us, does using Vanta change whether our report is trusted?",
                PlannedState::Open,
                "",
                "",
            ),
            question(
                "When Vanta is wrong",
                "When is Vanta the wrong call for a two-person startup, and what do we keep if we leave?",
                PlannedState::Open,
                "",
                "",
            ),
        ],
        ..MeetingPlan::default()
    }
}

#[cfg(not(all(windows, feature = "desktop")))]
fn main() {}
