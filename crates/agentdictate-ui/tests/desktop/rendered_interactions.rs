#![cfg(feature = "test-support")]

//! Headless shell interaction contracts.

use super::support::{self, DesktopHarness};

use std::{
    cell::RefCell,
    ops::Deref,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use agentdictate_core::{
    ClientCommand, ClientCommandKind, ModelCatalogFallback, ModelCatalogSnapshot,
    ModelCatalogStatus, Settings, TranscriptionProvider, WorkflowPhase, WorkflowSnapshot,
};
use agentdictate_ui::{
    AgentDictateWindowFrame, HistoryViewModel, ModelCatalogViewModel, RecoveryItemViewModel,
    RecoveryStage, ReplacementDraft, ReplacementRuleViewModel, ReplacementsViewModel, Route,
    SIDEBAR_OVERLAY_BREAKPOINT, SettingsShell, ShellViewModel, UsageDayViewModel, UsagePeriod,
    UsageTotals, UsageViewModel, WorkspaceAction, WorkspaceViewModel, test_support,
};
use gpui::{
    AppContext, Bounds, Entity, Modifiers, MouseButton, Pixels, ScrollDelta, ScrollWheelEvent,
    Size, StyledText, TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point,
    prelude::*, px, size,
};
use gpui_component::{Root, Theme};

struct Harness {
    shell: Entity<SettingsShell>,
    cx: &'static mut VisualTestContext,
}

impl DesktopHarness for Harness {
    fn visual_context(&mut self) -> &mut VisualTestContext {
        self.cx
    }
}

#[gpui::test]
fn overlay_failure_notice_follows_workspace_health(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    assert!(!harness.has("overlay-unavailable-notice"));
    for unavailable in [true, false] {
        harness.shell.update(harness.cx, |shell, cx| {
            let workspace = shell
                .view_model()
                .workspace
                .clone()
                .with_overlay_unavailable(unavailable);
            shell.apply_workspace_update(workspace, cx);
        });
        harness.cx.run_until_parked();
        assert_eq!(harness.has("overlay-unavailable-notice"), unavailable);
    }
}

#[gpui::test]
fn overview_starts_the_meeting_copilot(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let model = ShellViewModel::from_snapshot(
        Route::Overview,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    assert!(harness.has("overview-copilot"));
    harness.scroll_to("overview-copilot-start");
    harness.click("overview-copilot-start");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::OpenCopilot]
    );
}

#[gpui::test]
fn gpui_root_uses_the_tokscope_dark_palette(cx: &mut TestAppContext) {
    test_support::initialize(cx);

    cx.update(|cx| {
        let theme = Theme::global(cx);
        assert_eq!(theme.background, gpui::rgb(0x0a0a0a).into());
        assert_eq!(theme.secondary, gpui::rgb(0x121212).into());
        assert_eq!(theme.border, gpui::rgb(0x212121).into());
        assert_eq!(theme.window_border, gpui::rgb(0x212121).into());
    });
}

#[gpui::test]
fn single_line_clip_preserves_the_complete_shaped_text_run(cx: &mut TestAppContext) {
    let harness = Harness::open(cx);
    let value = "A complete transcript must remain shaped beyond the clipping viewport.";

    let truncated_text = StyledText::new(value);
    let truncated_layout = truncated_text.layout().clone();
    harness
        .cx
        .draw(point(px(0.), px(0.)), size(px(8.), px(20.)), |_, _| {
            gpui::div().w(px(8.)).truncate().child(truncated_text)
        });
    assert!(
        truncated_layout.position_for_index(value.len()).is_none(),
        "the old ellipsis path should discard the end of the shaped text run"
    );

    let clipped_text = StyledText::new(value);
    let clipped_layout = clipped_text.layout().clone();
    harness
        .cx
        .draw(point(px(0.), px(24.)), size(px(8.), px(20.)), |_, _| {
            test_support::single_line_clip_element("clip-regression", clipped_text).w(px(8.))
        });
    let shaped_end = clipped_layout
        .position_for_index(value.len())
        .expect("clipping must preserve the complete shaped text run");
    assert!(shaped_end.x > px(8.));
}

impl Harness {
    fn open(cx: &mut TestAppContext) -> Self {
        Self::open_with_size(cx, size(px(1_100.), px(780.)))
    }

    fn open_with_size(cx: &mut TestAppContext, viewport: Size<Pixels>) -> Self {
        let model = ShellViewModel::from_snapshot(
            Route::Overview,
            WorkflowSnapshot {
                phase: WorkflowPhase::Ready,
            },
        )
        .with_history(HistoryViewModel::new(18, 2));
        let refreshed = model.workspace.clone();
        Self::open_model_with_actions(
            cx,
            viewport,
            model,
            Arc::new(move |_| Ok(refreshed.clone())),
        )
    }

    fn open_model_with_actions(
        cx: &mut TestAppContext,
        viewport: Size<Pixels>,
        model: ShellViewModel,
        action_sink: agentdictate_ui::WorkspaceActionSink,
    ) -> Self {
        test_support::initialize(cx);
        let shell = cx.new(|_| SettingsShell::with_workspace_actions(model, action_sink));
        let root = shell.clone();
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        viewport,
                    ))),
                    ..Default::default()
                },
                |window, cx| {
                    let frame = cx.new(|_| AgentDictateWindowFrame::new(root));
                    cx.new(|cx| Root::new(frame, window, cx))
                },
            )
            .expect("headless settings window opens")
        });
        let cx = VisualTestContext::from_window(*window.deref(), cx).into_mut();
        cx.run_until_parked();
        Self { shell, cx }
    }

    fn open_connected(cx: &mut TestAppContext, commands: Arc<Mutex<Vec<ClientCommand>>>) -> Self {
        Self::open_connected_with(
            cx,
            ShellViewModel::from_snapshot(
                Route::Settings,
                WorkflowSnapshot {
                    phase: WorkflowPhase::Ready,
                },
            ),
            Settings::default(),
            false,
            commands,
        )
    }

    fn open_connected_with(
        cx: &mut TestAppContext,
        model: ShellViewModel,
        settings: Settings,
        has_api_key: bool,
        commands: Arc<Mutex<Vec<ClientCommand>>>,
    ) -> Self {
        test_support::initialize(cx);
        let workspace = model.workspace.clone();
        let shell_slot = Rc::new(RefCell::new(None));
        let window_slot = Rc::clone(&shell_slot);
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(0.)),
                        size(px(1_100.), px(780.)),
                    ))),
                    ..Default::default()
                },
                move |window, cx| {
                    let captured = Arc::clone(&commands);
                    let shell = cx.new(|cx| {
                        SettingsShell::connected_with_workspace_actions(
                            model,
                            settings,
                            has_api_key,
                            Arc::new(move |command| {
                                captured.lock().expect("command lock").push(command);
                                Ok(())
                            }),
                            Arc::new(move |_| Ok(workspace.clone())),
                            window,
                            cx,
                        )
                    });
                    *window_slot.borrow_mut() = Some(shell.clone());
                    let frame = cx.new(|_| AgentDictateWindowFrame::new(shell));
                    cx.new(|cx| Root::new(frame, window, cx))
                },
            )
            .expect("headless settings window opens")
        });
        let shell = shell_slot
            .borrow_mut()
            .take()
            .expect("settings shell was constructed");
        let cx = VisualTestContext::from_window(*window.deref(), cx).into_mut();
        cx.run_until_parked();
        Self { shell, cx }
    }

    fn resize(&mut self, viewport: Size<Pixels>) {
        self.cx.simulate_resize(viewport);
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
    }

    fn move_to(&mut self, selector: &'static str) {
        let position = self.bounds(selector).center();
        self.cx
            .simulate_mouse_move(position, None::<MouseButton>, Modifiers::none());
    }

    fn click(&mut self, selector: &'static str) {
        self.move_to("resize-right");
        self.click_direct(selector);
    }

    fn click_direct(&mut self, selector: &'static str) {
        support::click(self.cx, selector);
    }

    fn type_text(&mut self, selector: &'static str, text: &str) {
        self.click(selector);
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn scroll_route_by(&mut self, delta_y: f32) {
        let viewport = self.bounds("route-content");
        self.cx
            .simulate_mouse_move(viewport.center(), None::<MouseButton>, Modifiers::none());
        self.cx.simulate_event(ScrollWheelEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    fn active_route(&mut self) -> Route {
        self.shell
            .read_with(self.cx, |shell, _| shell.active_route())
    }

    fn sidebar_is_open(&mut self) -> bool {
        self.shell
            .read_with(self.cx, |shell, _| shell.sidebar_is_open())
    }

    fn sidebar_width(&mut self) -> Pixels {
        self.bounds("sidebar-rail").size.width
    }

    fn settle_sidebar_motion(&mut self) {
        std::thread::sleep(Duration::from_millis(230));
        self.shell.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }

    fn usage_period(&mut self) -> UsagePeriod {
        self.shell.read_with(self.cx, |shell, _| {
            shell.view_model().workspace.usage.period
        })
    }
}

#[gpui::test]
fn settings_explains_when_cached_model_choices_are_shown(cx: &mut TestAppContext) {
    let model = ShellViewModel::from_snapshot(
        Route::Settings,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        model_catalog: ModelCatalogViewModel::from(ModelCatalogSnapshot {
            status: ModelCatalogStatus::Failed {
                fallback: ModelCatalogFallback::Cached,
                message: "Network unavailable".to_owned(),
            },
            ..ModelCatalogSnapshot::default()
        }),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |_| Ok(refreshed.clone())),
    );

    harness.bounds("settings-model-catalog-cached");
}

#[gpui::test]
fn opening_connected_settings_refreshes_the_account_catalog_once(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let _harness = Harness::open_connected_with(
        cx,
        ShellViewModel::from_snapshot(
            Route::Settings,
            WorkflowSnapshot {
                phase: WorkflowPhase::Ready,
            },
        ),
        Settings::default(),
        true,
        Arc::clone(&commands),
    );

    let commands = commands.lock().expect("command lock");
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        commands[0].kind,
        ClientCommandKind::RefreshModelCatalog { .. }
    ));
}

