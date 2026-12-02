//! The shared motion engine: duration tiers, easings, spring presets, the hand-stepped spring helpers
//! ([`at_rest`], [`settle_toward`]), ambient helpers and [`MotionSettings`], the reduced-motion switch.
//!
//! Build-vs-buy: GPUI 0.3.14 already ships a retargetable, velocity-preserving analytic spring
//! ([`SpringConfig`], [`SpringAnimation`], `AnimationExt::with_spring`) that snaps under
//! [`gpui::App::reduce_motion`] and stops scheduling frames once settled. No external animation
//! crate was adopted: it would duplicate that solver and add a second frame model.
//!
//! Rules every surface keeps:
//! - Input is never delayed: handlers are live from frame 0.
//! - Reduced motion snaps to the final state and schedules zero frames (ambient loops off). GPUI's
//!   `with_animation` / `with_spring` already do this under [`gpui::App::reduce_motion`], so wrap elements in
//!   them unconditionally; only hand-stepped springs ([`settle_toward`]) need the flag.
//! - One-shot animations end and stop requesting frames; ambient loops run only while
//!   [`ambient_enabled`] is true.
//! - Animate through small isolated elements (`with_animation`, `with_spring`, [`crate::Spinner`]),
//!   never by notifying large views every frame.

use std::time::Duration;

use std::f32::consts::TAU;

use gpui::{Animation, App, Context, Pixels, Subscription, Window, px, sampled_easing};

pub use gpui::{
    AnimationExt, AnimationPhase, Interpolate, SpringAnimation, SpringConfig, SpringPlayback,
    SpringState,
};

/// Micro feedback (hover, press, tiny fades): 120ms.
pub const MICRO: Duration = Duration::from_millis(120);
/// Standard transition (overlays, toasts, tab changes): 220ms.
pub const STANDARD: Duration = Duration::from_millis(220);
/// Default fade + slide duration for overlays and toasts ([`STANDARD`]).
pub const OVERLAY_DURATION: Duration = STANDARD;
/// Maximum duration of any timed transition (big moves, hero reveals): 500ms. [`enter_animation`] keeps to it.
pub const MAX_DURATION: Duration = Duration::from_millis(500);
/// Full revolution period for [`crate::Spinner`]: 900ms.
pub const SPINNER_PERIOD: Duration = Duration::from_millis(900);

/// Default slide offset (in pixels) when an overlay or toast enters.
pub const OVERLAY_OFFSET_PX: f32 = 12.0;

/// Fast, crisp spring with a barely visible overshoot (damping ratio about 0.85). For hover,
/// press, indicators and small moves.
pub const SPRING_SNAPPY: SpringConfig = SpringConfig::new(520.0, 38.0, 1.0);
/// Critically damped spring: no overshoot, soft landing. For layout (width/height glides,
/// pane resize, expand/collapse).
pub const SPRING_SMOOTH: SpringConfig = SpringConfig::new(260.0, 32.2, 1.0);
/// Under-damped spring with a clear overshoot (damping ratio about 0.55). For entrances and
/// attention ("wow") moments.
pub const SPRING_BOUNCY: SpringConfig = SpringConfig::new(340.0, 20.0, 1.0);

/// The reduced-motion preference, read and written through GPUI's own [`App::reduce_motion`], so the custom
/// springs here and GPUI's `with_animation` / `with_spring` (which render their end state and schedule no frames
/// while it is set) never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionSettings;

impl MotionSettings {
    /// Whether reduced motion is on: transitions snap to their final state and ambient loops (such as
    /// [`crate::Spinner`]) render statically with no scheduled frames.
    pub fn is_reduced(cx: &App) -> bool {
        cx.reduce_motion()
    }

    /// Turn reduced motion on or off (GPUI's [`App::set_reduce_motion`]); every window redraws when it changes.
    pub fn set_reduced(cx: &mut App, reduced: bool) {
        cx.set_reduce_motion(reduced);
    }
}

/// A spring at rest at `position`.
pub fn at_rest(position: f32) -> SpringState {
    SpringState {
        position,
        velocity: 0.0,
    }
}

/// Advance `state` by `dt` seconds toward `goal` with `config`, keeping its velocity; returns whether it is still
/// moving (so the caller must request another frame). Once it is within `epsilon` of `goal` and nearly still it is
/// put [`at_rest`] on `goal`; with `snap` (reduced motion, or a change that must not animate) it goes there at once.
pub fn settle_toward(
    config: &SpringConfig,
    state: &mut SpringState,
    goal: f32,
    dt: f32,
    epsilon: f32,
    snap: bool,
) -> bool {
    if !snap {
        *state = config.step(*state, goal, dt);
        if !config.is_settled(*state, goal, epsilon) {
            return true;
        }
    }
    *state = at_rest(goal);
    false
}

/// Linear interpolation between `from` and `to` for `t` clamped to `0.0..=1.0`. Use
/// [`lerp_unclamped`] to let overshooting springs and [`ease_out_back`] go past `to`.
pub fn lerp(from: f32, to: f32, t: f32) -> f32 {
    let clamped = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    from + (to - from) * clamped
}

