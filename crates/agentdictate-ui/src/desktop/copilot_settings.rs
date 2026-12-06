//! The Meeting Copilot and API keys tabs of the main window's Settings, so
//! the copilot can be set up without starting a meeting. The copilot tab
//! shows the settings most people change, with the rest behind a
//! collapsed "Advanced" group. Choices save at once; text saves with any Save
//! button. A running meeting keeps its settings until the next one starts.
//!
//! Every API key lives in the copilot's settings file and is kept whichever
//! engine is chosen, so engines can be swapped without pasting keys again.
//! Dictation borrows the OpenAI key from there.

use std::{cell::RefCell, sync::Arc};

use agentdictate_core::{
    BrainSource, CopilotEffort, CopilotMode, CopilotProvider, CopilotSettings,
    CopilotShortcutConfig, LANGUAGES, McpTransport, ModelChoice, RewriteEngine, join_mcp_args,
    model_pace, split_mcp_args,
};
use gpui::{AppContext, Context, Entity, Window, prelude::*, px};
use gpui_component::{
    Selectable, Sizable,
    button::ButtonVariants,
    h_flex,
    highlighter::HighlightTheme,
    input::{Input, InputState},
    text::{TextView, TextViewStyle},
    v_flex,
};

use crate::action::action_button;
use crate::{CopilotOpens, ThemeTokens};

use super::{
    SettingsShell,
    copilot_view::shortcut_text,
    enabled_label, gpui_color,
    settings_page::{SettingsControlKind, control_slot, setting_label, settings_section},
};

type LoadCopilotSettings = dyn Fn() -> CopilotSettings + Send + Sync;
type SaveCopilotSettings = dyn Fn(&CopilotSettings) -> Result<(), String> + Send + Sync;
type AskDocuments = dyn Fn(&str) -> Result<String, String> + Send + Sync;

/// Reads and writes the copilot's settings file for the main window.
#[derive(Clone)]
pub struct CopilotSettingsStore {
    pub load: Arc<LoadCopilotSettings>,
    pub save: Arc<SaveCopilotSettings>,
    /// Answers a question from the knowledge folder alone, in Markdown.
    pub ask_documents: Arc<AskDocuments>,
}

thread_local! {
    /// Per UI thread, so each window's tests stay independent.
    static STORE: RefCell<Option<CopilotSettingsStore>> = const { RefCell::new(None) };
}

/// Lets the main window edit copilot settings; call on the UI thread before
/// it opens.
pub fn set_copilot_settings_store(store: CopilotSettingsStore) {
    STORE.with(|slot| *slot.borrow_mut() = Some(store));
}

fn store() -> Option<CopilotSettingsStore> {
    STORE.with(|slot| slot.borrow().clone())
}

