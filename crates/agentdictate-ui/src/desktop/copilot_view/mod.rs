//! The meeting copilot: a floating control bar with a live assistance panel.

mod answer;
mod bar;
mod panel;
mod sheet;
mod style;
mod transcript;
mod wrap_up;

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use agentdictate_core::{
    AlertKind, AnswerStatus, CopilotAction, CopilotAlert, CopilotEvent, CopilotHint,
    CopilotSettings, HintKind, ListenState, RewriteStyle, Speaker, format_offset,
};
use gpui::{
    Context, Entity, IntoElement, KeyDownEvent, MouseMoveEvent, Render, ScrollHandle, Subscription,
    Window, div, prelude::*, px,
};
use gpui_component::input::{InputEvent, InputState};

use crate::copilot::{
    AnswerCardModel, COPILOT_BAR_HEIGHT, COPILOT_LIVE_HEIGHT, COPILOT_PANEL_GAP,
    COPILOT_PANEL_HEIGHT, COPILOT_TOP_MARGIN, COPILOT_WIDTH, CopilotEffect, CopilotViewModel,
    CopilotWindowHost,
};
use crate::prompter::Prompter;

use style::{
    FONT, LiveFit, MORPH, PILL_HEIGHT, PROMPTER_HEIGHT, SHADOW_MARGIN, ShapeTracker, TEXT,
    apply_shape, color,
};

pub(super) use style::shortcut_text;

/// The level under which the user is between words, not speaking.
const VOICE_LEVEL: f32 = 0.27;
/// The other side saying this much more makes a second press ask again.
const NEW_WORDS: usize = 6;
/// How long what they said before a line was asked for may take to be
/// transcribed.
const SETTLE: Duration = Duration::from_secs(2);
/// A press this soon after a line appears is not about that line.
const JUST_SHOWN: Duration = Duration::from_millis(800);
/// How long the end button waits for its confirming second click.
const END_CONFIRM: Duration = Duration::from_secs(4);
const NOTICE_TTL: Duration = Duration::from_secs(4);
/// How long a hint stays on the bar: long enough to read at a glance twice.
const HINT_TTL: Duration = Duration::from_secs(9);
/// An alert is rarer and matters more, so it waits a little longer.
const ALERT_HINT_TTL: Duration = Duration::from_secs(14);
/// How long a hint stays after the mouse that was holding it moves on.
const HINT_GRACE: Duration = Duration::from_secs(3);