#[gpui::test]
fn entering_settings_refreshes_once_without_render_polling(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected_with(
        cx,
        ShellViewModel::from_snapshot(
            Route::Overview,
            WorkflowSnapshot {
                phase: WorkflowPhase::Ready,
            },
        ),
        Settings::default(),
        true,
        Arc::clone(&commands),
    );

    assert!(commands.lock().expect("command lock").is_empty());
    harness.click(Route::Settings.navigation_id());
    harness.click(Route::Settings.navigation_id());
    harness.cx.run_until_parked();

    let commands = commands.lock().expect("command lock");
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        commands[0].kind,
        ClientCommandKind::RefreshModelCatalog { .. }
    ));
}

#[gpui::test]
fn catalog_updates_do_not_reset_the_current_dirty_settings_draft(cx: &mut TestAppContext) {
    let model = ShellViewModel::from_snapshot(
        Route::Settings,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        model_catalog: ModelCatalogViewModel::from(ModelCatalogSnapshot {
            status: ModelCatalogStatus::Failed {
                fallback: ModelCatalogFallback::Cached,
                message: "Offline".to_owned(),
            },
            ..ModelCatalogSnapshot::default()
        }),
        ..WorkspaceViewModel::default()
    });
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness =
        Harness::open_connected_with(cx, model, Settings::default(), false, Arc::clone(&commands));

    harness.scroll_route_by(-120.);
    harness.scroll_to("toggle-streaming");
    harness.click("toggle-streaming");
    harness.bounds("settings-save-bar");
    harness.shell.update(harness.cx, |shell, cx| {
        shell.apply_workspace_update(
            WorkspaceViewModel {
                model_catalog: ModelCatalogViewModel::default(),
                ..shell.view_model().workspace.clone()
            },
            cx,
        );
    });
    harness.cx.run_until_parked();
    harness.bounds("settings-model-catalog-builtin");
    harness.scroll_route_by(10_000.);
    harness.click("save-settings");

    let commands = commands.lock().expect("command lock");
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0].kind,
        ClientCommandKind::UpdateSettings { settings, .. }
            if settings.transcription_model == "gpt-transcribe"
                && settings.cleanup_model == "gpt-5.4-nano"
                && settings.streaming_enabled
    ));
}

#[gpui::test]
fn recovery_rows_emit_typed_retry_actions(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(
            vec![RecoveryItemViewModel::new(
                "job-42",
                RecoveryStage::Delivery,
                "Today, 14:32",
                "2m 08s",
                "Paste target disappeared",
                Some("The transcript is safe".to_owned()),
            )],
            Vec::new(),
        ),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    harness.bounds("history-recovery-item-job-42");
    harness.click("history-copy-recovery-job-42");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::CopyRecovery {
            id: "job-42".to_owned()
        }]
    );

    harness.click("history-retry-recovery-job-42");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![
            WorkspaceAction::CopyRecovery {
                id: "job-42".to_owned()
            },
            WorkspaceAction::RetryRecovery {
                id: "job-42".to_owned(),
                stage: RecoveryStage::Delivery,
            }
        ]
    );
}

#[gpui::test]
fn deleting_recoverable_audio_requires_an_explicit_second_click(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(
            vec![RecoveryItemViewModel::new(
                "job-42",
                RecoveryStage::Transcription,
                "Today, 14:32",
                "2m 08s",
                "Network unavailable",
                None,
            )],
            Vec::new(),
        ),
        ..WorkspaceViewModel::default()
    });
    let refreshed = WorkspaceViewModel::default();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    assert!(!harness.has("history-copy-recovery-job-42"));
    harness.click("history-delete-recovery-job-42");
    assert!(actions.lock().expect("action lock").is_empty());
    harness.click("confirm-history-delete-recovery-job-42");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::DeleteRecovery {
            id: "job-42".to_owned(),
        }]
    );
}

#[gpui::test]
fn leaving_a_route_clears_its_destructive_confirmation_guidance(cx: &mut TestAppContext) {
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(
            vec![RecoveryItemViewModel::new(
                "job-42",
                RecoveryStage::Transcription,
                "Today, 14:32",
                "2m 08s",
                "Network unavailable",
                None,
            )],
            Vec::new(),
        ),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |_| Ok(refreshed.clone())),
    );

    harness.click("history-delete-recovery-job-42");
    harness.bounds("workspace-feedback");

    harness.click(Route::Settings.navigation_id());

    assert_eq!(harness.active_route(), Route::Settings);
    assert!(!harness.has("settings-feedback"));
}

#[gpui::test]
fn replacement_rows_emit_typed_toggle_actions(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let model = ShellViewModel::from_snapshot(
        Route::Replacements,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        replacements: ReplacementsViewModel::new(vec![ReplacementRuleViewModel::new(
            7,
            "agent dictate",
            "AgentDictate",
            true,
            false,
            true,
        )]),
        ..WorkspaceViewModel::default()
    });
    let refreshed = WorkspaceViewModel {
        replacements: ReplacementsViewModel::new(vec![ReplacementRuleViewModel::new(
            7,
            "agent dictate",
            "AgentDictate",
            false,
            false,
            true,
        )]),
        ..WorkspaceViewModel::default()
    };
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    harness.bounds("replacement-item-7");
    harness.bounds("replacement-add");
    harness.click("replacement-toggle-7");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::SetReplacementEnabled {
            id: 7,
            enabled: false,
        }]
    );
}

#[gpui::test]
fn replacement_editor_emits_complete_create_payload_and_applies_refresh(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let model = ShellViewModel::from_snapshot(
        Route::Replacements,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let refreshed = WorkspaceViewModel {
        replacements: ReplacementsViewModel::new(vec![ReplacementRuleViewModel::new(
            7,
            "agent dictate",
            "AgentDictate",
            true,
            false,
            true,
        )]),
        ..WorkspaceViewModel::default()
    };
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    harness.click("replacement-add");
    harness.bounds("replacement-editor");
    harness.type_text("replacement-editor-source", "agent dictate");
    harness.type_text("replacement-editor-output", "AgentDictate");
    harness.click("replacement-save-new");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::CreateReplacement {
            draft: ReplacementDraft::new("agent dictate", "AgentDictate"),
        }]
    );
    harness.bounds("replacement-item-7");
}

#[gpui::test]
fn replacement_editor_emits_complete_update_payload(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let workspace = WorkspaceViewModel {
        replacements: ReplacementsViewModel::new(vec![ReplacementRuleViewModel::new(
            7,
            "agent dictate",
            "AgentDictate",
            false,
            true,
            false,
        )]),
        ..WorkspaceViewModel::default()
    };
    let model = ShellViewModel::from_snapshot(
        Route::Replacements,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(workspace.clone());
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(workspace.clone())
        }),
    );

    harness.click("replacement-edit-7");
    harness.click("replacement-save-7");

    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::UpdateReplacement {
            id: 7,
            draft: ReplacementDraft {
                source: "agent dictate".to_owned(),
                replacement: "AgentDictate".to_owned(),
                enabled: false,
                case_sensitive: true,
                whole_word_only: false,
            },
        }]
    );
}

#[gpui::test]
fn overview_uses_tokscope_activity_layout_and_recent_history(cx: &mut TestAppContext) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured_actions = Arc::clone(&actions);
    let model = ShellViewModel::from_snapshot(
        Route::Overview,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(
            Vec::new(),
            vec![agentdictate_ui::TranscriptViewModel::new(
                17,
                "Today, 14:32",
                "The latest completed dictation stays close at hand.",
                9,
                "0:08",
            )],
        ),
        recent_transcripts: vec![agentdictate_ui::TranscriptViewModel::new(
            17,
            "Today, 14:32",
            "The latest completed dictation stays close at hand.",
            9,
            "0:08",
        )],
        usage: UsageViewModel::new(
            UsagePeriod::Last30Days,
            UsageTotals {
                dictations: 23,
                words: 4_891,
                audio_seconds: 754,
                estimated_cost_usd: 0.1842,
            },
            vec![
                UsageDayViewModel::new("Mon", 8, 820, 40, 0.031),
                UsageDayViewModel::new("Tue", 2, 120, 113, 0.012),
            ],
        ),
        ..WorkspaceViewModel::default()
    });
    let refreshed = WorkspaceViewModel {
        usage: UsageViewModel::new(
            UsagePeriod::Last7Days,
            UsageTotals {
                dictations: 4,
                words: 820,
                audio_seconds: 113,
                estimated_cost_usd: 0.031,
            },
            vec![UsageDayViewModel::new("Mon", 4, 820, 113, 0.031)],
        ),
        ..WorkspaceViewModel::default()
    };
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured_actions.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    let summary = harness.bounds("overview-activity-summary");
    let plot = harness.bounds("overview-activity-plot");
    assert!(summary.right() <= plot.left());
    let dictations = harness.bounds("overview-summary-dictations");
    let words = harness.bounds("overview-summary-words");
    let audio = harness.bounds("overview-summary-audio");
    let wpm = harness.bounds("overview-summary-wpm");
    let cost = harness.bounds("overview-summary-cost");
    let metrics = [audio, dictations, words, wpm, cost];
    assert!(
        metrics
            .windows(2)
            .all(|pair| pair[0].bottom() <= pair[1].top())
    );
    assert!(
        metrics
            .into_iter()
            .all(|metric| metric.left() == summary.left() && metric.right() == summary.right())
    );
    assert_eq!(summary.size.height, plot.size.height);
    let shorter_day = harness.bounds("overview-activity-marker-0");
    let longer_day = harness.bounds("overview-activity-marker-1");
    assert!(
        longer_day.top() < shorter_day.top(),
        "the chart should place the day with more dictation time higher"
    );
    harness.bounds("overview-recent-history");
    harness.bounds("overview-recent-transcript-17");
    assert!(!harness.has("overview-metric-dictations"));
    assert!(!harness.has("overview-workflow-health"));
    harness.click("usage-period-7-days");

    assert_eq!(harness.usage_period(), UsagePeriod::Last7Days);
    assert_eq!(
        *actions.lock().expect("action lock"),
        vec![WorkspaceAction::SelectUsagePeriod(UsagePeriod::Last7Days)]
    );

    harness.click("overview-history-view-all");
    assert_eq!(harness.active_route(), Route::History);
}