thread_local! {
    static OPEN_ON_COPILOT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Opens the next Settings on its Meeting Copilot tab, as the copilot's own
/// link to Settings does; call on the UI thread before the window opens.
pub fn open_settings_on_copilot() {
    OPEN_ON_COPILOT.with(|flag| flag.set(true));
}

/// Whether Settings should open on the Meeting Copilot tab; asked once.
pub(super) fn take_open_on_copilot() -> bool {
    OPEN_ON_COPILOT.with(std::cell::Cell::take) && store().is_some()
}

/// A switch: label, detail, whether it is on, and how to flip it.
type Toggle = (&'static str, &'static str, bool, fn(&mut CopilotSettings));

const SAVED: &str = "Saved. Applies when your next meeting starts.";
const KEYS_SAVED: &str = "Keys saved.";

#[derive(Default)]
pub(super) struct CopilotSettingsState {
    settings: Option<CopilotSettings>,
    openai_key: Option<Entity<InputState>>,
    anthropic_key: Option<Entity<InputState>>,
    assemblyai_key: Option<Entity<InputState>>,
    profile: Option<Entity<InputState>>,
    instructions: Option<Entity<InputState>>,
    leadlord_cli: Option<Entity<InputState>>,
    leadlord_token: Option<Entity<InputState>>,
    mcp_command: Option<Entity<InputState>>,
    mcp_args: Option<Entity<InputState>>,
    mcp_url: Option<Entity<InputState>>,
    mcp_token: Option<Entity<InputState>>,
    mcp_search_tool: Option<Entity<InputState>>,
    mcp_read_tool: Option<Entity<InputState>>,
    user_name: Option<Entity<InputState>>,
    calendar: Option<Entity<InputState>>,
    webhook: Option<Entity<InputState>>,
    shortcut_assist: Option<Entity<InputState>>,
    shortcut_toggle: Option<Entity<InputState>>,
    shortcut_ask: Option<Entity<InputState>>,
    shortcut_catch_up: Option<Entity<InputState>>,
    /// A question to try against the knowledge folder.
    docs_question: Option<Entity<InputState>>,
    /// The answer to it, or why there is none, in Markdown.
    docs_answer: Option<String>,
    docs_asking: bool,
    /// Whether the rarely changed settings are shown; closed on each open.
    advanced_open: bool,
    feedback: Option<String>,
}

impl CopilotSettingsState {
    /// Loads the copilot settings when a store was provided.
    pub(super) fn open(window: &mut Window, cx: &mut Context<SettingsShell>) -> Self {
        let Some(store) = store() else {
            return Self::default();
        };
        let settings = (store.load)();
        let openai_key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("sk-\u{2026}")
                .masked(true)
                .default_value(settings.openai_api_key.clone())
        });
        let anthropic_key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("sk-ant-\u{2026}")
                .masked(true)
                .default_value(settings.anthropic_api_key.clone())
        });
        let assemblyai_key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("AssemblyAI key")
                .masked(true)
                .default_value(settings.assemblyai_api_key.clone())
        });
        let profile = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(3)
                .placeholder("Your role, company, product, goals for calls\u{2026}")
                .default_value(settings.profile.clone())
        });
        let instructions = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .rows(2)
                .placeholder("e.g. Keep answers under 50 words. Use metric units.")
                .default_value(settings.custom_instructions.clone())
        });
        let leadlord_cli = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Path to Leadlord's packages/hq-cli/src/index.ts")
                .default_value(settings.leadlord_brain_cli.clone())
        });
        let leadlord_token = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Bitwarden Secrets Manager access token")
                .masked(true)
                .default_value(settings.leadlord_bws_access_token.clone())
        });
        let mcp_command = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. node, npx, uvx, or server path")
                .default_value(settings.mcp_brain.command.clone())
        });
        let mcp_args = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. -y @org/mcp-knowledge")
                .default_value(join_mcp_args(&settings.mcp_brain.args))
        });
        let mcp_url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://\u{2026} or http://127.0.0.1:\u{2026}/mcp")
                .masked(true)
                .default_value(settings.mcp_brain.url.clone())
        });
        let mcp_token = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional bearer token")
                .masked(true)
                .default_value(settings.mcp_brain.bearer_token.clone())
        });
        let mcp_search_tool = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional search tool (blank uses MCP resources)")
                .default_value(settings.mcp_brain.search_tool.clone())
        });
        let mcp_read_tool = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Optional read tool for matched pages")
                .default_value(settings.mcp_brain.read_tool.clone())
        });
        let user_name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Your first name, as people say it")
                .default_value(settings.user_name.clone())
        });
        let calendar = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Private .ics address from Outlook or Google Calendar")
                .masked(true)
                .default_value(settings.calendar_ics.clone())
        });
        let webhook = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://\u{2026}")
                .masked(true)
                .default_value(settings.webhook_url.clone())
        });
        let shortcut_assist = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Default (Ctrl+Enter), e.g. Ctrl+Alt+Enter or off")
                .default_value(settings.shortcuts.assist.clone())
        });
        let shortcut_toggle = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Default (Ctrl+\\), e.g. Ctrl+Alt+\\ or off")
                .default_value(settings.shortcuts.toggle.clone())
        });
        let shortcut_ask = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Default (Ctrl+Shift+Enter) or off")
                .default_value(settings.shortcuts.ask.clone())
        });
        let shortcut_catch_up = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Default (Ctrl+Shift+Backspace) or off")
                .default_value(settings.shortcuts.catch_up.clone())
        });
        let docs_question = cx.new(|cx| {
            InputState::new(window, cx).placeholder("e.g. What does the Team plan cost per seat?")
        });
        Self {
            settings: Some(settings),
            openai_key: Some(openai_key),
            anthropic_key: Some(anthropic_key),
            assemblyai_key: Some(assemblyai_key),
            profile: Some(profile),
            instructions: Some(instructions),
            leadlord_cli: Some(leadlord_cli),
            leadlord_token: Some(leadlord_token),
            mcp_command: Some(mcp_command),
            mcp_args: Some(mcp_args),
            mcp_url: Some(mcp_url),
            mcp_token: Some(mcp_token),
            mcp_search_tool: Some(mcp_search_tool),
            mcp_read_tool: Some(mcp_read_tool),
            user_name: Some(user_name),
            calendar: Some(calendar),
            webhook: Some(webhook),
            shortcut_assist: Some(shortcut_assist),
            shortcut_toggle: Some(shortcut_toggle),
            shortcut_ask: Some(shortcut_ask),
            shortcut_catch_up: Some(shortcut_catch_up),
            docs_question: Some(docs_question),
            docs_answer: None,
            docs_asking: false,
            advanced_open: false,
            feedback: None,
        }
    }

    pub(super) fn model(&self) -> Option<CopilotSectionModel> {
        Some(CopilotSectionModel {
            settings: self.settings.clone()?,
            openai_key: self.openai_key.clone()?,
            anthropic_key: self.anthropic_key.clone()?,
            assemblyai_key: self.assemblyai_key.clone()?,
            profile: self.profile.clone()?,
            instructions: self.instructions.clone()?,
            leadlord_cli: self.leadlord_cli.clone()?,
            leadlord_token: self.leadlord_token.clone()?,
            mcp_command: self.mcp_command.clone()?,
            mcp_args: self.mcp_args.clone()?,
            mcp_url: self.mcp_url.clone()?,
            mcp_token: self.mcp_token.clone()?,
            mcp_search_tool: self.mcp_search_tool.clone()?,
            mcp_read_tool: self.mcp_read_tool.clone()?,
            user_name: self.user_name.clone()?,
            calendar: self.calendar.clone()?,
            webhook: self.webhook.clone()?,
            shortcut_assist: self.shortcut_assist.clone()?,
            shortcut_toggle: self.shortcut_toggle.clone()?,
            shortcut_ask: self.shortcut_ask.clone()?,
            shortcut_catch_up: self.shortcut_catch_up.clone()?,
            docs_question: self.docs_question.clone()?,
            docs_answer: self.docs_answer.clone(),
            docs_asking: self.docs_asking,
            advanced_open: self.advanced_open,
            feedback: self.feedback.clone(),
        })
    }
}

pub(super) struct CopilotSectionModel {
    settings: CopilotSettings,
    openai_key: Entity<InputState>,
    anthropic_key: Entity<InputState>,
    assemblyai_key: Entity<InputState>,
    profile: Entity<InputState>,
    instructions: Entity<InputState>,
    leadlord_cli: Entity<InputState>,
    leadlord_token: Entity<InputState>,
    mcp_command: Entity<InputState>,
    mcp_args: Entity<InputState>,
    mcp_url: Entity<InputState>,
    mcp_token: Entity<InputState>,
    mcp_search_tool: Entity<InputState>,
    mcp_read_tool: Entity<InputState>,
    user_name: Entity<InputState>,
    calendar: Entity<InputState>,
    webhook: Entity<InputState>,
    shortcut_assist: Entity<InputState>,
    shortcut_toggle: Entity<InputState>,
    shortcut_ask: Entity<InputState>,
    shortcut_catch_up: Entity<InputState>,
    docs_question: Entity<InputState>,
    docs_answer: Option<String>,
    docs_asking: bool,
    advanced_open: bool,
    feedback: Option<String>,
}

impl CopilotSectionModel {
    /// What the last instant save did, shown above the page.
    pub(super) fn feedback(&self) -> Option<&str> {
        self.feedback.as_deref()
    }
}