/// Opacity in `0.0..=1.0` for an eased `progress` value.
pub fn opacity_for(progress: f32) -> f32 {
    lerp(0.0, 1.0, progress)
}

/// Linear interpolation that does not clamp `t`, so overshooting progress extrapolates.
/// A non-finite `t` yields `to`.
pub fn lerp_unclamped(from: f32, to: f32, t: f32) -> f32 {
    if t.is_finite() {
        from + (to - from) * t
    } else {
        to
    }
}

/// Offset in pixels sliding from `from_px` toward `0.0` as `progress` moves from `0.0` to `1.0`.
/// Not clamped: an overshooting `progress` (above `1.0`) moves past `0.0`.
pub fn offset_px(from_px: f32, progress: f32) -> Pixels {
    px(lerp_unclamped(from_px, 0.0, progress))
}

/// Quintic ease-out: very fast start, long soft settle. Input is clamped to `0.0..=1.0`.
pub fn ease_out_quint(t: f32) -> f32 {
    if !t.is_finite() {
        return 1.0;
    }
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv * inv * inv
}

/// A one-shot GPUI [`Animation`] of `duration` (at most [`MAX_DURATION`], at least 1ms) easing with
/// [`ease_out_quint`], for entrances. Under reduced motion GPUI renders its end state and schedules no frames.
pub fn enter_animation(duration: Duration) -> Animation {
    Animation::new(duration.clamp(Duration::from_millis(1), MAX_DURATION))
        .with_easing(ease_out_quint)
}

/// Smooth attention pulse over one cycle: `0.0` at `t = 0`, `1.0` at `t = 0.5`, back to `0.0`.
/// Use as an opacity weight for a repeating animation (e.g. the needs-you pulse).
pub fn pulse(t: f32) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    0.5 - 0.5 * (t.rem_euclid(1.0) * TAU).cos()
}

/// [`pulse`] mapped into `min..=max`, e.g. `pulse_between(t, 0.55, 1.0)` for a gentle glow.
pub fn pulse_between(t: f32, min: f32, max: f32) -> f32 {
    min + (max - min) * pulse(t)
}

/// Exponential ease-out: an almost instant start and a very long soft tail. Good for large
/// moves (panels, hero reveals). Input is clamped to `0.0..=1.0`.
pub fn ease_out_expo(t: f32) -> f32 {
    if !t.is_finite() {
        return 1.0;
    }
    let t = t.clamp(0.0, 1.0);
    if t >= 1.0 {
        1.0
    } else {
        1.0 - 2f32.powf(-10.0 * t)
    }
}

/// Ease-out with overshoot (peaks about 10% past `1.0`, then settles at `1.0`). The result
/// leaves `0.0..=1.0`, so pair it with [`lerp_unclamped`] or [`offset_px`]. Input is clamped.
pub fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    if !t.is_finite() {
        return 1.0;
    }
    let u = t.clamp(0.0, 1.0) - 1.0;
    1.0 + C3 * u * u * u + C1 * u * u
}

/// A one-shot [`Animation`] that plays a spring from `0` to `1` from rest and runs exactly until
/// the spring settles. Its eased value overshoots `1.0` for under-damped configs, so map it
/// with [`lerp_unclamped`]. Retargeting restarts it: for interruptible values (hover, layout,
/// tab indicator) prefer `with_spring` and [`SpringAnimation`], which keep velocity.
/// Under reduced motion GPUI renders the end state and schedules no frames.
pub fn spring_animation(config: SpringConfig) -> Animation {
    let (duration, easing) = sampled_easing(config, 0.002);
    Animation::new(duration).with_easing(easing)
}

/// Whether decorative looping motion (spinner, shimmer, pulse, drift) may run right now: false
/// under reduced motion or while the window is inactive. Ambient views must render a static
/// frame and request no animation frame when this is false.
pub fn ambient_enabled(window: &Window, cx: &App) -> bool {
    !MotionSettings::is_reduced(cx) && window.is_window_active()
}

/// A looping [`Animation`] of the given `period`, phase-locked to GPUI's shared clock so every
/// ambient effect on screen stays in sync. Only attach it while [`ambient_enabled`] is true
/// (render the static end state otherwise), and wrap the smallest element that changes.
pub fn ambient_animation(period: Duration) -> Animation {
    Animation::new(period.max(Duration::from_millis(1))).repeat_synced()
}

/// Re-render the calling view whenever its window gains or loses focus, so a view that gates
/// ambient motion on [`ambient_enabled`] restarts promptly on activation. Keep the returned
/// [`Subscription`] in the view; dropping it stops the observation.
pub fn notify_on_activation<T: 'static>(window: &mut Window, cx: &mut Context<T>) -> Subscription {
    cx.observe_window_activation(window, |_, _, cx| cx.notify())
}

