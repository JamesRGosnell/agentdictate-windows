#[cfg_attr(windows, path = "overlay_process/child_windows.rs")]
mod child;
mod helper;
mod protocol;
mod supervisor;
mod writer;

pub use helper::is_overlay_helper_argument;
#[cfg(feature = "desktop")]
pub use helper::run_overlay_helper;
pub use protocol::{ActiveRecordingUpdate, OverlayUpdate};
pub(crate) use supervisor::OVERLAY_CANNOT_TAKE_FOCUS;
pub use supervisor::{
    OVERLAY_HEALTH_FILE, OVERLAY_TEARDOWN_TIMEOUT, OverlayController, OverlayProcessAction,
    OverlayProcessState, OverlayTeardownError, overlay_update_recorder, start_overlay_presenter,
    start_overlay_presenter_with_timeout,
};
