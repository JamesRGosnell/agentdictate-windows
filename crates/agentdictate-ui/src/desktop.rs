use futures::{StreamExt, channel::mpsc};
use gpui::{
    App, Application, Bounds, Hsla, Subscription, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowKind, WindowOptions, point, prelude::*, px, rgb, size,
};
use gpui_component::{Root, TitleBar};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, mpsc::Receiver},
};

use crate::{
    Color, OverlayPresentation, ShellViewModel, ThemeTokens, UiActionError, WorkspaceActionSink,
    WorkspaceViewModel,
};

mod copilot_settings;
mod copilot_view;
mod history_action_lane;
mod history_page;
mod meeting_prep;
mod meetings_page;
mod overlay_view;
mod overview;
mod replacements_page;
mod settings_actions;
mod settings_form;
mod settings_page;
mod settings_shell;
mod shell_chrome;
mod shell_render;
pub(crate) mod single_line;
mod workspace_actions;

use settings_shell::{
    RouteUiState, SettingsCommandState, SettingsEditState, ShellLayoutState, WorkspaceActionState,
};

pub use copilot_settings::{
    CopilotSettingsStore, open_settings_on_copilot, set_copilot_settings_store,
};
pub use copilot_view::{CopilotActionSink, CopilotWindow};
pub use overlay_view::RecordingOverlay;
pub use settings_form::set_available_input_devices;

const SIDEBAR_WIDTH: f32 = 250.0;
const ROUTE_SCROLLBAR_WIDTH: f32 = 16.0;
pub const APPLICATION_ID: &str = "local.agentdictate.AgentDictate";

/// Starts the native GPUI settings window from a daemon snapshot.
pub type CommandSink =
    Arc<dyn Fn(agentdictate_core::ClientCommand) -> Result<(), UiActionError> + Send + Sync>;

/// Starts the settings window with connected workspace actions.
pub fn run_settings_shell_with_workspace_actions(
    model: ShellViewModel,
    settings: agentdictate_core::Settings,
    has_api_key: bool,
    command_sink: CommandSink,
    action_sink: WorkspaceActionSink,
) {
    run_settings_shell_internal(
        model,
        settings,
        has_api_key,
        command_sink,
        Some(action_sink),
        None,
    );
}

/// Starts the settings window with actions and event-driven daemon workspace
/// updates. Existing entrypoints remain available for callers that provide a
/// fixed startup snapshot.
pub fn run_settings_shell_with_workspace_actions_and_updates(
    model: ShellViewModel,
    settings: agentdictate_core::Settings,
    has_api_key: bool,
    command_sink: CommandSink,
    action_sink: WorkspaceActionSink,
    updates: Receiver<WorkspaceViewModel>,
) {
    run_settings_shell_internal(
        model,
        settings,
        has_api_key,
        command_sink,
        Some(action_sink),
        Some(updates),
    );
}

fn run_settings_shell_internal(
    model: ShellViewModel,
    settings: agentdictate_core::Settings,
    has_api_key: bool,
    command_sink: CommandSink,
    action_sink: Option<WorkspaceActionSink>,
    workspace_updates: Option<Receiver<WorkspaceViewModel>>,
) {
    Application::new()
        .with_assets(crate::AgentDictateAssets)
        .run(move |cx: &mut App| {
            crate::theme::initialize_gpui_theme(cx);
            let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
            let shell_slot = Rc::new(RefCell::new(None));
            let window_shell_slot = Rc::clone(&shell_slot);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitleBar::title_bar_options()),
                    window_background: WindowBackgroundAppearance::Opaque,
                    window_decorations: Some(WindowDecorations::Client),
                    app_id: Some(APPLICATION_ID.to_owned()),
                    window_min_size: Some(size(px(720.), px(480.))),
                    ..Default::default()
                },
                move |window, cx| {
                    #[cfg(windows)]
                    window.set_window_title("AgentDictate");
                    let view = cx.new(|cx| {
                        SettingsShell::connected_internal(
                            model,
                            settings,
                            has_api_key,
                            command_sink,
                            action_sink,
                            window,
                            cx,
                        )
                    });
                    *window_shell_slot.borrow_mut() = Some(view.clone());
                    let frame = cx.new(|_| crate::AgentDictateWindowFrame::new(view));
                    cx.new(|cx| Root::new(frame, window, cx))
                },
            )
            .expect("AgentDictate settings window should open");
            if let Some(workspace_updates) = workspace_updates {
                let shell = shell_slot
                    .borrow_mut()
                    .take()
                    .expect("settings shell should exist after its window opens")
                    .downgrade();
                let (sender, mut receiver) = mpsc::unbounded();
                std::thread::Builder::new()
                    .name("agentdictate-workspace-updates".into())
                    .spawn(move || {
                        while let Ok(workspace) = workspace_updates.recv() {
                            if sender.unbounded_send(workspace).is_err() {
                                return;
                            }
                        }
                    })
                    .expect("workspace update bridge should start");
                cx.spawn(async move |cx| {
                    while let Some(workspace) = receiver.next().await {
                        if shell
                            .update(cx, |shell, cx| {
                                shell.apply_workspace_update(workspace, cx);
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                })
                .detach();
            }
            cx.activate(true);
        });
}