#[gpui::test]
fn overview_starts_with_ten_and_can_reveal_twenty_more_independently_of_history_search(
    cx: &mut TestAppContext,
) {
    let recent_transcripts = (0..31)
        .map(|id| {
            agentdictate_ui::TranscriptViewModel::new(
                id,
                "Today, 14:32",
                format!("Recent transcript {id}"),
                3,
                "0:03",
            )
        })
        .collect();
    let model = ShellViewModel::from_snapshot(
        Route::Overview,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_page(
            Vec::new(),
            vec![agentdictate_ui::TranscriptViewModel::new(
                77,
                "Yesterday, 09:10",
                "A search result must not replace Overview recents.",
                8,
                "0:05",
            )],
            1,
            "search result".to_owned(),
            false,
        ),
        recent_transcripts,
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured.lock().expect("action lock").push(action);
            Ok(refreshed.clone())
        }),
    );

    for selector in [
        "overview-recent-transcript-0",
        "overview-recent-transcript-1",
        "overview-recent-transcript-2",
        "overview-recent-transcript-3",
        "overview-recent-transcript-4",
        "overview-recent-transcript-5",
        "overview-recent-transcript-6",
        "overview-recent-transcript-7",
        "overview-recent-transcript-8",
        "overview-recent-transcript-9",
    ] {
        assert!(harness.has(selector));
    }
    assert!(!harness.has("overview-recent-transcript-10"));
    assert!(harness.has("overview-recent-show-more"));
    assert!(!harness.has("overview-recent-transcript-77"));
    let title_clip = harness.bounds("overview-recent-transcript-title-9");
    assert!(title_clip.size.width > px(240.));

    harness.scroll_route_by(-1_000.);
    harness.click("overview-recent-show-more");
    harness.cx.run_until_parked();
    assert!(harness.has("overview-recent-transcript-10"));
    assert!(harness.has("overview-recent-transcript-29"));
    assert!(!harness.has("overview-recent-transcript-30"));

    harness.scroll_route_by(-2_000.);
    harness.click("history-copy-transcript-29");
    assert_eq!(
        actions.lock().expect("action lock").as_slice(),
        &[WorkspaceAction::CopyTranscript { id: 29 }]
    );
}

#[gpui::test]
fn live_workspace_update_replaces_overview_and_history_while_the_shell_stays_open(
    cx: &mut TestAppContext,
) {
    let model = ShellViewModel::from_snapshot(
        Route::Overview,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |_| Ok(refreshed.clone())),
    );
    assert!(!harness.has("overview-recent-transcript-77"));

    let workspace = WorkspaceViewModel {
        history: HistoryViewModel::from_records(
            Vec::new(),
            vec![agentdictate_ui::TranscriptViewModel::new(
                77,
                "Just now",
                "A live daemon update appeared without reopening the window.",
                10,
                "0:06",
            )],
        ),
        recent_transcripts: vec![agentdictate_ui::TranscriptViewModel::new(
            77,
            "Just now",
            "A live daemon update appeared without reopening the window.",
            10,
            "0:06",
        )],
        usage: UsageViewModel::new(
            UsagePeriod::Last7Days,
            UsageTotals {
                dictations: 1,
                words: 10,
                audio_seconds: 6,
                estimated_cost_usd: 0.01,
            },
            vec![UsageDayViewModel::new("Today", 1, 10, 6, 0.01)],
        ),
        ..WorkspaceViewModel::default()
    };
    harness.shell.update(harness.cx, |shell, cx| {
        shell.apply_workspace_update(workspace, cx);
    });
    harness.cx.run_until_parked();

    harness.bounds("overview-recent-transcript-77");
    assert_eq!(harness.usage_period(), UsagePeriod::Last7Days);
    harness.click(Route::History.navigation_id());
    harness.bounds("history-transcript-item-77");
}

#[gpui::test]
fn failed_workspace_refresh_preserves_the_previous_usage_snapshot(cx: &mut TestAppContext) {
    let model = ShellViewModel::from_snapshot(
        Route::Overview,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        usage: UsageViewModel::new(
            UsagePeriod::Last30Days,
            UsageTotals {
                dictations: 23,
                words: 4_891,
                audio_seconds: 754,
                estimated_cost_usd: 0.1842,
            },
            Vec::new(),
        ),
        ..WorkspaceViewModel::default()
    });
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(|_| Err(Box::new(std::io::Error::other("daemon unavailable")))),
    );

    harness.click("usage-period-7-days");

    assert_eq!(harness.usage_period(), UsagePeriod::Last30Days);
}

#[gpui::test]
fn compact_sidebar_opens_and_dismisses_without_changing_routes(cx: &mut TestAppContext) {
    let mut harness = Harness::open_with_size(cx, size(px(900.), px(700.)));
    assert!(!harness.has(Route::Overview.navigation_id()));

    harness.click("toggle-sidebar");
    assert!(harness.has(Route::Overview.navigation_id()));
    assert!(harness.has("sidebar-dismiss"));
    assert!(harness.has("sidebar-overlay-panel"));

    harness.click("sidebar-dismiss");
    assert!(!harness.sidebar_is_open());
    assert_eq!(harness.active_route(), Route::Overview);
}

#[gpui::test]
fn resizing_across_the_breakpoint_switches_the_rendered_sidebar_presentation(
    cx: &mut TestAppContext,
) {
    let wide_width = SIDEBAR_OVERLAY_BREAKPOINT as f32 + 1.0;
    let compact_width = SIDEBAR_OVERLAY_BREAKPOINT as f32 - 1.0;
    let mut harness = Harness::open_with_size(cx, size(px(wide_width), px(700.)));

    assert!(harness.has("sidebar-rail"));
    assert!(!harness.has("sidebar-overlay-panel"));
    let wide_content_width = harness.bounds("route-content").size.width;

    harness.resize(size(px(compact_width), px(700.)));
    harness.settle_sidebar_motion();
    assert!(!harness.sidebar_is_open());
    let compact_content_width = harness.bounds("route-content").size.width;
    assert!(compact_content_width > wide_content_width);

    harness.click("toggle-sidebar");
    harness.settle_sidebar_motion();
    assert!(harness.has("sidebar-overlay-panel"));
    assert!(harness.has("sidebar-dismiss"));

    harness.resize(size(px(wide_width), px(700.)));
    harness.settle_sidebar_motion();
    assert_eq!(harness.sidebar_width(), px(250.));
    assert_eq!(
        harness.bounds("route-content").size.width,
        wide_content_width
    );
}

#[gpui::test]
fn wide_sidebar_collapses_and_reopens_without_losing_the_toggle(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    assert_eq!(harness.sidebar_width(), px(250.));

    harness.click("toggle-sidebar");
    harness.settle_sidebar_motion();
    assert!(!harness.sidebar_is_open());
    assert_eq!(harness.sidebar_width(), px(0.));

    harness.click("toggle-sidebar");
    harness.settle_sidebar_motion();
    assert!(harness.sidebar_is_open());
    assert_eq!(harness.sidebar_width(), px(250.));
}

#[gpui::test]
fn flat_sidebar_and_integrated_window_chrome_are_stable(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);

    let frame = harness.bounds("agentdictate-window-frame");
    let content = harness.bounds("agentdictate-root");
    assert_eq!(content, frame, "the content must reach every window edge");

    for route in Route::ALL {
        harness.bounds(route.navigation_id());
    }
    harness.bounds("nav-dot-overview");
    harness.bounds("nav-dot-history");
    harness.bounds("nav-dot-meetings");
    harness.bounds("nav-dot-replacements");
    harness.bounds("nav-dot-settings");
    harness.bounds("page-context");
    harness.bounds("window-minimize");
    harness.bounds("window-maximize");
    harness.bounds("window-close");
    harness.bounds("resize-top");
    harness.bounds("resize-right");
    harness.bounds("resize-bottom");
    harness.bounds("resize-left");

    harness.click(Route::History.navigation_id());
    assert_eq!(harness.active_route(), Route::History);
}