impl SettingsShell {
    /// Applies a choice to the copilot settings and saves it at once.
    fn update_copilot(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut CopilotSettings),
    ) {
        let Some(settings) = self.copilot.settings.as_mut() else {
            return;
        };
        change(settings);
        self.copilot.feedback = Some(save(settings));
        cx.notify();
    }

    /// Saves the API keys tab. Dictation picks up a new OpenAI key on its
    /// next recording, so the model list is refreshed with it now.
    fn save_copilot_keys(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Option<Entity<InputState>>, cx: &Context<Self>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().trim().to_owned())
        };
        let openai = read(&self.copilot.openai_key, cx);
        let anthropic = read(&self.copilot.anthropic_key, cx);
        let assemblyai = read(&self.copilot.assemblyai_key, cx);
        let openai_before = self
            .copilot
            .settings
            .as_ref()
            .map(|settings| settings.openai_api_key.clone());
        self.update_copilot(cx, |settings| {
            if let Some(key) = openai {
                settings.openai_api_key = key;
            }
            if let Some(key) = anthropic {
                settings.anthropic_api_key = key;
            }
            if let Some(key) = assemblyai {
                settings.assemblyai_api_key = key;
            }
        });
        if self.copilot.feedback.as_deref() == Some(SAVED) {
            self.copilot.feedback = Some(KEYS_SAVED.to_owned());
        }
        let openai_after = self
            .copilot
            .settings
            .as_ref()
            .map(|settings| settings.openai_api_key.clone());
        if openai_after != openai_before && openai_after.as_ref().is_some_and(|key| !key.is_empty())
        {
            self.settings_commands.has_api_key = true;
            self.request_model_catalog_refresh();
        }
    }

    /// Saves the copilot's text fields: About you, instructions, and its
    /// connections.
    fn save_copilot_text(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Option<Entity<InputState>>, cx: &Context<Self>| {
            input
                .as_ref()
                .map(|input| input.read(cx).value().trim().to_owned())
        };
        let profile = read(&self.copilot.profile, cx);
        let instructions = read(&self.copilot.instructions, cx);
        let leadlord_cli = read(&self.copilot.leadlord_cli, cx);
        let leadlord_token = read(&self.copilot.leadlord_token, cx);
        let mcp_command = read(&self.copilot.mcp_command, cx);
        let mcp_args = read(&self.copilot.mcp_args, cx);
        let mcp_url = read(&self.copilot.mcp_url, cx);
        let mcp_token = read(&self.copilot.mcp_token, cx);
        let mcp_search_tool = read(&self.copilot.mcp_search_tool, cx);
        let mcp_read_tool = read(&self.copilot.mcp_read_tool, cx);
        let user_name = read(&self.copilot.user_name, cx);
        let calendar = read(&self.copilot.calendar, cx);
        let webhook = read(&self.copilot.webhook, cx);
        let shortcut_assist = read(&self.copilot.shortcut_assist, cx);
        let shortcut_toggle = read(&self.copilot.shortcut_toggle, cx);
        let shortcut_ask = read(&self.copilot.shortcut_ask, cx);
        let shortcut_catch_up = read(&self.copilot.shortcut_catch_up, cx);
        if let Some(current) = self.copilot.settings.as_ref() {
            let candidate_shortcuts = CopilotShortcutConfig {
                assist: shortcut_assist
                    .clone()
                    .unwrap_or_else(|| current.shortcuts.assist.clone()),
                toggle: shortcut_toggle
                    .clone()
                    .unwrap_or_else(|| current.shortcuts.toggle.clone()),
                ask: shortcut_ask
                    .clone()
                    .unwrap_or_else(|| current.shortcuts.ask.clone()),
                catch_up: shortcut_catch_up
                    .clone()
                    .unwrap_or_else(|| current.shortcuts.catch_up.clone()),
            };
            if let Err(error) = candidate_shortcuts.validate() {
                self.copilot.feedback = Some(error);
                cx.notify();
                return;
            }
        }
        self.update_copilot(cx, |settings| {
            if let Some(cli) = leadlord_cli {
                settings.leadlord_brain_cli = cli;
            }
            if let Some(token) = leadlord_token {
                settings.leadlord_bws_access_token = token;
            }
            if let Some(command) = mcp_command {
                settings.mcp_brain.command = command;
            }
            if let Some(args) = mcp_args {
                settings.mcp_brain.args = split_mcp_args(&args);
            }
            if let Some(url) = mcp_url {
                settings.mcp_brain.url = url;
            }
            if let Some(token) = mcp_token {
                settings.mcp_brain.bearer_token = token;
            }
            if let Some(search_tool) = mcp_search_tool {
                settings.mcp_brain.search_tool = search_tool;
            }
            if let Some(read_tool) = mcp_read_tool {
                settings.mcp_brain.read_tool = read_tool;
            }
            if let Some(user_name) = user_name {
                settings.user_name = user_name;
            }
            if let Some(calendar) = calendar {
                settings.calendar_ics = calendar;
            }
            if let Some(webhook) = webhook {
                settings.webhook_url = webhook;
            }
            if let Some(shortcut) = shortcut_assist {
                settings.shortcuts.assist = shortcut;
            }
            if let Some(shortcut) = shortcut_toggle {
                settings.shortcuts.toggle = shortcut;
            }
            if let Some(shortcut) = shortcut_ask {
                settings.shortcuts.ask = shortcut;
            }
            if let Some(shortcut) = shortcut_catch_up {
                settings.shortcuts.catch_up = shortcut;
            }
            if let Some(profile) = profile {
                settings.profile = profile;
            }
            if let Some(instructions) = instructions {
                settings.custom_instructions = instructions;
            }
        });
    }
}

impl SettingsShell {
    /// Tries a question against the knowledge folder, so the user sees what
    /// the copilot would say, and from which document, before a call.
    fn ask_copilot_documents(&mut self, cx: &mut Context<Self>) {
        let Some(store) = store() else {
            return;
        };
        let question = self
            .copilot
            .docs_question
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        if question.is_empty() || self.copilot.docs_asking {
            return;
        }
        self.copilot.docs_asking = true;
        self.copilot.docs_answer = None;
        cx.notify();
        let task = cx.background_spawn(async move { (store.ask_documents)(&question) });
        cx.spawn(async move |shell, cx| {
            let result = task.await;
            if let Some(shell) = shell.upgrade() {
                shell
                    .update(cx, |shell, cx| {
                        shell.copilot.docs_asking = false;
                        shell.copilot.docs_answer = Some(match result {
                            Ok(answer) => answer,
                            Err(error) => format!("Could not answer: {error}"),
                        });
                        cx.notify();
                    })
                    .ok();
            }
        })
        .detach();
    }
}

