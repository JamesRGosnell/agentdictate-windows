//! Shared palette, layout dimensions, small UI primitives, and bounds probes for the copilot.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use agentdictate_core::Grounding;
use gpui::{
    App, Bounds, Div, FontWeight, Hsla, IntoElement, Pixels, SharedString, Stateful, WeakEntity,
    canvas, div, prelude::*, px, svg,
};
use gpui_component::h_flex;

use crate::copilot::{COPILOT_LIVE_HEIGHT, CopilotShape, CopilotWindowHost};

use super::CopilotWindow;

#[cfg(windows)]
pub(super) const FONT: &str = "Segoe UI";
#[cfg(not(windows))]
pub(super) const FONT: &str = "Sans";

pub(super) const GLASS: u32 = 0x111114f2;
/// The panel lets the meeting show through; the bar, which is small, does
/// not need to.
pub(super) const PANEL_GLASS: u32 = 0x111114d1;
/// A card on the panel: a lift over its glass, not a wall behind it.
pub(super) const GLASS_RAISED: u32 = 0xffffff12;
pub(super) const BORDER: u32 = 0xffffff1a;
pub(super) const HAIRLINE: u32 = 0xffffff12;
pub(super) const HOVER: u32 = 0xffffff14;
pub(super) const TEXT: u32 = 0xf4f4f5ff;
pub(super) const MUTED: u32 = 0xa1a1aaff;
pub(super) const DIM: u32 = 0x71717aff;
pub(super) const ACCENT: u32 = 0xe6a48aff;
pub(super) const ACCENT_SOFT: u32 = 0xe6a48a29;
pub(super) const ME: u32 = 0x8ab4f8ff;
/// Colors for the other side's voices, Them A first.
/// None is close to the blue used for "You".
pub(super) const VOICES: [u32; 6] = [
    ACCENT, 0xc4b5fdff, 0x86efacff, 0xfcd34dff, 0xf9a8d4ff, 0x67e8f9ff,
];
pub(super) const DANGER: u32 = 0xf87171ff;
pub(super) const WARNING: u32 = 0xfbbf24ff;
pub(super) const SHADOW_MARGIN: f32 = 14.0;
/// The label under the bar for the control the mouse is on. It is opaque:
/// it may lie over the panel's top edge.
pub(super) const CAPTION_GLASS: u32 = 0x1c1c20ff;
pub(super) const CAPTION_HEIGHT: f32 = 22.0;
pub(super) const CAPTION_GAP: f32 = 3.0;
pub(super) const PILL_HEIGHT: f32 = 38.0;
pub(super) const PANEL_RADIUS: f32 = 18.0;
/// The shortest the live panel shrinks to around little content.
const LIVE_PANEL_MIN_HEIGHT: f32 = 160.0;
/// The bar while it shows a line to say.
pub(super) const PROMPTER_HEIGHT: f32 = 68.0;
pub(super) const PROMPTER_RADIUS: f32 = 22.0;
/// How long the bar takes to open for a line, and to close after it.
pub(super) const MORPH: Duration = Duration::from_millis(170);

pub(super) fn color(hex: u32) -> Hsla {
    gpui::rgba(hex).into()
}

pub(super) fn icon(name: &str, size: f32, tint: u32) -> impl IntoElement + use<> {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(color(tint))
}