#[gpui::test]
fn buttons_receive_clicks_after_every_resize_zone(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);

    for edge in [
        "resize-top",
        "resize-right",
        "resize-bottom",
        "resize-left",
        "resize-top-left",
        "resize-top-right",
        "resize-bottom-left",
        "resize-bottom-right",
    ] {
        harness.move_to(edge);
        harness.click_direct("overview-history-view-all");
        assert_eq!(harness.active_route(), Route::History, "after {edge}");

        harness.move_to(edge);
        harness.click_direct(Route::Overview.navigation_id());
        assert_eq!(harness.active_route(), Route::Overview, "after {edge}");
    }
}

fn meetings_model(selected: bool) -> ShellViewModel {
    let note = agentdictate_ui::MeetingNoteViewModel {
        id: "2026-10-13 0900 Pilot planning.md".to_owned(),
        title: "Pilot planning".to_owned(),
        started: "2026-10-13 09:00".to_owned(),
        duration: "11:33".to_owned(),
        overview: "Agreed on a 25-seat pilot.".to_owned(),
        with: "Sam Lee".to_owned(),
        search_text: String::new(),
        promises: vec![("Send the agreement".to_owned(), false)],
        talk_share: Some(42),
    };
    let detail = selected.then(|| agentdictate_ui::MeetingDetailViewModel {
        id: note.id.clone(),
        title: note.title.clone(),
        started: note.started.clone(),
        duration: note.duration.clone(),
        with: note.with.clone(),
        summary: "Agreed on a **25-seat pilot**.\n\n**Action items**\n- Send the agreement"
            .to_owned(),
        follow_up: Some("Hi Sam,\n\nThanks for today.".to_owned()),
        answers: String::new(),
        transcript: "**[0:02] Them:** Can we start small?".to_owned(),
        promises: note.promises.clone(),
        my_notes: "- [1:05] they renew in March".to_owned(),
        scorecard: "- **You spoke:** 42% of the words (420 of 1000)".to_owned(),
        leadlord_ready: false,
        summary_pending: false,
    });
    ShellViewModel::from_snapshot(
        Route::Meetings,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        meetings: agentdictate_ui::MeetingsViewModel {
            notes: vec![note],
            selected: detail,
            answer: None,
            plan: None,
        },
        ..WorkspaceViewModel::default()
    })
}

#[gpui::test]
fn meetings_list_saved_notes_and_open_one(cx: &mut TestAppContext) {
    let opened = meetings_model(true).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        meetings_model(false),
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(opened.clone())
        }),
    );
    assert!(harness.has("meetings-page"));
    harness.bounds("meetings-title-2026-10-13 0900 Pilot planning.md");
    harness.click("meetings-item-2026-10-13 0900 Pilot planning.md");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::OpenMeeting {
            id: "2026-10-13 0900 Pilot planning.md".to_owned()
        }]
    );
    assert!(harness.has("meetings-detail"));
    assert!(harness.has("meetings-summary"));
    assert!(harness.has("meetings-follow-up"));
    assert!(harness.has("meetings-transcript"));
}

#[gpui::test]
fn an_opened_meeting_copies_its_follow_up_and_returns_to_the_list(cx: &mut TestAppContext) {
    let list = meetings_model(false).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        meetings_model(true),
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(list.clone())
        }),
    );
    harness.click("meetings-copy-follow-up");
    assert!(harness.has("meetings-feedback"));
    assert_eq!(
        harness
            .cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("Hi Sam,\n\nThanks for today.")
    );
    harness.click("meetings-back");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::CloseMeeting]
    );
}

#[gpui::test]
fn the_meetings_list_shows_people_and_answers_questions_but_no_task_list(cx: &mut TestAppContext) {
    let mut answered = meetings_model(false).workspace;
    answered.meetings.answer = Some(agentdictate_ui::MeetingsAnswer {
        question: "What did Sam agree to?".to_owned(),
        answer: "A **25-seat pilot** (Meeting 2026-10-13 0900 Pilot planning).".to_owned(),
    });
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    test_support::initialize(cx);
    let model = meetings_model(false);
    let shell_slot = Rc::new(RefCell::new(None));
    let window_slot = Rc::clone(&shell_slot);
    let window = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1_100.), px(780.)),
                ))),
                ..Default::default()
            },
            move |window, cx| {
                let shell = cx.new(|cx| {
                    SettingsShell::connected_with_workspace_actions(
                        model,
                        agentdictate_core::Settings::default(),
                        false,
                        Arc::new(|_| Ok(())),
                        Arc::new(move |action| {
                            captured.lock().unwrap().push(action);
                            Ok(answered.clone())
                        }),
                        window,
                        cx,
                    )
                });
                *window_slot.borrow_mut() = Some(shell.clone());
                let frame = cx.new(|_| AgentDictateWindowFrame::new(shell));
                cx.new(|cx| Root::new(frame, window, cx))
            },
        )
        .expect("headless meetings window opens")
    });
    let shell = shell_slot.borrow_mut().take().unwrap();
    let visual = VisualTestContext::from_window(*window.deref(), cx).into_mut();
    visual.run_until_parked();
    let mut harness = Harness { shell, cx: visual };
    assert!(harness.has("meetings-people"));
    // What is owed is followed up where the meeting is sent on to, not here.
    assert!(!harness.has("meetings-open-promises"));
    assert!(!harness.has("meetings-talk-trend"));
    assert!(!harness.has("meetings-answer"));
    harness.type_text("meetings-search-input", "What did Sam agree to?");
    harness.click("meetings-ask");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::AskMeetings {
            question: "What did Sam agree to?".to_owned(),
        }]
    );
    assert!(harness.has("meetings-answer"));
}

#[gpui::test]
fn an_opened_meeting_shows_its_notes_without_a_task_list_or_scorecard(cx: &mut TestAppContext) {
    let opened = meetings_model(true).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        meetings_model(true),
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(opened.clone())
        }),
    );
    assert!(!harness.has("meetings-promises"));
    assert!(harness.has("meetings-my-notes"));
    assert!(!harness.has("meetings-scorecard"));
    harness.click("meetings-copy-notes");
    let copied = harness
        .cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    // What was promised still travels with the notes.
    assert!(copied.contains("- [ ] Send the agreement"));
    assert!(!copied.contains("Can we start small?"), "no transcript");
    assert!(actions.lock().unwrap().is_empty());
}

/// Two saved meetings, the second from a budget review.
fn two_meetings() -> ShellViewModel {
    let mut model = meetings_model(false);
    model
        .workspace
        .meetings
        .notes
        .push(agentdictate_ui::MeetingNoteViewModel {
            id: "2026-10-10 1000 Budget review.md".to_owned(),
            title: "Budget review".to_owned(),
            overview: "Q4 budget approved.".to_owned(),
            ..agentdictate_ui::MeetingNoteViewModel::default()
        });
    model
}

#[gpui::test]
fn meetings_are_searched_as_you_type(cx: &mut TestAppContext) {
    test_support::initialize(cx);
    let model = two_meetings();
    let list = model.workspace.clone();
    let shell_slot = Rc::new(RefCell::new(None));
    let window_slot = Rc::clone(&shell_slot);
    let window = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1_100.), px(780.)),
                ))),
                ..Default::default()
            },
            move |window, cx| {
                let shell = cx.new(|cx| {
                    SettingsShell::connected_with_workspace_actions(
                        model,
                        agentdictate_core::Settings::default(),
                        false,
                        Arc::new(|_| Ok(())),
                        Arc::new(move |_| Ok(list.clone())),
                        window,
                        cx,
                    )
                });
                *window_slot.borrow_mut() = Some(shell.clone());
                let frame = cx.new(|_| AgentDictateWindowFrame::new(shell));
                cx.new(|cx| Root::new(frame, window, cx))
            },
        )
        .expect("headless meetings window opens")
    });
    let shell = shell_slot.borrow_mut().take().unwrap();
    let visual = VisualTestContext::from_window(*window.deref(), cx).into_mut();
    visual.run_until_parked();
    let mut harness = Harness { shell, cx: visual };
    assert!(harness.has("meetings-item-2026-10-10 1000 Budget review.md"));
    harness.type_text("meetings-search-input", "sam pilot");
    assert!(harness.has("meetings-item-2026-10-13 0900 Pilot planning.md"));
    harness.type_text("meetings-search-input", " budget");
    assert!(harness.has("meetings-no-matches"));
}

#[gpui::test]
fn an_opened_meeting_drafts_its_email_and_deletes_only_once_confirmed(cx: &mut TestAppContext) {
    let opened = meetings_model(true).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        meetings_model(true),
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(opened.clone())
        }),
    );
    let id = "2026-10-13 0900 Pilot planning.md".to_owned();
    // With an email there is nothing left to write.
    assert!(!harness.has("meetings-write-email-2026-10-13 0900 Pilot planning.md"));
    // Leadlord is not set up here.
    assert!(!harness.has("meetings-send-leadlord-2026-10-13 0900 Pilot planning.md"));
    harness.click("meetings-draft-email-2026-10-13 0900 Pilot planning.md");
    assert!(harness.has("meetings-feedback"));
    harness.click("meetings-delete-2026-10-13 0900 Pilot planning.md");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::DraftMeetingEmail { id: id.clone() }]
    );
    harness.click("confirm-meetings-delete-2026-10-13 0900 Pilot planning.md");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [
            WorkspaceAction::DraftMeetingEmail { id: id.clone() },
            WorkspaceAction::DeleteMeeting { id },
        ]
    );
}