fn save(settings: &CopilotSettings) -> String {
    match store() {
        Some(store) => match (store.save)(settings) {
            Ok(()) => SAVED.to_owned(),
            Err(error) => format!("Could not save: {error}"),
        },
        None => "Copilot settings are not available here".to_owned(),
    }
}

/// The models offered for a provider, keeping the current pick listed.
fn models(provider: CopilotProvider, current: &str) -> Vec<ModelChoice> {
    let mut models = provider.suggested_models();
    if !current.is_empty() && !models.iter().any(|model| model.id == current) {
        models.insert(0, ModelChoice::new(current, current));
    }
    models
}

/// A model's chip label with its measured pace, like "GPT-6 Luna · Fastest".
fn model_chip_label(model: &ModelChoice) -> String {
    match model_pace(&model.id) {
        Some(pace) => format!("{} \u{00b7} {}", model.label, pace.label()),
        None => model.label.clone(),
    }
}

/// Builds the copilot's settings: the seven things most people change, then
/// everything else behind a collapsed "Advanced" group in four parts.
pub(super) fn section(
    model: CopilotSectionModel,
    theme: ThemeTokens,
    window: &mut Window,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    let CopilotSectionModel {
        settings,
        profile,
        instructions,
        leadlord_cli,
        leadlord_token,
        mcp_command,
        mcp_args,
        mcp_url,
        mcp_token,
        mcp_search_tool,
        mcp_read_tool,
        user_name,
        calendar,
        webhook,
        shortcut_assist,
        shortcut_toggle,
        shortcut_ask,
        shortcut_catch_up,
        docs_question,
        docs_answer,
        docs_asking,
        advanced_open,
        ..
    } = model;
    let provider = settings.provider;
    let engine_key = engine_key_row(&settings, theme, cx);
    let answer_model = settings.answer_model();
    let fast_model = settings.fast_model();

    let provider_chips = CopilotProvider::ALL
        .into_iter()
        .map(|choice| {
            chip(
                format!("copilot-settings-provider-{}", choice as usize),
                choice.label(),
                choice == provider,
                cx,
                move |settings| settings.provider = choice,
            )
        })
        .collect::<Vec<_>>();
    let answer_chips = models(provider, &answer_model)
        .into_iter()
        .enumerate()
        .map(|(index, choice)| {
            let id = choice.id.clone();
            chip(
                format!("copilot-settings-answer-{index}"),
                model_chip_label(&choice),
                choice.id == answer_model,
                cx,
                move |settings| settings.set_answer_model(id.clone()),
            )
        })
        .collect::<Vec<_>>();
    let fast_chips = models(provider, &fast_model)
        .into_iter()
        .enumerate()
        .map(|(index, choice)| {
            let id = choice.id.clone();
            chip(
                format!("copilot-settings-fast-{index}"),
                model_chip_label(&choice),
                choice.id == fast_model,
                cx,
                move |settings| settings.set_fast_model(id.clone()),
            )
        })
        .collect::<Vec<_>>();
    let mode_chips = CopilotMode::ALL
        .into_iter()
        .map(|mode| {
            chip(
                format!("copilot-settings-mode-{}", mode as usize),
                mode.label(),
                mode == settings.mode,
                cx,
                move |settings| settings.mode = mode,
            )
        })
        .collect::<Vec<_>>();
    let opens = CopilotOpens::from_settings(&settings);
    let opens_chips = CopilotOpens::ALL
        .into_iter()
        .map(|choice| {
            chip(
                format!("copilot-settings-opens-{}", choice.slug()),
                choice.label(),
                choice == opens,
                cx,
                move |settings| choice.apply(settings),
            )
        })
        .collect::<Vec<_>>();
    let effort_chips = CopilotEffort::ALL
        .into_iter()
        .map(|effort| {
            chip(
                format!("copilot-settings-effort-{}", effort as usize),
                effort.label(),
                effort == settings.effort,
                cx,
                move |settings| settings.effort = effort,
            )
        })
        .collect::<Vec<_>>();
    let rewrite_chips = RewriteEngine::ALL
        .into_iter()
        .enumerate()
        .map(|(index, engine)| {
            chip(
                format!("copilot-settings-rewrite-{index}"),
                engine.label(),
                engine == settings.rewrite_engine,
                cx,
                move |settings| settings.rewrite_engine = engine,
            )
        })
        .collect::<Vec<_>>();
    let brain_chips = BrainSource::ALL
        .into_iter()
        .enumerate()
        .map(|(index, source)| {
            chip(
                format!("copilot-settings-brain-{index}"),
                source.label(),
                source == settings.brain_source,
                cx,
                move |settings| settings.brain_source = source,
            )
        })
        .collect::<Vec<_>>();
    let mcp_transport_chips = McpTransport::ALL
        .into_iter()
        .enumerate()
        .map(|(index, transport)| {
            chip(
                format!("copilot-settings-mcp-transport-{index}"),
                transport.label(),
                transport == settings.mcp_brain.transport,
                cx,
                move |settings| settings.mcp_brain.transport = transport,
            )
        })
        .collect::<Vec<_>>();
    let spoken = settings.language.trim().to_lowercase();
    let mut language_chips = vec![chip(
        "copilot-settings-language-auto".to_owned(),
        "Automatic",
        spoken.is_empty(),
        cx,
        |settings| settings.language.clear(),
    )];
    language_chips.extend(LANGUAGES.into_iter().map(|(code, name)| {
        chip(
            format!("copilot-settings-language-{code}"),
            name,
            spoken == code,
            cx,
            move |settings| settings.language = code.to_owned(),
        )
    }));
    let translate = settings.translate_to.trim().to_lowercase();
    let mut translate_chips = vec![chip(
        "copilot-settings-translate-off".to_owned(),
        "Off",
        translate.is_empty(),
        cx,
        |settings| settings.translate_to.clear(),
    )];
    translate_chips.extend(LANGUAGES.into_iter().map(|(code, name)| {
        chip(
            format!("copilot-settings-translate-{code}"),
            name,
            translate == code,
            cx,
            move |settings| settings.translate_to = code.to_owned(),
        )
    }));

    // The order fixes each switch's `copilot-settings-toggle-N` selector, so
    // new switches go at the end. Switches no longer offered keep their
    // place, unshown, so the others keep their numbers: answering
    // automatically (0) is "When to answer"; the dictation shortcut (4) and
    // opening when a meeting starts (8) are "Opens"; the microphone (6) is
    // "Don't transcribe my side" (13); system audio (7) is always on; and
    // the compact panel (9) is gone.
    let toggles: [Option<Toggle>; 14] = [
        None,
        Some((
            "Instant answers",
            "A quick draft shows while the full answer is written",
            settings.instant_answers,
            |s| s.instant_answers = !s.instant_answers,
        )),
        Some((
            "Search the web",
            "Full answers can look things up",
            settings.web_search,
            |s| s.web_search = !s.web_search,
        )),
        Some((
            "Save meeting notes",
            "Notes and a follow-up email go to the Meetings page",
            settings.save_notes,
            |s| s.save_notes = !s.save_notes,
        )),
        None,
        Some((
            "Hide from screen sharing",
            "Others never see the copilot when you share your screen",
            settings.hide_from_screen_share,
            |s| s.hide_from_screen_share = !s.hide_from_screen_share,
        )),
        None,
        None,
        None,
        None,
        Some((
            "Live insights",
            "The topic, a checklist, and what you promised; also pauses automatic \
             answers during a presentation or video",
            settings.live_insights,
            |s| s.live_insights = !s.live_insights,
        )),
        Some((
            "Use my screen",
            "Typed questions include a screenshot, without the copilot in it",
            settings.screen_context,
            |s| s.screen_context = !s.screen_context,
        )),
        Some((
            "Remember past meetings",
            "Answers and the pre-call brief use your earlier meetings",
            settings.use_past_meetings,
            |s| s.use_past_meetings = !s.use_past_meetings,
        )),
        Some((
            "Don't transcribe my side",
            "Only the other side is heard; answers no longer see what you said",
            !settings.capture_microphone,
            |s| s.capture_microphone = !s.capture_microphone,
        )),
    ];
    let mut index = 0;
    let [
        _auto_answer,
        instant_answers,
        web_search,
        save_notes,
        _dictation_shortcut,
        hide_from_sharing,
        _microphone,
        _system_audio,
        _auto_start,
        _compact_panel,
        live_insights,
        screen,
        past_meetings,
        mute_my_side,
    ] = toggles.map(|toggle| {
        let row = toggle.map(|toggle| toggle_row(index, toggle, theme, cx));
        index += 1;
        row
    });

    // The one choice that changes the copilot most, first and on its own.
    let ask_keys = shortcut_text(&settings.shortcuts.assist_labels());
    let ask_mode_detail = if ask_keys.is_empty() {
        "Answers only when you click Ask AI. Fastest, since nothing waits for them to stop talking."
            .to_owned()
    } else {
        format!(
            "Answers only when you press {ask_keys} or Ask AI. Fastest, \
             since nothing waits for them to stop talking."
        )
    };
    let answer_mode = settings_section(
        "settings-group-copilot-mode",
        "Meeting Copilot",
        "Answers questions during your calls. Changes apply when your next meeting starts.",
        false,
        theme,
    )
    .child(
        gpui::div()
            .pb_2()
            .text_sm()
            .font_weight(gpui::FontWeight::MEDIUM)
            .child("When to answer"),
    )
    .child(
        h_flex()
            .w_full()
            .flex_wrap()
            .gap_3()
            .child(answer_mode_card(
                "copilot-settings-answer-mode-auto",
                "Automatically",
                "Answers appear by themselves when the other side asks you something.".to_owned(),
                settings.auto_answer,
                true,
                theme,
                cx,
            ))
            .child(answer_mode_card(
                "copilot-settings-answer-mode-ask",
                "When I ask",
                ask_mode_detail,
                !settings.auto_answer,
                false,
                theme,
                cx,
            )),
    );

    let engine = settings_section(
        "settings-group-copilot-engine",
        "Answer engine",
        "Which AI writes the answers, and with which models. Keys are kept under API keys, \
         so you can switch freely.",
        false,
        theme,
    )
    .child(chip_row("Engine", provider.detail(), provider_chips, theme))
    .children(engine_key)
    .child(chip_row(
        "Full answer model",
        "Writes the researched answer",
        answer_chips,
        theme,
    ))
    .child(chip_row(
        "Instant answer model",
        "Writes the quick draft that shows first",
        fast_chips,
        theme,
    ));

    let meetings = settings_section(
        "settings-group-copilot-meetings",
        "Your meetings",
        "What kind of calls, how the copilot opens, and what it keeps.",
        true,
        theme,
    )
    .child(chip_row(
        "Meeting type",
        "Shapes answers, the checklist, and the notes",
        mode_chips,
        theme,
    ))
    .child(chip_row(
        "Opens",
        "When the copilot appears for a call",
        opens_chips,
        theme,
    ))
    .children(save_notes);

    let about = settings_section(
        "settings-group-copilot-about",
        "You",
        "Helps answers speak for you and know your work.",
        true,
        theme,
    )
    .child(input_save_row(
        "copilot-settings-name",
        "Your name",
        "Alerts you when someone says it while you only listen",
        &user_name,
        "copilot-settings-save-name",
        theme,
        cx,
    ))
    .child(text_area_block(
        "About you",
        "Your role, company, and product",
        &profile,
        "copilot-settings-save-text",
        theme,
        cx,
    ));

    let advanced_body = advanced_open.then(|| {
        let asked = docs_answer.map(|answer| {
            let style = TextViewStyle {
                is_dark: true,
                highlight_theme: HighlightTheme::default_dark(),
                ..TextViewStyle::default()
            };
            gpui::div()
                .debug_selector(|| "copilot-settings-docs-answer".to_owned())
                .w_full()
                .text_sm()
                .text_color(gpui_color(theme.text))
                .child(
                    TextView::markdown("copilot-settings-docs-answer-text", answer, window, cx)
                        .style(style)
                        .selectable(true),
                )
        });
        let answers = advanced_group("settings-group-copilot-advanced-answers", "Answers", theme)
            .children(instant_answers)
            .children(web_search)
            .child(chip_row(
                "Thinking time",
                "How long full answers may think",
                effort_chips,
                theme,
            ))
            .child(chip_row(
                "Rewrite engine",
                "Rewrites the line to say when you ask",
                rewrite_chips,
                theme,
            ))
            .child(text_area_block(
                "Custom instructions",
                "Applied to every answer",
                &instructions,
                "copilot-settings-save-instructions",
                theme,
                cx,
            ));
        let audio = advanced_group(
            "settings-group-copilot-advanced-audio",
            "Audio and language",
            theme,
        )
        .child(chip_row(
            "Spoken language",
            "Pick one if names or accents are misheard",
            language_chips,
            theme,
        ))
        .child(chip_row(
            "Translate what they say",
            "Adds a translation under their lines in the transcript",
            translate_chips,
            theme,
        ))
        .children(mute_my_side);
        let privacy = advanced_group(
            "settings-group-copilot-advanced-privacy",
            "Privacy and screen",
            theme,
        )
        .children(hide_from_sharing)
        .children(screen)
        .children(live_insights)
        .children(past_meetings);
        let leadlord = settings.brain_source == BrainSource::Leadlord;
        let mcp = settings.brain_source == BrainSource::Mcp;
        let mcp_stdio = settings.mcp_brain.transport == McpTransport::Stdio;
        let connections = advanced_group(
            "settings-group-copilot-advanced-connections",
            "Connections",
            theme,
        )
        .child(input_save_row(
            "copilot-settings-calendar",
            "Calendar feed",
            "A private .ics address; names the meeting and who attends",
            &calendar,
            "copilot-settings-save-calendar",
            theme,
            cx,
        ))
        .child(input_save_row(
            "copilot-settings-webhook",
            "Send finished meetings to",
            "A webhook for your CRM, Notion, Zapier, or Make",
            &webhook,
            "copilot-settings-save-webhook",
            theme,
            cx,
        ))
        .child(chip_row(
            "Company knowledge",
            "Used alongside your knowledge folder",
            brain_chips,
            theme,
        ))
        .when(leadlord, |group| {
            group
                .child(input_save_row(
                    "copilot-settings-leadlord-cli",
                    "Leadlord brain",
                    "Path to Leadlord's packages/hq-cli/src/index.ts",
                    &leadlord_cli,
                    "copilot-settings-save-leadlord-cli",
                    theme,
                    cx,
                ))
                .child(input_save_row(
                    "copilot-settings-leadlord-token",
                    "Bitwarden access token",
                    "For the Leadlord brain. Stored on this computer.",
                    &leadlord_token,
                    "copilot-settings-save-leadlord-token",
                    theme,
                    cx,
                ))
        })
        .when(mcp, |group| {
            group
                .child(chip_row(
                    "MCP transport",
                    "How AgentDictate connects to your MCP knowledge server",
                    mcp_transport_chips,
                    theme,
                ))
                .when(mcp_stdio, |group| {
                    group
                        .child(input_save_row(
                            "copilot-settings-mcp-command",
                            "MCP command",
                            "Executable name or path (e.g. node, npx, uvx)",
                            &mcp_command,
                            "copilot-settings-save-mcp-command",
                            theme,
                            cx,
                        ))
                        .child(input_save_row(
                            "copilot-settings-mcp-args",
                            "MCP arguments",
                            "Arguments passed to the MCP command",
                            &mcp_args,
                            "copilot-settings-save-mcp-args",
                            theme,
                            cx,
                        ))
                })
                .when(!mcp_stdio, |group| {
                    group
                        .child(input_save_row(
                            "copilot-settings-mcp-url",
                            "MCP endpoint URL",
                            "HTTPS or loopback Streamable HTTP endpoint",
                            &mcp_url,
                            "copilot-settings-save-mcp-url",
                            theme,
                            cx,
                        ))
                        .child(input_save_row(
                            "copilot-settings-mcp-token",
                            "MCP bearer token",
                            "Optional. Stored on this computer.",
                            &mcp_token,
                            "copilot-settings-save-mcp-token",
                            theme,
                            cx,
                        ))
                })
                .child(input_save_row(
                    "copilot-settings-mcp-search-tool",
                    "MCP search tool",
                    "Optional tool name; leave blank to use MCP resources",
                    &mcp_search_tool,
                    "copilot-settings-save-mcp-search-tool",
                    theme,
                    cx,
                ))
                .child(input_save_row(
                    "copilot-settings-mcp-read-tool",
                    "MCP read tool",
                    "Optional tool name to fetch matched pages",
                    &mcp_read_tool,
                    "copilot-settings-save-mcp-read-tool",
                    theme,
                    cx,
                ))
        });
        let documents = v_flex()
            .w_full()
            .gap_2()
            .py_3()
            .child(setting_label(
                "Ask your documents",
                "Try a question and see which document answers it",
                theme,
            ))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        gpui::div()
                            .debug_selector(|| "copilot-settings-docs-question".to_owned())
                            .min_w_0()
                            .flex_1()
                            .child(Input::new(&docs_question).small().w_full()),
                    )
                    .child(
                        action_button("copilot-settings-docs-ask")
                            .debug_selector(|| "copilot-settings-docs-ask".to_owned())
                            .small()
                            .primary()
                            .label(if docs_asking { "Asking\u{2026}" } else { "Ask" })
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.ask_copilot_documents(cx);
                            })),
                    ),
            )
            .when_some(asked, |column, answer| column.child(answer));
        let shortcuts_group =
            advanced_group("copilot-settings-advanced-shortcuts", "Shortcuts", theme)
                .child(input_save_row(
                    "copilot-settings-shortcut-assist",
                    "Ask AI shortcut",
                    "Leave blank for Ctrl+Enter, set another chord, or type off to disable",
                    &shortcut_assist,
                    "copilot-settings-save-shortcut-assist",
                    theme,
                    cx,
                ))
                .child(input_save_row(
                    "copilot-settings-shortcut-toggle",
                    "Show or hide shortcut",
                    "Leave blank for Ctrl+\\, set another chord, or type off to disable",
                    &shortcut_toggle,
                    "copilot-settings-save-shortcut-toggle",
                    theme,
                    cx,
                ))
                .child(input_save_row(
                    "copilot-settings-shortcut-ask",
                    "Type a question shortcut",
                    "Leave blank for Ctrl+Shift+Enter, set another chord, or type off",
                    &shortcut_ask,
                    "copilot-settings-save-shortcut-ask",
                    theme,
                    cx,
                ))
                .child(input_save_row(
                    "copilot-settings-shortcut-catch-up",
                    "Catch me up shortcut",
                    "Leave blank for Ctrl+Shift+Backspace, set another chord, or type off",
                    &shortcut_catch_up,
                    "copilot-settings-save-shortcut-catch-up",
                    theme,
                    cx,
                ));
        v_flex()
            .w_full()
            .gap_4()
            .child(answers)
            .child(audio)
            .child(privacy)
            .child(connections)
            .child(shortcuts_group)
            .child(documents)
    });

    let advanced = v_flex()
        .w_full()
        .debug_selector(|| "settings-group-copilot-advanced".to_owned())
        .child(
            h_flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap_6()
                .pb_3()
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_1()
                        .child(
                            gpui::div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child("Advanced"),
                        )
                        .child(
                            gpui::div()
                                .text_xs()
                                .text_color(gpui_color(theme.text_muted))
                                .child(
                                    "Answers, audio and language, privacy and screen, and \
                                     connections. The defaults suit most people.",
                                ),
                        ),
                )
                .child(
                    action_button("copilot-settings-advanced")
                        .debug_selector(|| "copilot-settings-advanced".to_owned())
                        .small()
                        .label(if advanced_open { "Hide" } else { "Show" })
                        .on_click(cx.listener(|shell, _, _, cx| {
                            shell.copilot.advanced_open = !shell.copilot.advanced_open;
                            cx.notify();
                        })),
                ),
        )
        .children(advanced_body);

    v_flex()
        .w_full()
        .gap_6()
        .debug_selector(|| "settings-group-copilot".to_owned())
        .child(answer_mode)
        .child(engine)
        .child(meetings)
        .child(about)
        .child(advanced)
}

