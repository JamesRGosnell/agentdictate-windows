use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::CopilotMode;

/// Where copilot answers come from. Every provider streams text; web search
/// and screen context are honored where the provider supports them.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum CopilotProvider {
    /// The ChatGPT account already signed in for subscription dictation.
    #[default]
    ChatgptSubscription,
    /// Anthropic Messages API with an API key.
    AnthropicApi,
    /// The locally installed Claude Code CLI and its Claude subscription.
    ClaudeCode,
    /// OpenAI Responses API with an API key.
    OpenaiApi,
}

impl CopilotProvider {
    pub const ALL: [Self; 4] = [
        Self::ChatgptSubscription,
        Self::AnthropicApi,
        Self::ClaudeCode,
        Self::OpenaiApi,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ChatgptSubscription => "ChatGPT",
            Self::AnthropicApi => "Claude API",
            Self::ClaudeCode => "Claude Code",
            Self::OpenaiApi => "OpenAI API",
        }
    }

    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            Self::ChatgptSubscription => "Uses your ChatGPT sign-in. No API key needed.",
            Self::AnthropicApi => "Fastest Claude route. Needs an Anthropic API key.",
            Self::ClaudeCode => "Uses your Claude subscription through the claude CLI.",
            Self::OpenaiApi => "Uses an OpenAI API key.",
        }
    }

    /// Model used for answers when the user has not chosen one.
    #[must_use]
    pub const fn default_answer_model(self) -> &'static str {
        match self {
            Self::ChatgptSubscription => "gpt-6-sol",
            Self::AnthropicApi => "claude-sonnet-5-5",
            Self::ClaudeCode => "opus",
            Self::OpenaiApi => "gpt-6.1-sol",
        }
    }

    /// The provider's quickest model. It always judges turns and writes
    /// insights, whatever model the user picks for drafts, because those must
    /// keep pace with the call.
    #[must_use]
    pub const fn default_fast_model(self) -> &'static str {
        match self {
            Self::ChatgptSubscription => "gpt-6-luna",
            Self::AnthropicApi => "claude-haiku-5-5",
            Self::ClaudeCode => "haiku",
            Self::OpenaiApi => "gpt-6-luna",
        }
    }

    /// Default model for instant drafts: the most knowledgeable model that
    /// still answers in about a second. Measured on ChatGPT, GPT-6 Sol starts
    /// as fast as GPT-6 Luna (about 1.2 s without web search) and knows more;
    /// on Claude API, Sonnet 5.5 skips upfront thinking and sounds far sharper
    /// and more natural than Haiku.
    #[must_use]
    pub const fn default_instant_model(self) -> &'static str {
        match self {
            Self::ChatgptSubscription | Self::OpenaiApi => "gpt-6-sol",
            Self::AnthropicApi => "claude-sonnet-5-5",
            _ => self.default_fast_model(),
        }
    }

    /// Built-in model suggestions; the ChatGPT route replaces these with the
    /// live account catalog when it is available.
    #[must_use]
    pub fn suggested_models(self) -> Vec<ModelChoice> {
        let pairs: &[(&str, &str)] = match self {
            Self::ChatgptSubscription => &[
                ("gpt-6-sol", "GPT-6 Sol"),
                ("gpt-6.1-sol", "GPT-6.1 Sol"),
                ("gpt-6-astra", "GPT-6 Astra"),
                ("gpt-6-luna", "GPT-6 Luna"),
                ("gpt-5.6-sol", "GPT-5.6 Sol"),
                ("gpt-5.6-terra", "GPT-5.6 Terra"),
                ("gpt-5.6-luna", "GPT-5.6 Luna"),
            ],
            Self::AnthropicApi => &[
                ("claude-opus-5-5", "Claude Opus 5.5"),
                ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
                ("claude-haiku-5-5", "Claude Haiku 5.5"),
                ("claude-fable-5-2", "Claude Fable 5.2"),
            ],
            Self::ClaudeCode => &[
                ("opus", "Opus (latest)"),
                ("sonnet", "Sonnet (latest)"),
                ("haiku", "Haiku (latest)"),
                ("fable", "Fable (latest)"),
            ],
            Self::OpenaiApi => &[
                ("gpt-6.1-sol", "GPT-6.1 Sol"),
                ("gpt-6-sol", "GPT-6 Sol"),
                ("gpt-6.1-terra", "GPT-6.1 Terra"),
                ("gpt-6-astra", "GPT-6 Astra"),
                ("gpt-6-luna", "GPT-6 Luna"),
                ("gpt-5.5", "GPT-5.5"),
            ],
        };
        pairs
            .iter()
            .map(|(id, label)| ModelChoice::new(*id, *label))
            .collect()
    }

    #[must_use]
    pub const fn supports_screen(self) -> bool {
        true
    }
}