#[gpui::test]
fn a_meeting_goes_to_leadlord_only_once_confirmed(cx: &mut TestAppContext) {
    let id = "2026-10-13 0900 Pilot planning.md".to_owned();
    let send = "meetings-send-leadlord-2026-10-13 0900 Pilot planning.md";
    let mut model = meetings_model(true);
    let sent = Arc::new(Mutex::new(Vec::new()));
    model
        .workspace
        .meetings
        .selected
        .as_mut()
        .unwrap()
        .leadlord_ready = true;
    let workspace = model.workspace.clone();
    let captured = Arc::clone(&sent);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(workspace.clone())
        }),
    );
    harness.click(send);
    assert!(sent.lock().unwrap().is_empty(), "one click only asks");
    assert!(harness.has("meetings-feedback"));
    harness.click("confirm-meetings-send-leadlord-2026-10-13 0900 Pilot planning.md");
    assert_eq!(
        sent.lock().unwrap().as_slice(),
        [WorkspaceAction::SendMeetingToLeadlord { id }]
    );
    assert!(harness.has("meetings-feedback"));
}

#[gpui::test]
fn a_meeting_that_just_ended_shows_its_transcript_while_the_summary_is_written(
    cx: &mut TestAppContext,
) {
    let send = "meetings-send-leadlord-2026-10-13 0900 Pilot planning.md";
    let mut model = meetings_model(true);
    {
        let meeting = model.workspace.meetings.selected.as_mut().unwrap();
        meeting.leadlord_ready = true;
        meeting.summary_pending = true;
        meeting.summary.clear();
        meeting.follow_up = None;
    }
    let workspace = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |_| Ok(workspace.clone())),
    );
    // What can be read is there; what is on its way says so, and nothing is
    // sent on or written again before it arrives.
    assert!(harness.has("meetings-summary-pending"));
    assert!(harness.has("meetings-transcript"));
    assert!(!harness.has("meetings-summary"));
    assert!(!harness.has(send));
    assert!(!harness.has("meetings-write-email-2026-10-13 0900 Pilot planning.md"));
}

#[gpui::test]
fn a_meeting_saved_without_an_email_offers_to_write_one(cx: &mut TestAppContext) {
    let written = meetings_model(true).workspace;
    let mut model = meetings_model(true);
    model
        .workspace
        .meetings
        .selected
        .as_mut()
        .unwrap()
        .follow_up = None;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(written.clone())
        }),
    );
    let id = "2026-10-13 0900 Pilot planning.md".to_owned();
    let write = "meetings-write-email-2026-10-13 0900 Pilot planning.md";
    let draft = "meetings-draft-email-2026-10-13 0900 Pilot planning.md";
    assert!(!harness.has(draft));
    harness.click(write);
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::WriteMeetingEmail { id }]
    );
    assert!(harness.has("meetings-feedback"));
    assert!(harness.has(draft));
}

#[gpui::test]
fn the_overview_lists_recent_meetings_that_open_on_the_meetings_page(cx: &mut TestAppContext) {
    let mut model = two_meetings();
    model.select_route(Route::Overview);
    let opened = meetings_model(true).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(900.)),
        model,
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(opened.clone())
        }),
    );
    assert!(harness.has("overview-recent-meetings"));
    harness.click("meetings-item-2026-10-13 0900 Pilot planning.md");
    assert_eq!(harness.active_route(), Route::Meetings);
    assert_eq!(
        actions.lock().unwrap().first(),
        Some(&WorkspaceAction::OpenMeeting {
            id: "2026-10-13 0900 Pilot planning.md".to_owned()
        })
    );
    assert!(harness.has("meetings-detail"));
}

#[gpui::test]
fn opening_meetings_refreshes_the_saved_notes(cx: &mut TestAppContext) {
    let model = ShellViewModel::from_snapshot(
        Route::Overview,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let refreshed = meetings_model(false).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(refreshed.clone())
        }),
    );
    harness.click(Route::Meetings.navigation_id());
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::RefreshMeetings]
    );
    harness.bounds("meetings-item-2026-10-13 0900 Pilot planning.md");
}

#[gpui::test]
fn history_is_a_flat_dense_recovery_and_transcript_list(cx: &mut TestAppContext) {
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(
            vec![RecoveryItemViewModel::new(
                "job-dense",
                RecoveryStage::Transcription,
                "Today, 14:32",
                "0:08",
                "The recording is safe and ready to retry",
                None,
            )],
            vec![agentdictate_ui::TranscriptViewModel::new(
                31,
                "Today, 14:31",
                "A compact transcript row keeps the archive easy to scan.",
                10,
                "0:09",
            )],
        ),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |_| Ok(refreshed.clone())),
    );

    let recovery = harness.bounds("history-recovery-item-job-dense");
    let transcript = harness.bounds("history-transcript-item-31");
    assert!(recovery.size.height <= px(64.));
    assert!(transcript.size.height <= px(52.));
    assert!(recovery.center().y < transcript.center().y);
    assert!(!harness.has("history-review-recovery"));

    let title_clip = harness.bounds("history-transcript-title-31");
    let metadata_clip = harness.bounds("history-transcript-metadata-31");
    assert!(title_clip.size.width > px(240.));
    assert!(metadata_clip.size.width > px(160.));
}

#[gpui::test]
fn history_wheel_scroll_reaches_transcripts_after_many_recoveries(cx: &mut TestAppContext) {
    let recoveries = (0..8)
        .map(|index| {
            RecoveryItemViewModel::new(
                format!("job-{index}"),
                RecoveryStage::Transcription,
                "Today, 14:32",
                "0:08",
                "The recording is safe and ready to retry",
                None,
            )
        })
        .collect();
    let transcripts = (0..60)
        .map(|index| {
            agentdictate_ui::TranscriptViewModel::new(
                index,
                "Today, 14:31",
                format!("Transcript {index} remains reachable by normal wheel scrolling."),
                9,
                "0:08",
            )
        })
        .collect();
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(recoveries, transcripts),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(720.), px(520.)),
        model,
        Arc::new(move |_| Ok(refreshed.clone())),
    );

    let viewport = harness.bounds("route-content");
    let before = harness.bounds("history-transcript-item-59");
    assert!(
        before.top() >= viewport.bottom(),
        "final row should begin below the viewport before scrolling: row={before:?}, viewport={viewport:?}"
    );

    harness
        .cx
        .simulate_mouse_move(viewport.center(), None::<MouseButton>, Modifiers::none());
    harness.cx.simulate_event(ScrollWheelEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-10_000.))),
        ..Default::default()
    });
    harness.cx.run_until_parked();

    let after = harness.bounds("history-transcript-item-59");
    assert!(after.top() < before.top());
    assert!(after.bottom() <= viewport.bottom());
    assert!(after.bottom() > viewport.top());
}

#[gpui::test]
fn history_page_fills_the_route_and_loads_more_without_rendering_the_archive(
    cx: &mut TestAppContext,
) {
    let transcripts = (0..20)
        .map(|index| {
            agentdictate_ui::TranscriptViewModel::new(
                index,
                "Today, 14:31",
                format!("Transcript {index} remains readable in the bounded first page."),
                9,
                "0:08",
            )
        })
        .collect();
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_page(Vec::new(), transcripts, 2_553, String::new(), true),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(1_100.), px(780.)),
        model,
        Arc::new(move |action| {
            captured.lock().unwrap().push(action);
            Ok(refreshed.clone())
        }),
    );

    let route = harness.bounds("route-content");
    let page = harness.bounds("history-page");
    assert!(page.size.width >= route.size.width - px(56.));
    assert!(harness.has("history-transcript-item-0"));
    assert!(harness.has("history-transcript-item-19"));
    assert!(!harness.has("history-transcript-item-20"));

    harness
        .cx
        .simulate_mouse_move(route.center(), None::<MouseButton>, Modifiers::none());
    harness.cx.simulate_event(ScrollWheelEvent {
        position: route.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-10_000.))),
        ..Default::default()
    });
    harness.cx.run_until_parked();

    harness.click("history-load-more");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        &[WorkspaceAction::LoadMoreHistory]
    );
}

