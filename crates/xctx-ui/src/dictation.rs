//! App-wide optional dictation and the per-prompt recording lifetime.

use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use gpui::{
    AnyElement, App, Context, Entity, Focusable, Global, MouseButton, Render, Subscription, Task,
    Window, div, prelude::*, px,
};
use xctx_speech::{Addon, Event, Recording};

use crate::{Button, ButtonSize, ButtonVariant, IconName, IconSize, PromptInput, Spinner, Theme};

/// Install state shared by the command palette and opted-in composer controls.
pub struct Dictation {
    addon: Addon,
    installed: bool,
    changing: bool,
    active: Weak<()>,
}

impl Global for Dictation {}

impl Dictation {
    /// Expose dictation only on builds that know their matching release asset.
    pub fn init(root: PathBuf, cx: &mut App) {
        if let Some(addon) = Addon::new(root) {
            let installed = addon.installed();
            cx.set_global(Self {
                addon,
                installed,
                changing: false,
                active: Weak::new(),
            });
        }
    }

    /// Palette management action, its user-facing title, and whether it removes the add-on.
    pub fn management_action(cx: &App) -> Option<(String, bool)> {
        let state = cx.try_global::<Self>()?;
        if state.changing {
            return None;
        }
        let label = if state.installed {
            "Remove voice input".into()
        } else {
            format!(
                "Set up voice input (English · {} MB download)",
                state.addon.download_bytes().div_ceil(1_000_000)
            )
        };
        Some((label, state.installed))
    }

    /// Run the explicitly requested install or removal on the background executor.
    pub fn change(remove: bool, cx: &mut App) -> Option<Task<Result<(), String>>> {
        let state = cx.try_global::<Self>()?;
        if state.changing || state.installed != remove || state.active.strong_count() != 0 {
            return None;
        }
        let addon = state.addon.clone();
        cx.global_mut::<Self>().changing = true;
        Some(cx.background_executor().spawn(async move {
            if remove {
                addon.remove()
            } else {
                addon.install()
            }
        }))
    }

    /// Settle the command palette operation and update every composer that can dictate.
    pub fn complete_change(remove: bool, success: bool, cx: &mut App) {
        let state = cx.global_mut::<Self>();
        state.changing = false;
        if success {
            state.installed = !remove;
        }
        cx.refresh_windows();
    }

    /// The record control for an opted-in prompt, in the composer's control row: the mic at rest, or
    /// the live waveform, phase, Stop and Cancel while recording. Absent if dictation is not installed.
    pub fn control(input: &Entity<PromptInput>, cx: &App) -> Option<AnyElement> {
        let state = cx.try_global::<Self>()?;
        if !state.installed || state.changing {
            return None;
        }
        let prompt = input.read(cx);
        if !prompt.allows_dictation() {
            return None;
        }
        let theme = Theme::of(cx);
        if let Some(session) = &prompt.dictation {
            let listening = session.phase == Phase::Listening;
            let status = match session.phase {
                Phase::Starting => "Getting ready…",
                Phase::Listening => "Listening…",
                Phase::Stopping => "Stopping mic…",
                Phase::Finishing => "Finishing text…",
            };
            let visual = if listening {
                session.waveform.clone().into_any_element()
            } else {
                session.spinner.clone().into_any_element()
            };
            let mut control = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .pl(px(10.0))
                .pr(px(4.0))
                .py(px(4.0))
                .rounded_full()
                .bg(theme.selection)
                .child(visual)
                .child(
                    div()
                        .text_size(Theme::TEXT_XS)
                        .whitespace_nowrap()
                        .text_color(theme.text)
                        .child(status),
                );
            if listening {
                let target = input.downgrade();
                control = control.child(
                    Button::new("dictation", "Stop")
                        .size(ButtonSize::Regular)
                        .rounded_full()
                        .variant(ButtonVariant::Secondary)
                        .selected(true)
                        .tooltip("Stop and keep text (⌘⇧M) · Review before sending")
                        .on_click(move |_, window, cx| {
                            let _ = target.update(cx, |input, cx| {
                                input.toggle_dictation(window, cx);
                            });
                        }),
                );
            }
            let target = input.downgrade();
            control = control.child(
                Button::new("voice-cancel", "")
                    .icon(IconName::Close)
                    .size(ButtonSize::Regular)
                    .variant(ButtonVariant::Ghost)
                    .rounded_full()
                    .tooltip("Cancel and discard recording (Esc)")
                    .on_click(move |_, _, cx| {
                        let _ = target.update(cx, |input, cx| input.cancel_dictation(cx));
                    }),
            );
            return Some(microphone_control(control));
        }
        let elsewhere = state.active.strong_count() != 0;
        let target = input.downgrade();
        let button = Button::new("dictation", "")
            .size(ButtonSize::Regular)
            .rounded_full()
            .variant(ButtonVariant::Ghost)
            .icon(IconName::Microphone)
            .tooltip(if elsewhere {
                "Microphone is in use in another composer"
            } else {
                "Speak to type (⌘⇧M) · English · Audio stays on this Mac"
            })
            .disabled(elsewhere)
            .on_click(move |_, window, cx| {
                let _ = target.update(cx, |input, cx| input.toggle_dictation(window, cx));
            });
        Some(microphone_control(button))
    }
}