/// How quickly a model starts answering in the copilot, measured as the
/// first words of an instant draft (no web search).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPace {
    /// Under a second; smaller models with less world knowledge.
    Fastest,
    /// About a second; larger models, the best instant drafts.
    Fast,
    /// Several seconds.
    Slower,
}

impl ModelPace {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fastest => "Fastest",
            Self::Fast => "Fast",
            Self::Slower => "Slower",
        }
    }
}

/// The pace of a known model; `None` for models not yet measured.
#[must_use]
pub fn model_pace(id: &str) -> Option<ModelPace> {
    let id = id.trim().to_ascii_lowercase();
    match id.as_str() {
        "gpt-6-luna" | "gpt-5.6-luna" | "gpt-5.4-mini" | "haiku" | "claude-haiku-5-5" => {
            Some(ModelPace::Fastest)
        }
        "gpt-6-sol" | "gpt-5.6-sol" | "gpt-5.6-terra" | "sonnet" | "claude-sonnet-5-5" => {
            Some(ModelPace::Fast)
        }
        "gpt-6.1-sol" | "gpt-6-astra" | "opus" | "claude-opus-5-5" => Some(ModelPace::Slower),
        _ => None,
    }
}

/// A selectable model with a human label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub id: String,
    pub label: String,
}

impl ModelChoice {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

/// How much reasoning an answer may spend before speaking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopilotEffort {
    #[default]
    Low,
    Medium,
    High,
    /// No reasoning before the first word. For instant drafts; not offered
    /// as a setting. Listed last so the offered efforts keep their numbers.
    None,
    /// The least reasoning a model allows short of none. Not offered as a
    /// setting.
    Minimal,
}

impl CopilotEffort {
    /// The efforts offered for researched answers.
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None | Self::Minimal => "Instant",
            Self::Low => "Fast",
            Self::Medium => "Balanced",
            Self::High => "Deep",
        }
    }

    /// This effort for services whose least is low.
    #[must_use]
    pub const fn at_least_low(self) -> Self {
        match self {
            Self::None | Self::Minimal => Self::Low,
            other => other,
        }
    }

    /// The effort a name such as "minimal" stands for.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        [
            Self::None,
            Self::Minimal,
            Self::Low,
            Self::Medium,
            Self::High,
        ]
        .into_iter()
        .find(|effort| effort.as_str().eq_ignore_ascii_case(name.trim()))
    }
}

/// Languages offered for transcription and translation: ISO-639-1 code and
/// name.
pub const LANGUAGES: [(&str, &str); 12] = [
    ("en", "English"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("de", "German"),
    ("it", "Italian"),
    ("pt", "Portuguese"),
    ("nl", "Dutch"),
    ("ja", "Japanese"),
    ("zh", "Chinese"),
    ("ko", "Korean"),
    ("hi", "Hindi"),
    ("ar", "Arabic"),
];

/// A language's name from its code, or the code itself when unknown.
#[must_use]
pub fn language_name(code: &str) -> &str {
    LANGUAGES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(code.trim()))
        .map_or(code.trim(), |(_, name)| name)
}

/// Which model rewrites the line to say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewriteEngine {
    /// The answer engine's quickest model.
    #[default]
    Quickest,
    /// Claude Sonnet through the claude CLI and the user's Claude
    /// subscription, falling back to the quickest model when it fails.
    ClaudeSonnet,
}