#[gpui::test]
fn connected_history_search_emits_the_latest_query_without_a_fixed_delay(cx: &mut TestAppContext) {
    test_support::initialize(cx);
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let refreshed = model.workspace.clone();
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    let shell_slot = Rc::new(RefCell::new(None));
    let window_slot = Rc::clone(&shell_slot);
    let window = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1_100.), px(780.)),
                ))),
                ..Default::default()
            },
            move |window, cx| {
                let sink_workspace = refreshed.clone();
                let shell = cx.new(|cx| {
                    SettingsShell::connected_with_workspace_actions(
                        model,
                        agentdictate_core::Settings::default(),
                        false,
                        Arc::new(|_| Ok(())),
                        Arc::new(move |action| {
                            captured.lock().unwrap().push(action);
                            Ok(sink_workspace.clone())
                        }),
                        window,
                        cx,
                    )
                });
                *window_slot.borrow_mut() = Some(shell.clone());
                let frame = cx.new(|_| AgentDictateWindowFrame::new(shell));
                cx.new(|cx| Root::new(frame, window, cx))
            },
        )
        .expect("headless history window opens")
    });
    let shell = shell_slot.borrow_mut().take().unwrap();
    let visual = VisualTestContext::from_window(*window.deref(), cx).into_mut();
    visual.run_until_parked();
    let mut harness = Harness { shell, cx: visual };

    harness.type_text("history-search-input", "needle");

    assert_eq!(
        actions.lock().unwrap().last(),
        Some(&WorkspaceAction::SearchHistory {
            query: "needle".to_owned(),
        })
    );
}
#[gpui::test]
fn navigating_from_deep_history_opens_settings_at_its_own_top(cx: &mut TestAppContext) {
    let transcripts = (0..60)
        .map(|index| {
            agentdictate_ui::TranscriptViewModel::new(
                index,
                "Today, 14:32",
                format!("Transcript {index} keeps the history page tall."),
                9,
                "0:08",
            )
        })
        .collect();
    let model = ShellViewModel::from_snapshot(
        Route::History,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    )
    .with_workspace(WorkspaceViewModel {
        history: HistoryViewModel::from_records(Vec::new(), transcripts),
        ..WorkspaceViewModel::default()
    });
    let refreshed = model.workspace.clone();
    let mut harness = Harness::open_model_with_actions(
        cx,
        size(px(720.), px(520.)),
        model,
        Arc::new(move |_| Ok(refreshed.clone())),
    );

    let viewport = harness.bounds("route-content");
    harness
        .cx
        .simulate_mouse_move(viewport.center(), None::<MouseButton>, Modifiers::none());
    harness.cx.simulate_event(ScrollWheelEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-10_000.))),
        ..Default::default()
    });
    harness.cx.run_until_parked();
    assert!(harness.bounds("history-transcript-item-59").bottom() <= viewport.bottom());

    harness.click("toggle-sidebar");
    harness.settle_sidebar_motion();
    harness.click(Route::Settings.navigation_id());

    // Settings pins its tabs above the page, so its viewport starts lower.
    let viewport = harness.bounds("route-content");
    let settings = harness.bounds("settings-page");
    assert!(settings.top() >= viewport.top());
    assert!(settings.top() <= viewport.top() + px(32.));
}

#[gpui::test]
fn settings_is_one_aligned_page_with_clear_section_hierarchy(cx: &mut TestAppContext) {
    let mut harness = Harness::open(cx);
    harness.click(Route::Settings.navigation_id());

    let dictation = harness.bounds("settings-group-dictation");
    let cleanup = harness.bounds("settings-group-cleanup");
    let recording = harness.bounds("settings-group-recording-audio");
    let delivery = harness.bounds("settings-group-delivery-storage");
    for section in [cleanup, recording, delivery] {
        assert!((section.left() - dictation.left()).abs() <= px(1.));
        assert!((section.size.width - dictation.size.width).abs() <= px(1.));
    }
    assert!(dictation.top() < cleanup.top());
    assert!(cleanup.top() < recording.top());
    assert!(recording.top() < delivery.top());
    assert!(!harness.has("settings-group-advanced"));
}

#[gpui::test]
fn settings_scrollbar_keeps_the_viewport_height_while_content_moves(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected(cx, commands);
    let viewport = harness.bounds("route-content");
    let before = harness.bounds("route-scrollbar-settings");
    assert!((before.size.height - viewport.size.height).abs() <= px(1.));

    harness.scroll_to("settings-group-recording-audio");

    let after = harness.bounds("route-scrollbar-settings");
    assert_eq!(after, before);
    assert!(harness.bounds("settings-group-recording-audio").top() < viewport.bottom());
}

#[gpui::test]
fn connected_settings_exposes_runtime_inputs_and_saves_one_validated_snapshot(
    cx: &mut TestAppContext,
) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected(cx, Arc::clone(&commands));

    harness.bounds("settings-input-transcription-provider");
    harness.bounds("settings-input-transcription-model");
    harness.bounds("settings-input-language");
    harness.bounds("settings-hotkey-change");
    harness.bounds("settings-input-recording-mode");
    harness.bounds("settings-input-max-recording");
    harness.bounds("settings-input-ducked-volume");
    harness.bounds("settings-input-ducking-fade-out");
    harness.bounds("settings-input-ducking-fade-in");
    harness.bounds("settings-input-paste-shortcut");
    assert!(!harness.has("settings-clipboard"));
    assert!(!harness.has("settings-save-bar"));
    harness.scroll_route_by(-120.);
    harness.scroll_to("toggle-streaming");
    harness.click("toggle-streaming");
    assert!(commands.lock().expect("command lock").is_empty());
    harness.scroll_route_by(10_000.);
    harness.bounds("settings-save-bar");
    harness.click("save-settings");

    let commands = commands.lock().expect("command lock");
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0].kind,
        ClientCommandKind::UpdateSettings { settings, .. }
            if settings.hotkey == "Ctrl+Space"
                && settings.recording_mode == "toggle"
                && settings.max_recording_seconds == 300
                && settings.audio_ducking_fade_out_ms == 600
                && settings.audio_ducking_fade_in_ms == 600
                && settings.streaming_enabled != Settings::default().streaming_enabled
    ));
}

#[gpui::test]
fn chatgpt_subscription_replaces_api_controls_with_one_managed_model_status(
    cx: &mut TestAppContext,
) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected(cx, Arc::clone(&commands));

    harness.shell.update_in(harness.cx, |shell, window, cx| {
        shell.select_transcription_provider_for_test(
            TranscriptionProvider::ChatGptSubscription,
            window,
            cx,
        );
    });
    harness.cx.run_until_parked();

    harness.bounds("settings-input-transcription-provider");
    harness.bounds("settings-transcription-managed-by-chatgpt");
    harness.bounds("settings-input-language");
    assert!(!harness.has("settings-input-transcription-model"));
    // The ChatGPT route ignores the speech prompt, work context and
    // streaming, so none is offered.
    assert!(!harness.has("settings-input-transcription-prompt"));
    assert!(!harness.has("settings-input-project-context"));
    assert!(!harness.has("toggle-streaming"));
    assert!(!harness.has("settings-model-catalog-builtin"));
    harness.click("save-settings");

    let commands = commands.lock().expect("command lock");
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0].kind,
        ClientCommandKind::UpdateSettings { settings, .. }
            if settings.transcription_provider == TranscriptionProvider::ChatGptSubscription
    ));
}

#[gpui::test]
fn shortcut_capture_accepts_a_supported_chord_and_saves_it(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected(cx, Arc::clone(&commands));

    harness.scroll_to("settings-hotkey-change");
    harness.click("settings-hotkey-change");
    harness.bounds("settings-hotkey-capture");
    harness.bounds("settings-hotkey-cancel");
    harness.cx.simulate_keystrokes("ctrl-alt-d");
    harness.cx.run_until_parked();

    assert!(!harness.has("settings-hotkey-capture"));
    harness.bounds("settings-save-bar");
    harness.scroll_route_by(10_000.);
    harness.click("save-settings");

    let commands = commands.lock().expect("command lock");
    assert!(matches!(
        &commands[0].kind,
        ClientCommandKind::UpdateSettings { settings, .. }
            if settings.hotkey == "Ctrl+Alt+D"
    ));
}

#[gpui::test]
fn vocabulary_editor_saves_hints_and_explicit_aliases(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected(cx, Arc::clone(&commands));
    harness.scroll_to("settings-input-vocabulary");
    harness.type_text(
        "settings-input-vocabulary-control",
        "AgentDictate = agent dictate\nCodex",
    );
    harness.click("save-settings");
    let commands = commands.lock().unwrap();
    assert!(
        matches!(&commands[0].kind, ClientCommandKind::UpdateSettings { settings, .. }
        if settings.vocabulary == agentdictate_core::parse_vocabulary("AgentDictate = agent dictate\nCodex").unwrap())
    );
}

#[gpui::test]
fn populated_multiline_fields_accept_clicks_across_their_visible_width(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let settings = Settings {
        transcription_prompt:
            "The speaker is describing software changes, filenames, and project terminology."
                .repeat(3),
        project_context:
            "Current project context includes a long description that wraps across the editor."
                .repeat(3),
        vocabulary: agentdictate_core::parse_vocabulary(
            "ExampleProject = example project\nSecondProject\nThirdProject\nFourthProject",
        )
        .unwrap(),
        ..Settings::default()
    };
    let model = ShellViewModel::from_snapshot(
        Route::Settings,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let mut harness =
        Harness::open_connected_with(cx, model, settings, true, Arc::clone(&commands));
    for selector in [
        "settings-input-transcription-prompt-control",
        "settings-input-vocabulary-control",
        "settings-input-project-context-control",
    ] {
        harness.scroll_to(selector);
        let control = harness.bounds(selector);
        assert!(control.size.width > px(500.));
        let position = point(
            control.left() + control.size.width * 0.75,
            control.center().y,
        );
        harness.cx.simulate_click(position, Modifiers::none());
        harness.cx.simulate_input("Z");
        harness.cx.run_until_parked();
        harness.click("save-settings");
    }
    let commands = commands.lock().unwrap();
    let commands: Vec<_> = commands
        .iter()
        .filter(|command| matches!(command.kind, ClientCommandKind::UpdateSettings { .. }))
        .collect();
    assert_eq!(commands.len(), 3);
    assert!(
        matches!(&commands[2].kind, ClientCommandKind::UpdateSettings { settings, .. }
        if settings.transcription_prompt.contains('Z') && settings.project_context.contains('Z')
            && agentdictate_core::vocabulary_text(&settings.vocabulary).contains('Z'))
    );
}

#[gpui::test]
fn successful_api_key_save_clears_the_secret_field(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let mut harness = Harness::open_connected(cx, Arc::clone(&commands));

    // Without the copilot, the API keys tab holds dictation's own key.
    assert!(!harness.has("settings-tab-copilot"));
    harness.click("settings-tab-keys");
    harness.type_text("settings-api-key-input", "sk-test-secret");
    harness.click("save-api-key");
    assert!(!harness.has("settings-feedback"));
    harness.click("save-api-key");
    harness.bounds("api-key-feedback");

    let commands = commands.lock().expect("command lock");
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0].kind,
        ClientCommandKind::SetApiKey { api_key, .. }
            if api_key.expose_secret() == "sk-test-secret"
    ));
}

