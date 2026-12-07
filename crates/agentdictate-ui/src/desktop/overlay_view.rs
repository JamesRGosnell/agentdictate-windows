use gpui::{Context, Hsla, IntoElement, Render, Window, prelude::*, px};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{
    NOTICE_CARD_MAX_WIDTH, OVERLAY_WIDTH, OverlayPresentation, OverlayState, RECORDING_CARD_WIDTH,
    ThemeTokens, WaveformFrame, overlay_fade_active, overlay_opacity,
};

/// Text sizes and the side padding of a notice card.
const NOTICE_TITLE_SIZE: f32 = 13.;
const NOTICE_DETAIL_SIZE: f32 = 11.5;
const NOTICE_PADDING: f32 = 14.;

/// Width of `text` laid out on one line in the overlay font.
fn line_width(window: &mut Window, text: &str, size: f32, weight: gpui::FontWeight) -> f32 {
    let mut style = window.text_style().highlight(weight);
    style.font_family = OVERLAY_FONT.into();
    let run = gpui::TextRun {
        len: text.len(),
        font: style.font(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .layout_line(text, px(size), &[run], None)
            .width,
    )
}

#[cfg(windows)]
const OVERLAY_FONT: &str = "Segoe UI";
#[cfg(not(windows))]
const OVERLAY_FONT: &str = "Sans";

/// Per-dot opacities for the processing ellipsis: a soft sequential pulse
/// derived from wall-clock time so every frame is deterministic to render.
fn busy_dot_alphas() -> [f32; 3] {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64;
    let cycle = millis / 1_100.0 * std::f64::consts::TAU;
    core::array::from_fn(|index| {
        let phase = cycle - index as f64 * 0.85;
        (0.3 + 0.7 * (0.5 + 0.5 * phase.sin())) as f32
    })
}

fn waiting_ring(elapsed: Duration) -> impl IntoElement {
    let ring_phase = (elapsed.as_secs_f32() / 0.9).fract();
    let ring_color: Hsla = gpui::rgb(0xe6a48a).into();
    gpui::div()
        .debug_selector(|| "recording-overlay-waiting-ring".to_owned())
        .absolute()
        .left(px(3.))
        .top(px(3.))
        .size(px(32.))
        .children((0..16).map(|index| {
            let fraction = index as f32 / 16.;
            let angle = fraction * std::f32::consts::TAU;
            let trail = (fraction - ring_phase).rem_euclid(1.);
            gpui::div()
                .absolute()
                .left(px(15. + 14. * angle.sin()))
                .top(px(15. - 14. * angle.cos()))
                .size(px(2.))
                .rounded_full()
                .bg(ring_color.opacity(0.15 + 0.85 * trail.powi(3)))
        }))
}

/// GPUI content for the bottom-centered recording status window.
pub struct RecordingOverlay {
    state: OverlayState,
    active_recording: Option<crate::ActiveRecordingPresentation>,
    waveform: WaveformFrame,
    live_waveform: bool,
    last_sample_at: Option<Instant>,
    shown_at: Option<Instant>,
    dismissed_at: Option<Instant>,
    on_frame_submitted: Option<Box<dyn FnOnce()>>,
}

impl RecordingOverlay {
    pub fn new(state: OverlayState) -> Self {
        Self {
            state,
            active_recording: None,
            waveform: WaveformFrame::default(),
            live_waveform: false,
            last_sample_at: None,
            shown_at: None,
            dismissed_at: None,
            on_frame_submitted: None,
        }
    }

    pub fn from_presentation(presentation: OverlayPresentation) -> Self {
        Self {
            state: presentation.state(),
            active_recording: presentation.active_recording,
            waveform: WaveformFrame::default(),
            live_waveform: false,
            last_sample_at: None,
            shown_at: None,
            dismissed_at: None,
            on_frame_submitted: None,
        }
    }

    pub fn on_frame_submitted(mut self, callback: impl FnOnce() + 'static) -> Self {
        self.on_frame_submitted = Some(Box::new(callback));
        self
    }

    pub fn with_theme(state: OverlayState, _theme: ThemeTokens) -> Self {
        Self::new(state)
    }

    pub const fn state(&self) -> &OverlayState {
        &self.state
    }

    pub fn set_state(&mut self, state: OverlayState) {
        if self.state != state {
            self.waveform.reset();
            self.live_waveform = false;
            self.last_sample_at = None;
        }
        self.state = state;
        self.active_recording = None;
    }

    /// Receives live 60 Hz waveform bins pushed directly from the daemon's
    /// audio pipeline, bypassing filesystem WAV polling completely.
    pub fn push_waveform(&mut self, bins: [f32; crate::WAVEFORM_SOURCE_BIN_COUNT]) {
        if self.state == OverlayState::Recording {
            self.live_waveform = true;
            self.waveform.advance_live(&bins);
        }
    }

    /// Starts the fade-out while keeping the last visible content untouched.
    /// Idempotent: repeated dismissals keep the first timestamp.
    pub fn begin_dismissal(&mut self, now: Instant) {
        if self.dismissed_at.is_none() {
            self.dismissed_at = Some(now);
        }
    }

    /// Opacity of the production view, using the same clock as GPUI animation.
    pub fn opacity_at(&self, now: Instant) -> f32 {
        overlay_opacity(
            self.shown_at
                .map_or(Duration::ZERO, |shown| now.saturating_duration_since(shown)),
            self.dismissed_at
                .map(|dismissed| now.saturating_duration_since(dismissed)),
        )
    }

    pub fn set_presentation(&mut self, presentation: OverlayPresentation) {
        let state = presentation.state();
        let recording_changed = self
            .active_recording
            .as_ref()
            .map(|recording| &recording.audio_path)
            != presentation
                .active_recording
                .as_ref()
                .map(|recording| &recording.audio_path);
        if self.state != state || recording_changed {
            self.waveform.reset();
            self.live_waveform = false;
            self.last_sample_at = None;
        }
        self.state = state;
        self.active_recording = presentation.active_recording;
    }
}

impl Render for RecordingOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.state.label().to_owned();
        let stable_id = self.state.stable_id().to_owned();
        let recording = self.state == OverlayState::Recording;
        let starting = self.state == OverlayState::Starting;
        let notice = match &self.state {
            OverlayState::Notice(notice) => Some(*notice),
            _ => None,
        };
        // Processing states (transcribing, cleaning) animate a small pulsing
        // ellipsis so the helper visibly shows work in progress.
        let busy = self.state.is_visible() && !recording && !starting && notice.is_none();
        // A notice card grows to fit its longer line; every card is centered.
        let card_width = match notice {
            _ if starting => 40.,
            Some(notice) => {
                let title = line_width(
                    window,
                    notice.title(),
                    NOTICE_TITLE_SIZE,
                    gpui::FontWeight::MEDIUM,
                );
                let detail = notice.detail().map_or(0., |detail| {
                    line_width(window, detail, NOTICE_DETAIL_SIZE, gpui::FontWeight::NORMAL)
                });
                // An even width keeps the centered card on whole pixels.
                (((title.max(detail) + 2. * NOTICE_PADDING) / 2.).ceil() * 2.)
                    .clamp(RECORDING_CARD_WIDTH, NOTICE_CARD_MAX_WIDTH)
            }
            None => RECORDING_CARD_WIDTH,
        };
        let card_left = ((OVERLAY_WIDTH as f32 - card_width) / 2.).floor();
        let now = cx.background_executor().now();
        let shown_at = *self.shown_at.get_or_insert(now);
        let since_shown = now.saturating_duration_since(shown_at);
        let since_dismissal = self
            .dismissed_at
            .map(|dismissed| now.saturating_duration_since(dismissed));
        let opacity = self.opacity_at(now);
        // A callback scheduled by this render runs on the next platform frame,
        // after this fully faded-in scene has been submitted to the renderer.
        // This is not a claim about compositor visibility or occlusion.
        if opacity >= 1.0
            && let Some(callback) = self.on_frame_submitted.take()
        {
            window.on_next_frame(move |_, _| callback());
        }
        if starting || recording || busy || overlay_fade_active(since_shown, since_dismissal) {
            window.request_animation_frame();
        }
        let busy_label = label
            .trim_end_matches(['\u{2026}', '.'])
            .trim_end()
            .to_owned();
        let busy_dot_alphas = busy_dot_alphas();
        if recording
            && !self.live_waveform
            && self.last_sample_at.is_none_or(|sampled| {
                now.saturating_duration_since(sampled) >= Duration::from_millis(33)
            })
        {
            if let Some(active) = &self.active_recording {
                self.waveform
                    .advance(&crate::sample_recent_wav(&active.audio_path));
            }
            self.last_sample_at = Some(now);
        }

        let elapsed = self.active_recording.as_ref().map_or(0.0, |active| {
            let now_millis = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(i64::MAX as u128) as i64;
            crate::elapsed_seconds(active.started_at_unix_millis, now_millis)
        });
        let timer = crate::format_elapsed(elapsed);
        let timer_color: Hsla = gpui::rgba(0xf5f5f5f0).into();
        let mut timer_style = window.text_style().highlight(gpui::FontWeight::MEDIUM);
        timer_style.font_family = OVERLAY_FONT.into();
        let timer_run = gpui::TextRun {
            len: timer.len(),
            font: timer_style.font(),
            color: timer_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let timer_width = f32::from(
            window
                .text_system()
                .layout_line(&timer, px(13.), &[timer_run], None)
                .width,
        );
        let recording_layout = crate::recording_overlay_layout(timer_width);
        let bars = crate::waveform_bars(self.waveform.levels(), recording_layout.waveform);
        let waveform_color: Hsla = gpui::rgb(0xe6a48a).into();

        gpui::div()
            .debug_selector(move || stable_id)
            .relative()
            .size_full()
            .opacity(opacity)
            .when(self.state.is_visible(), |root| {
                root.child(
                    gpui::div()
                        .debug_selector(|| "recording-overlay-card".to_owned())
                        .absolute()
                        .left(px(card_left))
                        .top(px(6.))
                        .w(px(card_width))
                        .h(px(40.))
                        .overflow_hidden()
                        .rounded(px(20.))
                        .border_1()
                        .border_color(gpui::rgba(0xffffff26))
                        .bg(gpui::rgba(0x202023f5))
                        .shadow(vec![gpui::BoxShadow {
                            color: gpui::rgba(0x00000040).into(),
                            offset: gpui::point(px(0.), px(3.)),
                            blur_radius: px(6.),
                            spread_radius: px(0.),
                        }])
                        .when(starting, |card| card.child(waiting_ring(since_shown)))
                        .when(recording, |card| {
                            card.children(bars.into_iter().enumerate().map(|(index, bar)| {
                                gpui::div()
                                    .debug_selector(move || {
                                        format!("recording-overlay-wave-{index}")
                                    })
                                    .absolute()
                                    .left(px(bar.x))
                                    .top(px(bar.center_y - bar.height / 2.0))
                                    .w(px(bar.width))
                                    .h(px(bar.height))
                                    .rounded_full()
                                    .bg(waveform_color.opacity(bar.alpha))
                            }))
                            .child(
                                gpui::div()
                                    .absolute()
                                    .left(px(recording_layout.timer_x - 11.))
                                    .top(px(12.))
                                    .w(px(1.))
                                    .h(px(16.))
                                    .bg(gpui::rgba(0xffffff1c)),
                            )
                            .child(
                                gpui::div()
                                    .debug_selector(|| "recording-overlay-timer".to_owned())
                                    .absolute()
                                    .left(px(recording_layout.timer_x))
                                    .top_0()
                                    .w(px(recording_layout.timer_width))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .text_size(px(13.))
                                    .font_family(OVERLAY_FONT)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(timer_color)
                                    .child(timer),
                            )
                        })
                        .when_some(notice, |card, notice| {
                            card.child(
                                gpui::div()
                                    .debug_selector(|| "recording-overlay-notice".to_owned())
                                    .size_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .px(px(NOTICE_PADDING))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .font_family(OVERLAY_FONT)
                                    .child(
                                        gpui::div()
                                            .debug_selector(|| {
                                                "recording-overlay-notice-title".to_owned()
                                            })
                                            .max_w_full()
                                            .truncate()
                                            .text_size(px(NOTICE_TITLE_SIZE))
                                            .line_height(px(16.))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(gpui::rgba(0xf5f5f5f5))
                                            .child(notice.title()),
                                    )
                                    .when_some(notice.detail(), |text, detail| {
                                        text.child(
                                            gpui::div()
                                                .debug_selector(|| {
                                                    "recording-overlay-notice-detail".to_owned()
                                                })
                                                .max_w_full()
                                                .truncate()
                                                .text_size(px(NOTICE_DETAIL_SIZE))
                                                .line_height(px(14.))
                                                .text_color(gpui::rgba(0xf5f5f5b0))
                                                .child(detail),
                                        )
                                    }),
                            )
                        })
                        .when(busy, |card| {
                            card.child(
                                gpui::div()
                                    .size_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(12.))
                                    .px(px(16.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(13.))
                                    .font_family(OVERLAY_FONT)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(gpui::rgba(0xf5f5f5f5))
                                    .when(busy, |row| {
                                        row.child(
                                            gpui::div()
                                                .flex()
                                                .items_center()
                                                .gap(px(3.))
                                                .children(
                                                    busy_dot_alphas.into_iter().enumerate().map(
                                                        |(index, alpha)| {
                                                            let dot_color: Hsla =
                                                                gpui::rgb(0xe6a48a).into();
                                                            gpui::div()
                                                                .debug_selector(move || {
                                                                    format!(
                                                                        "recording-overlay-busy-dot-{index}"
                                                                    )
                                                                })
                                                                .w(px(3.5))
                                                                .h(px(3.5))
                                                                .rounded_full()
                                                                .bg(dot_color.opacity(alpha))
                                                        },
                                                    ),
                                                ),
                                        )
                                    })
                                    .child(gpui::div()
                                        .debug_selector(|| "recording-overlay-status-label".to_owned())
                                        .child(if busy { busy_label } else { label })),
                            )
                        }),
                )
            })
    }
}