/// The key the chosen engine answers with, if it needs one, and whether it
/// is saved; the keys themselves are edited under API keys.
fn engine_key_row(
    settings: &CopilotSettings,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> Option<gpui::Div> {
    let (detail, saved) = match settings.provider {
        CopilotProvider::AnthropicApi => (
            "Claude API answers with your Anthropic key",
            !settings.anthropic_api_key.trim().is_empty(),
        ),
        CopilotProvider::OpenaiApi => (
            "OpenAI API answers with your OpenAI key",
            !settings.openai_api_key.trim().is_empty(),
        ),
        CopilotProvider::ChatgptSubscription | CopilotProvider::ClaudeCode => return None,
    };
    Some(
        h_flex()
            .debug_selector(|| "copilot-settings-engine-key".to_owned())
            .min_h(px(52.))
            .justify_between()
            .gap_6()
            .border_b_1()
            .border_color(gpui_color(theme.border))
            .py_2()
            .child(setting_label("API key", detail, theme))
            .child(
                h_flex()
                    .flex_none()
                    .gap_3()
                    .child(
                        gpui::div()
                            .debug_selector(move || {
                                if saved {
                                    "copilot-settings-engine-key-saved".to_owned()
                                } else {
                                    "copilot-settings-engine-key-missing".to_owned()
                                }
                            })
                            .text_xs()
                            .text_color(gpui_color(if saved {
                                theme.success
                            } else {
                                theme.danger
                            }))
                            .child(if saved { "Saved" } else { "Not set" }),
                    )
                    .child(
                        action_button("copilot-settings-manage-keys")
                            .debug_selector(|| "copilot-settings-manage-keys".to_owned())
                            .small()
                            .label(if saved { "Manage keys" } else { "Add key" })
                            .on_click(cx.listener(|shell, _, _, cx| {
                                shell.select_settings_tab(
                                    super::settings_page::SettingsTab::Keys,
                                    cx,
                                );
                            })),
                    ),
            ),
    )
}

/// The API keys tab: every key the app can use, kept whichever engine is
/// chosen.
pub(super) fn keys_section(
    model: &CopilotSectionModel,
    dictation_has_openai_key: bool,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    let settings = &model.settings;
    let provider = settings.provider;
    let rows = [
        (
            "openai",
            "OpenAI",
            "Dictation with the OpenAI API source, meeting transcription, and the OpenAI API engine",
            &model.openai_key,
            !settings.openai_api_key.trim().is_empty() || dictation_has_openai_key,
            provider == CopilotProvider::OpenaiApi,
        ),
        (
            "anthropic",
            "Anthropic",
            "The Claude API answer engine",
            &model.anthropic_key,
            !settings.anthropic_api_key.trim().is_empty(),
            provider == CopilotProvider::AnthropicApi,
        ),
        (
            "assemblyai",
            "AssemblyAI",
            "Optional. Transcribes meetings faster than OpenAI",
            &model.assemblyai_key,
            !settings.assemblyai_api_key.trim().is_empty(),
            false,
        ),
    ];
    settings_section(
        "settings-group-keys",
        "API keys",
        "Stored on this computer. Keys stay saved when you switch engines.",
        false,
        theme,
    )
    .children(
        rows.into_iter()
            .map(|(slug, label, detail, input, saved, answers)| {
                key_row(slug, label, detail, input, saved, answers, theme, cx)
            }),
    )
}

/// One key: its masked field, its Save, and whether it is saved.
#[allow(clippy::too_many_arguments)]
fn key_row(
    slug: &'static str,
    label: &'static str,
    detail: &'static str,
    input: &Entity<InputState>,
    saved: bool,
    answers: bool,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    let status = if saved && answers {
        "In use for answers"
    } else if saved {
        "Saved"
    } else {
        "Not set"
    };
    v_flex()
        .debug_selector(move || format!("settings-key-{slug}"))
        .w_full()
        .gap_2()
        .border_b_1()
        .border_color(gpui_color(theme.border))
        .py_3()
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .gap_6()
                .child(setting_label(label, detail, theme))
                .child(
                    gpui::div()
                        .debug_selector(move || {
                            format!(
                                "settings-key-{slug}-{}",
                                if saved { "saved" } else { "missing" }
                            )
                        })
                        .flex_none()
                        .text_xs()
                        .text_color(gpui_color(if saved {
                            theme.success
                        } else {
                            theme.text_muted
                        }))
                        .child(status),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .child(
                    gpui::div()
                        .debug_selector(move || format!("settings-key-{slug}-input"))
                        .min_w_0()
                        .flex_1()
                        .child(Input::new(input).small().w_full()),
                )
                .child(
                    action_button(gpui::ElementId::Name(
                        format!("settings-key-{slug}-save").into(),
                    ))
                    .debug_selector(move || format!("settings-key-{slug}-save"))
                    .small()
                    .primary()
                    .label("Save")
                    .on_click(cx.listener(|shell, _, _, cx| shell.save_copilot_keys(cx))),
                ),
        )
}

/// One labelled part of the "Advanced" group.
fn advanced_group(selector: &'static str, title: &'static str, theme: ThemeTokens) -> gpui::Div {
    v_flex()
        .w_full()
        .debug_selector(move || selector.to_owned())
        .child(
            gpui::div()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui_color(theme.text_muted))
                .child(title),
        )
}