/// Gives the main window a copilot settings store kept in memory.
fn copilot_store(
    settings: agentdictate_core::CopilotSettings,
) -> Arc<Mutex<agentdictate_core::CopilotSettings>> {
    let saved = Arc::new(Mutex::new(settings));
    let load = Arc::clone(&saved);
    let store = Arc::clone(&saved);
    agentdictate_ui::set_copilot_settings_store(agentdictate_ui::CopilotSettingsStore {
        load: Arc::new(move || load.lock().unwrap().clone()),
        save: Arc::new(move |settings| {
            *store.lock().unwrap() = settings.clone();
            Ok(())
        }),
        ask_documents: Arc::new(|question| Ok(format!("Asked: {question}"))),
        test_brain: Arc::new(|settings| {
            Ok(format!(
                "{} connected (test).",
                settings.brain_source.label()
            ))
        }),
    });
    saved
}

impl Harness {
    /// Scrolls the page until `selector` sits near the top of the view.
    fn reveal(&mut self, selector: &'static str) {
        let top = self.bounds(selector).top();
        self.scroll_route_by(-(f32::from(top) - 300.));
    }

    fn open_copilot_tab(&mut self) {
        self.click("settings-tab-copilot");
    }

    fn open_copilot_advanced(&mut self) {
        self.open_copilot_tab();
        self.scroll_to("copilot-settings-advanced");
        self.click("copilot-settings-advanced");
    }
}

#[gpui::test]
fn settings_edit_the_meeting_copilot_without_opening_it(cx: &mut TestAppContext) {
    let saved = copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    // The copilot has its own tab, so dictation's page does not run into it.
    assert!(!harness.has("settings-group-copilot"));
    harness.open_copilot_tab();
    assert!(harness.has("settings-group-copilot"));
    // ChatGPT needs no key, so none is asked for here.
    assert!(!harness.has("copilot-settings-engine-key"));
    harness.reveal("copilot-settings-provider-3");
    // OpenAI API is the fourth engine; choosing it saves at once and shows
    // that its key is missing.
    harness.click("copilot-settings-provider-3");
    assert_eq!(
        saved.lock().unwrap().provider,
        agentdictate_core::CopilotProvider::OpenaiApi
    );
    assert!(harness.has("copilot-settings-engine-key-missing"));
    assert!(harness.has("copilot-settings-feedback"));
    // When to answer is its own group, above the engine, and not a switch.
    assert!(
        harness.bounds("settings-group-copilot-mode").top()
            < harness.bounds("settings-group-copilot-engine").top()
    );
    assert!(!harness.has("copilot-settings-toggle-0"));
    assert!(harness.has("copilot-settings-toggle-3"));
    assert!(saved.lock().unwrap().auto_answer);
    assert!(harness.has("copilot-settings-answer-mode-auto-selected"));
    harness.reveal("copilot-settings-answer-mode-ask");
    harness.click("copilot-settings-answer-mode-ask");
    assert!(!saved.lock().unwrap().auto_answer);
    assert!(harness.has("copilot-settings-answer-mode-ask-selected"));
    harness.click("copilot-settings-answer-mode-auto");
    assert!(saved.lock().unwrap().auto_answer);
    assert!(harness.has("copilot-settings-answer-mode-auto-selected"));
    harness.open_copilot_advanced();
    // What the in-call sheet no longer offers is here.
    for selector in [
        "copilot-settings-brain-0",
        "copilot-settings-effort-0",
        "copilot-settings-rewrite-0",
        "copilot-settings-language-auto",
        "copilot-settings-translate-off",
        "copilot-settings-docs-ask",
    ] {
        assert!(harness.has(selector), "{selector}");
    }
    harness.reveal("copilot-settings-rewrite-1");
    harness.click("copilot-settings-rewrite-1");
    assert_eq!(
        saved.lock().unwrap().rewrite_engine,
        agentdictate_core::RewriteEngine::ClaudeSonnet
    );
    harness.reveal("copilot-settings-language-fr");
    harness.click("copilot-settings-language-fr");
    assert_eq!(saved.lock().unwrap().language, "fr");
}

#[gpui::test]
fn the_meeting_copilot_folds_rarely_changed_settings_until_advanced_opens(cx: &mut TestAppContext) {
    copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    harness.open_copilot_tab();
    // When to answer, the engine and its models, meeting type, how it
    // opens, saving notes, your name, and about you.
    for selector in [
        "copilot-settings-answer-mode-auto",
        "copilot-settings-provider-0",
        "copilot-settings-answer-0",
        "copilot-settings-fast-0",
        "copilot-settings-mode-0",
        "copilot-settings-opens-shortcut",
        "copilot-settings-toggle-3",
        "copilot-settings-name",
        "copilot-settings-save-text",
    ] {
        assert!(harness.has(selector), "{selector}");
    }
    // None of these has been drawn in this window yet.
    for selector in [
        "copilot-settings-toggle-1",
        "copilot-settings-toggle-2",
        "copilot-settings-toggle-5",
        "copilot-settings-toggle-10",
        "copilot-settings-toggle-11",
        "copilot-settings-toggle-12",
        "copilot-settings-toggle-13",
        "copilot-settings-effort-0",
        "copilot-settings-rewrite-0",
        "copilot-settings-language-auto",
        "copilot-settings-translate-off",
        "copilot-settings-calendar",
        "copilot-settings-webhook",
        "copilot-settings-brain-0",
        "copilot-settings-docs-ask",
        "settings-group-copilot-advanced-answers",
    ] {
        assert!(
            !harness.has(selector),
            "{selector} shows before Advanced opens"
        );
    }
    harness.open_copilot_advanced();
    for selector in [
        "settings-group-copilot-advanced-answers",
        "settings-group-copilot-advanced-audio",
        "settings-group-copilot-advanced-privacy",
        "settings-group-copilot-advanced-connections",
        "copilot-settings-toggle-1",
        "copilot-settings-toggle-2",
        "copilot-settings-toggle-5",
        "copilot-settings-toggle-10",
        "copilot-settings-toggle-11",
        "copilot-settings-toggle-12",
        "copilot-settings-toggle-13",
        "copilot-settings-calendar",
        "copilot-settings-webhook",
        "copilot-settings-docs-ask",
    ] {
        assert!(harness.has(selector), "{selector}");
    }
    // Replaced or removed, so never drawn: the old switches, the compact
    // panel, the meeting goal, and the Leadlord fields while it is not used.
    for selector in [
        "copilot-settings-toggle-0",
        "copilot-settings-toggle-4",
        "copilot-settings-toggle-6",
        "copilot-settings-toggle-7",
        "copilot-settings-toggle-8",
        "copilot-settings-toggle-9",
        "copilot-settings-goal",
        "copilot-settings-leadlord-cli",
    ] {
        assert!(!harness.has(selector), "{selector}");
    }
    // The four parts come in order, with Ask your documents last.
    let tops = [
        "settings-group-copilot-advanced-answers",
        "settings-group-copilot-advanced-audio",
        "settings-group-copilot-advanced-privacy",
        "settings-group-copilot-advanced-connections",
        "copilot-settings-docs-ask",
    ]
    .map(|selector| harness.bounds(selector).top());
    assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{tops:?}");
}

#[gpui::test]
fn the_copilot_opens_choice_saves_both_switches(cx: &mut TestAppContext) {
    let saved = copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    let switches = |saved: &Arc<Mutex<agentdictate_core::CopilotSettings>>| {
        let saved = saved.lock().unwrap();
        (saved.auto_start, saved.launch_from_dictation_hotkey)
    };
    harness.open_copilot_tab();
    harness.reveal("copilot-settings-opens-auto");
    harness.click("copilot-settings-opens-auto");
    assert_eq!(switches(&saved), (true, true));
    harness.click("copilot-settings-opens-tray");
    assert_eq!(switches(&saved), (false, false));
    harness.click("copilot-settings-opens-shortcut");
    assert_eq!(switches(&saved), (false, true));
}

#[gpui::test]
fn dont_transcribe_my_side_turns_the_microphone_off(cx: &mut TestAppContext) {
    let saved = copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    harness.open_copilot_advanced();
    harness.reveal("copilot-settings-toggle-13");
    harness.click("copilot-settings-toggle-13");
    assert!(!saved.lock().unwrap().capture_microphone);
    assert!(saved.lock().unwrap().capture_system_audio);
    harness.click("copilot-settings-toggle-13");
    assert!(saved.lock().unwrap().capture_microphone);
}

#[gpui::test]
fn company_knowledge_asks_for_leadlord_setup_only_when_chosen(cx: &mut TestAppContext) {
    let saved = copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    harness.open_copilot_advanced();
    harness.reveal("copilot-settings-brain-1");
    harness.click("copilot-settings-brain-1");
    assert_eq!(
        saved.lock().unwrap().brain_source,
        agentdictate_core::BrainSource::PersonalHq
    );
    assert!(!harness.has("copilot-settings-leadlord-cli"));
    harness.click("copilot-settings-brain-2");
    assert_eq!(
        saved.lock().unwrap().brain_source,
        agentdictate_core::BrainSource::Leadlord
    );
    harness.reveal("copilot-settings-leadlord-token");
    assert!(harness.has("copilot-settings-leadlord-cli"));
    let control = harness.bounds("copilot-settings-leadlord-token-control");
    let position = point(control.left() + px(24.), control.center().y);
    harness.cx.simulate_click(position, Modifiers::none());
    harness.cx.simulate_input("synthetic-company-token");
    harness.cx.run_until_parked();
    harness.click("copilot-settings-save-leadlord-token");
    assert_eq!(
        saved.lock().unwrap().leadlord_bws_access_token,
        "synthetic-company-token"
    );
}

