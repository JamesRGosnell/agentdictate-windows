//! GPUI presentation module for AgentDictate.

#[cfg(feature = "desktop")]
mod action;
#[cfg(feature = "desktop")]
mod assets;
mod copilot;
#[cfg(feature = "desktop")]
mod desktop;
mod history;
mod meetings;
mod model_catalog;
mod overlay;
#[cfg(feature = "desktop")]
mod prompter;
mod replacements;
mod route;
mod settings;
mod shell_layout;
#[cfg(feature = "desktop")]
mod sidebar_motion;
mod theme;
mod usage;
mod view_model;
#[cfg(feature = "desktop")]
mod window_frame;
mod workspace;

#[cfg(feature = "desktop")]
#[doc(hidden)]
pub use assets::AgentDictateAssets;
pub use copilot::{
    AnswerCardModel, COPILOT_BAR_HEIGHT, COPILOT_LIVE_HEIGHT, COPILOT_PANEL_GAP,
    COPILOT_PANEL_HEIGHT, COPILOT_PANEL_WIDTH, COPILOT_SETTINGS_LINK, COPILOT_TOP_MARGIN,
    COPILOT_WIDTH, CopilotEffect, CopilotOpens, CopilotShape, CopilotViewModel, CopilotWindowHost,
    LEVEL_HISTORY, source_host,
};
#[cfg(feature = "desktop")]
pub use desktop::{
    APPLICATION_ID, CopilotActionSink, CopilotSettingsStore, CopilotWindow, RecordingOverlay,
    SettingsShell, open_settings_on_copilot, run_copilot_window, run_recording_overlay,
    run_settings_shell_with_workspace_actions,
    run_settings_shell_with_workspace_actions_and_updates, set_available_input_devices,
    set_copilot_settings_store,
};
pub use history::{
    HistoryViewModel, RecoveryItemViewModel, RecoveryStage, RecoveryViewModel, TranscriptViewModel,
};
pub use meetings::{
    MeetingDetailViewModel, MeetingNoteViewModel, MeetingsAnswer, MeetingsViewModel, NotesSection,
    OpenPromiseViewModel, PersonViewModel, TranscriptRow,
};
pub use model_catalog::{
    ModelCatalogOptionViewModel, ModelCatalogStatusSource, ModelCatalogStatusViewModel,
    ModelCatalogViewModel, ReasoningOptionViewModel,
};
pub use overlay::{
    ActiveRecordingPresentation, NOTICE_CARD_MAX_WIDTH, OVERLAY_BOTTOM_GAP, OVERLAY_FADE_HOLD,
    OVERLAY_FADE_IN, OVERLAY_FADE_OUT, OVERLAY_HEIGHT, OVERLAY_NOTICE_HOLD, OVERLAY_WIDTH,
    OverlayInput, OverlayPresentation, OverlayState, OverlayWindowPolicy, RECORDING_CARD_WIDTH,
    RecordingOverlayLayout, WAVEFORM_BAR_COUNT, WAVEFORM_SOURCE_BIN_COUNT, WAVEFORM_WINDOW_SAMPLES,
    WaveformArea, WaveformBar, WaveformFrame, elapsed_seconds, fit_waveform, format_elapsed,
    overlay_fade_active, overlay_opacity, recording_overlay_layout, sample_recent_wav,
    waveform_bars, waveform_bins_from_f32,
};
pub use replacements::{ReplacementDraft, ReplacementRuleViewModel, ReplacementsViewModel};
pub use route::{Route, RouteParseError};
pub use settings::{SettingsDraft, SettingsDraftError};
pub use shell_layout::{
    SIDEBAR_OVERLAY_BREAKPOINT, ShellLayout, SidebarMode, sidebar_open_for_layout,
};
pub use theme::{Color, RadiusTokens, SpacingTokens, ThemeTokens, TypographyTokens};
pub use usage::{UsageDayViewModel, UsagePeriod, UsageTotals, UsageViewModel};
pub use view_model::{
    HotkeyViewModel, NavigationItemViewModel, ShellViewModel, StatusTone, StatusViewModel,
};
#[cfg(feature = "desktop")]
pub use window_frame::AgentDictateWindowFrame;
pub use workspace::{UiActionError, WorkspaceAction, WorkspaceActionSink, WorkspaceViewModel};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod test_support {
    /// Initialize GPUI Component inside a headless rendered-interaction test.
    pub fn initialize(cx: &mut gpui::TestAppContext) {
        cx.update(crate::theme::initialize_gpui_theme);
    }

    /// Initialize the meeting copilot's transparent-root theme.
    pub fn initialize_copilot(cx: &mut gpui::TestAppContext) {
        cx.update(crate::theme::initialize_copilot_theme);
    }

    /// Render the production single-line clipping primitive around an
    /// inspectable text element.
    pub fn single_line_clip_element(
        selector: &'static str,
        element: impl gpui::IntoElement,
    ) -> gpui::Div {
        crate::desktop::single_line::single_line_clip_element(selector, element)
    }
}