/// One of the two "When to answer" choices: a large card with a radio mark,
/// outlined in the accent colour while chosen. The chosen card's mark is
/// `{selector}-selected`.
fn answer_mode_card(
    selector: &'static str,
    title: &'static str,
    detail: String,
    selected: bool,
    automatic: bool,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> gpui::Stateful<gpui::Div> {
    let mark = gpui::div()
        .mt(px(2.))
        .size(px(16.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(gpui_color(if selected {
            theme.accent
        } else {
            theme.text_muted
        }))
        .when(selected, |mark| {
            mark.child(
                gpui::div()
                    .debug_selector(move || format!("{selector}-selected"))
                    .size(px(8.))
                    .rounded_full()
                    .bg(gpui_color(theme.accent)),
            )
        });
    h_flex()
        .id(selector)
        .debug_selector(move || selector.to_owned())
        .min_w(px(240.))
        .flex_1()
        .items_start()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_2()
        .border_color(gpui_color(if selected {
            theme.accent
        } else {
            theme.border
        }))
        .bg(gpui_color(if selected {
            theme.surface_hovered
        } else {
            theme.surface
        }))
        .cursor_pointer()
        .hover(|card| card.bg(gpui_color(theme.surface_hovered)))
        .child(mark)
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap_1()
                .child(
                    gpui::div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    gpui::div()
                        .text_xs()
                        .text_color(gpui_color(theme.text_muted))
                        .child(detail),
                ),
        )
        .on_click(cx.listener(move |shell, _, _, cx| {
            shell.update_copilot(cx, |settings| settings.auto_answer = automatic);
        }))
}

/// A switch row, laid out like the page's other switches.
fn toggle_row(
    index: usize,
    (label, detail, enabled, toggle): Toggle,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    h_flex()
        .min_h(px(52.))
        .justify_between()
        .gap_6()
        .border_b_1()
        .border_color(gpui_color(theme.border))
        .py_2()
        .child(setting_label(label, detail, theme))
        .child(
            action_button(("copilot-settings-toggle", index))
                .debug_selector(move || format!("copilot-settings-toggle-{index}"))
                .small()
                .selected(enabled)
                .label(enabled_label(enabled))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.update_copilot(cx, toggle);
                })),
        )
}