#[gpui::test]
fn company_knowledge_shows_mcp_fields_only_when_chosen(cx: &mut TestAppContext) {
    let saved = copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    harness.open_copilot_advanced();
    harness.reveal("copilot-settings-brain-3");
    assert!(!harness.has("copilot-settings-mcp-command"));
    assert!(!harness.has("copilot-settings-mcp-url"));

    harness.click("copilot-settings-brain-3");
    assert_eq!(
        saved.lock().unwrap().brain_source,
        agentdictate_core::BrainSource::Mcp
    );
    harness.reveal("copilot-settings-mcp-command");
    assert!(harness.has("copilot-settings-mcp-command"));
    assert!(harness.has("copilot-settings-mcp-args"));
    assert!(harness.has("copilot-settings-mcp-search-tool"));
    assert!(harness.has("copilot-settings-mcp-read-tool"));
    assert!(!harness.has("copilot-settings-mcp-url"));
    assert!(!harness.has("copilot-settings-leadlord-cli"));

    let control = harness.bounds("copilot-settings-mcp-command-control");
    let position = point(control.left() + px(24.), control.center().y);
    harness.cx.simulate_click(position, Modifiers::none());
    harness.cx.simulate_input("npx");
    harness.cx.run_until_parked();
    harness.click("copilot-settings-save-mcp-command");
    assert_eq!(saved.lock().unwrap().mcp_brain.command, "npx");

    harness.reveal("copilot-settings-mcp-transport-1");
    harness.click("copilot-settings-mcp-transport-1");
    assert_eq!(
        saved.lock().unwrap().mcp_brain.transport,
        agentdictate_core::McpTransport::Http
    );
    harness.reveal("copilot-settings-mcp-url");
    assert!(harness.has("copilot-settings-mcp-url"));
    assert!(harness.has("copilot-settings-mcp-token"));

    // A fresh window configured for HTTP transport omits Stdio-only inputs.
    let http_settings = agentdictate_core::CopilotSettings {
        brain_source: agentdictate_core::BrainSource::Mcp,
        mcp_brain: agentdictate_core::McpBrainSettings {
            transport: agentdictate_core::McpTransport::Http,
            ..agentdictate_core::McpBrainSettings::default()
        },
        ..agentdictate_core::CopilotSettings::default()
    };
    let _saved_http = copilot_store(http_settings);
    let mut http_harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    http_harness.open_copilot_advanced();
    http_harness.reveal("copilot-settings-mcp-url");
    assert!(http_harness.has("copilot-settings-mcp-url"));
    assert!(http_harness.has("copilot-settings-mcp-token"));
    assert!(!http_harness.has("copilot-settings-mcp-command"));
    assert!(!http_harness.has("copilot-settings-mcp-args"));
}

#[gpui::test]
fn api_keys_are_kept_whichever_engine_answers(cx: &mut TestAppContext) {
    let saved = copilot_store(agentdictate_core::CopilotSettings::default());
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    harness.click("settings-tab-keys");
    for selector in [
        "settings-key-openai-missing",
        "settings-key-anthropic-missing",
        "settings-key-assemblyai-missing",
    ] {
        assert!(harness.has(selector), "{selector}");
    }
    // An Anthropic key can be stored while ChatGPT still answers.
    harness.type_text("settings-key-anthropic-input", "sk-ant-synthetic");
    harness.click("settings-key-anthropic-save");
    {
        let saved = saved.lock().unwrap();
        assert_eq!(saved.anthropic_api_key, "sk-ant-synthetic");
        assert_eq!(
            saved.provider,
            agentdictate_core::CopilotProvider::ChatgptSubscription
        );
    }
    assert!(harness.has("settings-key-anthropic-saved"));
    assert!(harness.has("copilot-settings-feedback"));

    // Switching to the Claude API finds the key already saved, and the
    // other engines' keys stay where they were.
    harness.click("settings-tab-copilot");
    harness.reveal("copilot-settings-provider-1");
    harness.click("copilot-settings-provider-1");
    assert!(harness.has("copilot-settings-engine-key-saved"));
    harness.click("copilot-settings-provider-3");
    assert!(harness.has("copilot-settings-engine-key-missing"));
    assert_eq!(saved.lock().unwrap().anthropic_api_key, "sk-ant-synthetic");
    // Its button goes straight to the keys.
    harness.click("copilot-settings-manage-keys");
    assert!(harness.has("settings-group-keys"));
    assert!(harness.has("settings-key-anthropic-saved"));
}

#[gpui::test]
fn ducking_details_show_only_while_ducking_is_on(cx: &mut TestAppContext) {
    let commands = Arc::new(Mutex::new(Vec::new()));
    let settings = Settings {
        audio_ducking_enabled: false,
        ..Settings::default()
    };
    let model = ShellViewModel::from_snapshot(
        Route::Settings,
        WorkflowSnapshot {
            phase: WorkflowPhase::Ready,
        },
    );
    let mut harness = Harness::open_connected_with(cx, model, settings, true, commands);
    harness.scroll_to("toggle-audio-ducking");
    for selector in [
        "settings-input-ducked-volume",
        "settings-input-ducking-fade-out",
        "settings-input-ducking-fade-in",
    ] {
        assert!(!harness.has(selector), "{selector}");
    }
    harness.click("toggle-audio-ducking");
    harness.bounds("settings-input-ducked-volume");
    harness.bounds("settings-input-ducking-fade-in");
}

#[gpui::test]
fn the_copilots_link_opens_settings_on_its_tab(cx: &mut TestAppContext) {
    copilot_store(agentdictate_core::CopilotSettings::default());
    agentdictate_ui::open_settings_on_copilot();
    let mut harness = Harness::open_connected(cx, Arc::new(Mutex::new(Vec::new())));
    assert!(harness.has("settings-group-copilot"));
    assert!(!harness.has("settings-group-dictation"));
}

#[gpui::test]
fn a_meeting_is_prepared_from_pasted_questions(cx: &mut TestAppContext) {
    let mut prepared = meetings_model(false).workspace;
    prepared.meetings.plan = Some(agentdictate_core::MeetingPlan {
        id: "a".into(),
        title: "Vanta call".into(),
        source: "1. What does it cost?".into(),
        questions: vec![agentdictate_core::PlannedQuestion {
            label: "Cost".into(),
            ask: "What does it cost?".into(),
            needs: vec!["Year 1 total".into()],
            ..agentdictate_core::PlannedQuestion::default()
        }],
        ..agentdictate_core::MeetingPlan::default()
    });
    let empty = meetings_model(false).workspace;
    let actions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&actions);
    test_support::initialize(cx);
    let model = meetings_model(false);
    let shell_slot = Rc::new(RefCell::new(None));
    let window_slot = Rc::clone(&shell_slot);
    let window = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(1_100.), px(900.)),
                ))),
                ..Default::default()
            },
            move |window, cx| {
                let shell = cx.new(|cx| {
                    SettingsShell::connected_with_workspace_actions(
                        model,
                        agentdictate_core::Settings::default(),
                        false,
                        Arc::new(|_| Ok(())),
                        Arc::new(move |action| {
                            let clears = action == WorkspaceAction::ClearMeetingPlan;
                            captured.lock().unwrap().push(action);
                            Ok(if clears {
                                empty.clone()
                            } else {
                                prepared.clone()
                            })
                        }),
                        window,
                        cx,
                    )
                });
                *window_slot.borrow_mut() = Some(shell.clone());
                let frame = cx.new(|_| AgentDictateWindowFrame::new(shell));
                cx.new(|cx| Root::new(frame, window, cx))
            },
        )
        .expect("headless settings window opens")
    });
    let shell = shell_slot.borrow_mut().take().expect("shell is captured");
    let cx = VisualTestContext::from_window(*window.deref(), cx).into_mut();
    cx.run_until_parked();
    let mut harness = Harness { shell, cx };
    harness.click("meeting-plan-new");
    assert!(harness.has("meeting-plan-editor"));
    // Nothing pasted asks for nothing.
    harness.click("meeting-plan-save");
    assert!(actions.lock().unwrap().is_empty());
    assert!(harness.has("meetings-feedback"));
    harness.click("meeting-plan-cancel");
    harness.click("meeting-plan-new");
    harness.cx.simulate_input("1. What does it cost?");
    harness.cx.run_until_parked();
    harness.click("meeting-plan-save");
    assert_eq!(
        actions.lock().unwrap().as_slice(),
        [WorkspaceAction::PrepareMeeting {
            text: "1. What does it cost?".to_owned()
        }]
    );
    assert!(harness.has("meeting-plan"));
    assert!(harness.has("meeting-plan-question-0"));
    harness.click("meeting-plan-clear");
    assert_eq!(
        actions.lock().unwrap().last(),
        Some(&WorkspaceAction::ClearMeetingPlan)
    );
    let plan = harness.shell.read_with(harness.cx, |shell, _| {
        shell.view_model().workspace.meetings.plan.clone()
    });
    assert_eq!(plan, None);
}