/// An alert as the one line the bar shows for it.
fn alert_hint(alert: &CopilotAlert) -> CopilotHint {
    CopilotHint {
        kind: HintKind::Alert,
        label: match alert.kind {
            AlertKind::Mention => "They said your name",
            AlertKind::Contradiction => "Check what you said",
        }
        .to_owned(),
        text: alert.text.clone(),
        grounding: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Live,
    Transcript,
}

pub type CopilotActionSink = Arc<dyn Fn(CopilotAction) + Send + Sync>;

/// The line to say being followed on the bar.
struct Prompting {
    answer: u64,
    prompter: Prompter,
    shown: Instant,
    advanced: Instant,
    /// What the other side had said when the line was asked for.
    them_words: usize,
    /// A newer answer, which takes over once it has a line to show.
    upcoming: Option<u64>,
}

pub struct CopilotWindow {
    model: CopilotViewModel,
    actions: CopilotActionSink,
    host: Rc<dyn CopilotWindowHost>,
    tab: Tab,
    panel_open: bool,
    /// When the hint on the bar appeared.
    hint_shown: Option<Instant>,
    /// The alert waiting in the model has had its line on the bar.
    alert_hinted: bool,
    /// Send to Leadlord was clicked once and waits for a second click.
    confirm_leadlord: bool,
    prompting: Option<Prompting>,
    /// When the bar began changing between its controls and a line.
    morph: Option<Instant>,
    /// How wide the bar is with its controls, measured before a line opened.
    controls_width: f32,
    settings_open: bool,
    visible: bool,
    typing: bool,
    ask: Entity<InputState>,
    /// The voice being named, from the transcript.
    naming: Option<u8>,
    name_input: Entity<InputState>,
    /// What the user wants from this meeting.
    goal: Entity<InputState>,
    /// The brief was closed for this session.
    brief_closed: bool,
    body_scroll: ScrollHandle,
    transcript_scroll: ScrollHandle,
    expanded: HashSet<u64>,
    window_size: Option<(f32, f32)>,
    capture_excluded: bool,
    notice_at: Option<Instant>,
    shape: Rc<RefCell<ShapeTracker>>,
    live_fit: Rc<Cell<LiveFit>>,
    /// The end button was clicked once; a second click ends the meeting.
    end_armed_at: Option<Instant>,
    /// The bar control the mouse is on, named under the bar.
    caption: Option<bar::BarControl>,
    /// The mouse is on the hint, which stays while it is.
    hint_held: bool,
    /// The mouse was over the window when it was last drawn.
    window_hovered: bool,
    /// The host has been told the mouse left, and it has not come back.
    mouse_told_outside: bool,
    _subscriptions: Vec<Subscription>,
}

impl CopilotWindow {
    pub fn new(
        model: CopilotViewModel,
        actions: CopilotActionSink,
        host: Rc<dyn CopilotWindowHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ask = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Ask anything, or \u{201c}note: \u{2026}\u{201d} to keep it")
                .clean_on_escape()
        });
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Their name"));
        let goal = cx.new(|cx| {
            InputState::new(window, cx).placeholder("e.g. Get a second meeting, ask about budget")
        });
        let mut subscriptions = vec![cx.subscribe_in(
            &ask,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let question = input.read(cx).value().trim().to_owned();
                    if !question.is_empty() {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                        (this.actions)(CopilotAction::Ask(question));
                        this.tab = Tab::Live;
                        this.settings_open = false;
                        this.panel_open = true;
                        this.stop_typing(true, cx);
                        cx.notify();
                    }
                }
            },
        )];
        subscriptions.push(cx.subscribe_in(
            &name_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if let (InputEvent::PressEnter { .. }, Some(voice)) = (event, this.naming) {
                    let name = input.read(cx).value().to_string();
                    this.name_voice(voice, &name, cx);
                }
            },
        ));
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && this.typing {
                this.stop_typing(false, cx);
                cx.notify();
            }
        }));
        let capture_excluded = model.settings.hide_from_screen_share;
        let mut view = Self {
            model,
            actions,
            host,
            tab: Tab::Live,
            // The session starts as the bar alone so it covers as little of
            // the meeting as possible; content opens the panel.
            panel_open: false,
            hint_shown: None,
            alert_hinted: false,
            confirm_leadlord: false,
            prompting: None,
            morph: None,
            controls_width: COPILOT_WIDTH / 2.0,
            settings_open: false,
            visible: true,
            typing: false,
            ask,
            naming: None,
            name_input,
            goal,
            brief_closed: false,
            body_scroll: ScrollHandle::new(),
            transcript_scroll: ScrollHandle::new(),
            expanded: HashSet::new(),
            window_size: None,
            capture_excluded,
            notice_at: None,
            shape: Rc::default(),
            live_fit: Rc::default(),
            end_armed_at: None,
            caption: None,
            hint_held: false,
            window_hovered: false,
            mouse_told_outside: false,
            _subscriptions: subscriptions,
        };
        view.load_text_settings(window, cx);
        view.start_ticker(cx);
        view
    }

    /// Redraws at a modest rate for meters, the timer, and status pulses.
    fn start_ticker(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(prompting) = this.read_with(cx, |this, _| this.prompting.is_some()) else {
                    return;
                };
                // The line to say moves with the voice, so it needs a finer
                // beat than the meters.
                cx.background_executor()
                    .timer(Duration::from_millis(if prompting { 33 } else { 90 }))
                    .await;
                let Ok(animating) = this.update(cx, |this, cx| {
                    this.follow_voice(cx);
                    if this.notice_at.is_some_and(|at| at.elapsed() >= NOTICE_TTL) {
                        this.notice_at = None;
                        this.model.notice = None;
                    }
                    if this
                        .end_armed_at
                        .is_some_and(|at| at.elapsed() >= END_CONFIRM)
                    {
                        this.end_armed_at = None;
                        cx.notify();
                    }
                    if this.hint_expired() {
                        this.clear_hint();
                        cx.notify();
                    }
                    let animating = this.visible
                        && (matches!(
                            this.model.listen,
                            ListenState::Listening | ListenState::Starting
                        ) || this.model.answer_active()
                            || this.prompting.is_some()
                            || this.hint_shown.is_some()
                            || this.model.ending);
                    if animating {
                        cx.notify();
                    }
                    animating
                }) else {
                    return;
                };
                if !animating {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                }
            }
        })
        .detach();
    }

    fn load_text_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let goal = self.model.settings.meeting_goal.clone();
        self.goal
            .update(cx, |input, cx| input.set_value(goal, window, cx));
    }

    pub fn apply(&mut self, event: CopilotEvent, window: &mut Window, cx: &mut Context<Self>) {
        let event = match event {
            // The meeting is on the Meetings page now; what is still being
            // written arrives there.
            CopilotEvent::NotesOpened => {
                self.model.apply(event);
                self.panel_open = false;
                self.prompting = None;
                self.clear_hint();
                self.stop_typing(false, cx);
                self.set_visible(false, cx);
                cx.notify();
                return;
            }
            // A question nobody picked waits for a free bar: never over a
            // line being said, something being read, or a hidden copilot.
            CopilotEvent::PlanPrompt {
                line,
                requested: false,
                ..
            } if self.prompting.is_some() || self.panel_open || self.typing || !self.visible => {
                self.model.plan_next = Some(line);
                cx.notify();
                return;
            }
            // An alert on the bar matters more than what a term means: it
            // keeps the bar until it has had its time.
            CopilotEvent::Hint(_)
                if self.hint_shown.is_some()
                    && self
                        .model
                        .hint
                        .as_ref()
                        .is_some_and(|hint| hint.kind == HintKind::Alert) =>
            {
                return;
            }
            event => event,
        };
        let planned = match &event {
            CopilotEvent::PlanPrompt { id, .. } => Some(*id),
            _ => None,
        };
        let had_notice = self.model.notice.clone();
        let settings_event = matches!(event, CopilotEvent::Settings(_));
        let answer_started = match &event {
            CopilotEvent::AnswerStarted {
                id,
                spoken,
                automatic,
                ..
            } => Some((*id, *spoken, *automatic)),
            _ => None,
        };
        self.follow_words(&event);
        let corrected = self.newest_corrected();
        // The meeting is over: whatever was open gives way to a small bar
        // that says the notes are being written, and then that they are
        // ready. The wrap-up opens only when the user asks for it.
        let ending = matches!(
            event,
            CopilotEvent::Ending | CopilotEvent::NotesSaved { .. }
        );
        let alert = matches!(event, CopilotEvent::Alert(_));
        let hinted = matches!(event, CopilotEvent::Hint(_));
        if alert {
            self.alert_hinted = false;
        }
        if answer_started.is_some()
            && let Some(latest) = self.model.answers.last()
            && (latest.status.is_active() || latest.instant_active)
        {
            // The answer being written keeps showing in full below the new
            // one.
            self.expanded.insert(latest.id);
        }
        match self.model.apply(event) {
            CopilotEffect::None => {}
            CopilotEffect::ToggleVisibility => self.set_visible(!self.visible, cx),
            CopilotEffect::Show => self.set_visible(true, cx),
            CopilotEffect::Assist => self.assist(cx),
            CopilotEffect::FocusAsk => {
                self.open_panel();
                self.start_typing(window, cx);
            }
            CopilotEffect::ScrollTranscript => {
                if self.tab == Tab::Transcript {
                    self.transcript_scroll.scroll_to_bottom();
                }
            }
            CopilotEffect::Exit => {
                cx.quit();
                return;
            }
        }
        if hinted {
            // A hint is for a free bar: never over a line being said,
            // something being read, or a hidden copilot.
            if self.bar_is_free() {
                self.hint_shown = Some(Instant::now());
            } else {
                self.model.hint = None;
            }
        }
        if let Some((id, spoken, automatic)) = answer_started {
            // A line to say goes on the bar; only what the user is already
            // reading in the panel, or asked to read, belongs there. Without
            // the microphone the bar cannot follow them through it.
            let reading = self.panel_open && (automatic || self.typing);
            if !spoken || reading || !self.model.settings.capture_microphone {
                self.stop_prompting(cx);
                self.open_panel();
            } else if let Some(prompting) = &mut self.prompting
                && !prompting.prompter.is_empty()
            {
                // The user may be in the middle of the line showing.
                prompting.upcoming = Some(id);
            } else {
                self.start_prompting(id);
            }
        }
        if let Some(id) = planned {
            self.start_prompting(id);
        }
        self.update_line();
        if !corrected
            && self.newest_corrected()
            && self.prompting.is_none()
            && !self.panel_open
            && self.model.settings.capture_microphone
        {
            // They have said the line, and it was wrong.
            if let Some(id) = self.model.answers.last().map(|answer| answer.id) {
                self.start_prompting(id);
                self.update_line();
            }
        }
        if alert && self.prompting.is_none() {
            self.show_alert(cx);
        }
        if ending {
            self.panel_open = false;
            self.settings_open = false;
            self.tab = Tab::Live;
            self.prompting = None;
            self.clear_hint();
            self.stop_typing(false, cx);
            self.set_visible(true, cx);
        }
        if settings_event && !self.settings_open {
            self.load_text_settings(window, cx);
        }
        if self.model.notice.is_some() && self.model.notice != had_notice {
            self.notice_at = Some(Instant::now());
        }
        cx.notify();
    }

    fn newest_corrected(&self) -> bool {
        self.model
            .answers
            .last()
            .is_some_and(AnswerCardModel::is_corrected)
    }

    /// Shows the newest answer's line as written so far.
    fn update_line(&mut self) {
        let Some(answer) = self.model.answers.last() else {
            return;
        };
        let (id, script, automatic) = (answer.id, answer.script(), answer.automatic);
        let failed = matches!(answer.status, AnswerStatus::Failed(_));
        let only_research = script.is_empty() && !answer.body.trim().is_empty();
        let Some(prompting) = &mut self.prompting else {
            return;
        };
        if only_research {
            // Nothing was written to be said: this is for reading, which
            // the user gets by asking, never by an answer nobody asked for.
            self.prompting = None;
            self.morph = Some(Instant::now());
            if !automatic {
                self.open_panel();
            }
            return;
        }
        if prompting.upcoming == Some(id) && failed && automatic {
            // Nobody asked for it; the line showing is still good.
            prompting.upcoming = None;
        } else if prompting.upcoming == Some(id) && (failed || !script.is_empty()) {
            self.start_prompting(id);
        }
        if let Some(prompting) = &mut self.prompting
            && prompting.answer == id
        {
            prompting.prompter.set_line(&script);
        }
    }

    /// Opens the panel on its newest answer.
    fn open_panel(&mut self) {
        self.panel_open = true;
        self.clear_hint();
        self.settings_open = false;
        self.tab = Tab::Live;
        self.body_scroll.set_offset(gpui::point(px(0.), px(0.)));
    }

    /// An alert is worth a glance, hidden or collapsed, but never the panel:
    /// it goes on the bar as one line. A panel already open shows it in full.
    fn show_alert(&mut self, cx: &mut Context<Self>) {
        self.set_visible(true, cx);
        if self.panel_open || self.alert_hinted {
            return;
        }
        let Some(alert) = &self.model.alert else {
            return;
        };
        self.model.hint = Some(alert_hint(alert));
        self.hint_shown = Some(Instant::now());
        self.alert_hinted = true;
    }

    fn close_alert(&mut self) {
        self.model.alert = None;
    }

    /// Whether the bar shows only its controls, so a hint may take it.
    fn bar_is_free(&self) -> bool {
        self.visible
            && self.prompting.is_none()
            && !self.panel_open
            && !self.typing
            && !self.model.ending
            && self.model.notes_path.is_none()
    }

    fn hint_ttl(&self) -> Duration {
        match self.model.hint.as_ref().map(|hint| hint.kind) {
            Some(HintKind::Alert) => ALERT_HINT_TTL,
            _ => HINT_TTL,
        }
    }

    fn hint_expired(&self) -> bool {
        !self.hint_held
            && self
                .hint_shown
                .is_some_and(|shown| shown.elapsed() >= self.hint_ttl())
    }

    /// The share of its time the hint on the bar still has, from 1 to 0.
    fn hint_time_left(&self) -> f32 {
        if self.hint_held {
            return 1.0;
        }
        let ttl = self.hint_ttl().as_secs_f32();
        self.hint_shown.map_or(0.0, |shown| {
            (1.0 - shown.elapsed().as_secs_f32() / ttl).clamp(0.0, 1.0)
        })
    }

    /// The mouse came onto the hint, or left it. A hint that was being read
    /// gets a moment more once the mouse moves on.
    fn hold_hint(&mut self, held: bool) {
        if self.hint_held
            && !held
            && let Some(shown) = self.hint_shown
        {
            let latest = Instant::now()
                .checked_sub(self.hint_ttl().saturating_sub(HINT_GRACE))
                .unwrap_or(shown);
            self.hint_shown = Some(shown.max(latest));
        }
        self.hint_held = held;
    }

    /// Takes the hint off the bar. An alert that had its glance is done
    /// with, unless the panel is showing it in full.
    fn clear_hint(&mut self) {
        self.hint_shown = None;
        self.hint_held = false;
        if let Some(hint) = self.model.hint.take()
            && hint.kind == HintKind::Alert
            && !self.panel_open
        {
            self.model.alert = None;
        }
    }

    /// The hint on the bar, if one is showing.
    #[cfg(feature = "test-support")]
    pub fn hinted(&self) -> Option<CopilotHint> {
        self.model
            .hint
            .clone()
            .filter(|_| self.hint_shown.is_some())
    }

    /// The assist shortcut: asks what to say or, pressed again while that
    /// line still answers what they said, shows everything behind it.
    fn assist(&mut self, cx: &mut Context<Self>) {
        let shown = self.visible;
        self.set_visible(true, cx);
        let failed = self
            .model
            .latest_answer()
            .is_some_and(|answer| matches!(answer.status, AnswerStatus::Failed(_)));
        match &self.prompting {
            // A line that appeared by itself under the user's finger is
            // already what they were asking for.
            Some(prompting) if shown && prompting.shown.elapsed() < JUST_SHOWN => {}
            Some(prompting)
                if shown
                    && !failed
                    && self.model.them_words() < prompting.them_words + NEW_WORDS =>
            {
                if prompting.upcoming.is_none() && !prompting.prompter.is_empty() {
                    self.open_panel();
                }
            }
            _ => self.act(CopilotAction::Assist),
        }
    }

    fn start_prompting(&mut self, answer: u64) {
        self.model.drop_planned(Some(answer));
        // A hint on the bar is as wide as its words, not as the controls.
        let hinting = self.hint_shown.is_some();
        self.hint_shown = None;
        self.model.hint = None;
        if self.prompting.is_none() {
            if self.morph.is_none()
                && !hinting
                && let Some(bar) = self.shape.borrow().bar
            {
                self.controls_width = f32::from(bar.size.width) + 2.0;
            }
            self.morph = Some(Instant::now());
        }
        let asked = self
            .model
            .latest_answer()
            .is_some_and(|answer| !answer.automatic);
        if self.panel_open && asked {
            // Asking for a line is the answer to the alert showing.
            self.model.alert = None;
        }
        self.panel_open = false;
        self.settings_open = false;
        self.prompting = Some(Prompting {
            answer,
            prompter: Prompter::new(&self.model.partial_me),
            shown: Instant::now(),
            advanced: Instant::now(),
            them_words: self.model.them_words(),
            upcoming: None,
        });
    }

    fn stop_prompting(&mut self, cx: &mut Context<Self>) {
        if self.prompting.take().is_some() {
            self.morph = Some(Instant::now());
            self.model.drop_planned(None);
            // An alert raised meanwhile waited for the line to be said.
            if self.model.alert.is_some() {
                self.show_alert(cx);
            }
        }
    }

    /// The phrase on the bar, while there is a line to say.
    #[cfg(feature = "test-support")]
    pub fn prompted(&self) -> Option<String> {
        self.prompting
            .as_ref()
            .and_then(|prompting| prompting.prompter.cue())
            .map(|cue| cue.phrase)
    }

    /// The prepared question the panel suggests, if any.
    #[cfg(feature = "test-support")]
    pub fn suggested_question(&self) -> Option<String> {
        self.model.plan_next.clone()
    }

    /// How many answers the panel holds.
    #[cfg(feature = "test-support")]
    pub fn answers_shown(&self) -> usize {
        self.model.answers.len()
    }

    /// Moves the line to say along with the words just heard.
    fn follow_words(&mut self, event: &CopilotEvent) {
        let Some(Prompting { prompter, .. }) = &mut self.prompting else {
            return;
        };
        match event {
            CopilotEvent::PartialTranscript {
                speaker: Speaker::Me,
                text,
            } => prompter.hear(text),
            CopilotEvent::Transcript(line) => match line.speaker {
                Speaker::Me => prompter.hear_line(&line.text),
                Speaker::Them => prompter.hear_them(&line.text),
            },
            _ => {}
        }
    }

    /// Moves the line to say along with the user's voice, and takes it away
    /// once it has done its job.
    fn follow_voice(&mut self, cx: &mut Context<Self>) {
        let Some(prompting) = &mut self.prompting else {
            return;
        };
        let speaking = self.model.speaking_me
            && self
                .model
                .levels_me
                .last()
                .is_some_and(|level| *level >= VOICE_LEVEL);
        let now = Instant::now();
        let elapsed = now.duration_since(prompting.advanced).as_secs_f32();
        prompting.advanced = now;
        prompting.prompter.advance(elapsed, speaking);
        if prompting.shown.elapsed() < SETTLE {
            prompting.them_words = prompting.them_words.max(self.model.them_words());
        }
        let written = prompting.upcoming.is_none()
            && self.model.answers.last().is_none_or(|answer| {
                !answer.instant_active
                    && (!answer.status.is_active() || !answer.script().is_empty())
            });
        if prompting.prompter.is_over(written) {
            self.stop_prompting(cx);
        }
    }

    /// Opens the settings sheet.
    pub fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        self.panel_open = true;
        self.load_text_settings(window, cx);
        cx.notify();
    }

    /// Switches the panel to the live transcript.
    pub fn show_transcript(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::Transcript;
        self.settings_open = false;
        self.panel_open = true;
        cx.notify();
    }

    /// Names the line-to-say button under the bar, as the mouse on it does.
    pub fn show_assist_caption(&mut self, cx: &mut Context<Self>) {
        self.caption = Some(bar::BarControl::Assist);
        cx.notify();
    }

    pub fn set_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.panel_open = open;
        cx.notify();
    }

    fn act(&self, action: CopilotAction) {
        (self.actions)(action);
    }

    fn update_settings(&mut self, change: impl FnOnce(&mut CopilotSettings)) {
        let mut settings = self.model.settings.clone();
        change(&mut settings);
        self.model.settings = settings.clone();
        self.act(CopilotAction::UpdateSettings(Box::new(settings)));
    }

    fn save_text_settings(&mut self, cx: &mut Context<Self>) {
        // The goal is the sheet's only text; the rest is edited in Settings.
        let goal = self.goal.read(cx).value().trim().to_owned();
        self.update_settings(|settings| settings.meeting_goal = goal);
        self.model.notice = Some("Goal saved".into());
        self.notice_at = Some(Instant::now());
    }

    fn panel_height(&self) -> f32 {
        if self.live_body_shown() {
            self.live_fit.get().height().unwrap_or(COPILOT_LIVE_HEIGHT)
        } else if self.settings_open
            || self.tab == Tab::Transcript
            || self.model.ending
            || self.model.notes_path.is_some()
        {
            COPILOT_PANEL_HEIGHT
        } else {
            COPILOT_LIVE_HEIGHT
        }
    }

    /// Whether the panel shows only live insights, which fit their content.
    /// Answers get the full height from their first word, so the ask box does
    /// not move while one streams in; settings, the transcript, and the
    /// wrap-up keep full height too.
    fn live_body_shown(&self) -> bool {
        !self.settings_open
            && self.tab == Tab::Live
            && !self.model.ending
            && self.model.notes_path.is_none()
            && self.model.answers.is_empty()
    }

    /// Whether only the notes-ready bar is shown: the notes are saved and
    /// the wrap-up has not been opened.
    fn notes_ready_shown(&self) -> bool {
        self.model.notes_path.is_some() && !self.panel_open
    }

    /// Whether only a bar saying the notes are being written is shown.
    fn writing_notes_shown(&self) -> bool {
        self.model.ending && self.model.notes_path.is_none() && !self.panel_open
    }

    fn desired_size(&self) -> (f32, f32) {
        let height = COPILOT_TOP_MARGIN
            + COPILOT_BAR_HEIGHT
            + if self.panel_open {
                COPILOT_PANEL_GAP + self.panel_height()
            } else if self.prompting.is_some() || self.morph.is_some() {
                PROMPTER_HEIGHT - PILL_HEIGHT
            } else {
                0.0
            }
            + SHADOW_MARGIN;
        (COPILOT_WIDTH, height)
    }

    /// Host window calls run on a later turn of the event loop: Win32 sends
    /// size and activation messages synchronously, and GPUI must not be
    /// re-entered while it is rendering.
    fn with_host(
        &self,
        cx: &mut Context<Self>,
        call: impl FnOnce(&dyn CopilotWindowHost) + 'static,
    ) {
        let host = Rc::clone(&self.host);
        cx.spawn(async move |_, _| call(host.as_ref())).detach();
    }

    fn sync_host(&mut self, cx: &mut Context<Self>) {
        let size = self.desired_size();
        if self.window_size != Some(size) {
            self.window_size = Some(size);
            self.with_host(cx, move |host| host.resize(size.0, size.1));
        }
        let excluded = self.model.settings.hide_from_screen_share;
        if self.capture_excluded != excluded {
            self.capture_excluded = excluded;
            self.with_host(cx, move |host| host.set_capture_excluded(excluded));
        }
    }

    fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if !visible && self.typing {
            self.stop_typing(true, cx);
        }
        self.with_host(cx, move |host| host.set_visible(visible));
    }

    fn start_typing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            self.set_visible(true, cx);
        }
        if !self.typing {
            self.typing = true;
            self.with_host(cx, |host| host.begin_typing());
        }
        self.ask.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn start_settings_typing(&mut self, cx: &mut Context<Self>) {
        if !self.typing {
            self.typing = true;
            self.with_host(cx, |host| host.begin_typing());
        }
    }

    fn stop_typing(&mut self, restore_focus: bool, cx: &mut Context<Self>) {
        if self.typing {
            self.typing = false;
            self.with_host(cx, move |host| host.end_typing(restore_focus));
        }
    }

    fn rewrite(&mut self, id: u64, style: RewriteStyle, cx: &mut Context<Self>) {
        if let Some(text) = self.model.begin_rewrite(id, style) {
            self.act(CopilotAction::Rewrite { id, style, text });
            cx.notify();
        }
    }

    fn step_version(&mut self, id: u64, forward: bool, cx: &mut Context<Self>) {
        if let Some(text) = self.model.step_version(id, forward) {
            self.act(CopilotAction::KeepVersion { id, text });
            cx.notify();
        }
    }

    /// Opens the name editor for one of the other side's voices.
    pub fn begin_naming(&mut self, voice: u8, window: &mut Window, cx: &mut Context<Self>) {
        self.naming = Some(voice);
        let current = self
            .model
            .speaker_names
            .get(&voice)
            .cloned()
            .unwrap_or_default();
        self.name_input.update(cx, |input, cx| {
            input.set_value(current, window, cx);
            input.focus(window, cx);
        });
        self.start_settings_typing(cx);
        cx.notify();
    }

    /// Names a voice; an empty name returns it to "Them A".
    fn name_voice(&mut self, voice: u8, name: &str, cx: &mut Context<Self>) {
        self.model.name_speaker(voice, name);
        self.act(CopilotAction::NameSpeaker {
            voice,
            name: name.trim().to_owned(),
        });
        self.naming = None;
        self.stop_typing(true, cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            if self.settings_open {
                self.settings_open = false;
            }
            self.naming = None;
            self.stop_typing(true, cx);
            cx.notify();
        }
    }

    fn elapsed_label(&self) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        format_offset(
            now.saturating_sub(self.model.session_started_unix_ms)
                .max(0) as u64,
        )
    }
}