impl RewriteEngine {
    pub const ALL: [Self; 2] = [Self::Quickest, Self::ClaudeSonnet];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Quickest => "Fastest model",
            Self::ClaudeSonnet => "Claude Sonnet",
        }
    }
}

/// Persisted copilot preferences, stored beside the dictation settings in
/// `copilot.json` so the meeting assistant evolves independently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrainSource {
    #[default]
    None,
    PersonalHq,
    Leadlord,
    Mcp,
}

impl BrainSource {
    pub const ALL: [Self; 4] = [Self::None, Self::PersonalHq, Self::Leadlord, Self::Mcp];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::PersonalHq => "Personal HQ",
            Self::Leadlord => "Leadlord",
            Self::Mcp => "MCP server",
        }
    }
}

/// How AgentDictate talks to a Model Context Protocol (MCP) knowledge server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    /// Local command speaking newline-delimited JSON-RPC 2.0 on stdin/stdout.
    #[default]
    Stdio,
    /// HTTPS or loopback Streamable HTTP endpoint accepting JSON-RPC 2.0 POSTs.
    Http,
}

impl McpTransport {
    pub const ALL: [Self; 2] = [Self::Stdio, Self::Http];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stdio => "Stdio",
            Self::Http => "HTTP",
        }
    }
}

/// Configuration for a Model Context Protocol (MCP) knowledge connector.
///
/// The answer worker calls the MCP server directly from Rust with bounded
/// excerpts; tool schemas and tool catalogs are never added to LLM prompts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpBrainSettings {
    pub transport: McpTransport,
    /// For `Stdio`: executable name or path (e.g. `node`, `npx`, `uvx`).
    pub command: String,
    /// For `Stdio`: arguments passed to `command`.
    pub args: Vec<String>,
    /// For `Stdio`: extra environment variables passed only to the child process.
    pub env: BTreeMap<String, String>,
    /// For `Http`: HTTPS or loopback HTTP Streamable HTTP MCP endpoint URL.
    pub url: String,
    /// For `Http`: optional bearer token sent in `Authorization: Bearer ...`.
    pub bearer_token: String,
    /// MCP tool name called to search knowledge; when empty, falls back to
    /// `resources/list` and `resources/read`.
    pub search_tool: String,
    /// Argument name for the query string passed to `search_tool` (defaults to `"query"`).
    pub search_query_arg: String,
    /// Optional MCP tool name called to fetch full page text for each search hit.
    pub read_tool: String,
    /// Optional argument name for the hit identifier passed to `read_tool`.
    pub read_id_arg: String,
}

/// Splits a whitespace-delimited MCP argument string while honoring single and
/// double quotes and preserving Windows path backslashes.
#[must_use]
pub fn split_mcp_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('"') => {
                if ch == '\\' && chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else if ch == '"' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some(_) => unreachable!(),
            None => {
                if ch.is_whitespace() {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
        }
    }
    if in_token {
        args.push(current);
    }
    args
}

/// Formats MCP arguments for a single-line text field so [`split_mcp_args`]
/// restores the original list.
#[must_use]
pub fn join_mcp_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty()
                || arg
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\'')
            {
                let escaped = arg.replace('"', "\\\"");
                format!("\"{escaped}\"")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Optional overrides for Meeting Copilot's global shortcuts.
///
/// Empty strings keep the built-in defaults (`Ctrl+Enter`, `Ctrl+\`,
/// `Ctrl+Shift+Enter`, `Ctrl+Shift+Backspace`). `"off"` or `"none"` disables
/// a shortcut so it never intercepts keys in other apps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopilotShortcutConfig {
    pub assist: String,
    pub toggle: String,
    pub ask: String,
    pub catch_up: String,
}