/// Runs a focus-neutral X11 overlay. Placement completes before its first
/// animated frame; frame submission is acknowledged separately from creation.
#[doc(hidden)]
#[cfg(windows)]
type OverlayWindowId = usize;
#[cfg(unix)]
type OverlayWindowId = u32;

pub fn run_recording_overlay(
    initial: OverlayPresentation,
    snapshots: Receiver<crate::OverlayInput>,
    on_created: impl FnOnce(OverlayWindowId, f32) + 'static,
    on_frame_submitted: impl FnOnce() + 'static,
) {
    Application::new()
        .with_assets(crate::AgentDictateAssets)
        .run(move |cx: &mut App| {
            crate::theme::initialize_gpui_theme(cx);
            let (sender, mut receiver) = mpsc::unbounded();
            std::thread::Builder::new()
                .name("agentdictate-overlay-events".into())
                .spawn(move || {
                    while let Ok(snapshot) = snapshots.recv() {
                        if sender.unbounded_send(snapshot).is_err() {
                            return;
                        }
                    }
                })
                .expect("overlay event bridge should start");

            let initial_state = initial.state();
            if !initial_state.is_visible() {
                cx.quit();
                return;
            }
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(
                        px(crate::OVERLAY_WIDTH as f32),
                        px(crate::OVERLAY_HEIGHT as f32),
                    ),
                ))),
                titlebar: None,
                focus: false,
                // Windows shows the overlay as it is placed (see below).
                show: !cfg!(windows),
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id: None,
                window_background: WindowBackgroundAppearance::Transparent,
                // PopUp maps to _NET_WM_WINDOW_TYPE_NOTIFICATION on X11. Sharing
                // the main application id also prevents a second app identity.
                app_id: Some(APPLICATION_ID.to_owned()),
                window_min_size: None,
                window_decorations: None,
                tabbing_identifier: None,
            };
            // On Windows, moving the window makes Windows report the move
            // back to GPUI synchronously. While this startup code runs GPUI
            // holds its app state, so it would log "RefCell already borrowed"
            // and drop the move. The overlay therefore opens hidden and is
            // placed, and shown, by a task that runs once startup returns.
            let created = std::cell::Cell::new(None);
            let overlay_window = cx
                .open_window(options, |window, cx| {
                    let handle = HasWindowHandle::window_handle(window)
                        .expect("overlay native window handle should exist");
                    let id = match handle.as_raw() {
                        RawWindowHandle::Xcb(handle) => handle.window.get() as OverlayWindowId,
                        RawWindowHandle::Xlib(handle) => handle.window as OverlayWindowId,
                        #[cfg(windows)]
                        RawWindowHandle::Win32(handle) => handle.hwnd.get() as usize,
                        _ => panic!("unsupported overlay window backend"),
                    };
                    created.set(Some((id, window.scale_factor())));
                    cx.new(|_| {
                        RecordingOverlay::from_presentation(initial)
                            .on_frame_submitted(on_frame_submitted)
                    })
                })
                .expect("recording overlay should open");
            let created = created.take();
            #[cfg(windows)]
            cx.spawn(async move |_| {
                if let Some((id, scale)) = created {
                    on_created(id, scale);
                }
            })
            .detach();
            #[cfg(not(windows))]
            if let Some((id, scale)) = created {
                on_created(id, scale);
            }

            cx.spawn(async move |cx| {
                while let Some(input) = receiver.next().await {
                    match input {
                        crate::OverlayInput::Presentation(presentation) => {
                            if !presentation.state().is_visible() {
                                break;
                            }
                            let _ = overlay_window.update(cx, |overlay, _, cx| {
                                overlay.set_presentation(presentation);
                                cx.notify();
                            });
                        }
                        crate::OverlayInput::Waveform(bins) => {
                            let _ = overlay_window.update(cx, |overlay, _, cx| {
                                overlay.push_waveform(bins);
                                cx.notify();
                            });
                        }
                    }
                }
                // Fade before destroying: an instant destroy of the dark card
                // beside the taskbar reads as a flash at paste time. A
                // dictation restarted within the hold spawns a fresh helper
                // while this one finishes fading — a sub-150ms overlap of a
                // mostly transparent card.
                let _ = overlay_window.update(cx, |overlay, _, cx| {
                    overlay.begin_dismissal(cx.background_executor().now());
                    cx.notify();
                });
                cx.background_executor()
                    .timer(crate::OVERLAY_FADE_HOLD)
                    .await;
                let _ = overlay_window.update(cx, |_, window, _| window.remove_window());
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
}

/// Runs the meeting copilot window until the engine asks it to exit.
///
/// `make_host` receives the native window id and scale factor once the
/// window exists and returns the platform host used for resizing, visibility,
/// and keyboard activation.
pub fn run_copilot_window(
    initial: crate::CopilotViewModel,
    events: Receiver<agentdictate_core::CopilotEvent>,
    actions: CopilotActionSink,
    make_host: impl FnOnce(OverlayWindowId, f32) -> Rc<dyn crate::CopilotWindowHost> + 'static,
) {
    Application::new()
        .with_assets(crate::AgentDictateAssets)
        .run(move |cx: &mut App| {
            crate::theme::initialize_copilot_theme(cx);
            let (sender, mut receiver) = mpsc::unbounded();
            std::thread::Builder::new()
                .name("agentdictate-copilot-events".into())
                .spawn(move || {
                    while let Ok(event) = events.recv() {
                        if sender.unbounded_send(event).is_err() {
                            return;
                        }
                    }
                })
                .expect("copilot event bridge should start");
            let height = crate::COPILOT_TOP_MARGIN
                + crate::COPILOT_BAR_HEIGHT
                + crate::COPILOT_PANEL_GAP
                + crate::COPILOT_PANEL_HEIGHT
                + 14.;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(crate::COPILOT_WIDTH), px(height)),
                ))),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                display_id: None,
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some(APPLICATION_ID.to_owned()),
                window_min_size: None,
                window_decorations: None,
                tabbing_identifier: None,
            };
            let view_slot = Rc::new(RefCell::new(None));
            let window_view_slot = Rc::clone(&view_slot);
            let copilot_window = cx
                .open_window(options, move |window, cx| {
                    let handle = HasWindowHandle::window_handle(window)
                        .expect("copilot native window handle should exist");
                    let id = match handle.as_raw() {
                        RawWindowHandle::Xcb(handle) => handle.window.get() as OverlayWindowId,
                        RawWindowHandle::Xlib(handle) => handle.window as OverlayWindowId,
                        #[cfg(windows)]
                        RawWindowHandle::Win32(handle) => handle.hwnd.get() as usize,
                        _ => panic!("unsupported copilot window backend"),
                    };
                    #[cfg(windows)]
                    window.set_window_title("AgentDictate Copilot");
                    let host = make_host(id, window.scale_factor());
                    let view = cx.new(|cx| CopilotWindow::new(initial, actions, host, window, cx));
                    *window_view_slot.borrow_mut() = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("copilot window should open");
            let view = view_slot
                .borrow_mut()
                .take()
                .expect("copilot view should exist after its window opens");
            cx.spawn(async move |cx| {
                while let Some(event) = receiver.next().await {
                    let exit = matches!(event, agentdictate_core::CopilotEvent::Exit);
                    let _ = copilot_window.update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| view.apply(event, window, cx));
                    });
                    if exit {
                        break;
                    }
                }
                cx.update(|cx| cx.quit())
            })
            .detach();
        });
}

/// GPUI settings shell built from the toolkit-independent presentation model.
///
/// The shell owns navigation interactions while individual routes remain free
/// to supply their own content components as the migration proceeds.
pub struct SettingsShell {
    model: ShellViewModel,
    theme: ThemeTokens,
    settings: SettingsEditState,
    settings_commands: SettingsCommandState,
    workspace_actions: WorkspaceActionState,
    routes: RouteUiState,
    layout: ShellLayoutState,
    copilot: copilot_settings::CopilotSettingsState,
    _subscriptions: Vec<Subscription>,
}

const fn enabled_label(enabled: bool) -> &'static str {
    if enabled { "On" } else { "Off" }
}

fn gpui_color(color: Color) -> Hsla {
    rgb((u32::from(color.red) << 16) | (u32::from(color.green) << 8) | u32::from(color.blue)).into()
}