/// A one-line field with its own Save, laid out like the page's API key row.
fn input_save_row(
    selector: &'static str,
    label: &'static str,
    detail: &'static str,
    input: &Entity<InputState>,
    save: &'static str,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    h_flex()
        .debug_selector(move || selector.to_owned())
        .min_h(px(54.))
        .items_start()
        .flex_wrap()
        .justify_between()
        .gap_6()
        .border_b_1()
        .border_color(gpui_color(theme.border))
        .py_2()
        .child(setting_label(label, detail, theme))
        .child(
            control_slot(selector, SettingsControlKind::Credential)
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    gpui::div()
                        .min_w_0()
                        .flex_1()
                        .child(Input::new(input).small()),
                )
                .child(save_button(save, cx)),
        )
}

/// A multi-line field across the page width, with its Save underneath.
fn text_area_block(
    label: &'static str,
    detail: &'static str,
    input: &Entity<InputState>,
    save: &'static str,
    theme: ThemeTokens,
    cx: &mut Context<SettingsShell>,
) -> gpui::Div {
    v_flex()
        .w_full()
        .gap_2()
        .border_b_1()
        .border_color(gpui_color(theme.border))
        .py_3()
        .child(setting_label(label, detail, theme))
        .child(Input::new(input).small().w_full())
        .child(h_flex().justify_end().child(save_button(save, cx)))
}