/// Persisted preferences; brain credentials remain owned by HQ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CopilotSettings {
    pub brain_source: BrainSource,
    /// A separately enrolled HQ CLI profile, never the owner's default login.
    pub personal_hq_profile: String,
    /// Leadlord's HQ CLI entry point, packages/hq-cli/src/index.ts (launched with Node).
    pub leadlord_brain_cli: String,
    /// Bitwarden machine-account access token, stored with the protected settings.
    pub leadlord_bws_access_token: String,
    /// Generalized MCP knowledge connector settings, used when `brain_source` is `Mcp`.
    #[serde(default)]
    pub mcp_brain: McpBrainSettings,
    pub provider: CopilotProvider,
    /// Answer model per provider; missing entries use the provider default.
    pub answer_models: BTreeMap<CopilotProvider, String>,
    /// Fast model per provider for instant drafts and meeting notes.
    pub fast_models: BTreeMap<CopilotProvider, String>,
    pub effort: CopilotEffort,
    /// A fast model drafts a reply while the answer model researches.
    pub instant_answers: bool,
    pub web_search: bool,
    pub screen_context: bool,
    pub auto_answer: bool,
    pub live_insights: bool,
    /// The dictation shortcut opens the copilot when a meeting is detected.
    pub launch_from_dictation_hotkey: bool,
    pub capture_microphone: bool,
    pub capture_system_audio: bool,
    /// Excludes the copilot window from screen sharing, recording, and
    /// screenshots.
    pub hide_from_screen_share: bool,
    pub mode: CopilotMode,
    /// Background the copilot should know about the user.
    pub profile: String,
    /// Extra standing instructions for every answer.
    pub custom_instructions: String,
    pub anthropic_api_key: String,
    pub openai_api_key: String,
    /// Transcribes calls with AssemblyAI when set: its model ends a
    /// speaker's turn sooner than a fixed pause can.
    #[serde(default)]
    pub assemblyai_api_key: String,
    pub save_notes: bool,
    /// Answers may draw on notes from earlier meetings.
    pub use_past_meetings: bool,
    /// The user has dismissed the first-run welcome.
    pub onboarded: bool,
    /// Which model rewrites the line to say.
    pub rewrite_engine: RewriteEngine,
    /// Optional ISO-639-1 transcription language; empty means automatic.
    pub language: String,
    /// Language the other side's speech is translated into; empty for none.
    pub translate_to: String,
    /// The user's name as the other side says it, for the mention alert;
    /// empty uses the Windows account name.
    pub user_name: String,
    /// What the user wants from the meeting about to start. It becomes the
    /// checklist and is cleared when the meeting ends.
    pub meeting_goal: String,
    /// The copilot opens by itself when a meeting starts.
    pub auto_start: bool,
    /// Address that receives each finished meeting as JSON; empty for none.
    pub webhook_url: String,
    /// A calendar feed (an .ics address or file) that names the meeting and
    /// who is in it; empty for none.
    pub calendar_ics: String,
    /// Optional global shortcut overrides (empty = default, `"off"` = disabled).
    #[serde(default)]
    pub shortcuts: CopilotShortcutConfig,
}

impl Default for CopilotSettings {
    fn default() -> Self {
        Self {
            brain_source: BrainSource::None,
            personal_hq_profile: "agentdictate".into(),
            leadlord_brain_cli: String::new(),
            leadlord_bws_access_token: String::new(),
            mcp_brain: McpBrainSettings::default(),
            provider: CopilotProvider::default(),
            answer_models: BTreeMap::new(),
            fast_models: BTreeMap::new(),
            effort: CopilotEffort::default(),
            instant_answers: true,
            web_search: true,
            screen_context: true,
            auto_answer: true,
            live_insights: true,
            launch_from_dictation_hotkey: true,
            capture_microphone: true,
            capture_system_audio: true,
            hide_from_screen_share: true,
            mode: CopilotMode::default(),
            profile: String::new(),
            custom_instructions: String::new(),
            anthropic_api_key: String::new(),
            openai_api_key: String::new(),
            assemblyai_api_key: String::new(),
            save_notes: true,
            use_past_meetings: true,
            onboarded: false,
            rewrite_engine: RewriteEngine::default(),
            language: String::new(),
            translate_to: String::new(),
            user_name: String::new(),
            meeting_goal: String::new(),
            auto_start: false,
            webhook_url: String::new(),
            calendar_ics: String::new(),
            shortcuts: CopilotShortcutConfig::default(),
        }
    }
}

