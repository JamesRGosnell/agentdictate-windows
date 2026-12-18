#![cfg_attr(windows, windows_subsystem = "windows")]
use std::sync::Arc;

use agentdictate_app::{
    AppPaths, WorkspaceClient, WorkspaceError, bootstrap_daemon_service, init_file_logging,
};
use agentdictate_core::{ClientCommand, ServerMessageKind};
use agentdictate_runtime::IpcClient;
use agentdictate_ui::{
    Route, ShellViewModel, UiActionError, run_settings_shell_with_workspace_actions,
    run_settings_shell_with_workspace_actions_and_updates,
};

fn main() {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(u32::MAX);
        let id: Vec<u16> = "local.agentdictate.AgentDictate"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(id.as_ptr());
    }
    if let Err(error) = run() {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::{
                System::Console::GetConsoleWindow, UI::WindowsAndMessaging::*,
            };
            if GetConsoleWindow().is_null()
                && (std::env::args().len() == 1
                    || matches!(
                        std::env::args().nth(1).as_deref(),
                        Some("login" | "--route")
                    ))
            {
                let message: Vec<u16> =
                    format!("{error:#}").encode_utf16().chain(Some(0)).collect();
                let title: Vec<u16> = "AgentDictate".encode_utf16().chain(Some(0)).collect();
                MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let paths = AppPaths::from_environment()?;
    let args: Vec<_> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if args.as_slice() == ["login"] {
        return agentdictate_app::sign_in_with_chatgpt();
    }
    #[cfg(windows)]
    if args.first().map(String::as_str) == Some("copilot") {
        return match args.get(1).map(String::as_str) {
            None => agentdictate_app::launch_copilot().map_err(Into::into),
            Some("--brain-check") => agentdictate_app::check_copilot_brain(),
            Some("--check") => {
                let latency = args.iter().any(|arg| arg == "--latency");
                let speech = args
                    .iter()
                    .skip(2)
                    .find(|arg| !arg.starts_with("--"))
                    .map(std::path::PathBuf::from);
                let failures = agentdictate_app::run_copilot_check(speech.as_deref(), latency)?;
                anyhow::ensure!(failures == 0, "{failures} copilot check(s) failed");
                Ok(())
            }
            Some("--replay") => {
                let call = args
                    .iter()
                    .skip(2)
                    .find(|arg| !arg.starts_with("--"))
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "usage: copilot --replay <call.wav> [--upload] [--instant=<model>]"
                        )
                    })?;
                let upload = args.iter().any(|arg| arg == "--upload");
                let instant = args.iter().find_map(|arg| arg.strip_prefix("--instant="));
                let problems = agentdictate_app::run_copilot_replay(
                    std::path::Path::new(call),
                    upload,
                    instant,
                )?;
                anyhow::ensure!(problems == 0, "{problems} replay problem(s)");
                Ok(())
            }
            Some("--score") => {
                let recording = args
                    .iter()
                    .skip(2)
                    .find(|arg| !arg.starts_with("--"))
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "usage: copilot --score <recording> [--me=<speaker>] [--minutes=<n>] [--from=<minute>] [--documents=<folder>]"
                        )
                    })?;
                let value = |name: &str| args.iter().find_map(|arg| arg.strip_prefix(name));
                let problems = agentdictate_app::run_copilot_score(
                    std::path::Path::new(recording),
                    value("--me="),
                    value("--minutes=").and_then(|minutes| minutes.parse().ok()),
                    value("--from=")
                        .and_then(|from| from.parse().ok())
                        .unwrap_or(0.0),
                    value("--documents=").map(std::path::Path::new),
                )?;
                anyhow::ensure!(problems == 0, "{problems} problem(s) while scoring");
                Ok(())
            }
            Some("--echo-test") => {
                let speech = args.get(2).ok_or_else(|| {
                    anyhow::anyhow!("usage: agentdictate copilot --echo-test speech.wav")
                })?;
                let failures =
                    agentdictate_app::run_copilot_echo_test(std::path::Path::new(speech))?;
                anyhow::ensure!(failures == 0, "{failures} echo check(s) failed");
                Ok(())
            }
            Some("--voices") => {
                let paths: Vec<std::path::PathBuf> =
                    args.iter().skip(2).map(std::path::PathBuf::from).collect();
                anyhow::ensure!(
                    !paths.is_empty(),
                    "usage: agentdictate copilot --voices recording.wav..."
                );
                agentdictate_app::run_copilot_voices(&paths)?;
                Ok(())
            }
            Some("--names") => {
                let failures = agentdictate_app::run_copilot_names()?;
                anyhow::ensure!(failures == 0, "{failures} naming check(s) failed");
                Ok(())
            }
            Some("--rewrites") => {
                let failures =
                    agentdictate_app::run_copilot_rewrites(args.get(2).map(String::as_str))?;
                anyhow::ensure!(failures == 0, "{failures} rewrite check(s) failed");
                Ok(())
            }
            Some("--bakeoff") => {
                let rest = args.get(2..).unwrap_or_default();
                let (rounds, models) = match rest.first().and_then(|arg| arg.parse().ok()) {
                    Some(rounds) => (rounds, &rest[1..]),
                    None => (2, rest),
                };
                let failures = agentdictate_app::run_copilot_bakeoff(rounds, models)?;
                anyhow::ensure!(failures == 0, "{failures} bake-off check(s) failed");
                Ok(())
            }
            Some(flag @ ("--questions" | "--answers")) => {
                let fresh = args.iter().any(|arg| arg == "--fresh");
                let samples = args
                    .iter()
                    .find_map(|arg| arg.strip_prefix("--samples="))
                    .and_then(|count| count.parse().ok())
                    .unwrap_or(1);
                let files: Vec<std::path::PathBuf> = args
                    .iter()
                    .skip(2)
                    .filter(|arg| !arg.starts_with("--"))
                    .map(std::path::PathBuf::from)
                    .collect();
                let failures = if flag == "--answers" {
                    agentdictate_app::run_copilot_answers(&files, fresh, samples)?
                } else {
                    // `--model` asks the model even where a decision
                    // service would judge.
                    let ask_model = args.iter().any(|arg| arg == "--model");
                    agentdictate_app::run_copilot_questions(&files, fresh, samples, ask_model)?
                };
                anyhow::ensure!(failures == 0, "{failures} model call(s) failed");
                Ok(())
            }
            Some("--bakeoff-notes") => {
                let failures =
                    agentdictate_app::run_copilot_notes_bakeoff(args.get(2..).unwrap_or_default())?;
                anyhow::ensure!(failures == 0, "{failures} notes check(s) failed");
                Ok(())
            }
            Some("--primer") => {
                let failures =
                    agentdictate_app::run_copilot_primer(args.get(2).map(String::as_str))?;
                anyhow::ensure!(failures == 0, "{failures} primer check(s) failed");
                Ok(())
            }
            Some("--window") => {
                let image = args.get(2).map(std::path::PathBuf::from);
                let failures = agentdictate_app::run_copilot_window(image.as_deref())?;
                anyhow::ensure!(failures == 0, "the meeting window could not be read");
                Ok(())
            }
            Some("--hints") => {
                let value = |name: &str| args.iter().find_map(|arg| arg.strip_prefix(name));
                let call = args[2..]
                    .iter()
                    .find(|arg| !arg.starts_with("--"))
                    .map(std::path::Path::new)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "usage: agentdictate copilot --hints <meeting.md | call.txt> [--model=<id>] [--limit=<n>] [--no-brain]"
                        )
                    })?;
                let limit = value("--limit=")
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| anyhow::anyhow!("--limit takes a number of lines"))?;
                let unreadable = agentdictate_app::run_copilot_hints(
                    call,
                    value("--model="),
                    limit,
                    !args.iter().any(|arg| arg == "--no-brain"),
                )?;
                if unreadable > 0 {
                    anyhow::bail!("{unreadable} replies were neither a hint nor NONE");
                }
                Ok(())
            }
            Some("--plan") => {
                // A subscription in place of the saved engine, to try this
                // without spending an API key.
                let engine = args.iter().find_map(|arg| arg.strip_prefix("--engine="));
                let mut files = args[2..]
                    .iter()
                    .filter(|arg| !arg.starts_with("--"))
                    .map(std::path::Path::new);
                let prep = files.next().ok_or_else(|| {
                    anyhow::anyhow!(
                        "usage: agentdictate copilot --plan <prep.txt> [call.txt] [--engine=claude:sonnet]"
                    )
                })?;
                let failures = agentdictate_app::run_copilot_plan(prep, files.next(), engine)?;
                if failures > 0 {
                    anyhow::bail!("{failures} replies could not be read");
                }
                Ok(())
            }
            Some("--drill") => {
                let stress = args.iter().any(|arg| arg == "--stress");
                let persona = args
                    .iter()
                    .find_map(|arg| arg.strip_prefix("--persona="))
                    .or_else(|| {
                        args.iter()
                            .skip(2)
                            .find(|arg| !arg.starts_with("--"))
                            .map(String::as_str)
                    });
                let failures = agentdictate_app::run_copilot_drill(persona, stress)?;
                anyhow::ensure!(failures == 0, "{failures} drill check(s) had warnings");
                Ok(())
            }
            Some(other) => anyhow::bail!("unknown copilot option: {other}"),
        };
    }
    // `--route meetings` opens the settings window on a page, as the tray's
    // Meeting notes item does; `--route copilot-settings` opens Settings on
    // its Meeting Copilot tab, as the copilot's link does; and `--route
    // meetings --meeting <notes file>` opens one meeting, as the copilot does
    // when a meeting ends.
    let mut route = Route::Overview;
    let mut meeting = None;
    let args = match args.as_slice() {
        [flag, slug, meeting_flag, id] if flag == "--route" && meeting_flag == "--meeting" => {
            route = slug.parse().map_err(anyhow::Error::msg)?;
            meeting = Some(id.clone());
            Vec::new()
        }
        [flag, slug] if flag == "--route" && slug == "copilot-settings" => {
            route = Route::Settings;
            agentdictate_ui::open_settings_on_copilot();
            Vec::new()
        }
        [flag, slug] if flag == "--route" => {
            route = slug.parse().map_err(anyhow::Error::msg)?;
            Vec::new()
        }
        _ => args,
    };
    #[cfg(windows)]
    if args.as_slice() == ["restart"] {
        let _log_guard = init_file_logging(&paths.logs, "agentdictate.log")?;
        let daemon = std::env::current_exe()?.with_file_name("agentdictated.exe");
        return agentdictate_app::restart_daemon_service(
            &paths.runtime,
            &paths.daemon_service_file,
            &daemon,
        );
    }
    if !args.is_empty() {
        let command = match args.as_slice() {
            [command] if command == "quit" => ClientCommand::quit(1),
            [command] if command == "status" => ClientCommand::get_snapshot(1),
            [command] if command == "stop" => ClientCommand::stop_recording(1),
            [command] if command == "cancel" => ClientCommand::cancel(1),
            [command] if command == "start" => ClientCommand::start_recording(1),
            [command, flag, mode] if command == "start" && flag == "--mode" => {
                ClientCommand::start_recording_in_mode(1, mode.parse().map_err(anyhow::Error::msg)?)
            }
            _ => {
                #[cfg(windows)]
                anyhow::bail!(
                    "Usage: agentdictate [start [--mode dictate|literal] | stop | cancel | status | restart | quit | login | copilot | --route <page>]"
                );
                #[cfg(not(windows))]
                anyhow::bail!(
                    "Usage: agentdictate [start [--mode dictate|literal] | stop | cancel | status | quit | --route <page>]"
                );
            }
        };
        let (mut client, _) = IpcClient::connect(&paths.runtime)?;
        let response = client.send(command)?;
        if args[0] == "status" {
            println!("{}", serde_json::to_string(&response)?);
        }
        if let ServerMessageKind::CommandRejected { error, .. } = response.kind {
            anyhow::bail!(error);
        }
        return Ok(());
    }
    let _log_guard = init_file_logging(&paths.logs, "agentdictate.log")?;
    tracing::info!("native settings window starting");
    #[cfg(windows)]
    {
        if let Err(error) = agentdictate_app::install_copilot_settings_store() {
            tracing::warn!(%error, "copilot settings are unavailable in Settings");
        }
        agentdictate_ui::set_available_input_devices(agentdictate_app::available_input_devices());
    }
    let (mut bootstrap_client, initial) = connect_or_start_daemon(&paths)?;
    let workspace = bootstrap_client.send(ClientCommand::get_workspace(1))?;
    // UI actions use short-lived sessions so a closed settings window cannot
    // retain an unnecessary daemon connection.
    drop(bootstrap_client);
    let ServerMessageKind::Snapshot {
        snapshot, settings, ..
    } = initial.kind
    else {
        anyhow::bail!("AgentDictate daemon rejected its initial snapshot request")
    };
    let settings = *settings;
    let ServerMessageKind::Workspace { workspace, .. } = workspace.kind else {
        anyhow::bail!("AgentDictate daemon did not provide workspace data")
    };
    let runtime = paths.runtime.clone();
    let workspace_client = Arc::new(
        WorkspaceClient::new(runtime.clone(), *workspace)
            .with_meetings_dir(paths.meetings_dir())
            .with_copilot(paths.clone()),
    );
    if let Some(id) = meeting
        && let Err(error) =
            workspace_client.perform(agentdictate_ui::WorkspaceAction::OpenMeeting { id })
    {
        // The list still shows it, newest first.
        tracing::warn!(%error, "the finished meeting could not be opened");
    }
    let mut workspace_model = workspace_client.view_model()?;
    let workspace_updates = match workspace_client
        .watch_with_catalog(&paths.database_file, paths.model_catalog_cache_file())
    {
        Ok(updates) => {
            // The watcher is registered before this refresh. A database write
            // racing with window startup is therefore either observed by the
            // refresh or queued by inotify, rather than being silently lost.
            match workspace_client.refresh() {
                Ok(refreshed) => workspace_model = refreshed,
                Err(error) => tracing::warn!(%error, "initial live workspace refresh failed"),
            }
            Some(updates)
        }
        Err(error) => {
            tracing::warn!(%error, "live workspace updates are unavailable");
            None
        }
    };
    let workspace_action_sink = {
        let workspace_client = Arc::clone(&workspace_client);
        Arc::new(move |action| {
            workspace_client
                .perform(action)
                .map_err(|error| -> UiActionError { Box::new(error) })
        })
    };
    let command_sink = Arc::new(move |command| -> Result<(), UiActionError> {
        let (mut client, _) = IpcClient::connect(&runtime)
            .map_err(|error| -> UiActionError { Box::new(WorkspaceError::from(error)) })?;
        let response = client
            .send(command)
            .map_err(|error| -> UiActionError { Box::new(WorkspaceError::from(error)) })?;
        match response.kind {
            ServerMessageKind::CommandRejected { error, .. } => {
                Err(Box::new(WorkspaceError::CommandRejected { message: error }))
            }
            ServerMessageKind::Snapshot { .. }
            | ServerMessageKind::Workspace { .. }
            | ServerMessageKind::HistoryPage { .. } => Ok(()),
        }
    });
    let model = ShellViewModel::from_app_snapshot(route, snapshot).with_workspace(workspace_model);
    match workspace_updates {
        Some(updates) => run_settings_shell_with_workspace_actions_and_updates(
            model,
            settings.values,
            settings.has_api_key,
            command_sink,
            workspace_action_sink,
            updates,
        ),
        None => run_settings_shell_with_workspace_actions(
            model,
            settings.values,
            settings.has_api_key,
            command_sink,
            workspace_action_sink,
        ),
    }
    Ok(())
}

fn connect_or_start_daemon(
    paths: &AppPaths,
) -> anyhow::Result<(IpcClient, agentdictate_core::ServerMessage)> {
    let daemon = std::env::current_exe()?.with_file_name(if cfg!(windows) {
        "agentdictated.exe"
    } else {
        "agentdictated"
    });
    bootstrap_daemon_service(&paths.runtime, &paths.daemon_service_file, &daemon)?;
    IpcClient::connect(&paths.runtime).map_err(Into::into)
}