/// Bars in the live waveform and the height it draws into.
const WAVE_BARS: usize = 32;
const WAVE_HEIGHT: f32 = 18.0;

/// Map microphone RMS onto a readable bar height using a −50 dB to −10 dB range.
fn wave_level(rms: f32) -> f32 {
    let decibels = 20.0 * rms.max(1e-6).log10();
    ((decibels + 50.0) / 40.0).clamp(0.0, 1.0)
}

/// Scrolling microphone bars. An entity so level ticks repaint only the waveform, not its host row.
struct Waveform {
    levels: Vec<f32>,
}

impl Waveform {
    fn new() -> Self {
        Self {
            levels: vec![0.0; WAVE_BARS],
        }
    }

    fn push(&mut self, level: f32) {
        self.levels.remove(0);
        self.levels.push(level);
    }
}

impl Render for Waveform {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .h(px(WAVE_HEIGHT))
            .children(self.levels.iter().map(|&level| {
                div()
                    .flex_none()
                    .w(px(2.0))
                    .h(px(2.0 + level * (WAVE_HEIGHT - 2.0)))
                    .rounded_full()
                    .bg(theme.accent)
            }))
    }
}

fn microphone_control(button: impl IntoElement) -> AnyElement {
    div()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            // A focusable ancestor otherwise steals focus on mouse-down,
            // cancelling the session before the Stop click can run.
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(button)
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Listening,
    Stopping,
    Finishing,
}

pub(crate) struct Session {
    lease: Rc<()>,
    recording: Recording,
    spinner: Entity<Spinner>,
    phase: Phase,
    waveform: Entity<Waveform>,
    pub(crate) preview: String,
    _listeners: [Subscription; 3],
}

impl PromptInput {
    /// Whether a dictation session owns this draft, including finalization.
    pub fn is_dictating(&self) -> bool {
        self.dictation.is_some()
    }