fn chip_row(
    label: &'static str,
    detail: &'static str,
    chips: impl IntoIterator<Item = gpui_component::button::Button>,
    theme: ThemeTokens,
) -> gpui::Div {
    v_flex()
        .w_full()
        .gap_2()
        .border_b_1()
        .border_color(gpui_color(theme.border))
        .py_3()
        .child(setting_label(label, detail, theme))
        .child(h_flex().flex_wrap().gap_2().children(chips))
}

fn chip(
    id: String,
    label: impl Into<gpui::SharedString>,
    selected: bool,
    cx: &mut Context<SettingsShell>,
    change: impl Fn(&mut CopilotSettings) + Clone + 'static,
) -> gpui_component::button::Button {
    let selector = id.clone();
    action_button(gpui::ElementId::Name(id.into()))
        .debug_selector(move || selector.clone())
        .small()
        .selected(selected)
        .label(label.into())
        .on_click(cx.listener(move |shell, _, _, cx| {
            let change = change.clone();
            shell.update_copilot(cx, move |settings| change(settings));
        }))
}

/// Every Save stores all of the copilot's text fields at once.
fn save_button(
    selector: &'static str,
    cx: &mut Context<SettingsShell>,
) -> gpui_component::button::Button {
    action_button(selector)
        .debug_selector(move || selector.to_owned())
        .small()
        .primary()
        .label("Save")
        .on_click(cx.listener(|shell, _, _, cx| shell.save_copilot_text(cx)))
}