impl CopilotSettings {
    #[must_use]
    pub fn answer_model(&self) -> String {
        self.answer_models
            .get(&self.provider)
            .map(|model| model.trim())
            .filter(|model| !model.is_empty())
            .unwrap_or(self.provider.default_answer_model())
            .to_owned()
    }

    #[must_use]
    pub fn fast_model(&self) -> String {
        self.fast_models
            .get(&self.provider)
            .map(|model| model.trim())
            .filter(|model| !model.is_empty())
            .unwrap_or(self.provider.default_instant_model())
            .to_owned()
    }

    pub fn set_answer_model(&mut self, model: impl Into<String>) {
        self.answer_models.insert(self.provider, model.into());
    }

    pub fn set_fast_model(&mut self, model: impl Into<String>) {
        self.fast_models.insert(self.provider, model.into());
    }

    /// Whether Leadlord's HQ tool is set up, whichever brain answers draw on.
    #[must_use]
    pub fn has_leadlord(&self) -> bool {
        !self.leadlord_brain_cli.trim().is_empty()
    }

    /// A copy safe to log or render: API keys are reduced to presence.
    #[must_use]
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        if !copy.leadlord_bws_access_token.is_empty() {
            copy.leadlord_bws_access_token = "<set>".into();
        }
        if !copy.mcp_brain.bearer_token.is_empty() {
            copy.mcp_brain.bearer_token = "<set>".into();
        }
        for value in copy.mcp_brain.env.values_mut() {
            if !value.is_empty() {
                *value = "<set>".into();
            }
        }
        if !copy.anthropic_api_key.is_empty() {
            copy.anthropic_api_key = "<set>".into();
        }
        if !copy.openai_api_key.is_empty() {
            copy.openai_api_key = "<set>".into();
        }
        if !copy.assemblyai_api_key.is_empty() {
            copy.assemblyai_api_key = "<set>".into();
        }
        // Both addresses carry a secret in their path.
        if !copy.webhook_url.is_empty() {
            copy.webhook_url = "<set>".into();
        }
        if !copy.calendar_ics.is_empty() {
            copy.calendar_ics = "<set>".into();
        }
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_to_the_signed_in_chatgpt_route() {
        let settings = CopilotSettings::default();
        assert_eq!(settings.provider, CopilotProvider::ChatgptSubscription);
        assert_eq!(settings.answer_model(), "gpt-6-sol");
        assert!(settings.instant_answers);
        assert_eq!(settings.fast_model(), "gpt-6-sol");
        assert!(
            settings.web_search && settings.auto_answer && settings.launch_from_dictation_hotkey
        );
    }