    pub(crate) fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        if self.dictation.take().is_some() {
            cx.notify();
            cx.refresh_windows();
        }
    }

    pub(crate) fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(session) = &mut self.dictation {
            match session.phase {
                Phase::Starting => {
                    self.cancel_dictation(cx);
                }
                Phase::Listening => {
                    session.recording.finish();
                    session.phase = Phase::Stopping;
                    cx.refresh_windows();
                }
                Phase::Stopping | Phase::Finishing => {}
            }
            return true;
        }
        let Some(state) = cx.try_global::<Dictation>() else {
            return false;
        };
        if !self.allows_dictation()
            || !state.installed
            || state.changing
            || state.active.strong_count() != 0
        {
            return false;
        }
        self.dictation_error = None;
        let (recording, mut events) = match state.addon.record() {
            Ok(recording) => recording,
            Err(error) => {
                self.dictation_error = Some(error.into());
                cx.notify();
                return true;
            }
        };
        let lease = Rc::new(());
        let id = Rc::downgrade(&lease);
        let level_id = id.clone();
        cx.global_mut::<Dictation>().active = id.clone();
        let focus = self.focus_handle(cx);
        focus.focus(window, cx);
        let listeners = [
            cx.on_blur(&focus, window, |input, _, cx| {
                input.cancel_dictation(cx);
            }),
            cx.observe_window_activation(window, |input, window, cx| {
                if !window.is_window_active() {
                    input.cancel_dictation(cx);
                }
            }),
            cx.on_app_quit(|input, cx| {
                input.cancel_dictation(cx);
                async {}
            }),
        ];
        self.dictation = Some(Session {
            lease,
            recording,
            spinner: cx.new(|_| Spinner::new().size(IconSize::Xs)),
            phase: Phase::Starting,
            waveform: cx.new(|_| Waveform::new()),
            preview: String::new(),
            _listeners: listeners,
        });
        cx.notify();
        cx.refresh_windows();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let event = events
                    .next()
                    .await
                    .unwrap_or_else(|| Event::Error("Voice input stopped. Try again.".into()));
                let keep_going = this.update_in(cx, |input, window, cx| {
                    if !input.matches_dictation(&id) {
                        return false;
                    }
                    if !window.is_window_active() || !input.focus_handle(cx).is_focused(window) {
                        input.cancel_dictation(cx);
                        return false;
                    }
                    input.apply_dictation_event(event, cx)
                });
                if !matches!(keep_going, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let alive = this.update_in(cx, |input, _, cx| {
                    if !input.matches_dictation(&level_id) {
                        return false;
                    }
                    input.sample_level(cx);
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        true
    }

    fn matches_dictation(&self, id: &Weak<()>) -> bool {
        self.dictation
            .as_ref()
            .is_some_and(|session| id.as_ptr() == Rc::as_ptr(&session.lease))
    }

    /// Shift in the newest microphone level and repaint the waveform.
    fn sample_level(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.dictation else {
            return;
        };
        let level = if session.phase == Phase::Listening {
            wave_level(session.recording.level())
        } else {
            0.0
        };
        session.waveform.update(cx, |waveform, cx| {
            waveform.push(level);
            cx.notify();
        });
    }

    fn apply_dictation_event(&mut self, event: Event, cx: &mut Context<Self>) -> bool {
        let Some(session) = &mut self.dictation else {
            return false;
        };
        let result = match event {
            Event::Ready => {
                session.phase = Phase::Listening;
                cx.refresh_windows();
                return true;
            }
            Event::Finishing => {
                session.phase = Phase::Finishing;
                cx.refresh_windows();
                return true;
            }
            Event::Preview(text) => {
                if session.preview != text {
                    session.preview = text;
                    cx.notify();
                }
                return true;
            }
            Event::Final(text) => Ok(text),
            Event::NoSpeech => {
                Err("No speech heard. Try speaking closer to the microphone.".into())
            }
            Event::Error(error) => Err(error),
        };
        self.cancel_dictation(cx);
        match result {
            Ok(text) => self.commit_dictation(&text),
            Err(error) => self.dictation_error = Some(error.into()),
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{FocusHandle, Modifiers, Render, TestAppContext};
    use std::cell::Cell;

    struct Host {
        input: Entity<PromptInput>,
        focus: FocusHandle,
        stopped: Rc<Cell<bool>>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let stopped = self.stopped.clone();
            div()
                .track_focus(&self.focus)
                .child(self.input.clone())
                .child(microphone_control(
                    Button::new("stop", "Stop")
                        .selector("stop-dictation")
                        .on_click(move |_, _, _| stopped.set(true)),
                ))
        }
    }

    #[test]
    fn wave_level_maps_silence_to_zero_and_clips_loud_input() {
        assert_eq!(wave_level(0.0), 0.0);
        assert!(wave_level(0.01) > 0.2);
        assert_eq!(wave_level(1.0), 1.0);
    }

    #[gpui::test]
    fn stop_click_preserves_composer_focus(cx: &mut TestAppContext) {
        let stopped = Rc::new(Cell::new(false));
        let stop = stopped.clone();
        let (host, cx) = cx.add_window_view(|_, cx| Host {
            input: cx.new(PromptInput::new),
            focus: cx.focus_handle(),
            stopped: stop,
        });
        let blurred = Rc::new(Cell::new(false));
        let blur = blurred.clone();
        let subscription = host.update_in(cx, |host, window, cx| {
            let focus = host.input.focus_handle(cx);
            focus.focus(window, cx);
            cx.on_blur(&focus, window, move |_, _, _| blur.set(true))
        });
        cx.run_until_parked();
        let bounds = cx.debug_bounds("stop-dictation").unwrap();
        cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(!blurred.get(), "mouse-down must not cancel dictation");
        cx.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(stopped.get(), "Stop must still receive its click");
        assert!(!blurred.get());
        drop(subscription);
    }
}