/// A shortcut's keycap labels as words for a sentence, like "Ctrl+Enter".
pub(in crate::desktop) fn shortcut_text(labels: &[String]) -> String {
    labels
        .iter()
        .map(|key| {
            if key == "\u{21b5}" {
                "Enter"
            } else {
                key.as_str()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

pub(super) fn keycaps(labels: &[String]) -> impl IntoElement + use<> {
    h_flex().gap(px(3.)).children(labels.iter().map(|label| {
        div()
            .min_w(px(16.))
            .h(px(16.))
            .px(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .bg(color(0xffffff12))
            .border_1()
            .border_color(color(0xffffff1c))
            .text_size(px(10.))
            .text_color(color(MUTED))
            .child(label.clone())
    }))
}

pub(super) fn chip(id: impl Into<gpui::ElementId>, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px(px(11.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .rounded(px(14.))
        .border_1()
        .text_size(px(12.))
        .cursor_pointer()
        .when(selected, |chip| {
            chip.bg(color(ACCENT_SOFT))
                .border_color(color(0xe6a48a66))
                .text_color(color(TEXT))
        })
        .when(!selected, |chip| {
            chip.bg(color(0xffffff08))
                .border_color(color(HAIRLINE))
                .text_color(color(MUTED))
                .hover(|style| style.bg(color(HOVER)).text_color(color(TEXT)))
        })
}

/// Bar buttons occlude the bar's drag area so clicks reach them.
pub(super) fn bar_button(id: &'static str) -> Stateful<Div> {
    div()
        .debug_selector(move || id.to_owned())
        .id(id)
        .occlude()
        .h(px(30.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .rounded(px(15.))
        .cursor_pointer()
        .text_color(color(TEXT))
        .hover(|style| style.bg(color(HOVER)))
}

pub(super) fn icon_button(id: &'static str, name: &'static str, tint: u32) -> Stateful<Div> {
    div()
        .debug_selector(move || id.to_owned())
        .id(id)
        .occlude()
        .size(px(28.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .cursor_pointer()
        .hover(|style| style.bg(color(HOVER)))
        .child(icon(name, 14., tint))
}

/// A small mark saying where a line's facts come from.
pub(super) fn grounding_mark(grounding: Grounding) -> impl IntoElement + use<> {
    let mine = grounding == Grounding::Mine;
    h_flex()
        .gap(px(4.))
        .text_color(color(if mine { ACCENT } else { DIM }))
        .child(icon(
            if mine { "check" } else { "globe" },
            10.,
            if mine { ACCENT } else { DIM },
        ))
        .child(grounding.label())
}

pub(super) fn divider() -> impl IntoElement + use<> {
    div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(color(BORDER))
}

pub(super) fn section_label(text: &'static str) -> impl IntoElement + use<> {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(DIM))
        .child(text.to_uppercase())
}

pub(super) fn pulse(period_ms: f64) -> f32 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64;
    (0.5 + 0.5 * (millis / period_ms * std::f64::consts::TAU).sin()) as f32
}

/// Measured heights that let the live panel shrink to its content, so it
/// covers no more of the meeting than it needs to.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct LiveFit {
    /// Header, footer, and border: the panel height minus the body viewport.
    chrome: Option<f32>,
    content: Option<f32>,
}

impl LiveFit {
    pub(super) fn height(self) -> Option<f32> {
        Some(
            (self.chrome? + self.content?)
                .ceil()
                .clamp(LIVE_PANEL_MIN_HEIGHT, COPILOT_LIVE_HEIGHT),
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum FitProbe {
    /// The body viewport, laid out inside a panel of this height.
    Viewport {
        panel_height: f32,
    },
    Content,
}

/// An invisible element that reports its parent's height for [`LiveFit`],
/// re-rendering the copilot on a later turn when a height changes.
pub(super) fn fit_probe(
    fit: &Rc<Cell<LiveFit>>,
    view: WeakEntity<CopilotWindow>,
    probe: FitProbe,
) -> impl IntoElement + use<> {
    let fit = Rc::clone(fit);
    canvas(
        move |bounds, _, cx| {
            let height = f32::from(bounds.size.height);
            let mut next = fit.get();
            let slot = match probe {
                FitProbe::Viewport { panel_height } => {
                    next.chrome = Some(panel_height - height);
                    next.chrome
                }
                FitProbe::Content => {
                    next.content = Some(height);
                    next.content
                }
            };
            let previous = match probe {
                FitProbe::Viewport { .. } => fit.get().chrome,
                FitProbe::Content => fit.get().content,
            };
            if previous.zip(slot).is_some_and(|(a, b)| (a - b).abs() < 0.5) {
                return;
            }
            let resized = next.height() != fit.get().height();
            fit.set(next);
            if resized {
                let view = view.clone();
                cx.spawn(async move |cx| {
                    let _ = view.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Measured bounds of the bar and panel, applied to the host as the window's
/// clickable shape whenever they change.
#[derive(Default)]
pub(super) struct ShapeTracker {
    pub(super) bar: Option<Bounds<Pixels>>,
    pub(super) panel: Option<Bounds<Pixels>>,
    /// The label under the bar, while it shows.
    pub(super) caption: Option<Bounds<Pixels>>,
    /// The window scale; the host region is in device pixels, so moving to a
    /// monitor with different scaling must reapply the same logical shape.
    scale: f32,
    applied: Option<(Vec<CopilotShape>, f32)>,
}

impl ShapeTracker {
    fn shapes(&self) -> Vec<CopilotShape> {
        // Probes measure inside the 1px border of the bar and panel.
        let shape = |bounds: Bounds<Pixels>, radius: f32| CopilotShape {
            x: f32::from(bounds.origin.x) - 1.0,
            y: f32::from(bounds.origin.y) - 1.0,
            width: f32::from(bounds.size.width) + 2.0,
            height: f32::from(bounds.size.height) + 2.0,
            radius,
        };
        self.bar
            .map(|bounds| {
                let height = f32::from(bounds.size.height) + 2.0;
                shape(bounds, PROMPTER_RADIUS.min(height / 2.0))
            })
            .into_iter()
            .chain(self.panel.map(|bounds| shape(bounds, PANEL_RADIUS)))
            .chain(
                self.caption
                    .map(|bounds| shape(bounds, CAPTION_HEIGHT / 2.0)),
            )
            .collect()
    }
}

/// Applies the tracked shape on a later turn of the event loop, since the
/// window region change sends Win32 messages back into GPUI.
pub(super) fn apply_shape(
    tracker: &Rc<RefCell<ShapeTracker>>,
    host: &Rc<dyn CopilotWindowHost>,
    cx: &App,
) {
    let applied = {
        let tracker = tracker.borrow();
        (tracker.shapes(), tracker.scale)
    };
    if applied.0.is_empty() || tracker.borrow().applied.as_ref() == Some(&applied) {
        return;
    }
    let shapes = applied.0.clone();
    tracker.borrow_mut().applied = Some(applied);
    let host = Rc::clone(host);
    cx.spawn(async move |_| host.set_shape(&shapes)).detach();
}

/// Which visible part of the window a probe measures.
#[derive(Clone, Copy)]
enum Part {
    Bar,
    Panel,
    Caption,
}

/// An invisible element that reports its parent's bounds for the window shape.
pub(super) fn shape_probe(
    tracker: &Rc<RefCell<ShapeTracker>>,
    host: &Rc<dyn CopilotWindowHost>,
    panel: bool,
) -> impl IntoElement + use<> {
    part_probe(tracker, host, if panel { Part::Panel } else { Part::Bar })
}

/// The same for the label under the bar.
pub(super) fn caption_probe(
    tracker: &Rc<RefCell<ShapeTracker>>,
    host: &Rc<dyn CopilotWindowHost>,
) -> impl IntoElement + use<> {
    part_probe(tracker, host, Part::Caption)
}

fn part_probe(
    tracker: &Rc<RefCell<ShapeTracker>>,
    host: &Rc<dyn CopilotWindowHost>,
    part: Part,
) -> impl IntoElement + use<> {
    let tracker = Rc::clone(tracker);
    let host = Rc::clone(host);
    canvas(
        move |bounds, window, cx| {
            {
                let mut shape = tracker.borrow_mut();
                shape.scale = window.scale_factor();
                match part {
                    Part::Bar => shape.bar = Some(bounds),
                    Part::Panel => shape.panel = Some(bounds),
                    Part::Caption => shape.caption = Some(bounds),
                }
            }
            apply_shape(&tracker, &host, cx);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}