impl CopilotWindow {
    /// The window hears that the mouse left it, but not where it went, so
    /// whatever was under the mouse would stay lit, and a label under the bar
    /// would stay up. The window is as small as what it shows, which makes
    /// leaving it the usual way off a button. The host says the mouse is
    /// outside, once for each time it leaves, and everything settles.
    fn notice_the_mouse_leaving(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hovered = window.is_window_hovered();
        if self.window_hovered && !hovered && !self.mouse_told_outside {
            self.mouse_told_outside = true;
            self.with_host(cx, |host| host.mouse_left());
        }
        self.window_hovered = hovered;
    }
}

impl Render for CopilotWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.notice_the_mouse_leaving(window, cx);
        if self.panel_open {
            // The panel shows the line with everything else.
            self.prompting = None;
            self.morph = None;
            self.hint_shown = None;
            self.model.hint = None;
        }
        if self.morph.is_some_and(|morph| morph.elapsed() >= MORPH) {
            self.morph = None;
        }
        if self.hint_shown.is_none() {
            self.hint_held = false;
        }
        // A control that left the bar never hears the mouse leave it.
        if !self.visible
            || self.prompting.is_some()
            || self.hint_shown.is_some()
            || self.model.ending
            || self.model.notes_path.is_some()
        {
            self.caption = None;
        }
        self.sync_host(cx);
        if !self.panel_open && self.shape.borrow().panel.is_some() {
            self.shape.borrow_mut().panel = None;
            apply_shape(&self.shape, &self.host, cx);
        }
        // The label under the bar is measured as it is painted; it leaves
        // the window's shape once the mouse has moved on.
        if (self.caption.is_none() || !self.visible) && self.shape.borrow().caption.is_some() {
            self.shape.borrow_mut().caption = None;
            apply_shape(&self.shape, &self.host, cx);
        }
        let bar = if self.notes_ready_shown() {
            self.render_notes_ready(cx).into_any_element()
        } else if self.writing_notes_shown() {
            self.render_writing_pill(cx).into_any_element()
        } else {
            self.render_bar(window, cx).into_any_element()
        };
        let panel = self.panel_open.then(|| self.render_panel(window, cx));
        div()
            .id("copilot-root")
            .size_full()
            .font_family(FONT)
            .text_color(color(TEXT))
            .text_size(px(13.))
            .on_key_down(cx.listener(Self::on_key_down))
            // The mouse is back inside: its next leaving is told again.
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, _| {
                this.mouse_told_outside = false;
            }))
            .child(bar)
            .children(panel)
    }
}