    #[test]
    fn per_provider_models_round_trip_through_json() {
        let mut settings = CopilotSettings {
            provider: CopilotProvider::AnthropicApi,
            ..CopilotSettings::default()
        };
        settings.set_answer_model("claude-sonnet-5-5");
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"anthropic_api\":\"claude-sonnet-5-5\""));
        let restored: CopilotSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.answer_model(), "claude-sonnet-5-5");
        assert_eq!(restored.fast_model(), "claude-sonnet-5-5");
    }

    #[test]
    fn partial_settings_files_fill_defaults() {
        let restored: CopilotSettings =
            serde_json::from_str(r#"{"provider":"claude_code","auto_answer":false}"#).unwrap();
        assert_eq!(restored.provider, CopilotProvider::ClaudeCode);
        assert!(!restored.auto_answer);
        assert!(restored.web_search);
        assert_eq!(restored.answer_model(), "opus");
    }

    #[test]
    fn redaction_hides_keys() {
        let settings = CopilotSettings {
            anthropic_api_key: "sk-ant-secret".into(),
            leadlord_bws_access_token: "synthetic-bws-secret".into(),
            ..CopilotSettings::default()
        };
        let redacted = settings.redacted();
        assert_eq!(redacted.anthropic_api_key, "<set>");
        assert_eq!(redacted.leadlord_bws_access_token, "<set>");
        assert!(redacted.openai_api_key.is_empty());
    }

    #[test]
    fn known_models_are_labeled_by_pace() {
        assert_eq!(model_pace("gpt-6-luna"), Some(ModelPace::Fastest));
        assert_eq!(model_pace("gpt-6-sol"), Some(ModelPace::Fast));
        assert_eq!(model_pace("gpt-6.1-sol"), Some(ModelPace::Slower));
        assert_eq!(model_pace("gpt-6-astra"), Some(ModelPace::Slower));
        assert_eq!(model_pace("some-new-model"), None);
        assert_eq!(
            model_pace(CopilotProvider::ChatgptSubscription.default_fast_model()),
            Some(ModelPace::Fastest)
        );
        // Instant drafts default to the larger model that is just as quick.
        assert_eq!(CopilotSettings::default().fast_model(), "gpt-6-sol");
        assert_eq!(
            model_pace(&CopilotSettings::default().fast_model()),
            Some(ModelPace::Fast)
        );
    }

    #[test]
    fn past_meetings_are_used_unless_turned_off() {
        assert!(CopilotSettings::default().use_past_meetings);
        let saved: CopilotSettings = serde_json::from_str("{\"save_notes\": false}").unwrap();
        assert!(saved.use_past_meetings);
    }

    #[test]
    fn legacy_brain_settings_deserialize_unchanged_and_mcp_secrets_are_redacted() {
        let legacy: CopilotSettings = serde_json::from_str(
            r#"{
                "brain_source": "leadlord",
                "personal_hq_profile": "agentdictate",
                "leadlord_brain_cli": "C:\\leadlord\\packages\\hq-cli\\src\\index.ts",
                "leadlord_bws_access_token": "bws-secret"
            }"#,
        )
        .unwrap();
        assert_eq!(legacy.brain_source, BrainSource::Leadlord);
        assert_eq!(legacy.personal_hq_profile, "agentdictate");
        assert_eq!(
            legacy.leadlord_brain_cli,
            r"C:\leadlord\packages\hq-cli\src\index.ts"
        );
        assert_eq!(legacy.leadlord_bws_access_token, "bws-secret");
        assert_eq!(legacy.mcp_brain, McpBrainSettings::default());

        let personal: CopilotSettings = serde_json::from_str(
            r#"{"brain_source": "personal_hq", "personal_hq_profile": "my-hq"}"#,
        )
        .unwrap();
        assert_eq!(personal.brain_source, BrainSource::PersonalHq);
        assert_eq!(personal.personal_hq_profile, "my-hq");

        let mut mcp = CopilotSettings {
            brain_source: BrainSource::Mcp,
            mcp_brain: McpBrainSettings {
                transport: McpTransport::Http,
                url: "https://mcp.example.com/mcp".into(),
                bearer_token: "mcp-secret-token".into(),
                search_tool: "knowledge_search".into(),
                ..McpBrainSettings::default()
            },
            ..CopilotSettings::default()
        };
        mcp.mcp_brain
            .env
            .insert("API_KEY".into(), "env-secret".into());
        mcp.mcp_brain.env.insert("EMPTY".into(), String::new());
        let json = serde_json::to_string(&mcp).unwrap();
        let round_trip: CopilotSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(round_trip, mcp);

        let redacted = mcp.redacted();
        assert_eq!(redacted.mcp_brain.bearer_token, "<set>");
        assert_eq!(
            redacted.mcp_brain.env.get("API_KEY").map(String::as_str),
            Some("<set>")
        );
        assert_eq!(
            redacted.mcp_brain.env.get("EMPTY").map(String::as_str),
            Some("")
        );
    }

    #[test]
    fn mcp_args_split_and_join_preserve_quotes_and_windows_paths() {
        let args = vec![
            "-y".to_owned(),
            r"C:\Program Files\My Server\index.js".to_owned(),
            "--label".to_owned(),
            r#"sales "q4""#.to_owned(),
        ];
        let joined = join_mcp_args(&args);
        assert_eq!(split_mcp_args(&joined), args);
        assert_eq!(
            split_mcp_args("  --flag 'value with spaces'  plain "),
            vec!["--flag", "value with spaces", "plain"]
        );
        assert!(split_mcp_args("   ").is_empty());
    }
}