/// Map a looping phase `t` (`0.0..=1.0`) to a sweep position for a shimmer or highlight band,
/// travelling from `-margin` to `1.0 + margin` (fractions of the element's width) so the band
/// fully enters and leaves. Multiply by the element width to place it.
pub fn sweep(t: f32, margin: f32) -> f32 {
    let t = if t.is_finite() {
        t.rem_euclid(1.0)
    } else {
        0.0
    };
    -margin + t * (1.0 + 2.0 * margin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulse_is_a_smooth_closed_cycle() {
        assert!(pulse(0.0).abs() < 1e-6);
        assert!((pulse(0.5) - 1.0).abs() < 1e-6);
        assert!((pulse(1.0)).abs() < 1e-5);
        assert!((pulse(0.25) - 0.5).abs() < 1e-5);
        assert_eq!(pulse(f32::NAN), 0.0);
        assert!((pulse_between(0.5, 0.5, 1.0) - 1.0).abs() < 1e-6);
        assert!((pulse_between(0.0, 0.5, 1.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn expo_and_back_easings() {
        assert_eq!(ease_out_expo(0.0), 0.0);
        assert_eq!(ease_out_expo(1.0), 1.0);
        assert_eq!(ease_out_expo(f32::NAN), 1.0);
        assert!(ease_out_expo(0.3) > ease_out_quint(0.3) - 0.2);
        assert!(ease_out_back(0.0).abs() < 1e-6);
        assert!((ease_out_back(1.0) - 1.0).abs() < 1e-6);
        let peak = (1..100)
            .map(|i| ease_out_back(i as f32 / 100.0))
            .fold(0.0, f32::max);
        assert!(peak > 1.05 && peak < 1.15);
    }

    #[test]
    fn spring_presets_behave_and_settle() {
        for (cfg, overshoots) in [
            (SPRING_SNAPPY, true),
            (SPRING_SMOOTH, false),
            (SPRING_BOUNCY, true),
        ] {
            let mut st = at_rest(0.0);
            let mut peak = 0.0f32;
            for _ in 0..120 {
                st = cfg.step(st, 1.0, 1.0 / 120.0);
                peak = peak.max(st.position);
            }
            assert_eq!(peak > 1.0005, overshoots, "{cfg:?} peak {peak}");
            assert!(cfg.is_settled(st, 1.0, 0.002));
            let (d, _) = sampled_easing(cfg, 0.002);
            assert!(d <= Duration::from_millis(900), "{cfg:?} settles in {d:?}");
        }
        assert!(SPRING_BOUNCY.canonical().1 < SPRING_SNAPPY.canonical().1);
    }

    #[test]
    fn retargeting_keeps_velocity() {
        let mut st = at_rest(0.0);
        st = SPRING_SNAPPY.step(st, 1.0, 0.05);
        assert!(st.velocity > 0.0);
        let st2 = SPRING_SNAPPY.step(st, 0.0, 0.0);
        assert_eq!(st2.velocity, st.velocity);
        assert_eq!(st2.position, st.position);
    }

    #[test]
    fn settle_toward_moves_then_rests_exactly_on_the_goal() {
        let mut state = at_rest(0.0);
        let mut frames = 0;
        while settle_toward(&SPRING_SNAPPY, &mut state, 1.0, 1.0 / 60.0, 0.002, false) {
            frames += 1;
            assert!(frames < 120, "a snappy spring settles within two seconds");
        }
        assert!(frames > 0);
        assert_eq!(state, at_rest(1.0));
        // At rest on the goal it asks for no frames.
        assert!(!settle_toward(
            &SPRING_SNAPPY,
            &mut state,
            1.0,
            1.0 / 60.0,
            0.002,
            false
        ));
    }

    #[test]
    fn settle_toward_snaps_when_asked() {
        let mut state = SpringState {
            position: 0.3,
            velocity: 4.0,
        };
        assert!(!settle_toward(
            &SPRING_BOUNCY,
            &mut state,
            2.0,
            1.0 / 60.0,
            0.01,
            true
        ));
        assert_eq!(state, at_rest(2.0));
    }

    #[test]
    fn enter_animation_is_bounded() {
        assert_eq!(
            enter_animation(Duration::ZERO).duration,
            Duration::from_millis(1)
        );
        assert_eq!(
            enter_animation(Duration::from_secs(9)).duration,
            MAX_DURATION
        );
        assert_eq!(enter_animation(MICRO).duration, MICRO);
    }

    #[test]
    fn spring_and_ambient_animations() {
        let a = spring_animation(SPRING_BOUNCY);
        assert!(a.oneshot);
        assert!((a.easing)(0.0).abs() < 1e-6);
        assert!(((a.easing)(1.0) - 1.0).abs() < 1e-6);
        let max = (1..200)
            .map(|i| (a.easing)(i as f32 / 200.0))
            .fold(0.0, f32::max);
        assert!(max > 1.0);
        let amb = ambient_animation(Duration::ZERO);
        assert!(!amb.oneshot && amb.synced && !amb.duration.is_zero());
    }
}
