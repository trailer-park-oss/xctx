//! Self-contained [`Spinner`] GPUI entity for running activity indicators.
//!
//! Per performance rule 3 in `docs/architecture.md`, `Spinner` is its own GPUI entity so each animation
//! frame notifies only the spinner view and never re-renders the parent workspace or pane tree.
//! When reduced motion is enabled, or the window is inactive ([`ambient_enabled`]), the spinner
//! renders statically and schedules zero animation frames; it resumes when the window activates.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use gpui::{Context, Radians, Subscription, Window, prelude::*, radians};

use crate::icon::{Icon, IconName, IconSize};
use crate::motion::{SPINNER_PERIOD, ambient_enabled, notify_on_activation};
use crate::theme::Tone;

/// Compute the rotation angle of a spinner at `elapsed` within `period`.
///
/// Returns `0` radians when `reduced_motion` is `true` or `period` is zero.
pub fn spinner_angle(elapsed: Duration, period: Duration, reduced_motion: bool) -> Radians {
    if reduced_motion || period.is_zero() {
        return radians(0.0);
    }
    let period_nanos = period.as_nanos();
    let phase = (elapsed.as_nanos() % period_nanos) as f64 / period_nanos as f64;
    radians((phase as f32) * TAU)
}

/// An isolated GPUI entity displaying a rotating activity indicator.
///
/// Construct with `cx.new(|_| Spinner::new())` and mount the `Entity<Spinner>` directly inside a
/// parent view. Ticking calls `window.request_animation_frame()`, which only invalidates this
/// entity.
pub struct Spinner {
    size: IconSize,
    active: bool,
    started_at: Instant,
    activation: Option<Subscription>,
}

impl Default for Spinner {
    fn default() -> Self {
        Self::new()
    }
}

impl Spinner {
    /// Create an active [`IconSize::Sm`] spinner tinted with [`Tone::Accent`].
    pub fn new() -> Self {
        Self {
            size: IconSize::Sm,
            active: true,
            started_at: Instant::now(),
            activation: None,
        }
    }

    /// Set the icon size.
    pub fn size(mut self, size: IconSize) -> Self {
        self.size = size;
        self
    }

    /// Toggle whether the spinner is active, notifying only this entity.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            if active {
                self.started_at = Instant::now();
            }
            cx.notify();
        }
    }
}

impl Render for Spinner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.active && self.activation.is_none() {
            self.activation = Some(notify_on_activation(window, cx));
        }
        let (icon_name, angle) = if !self.active {
            (IconName::Idle, None)
        } else if !ambient_enabled(window, cx) {
            // Reduced motion or inactive window: static running glyph, no frames scheduled.
            (IconName::Running, None)
        } else {
            let angle = spinner_angle(self.started_at.elapsed(), SPINNER_PERIOD, false);
            window.request_animation_frame();
            (IconName::Running, Some(angle))
        };

        let mut icon = Icon::new(icon_name).size(self.size).tone(Tone::Accent);
        if let Some(angle) = angle {
            icon = icon.rotation(angle);
        }
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_angle_wraps_and_stops_for_reduced_motion() {
        let period = Duration::from_millis(1000);
        assert_eq!(
            spinner_angle(Duration::from_millis(250), period, true),
            radians(0.0)
        );
        assert_eq!(
            spinner_angle(Duration::from_millis(250), Duration::ZERO, false),
            radians(0.0)
        );

        let quarter: f32 = spinner_angle(Duration::from_millis(250), period, false).0;
        assert!((quarter - TAU * 0.25).abs() < 1e-5);

        let wrapped: f32 = spinner_angle(Duration::from_millis(1250), period, false).0;
        assert!((wrapped - TAU * 0.25).abs() < 1e-5);
    }
}
