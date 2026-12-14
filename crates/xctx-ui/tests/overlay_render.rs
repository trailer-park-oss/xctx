//! Headless GPUI render tests for `Overlay` scrim, Escape and focus-trap behaviour.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Context, FocusHandle, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext,
    Window, div, prelude::*, px,
};
use xctx_ui::overlay::OverlayPlacement;
use xctx_ui::{MotionSettings, Overlay, Theme};

struct OverlayHost {
    open: bool,
    focus_handle: FocusHandle,
    events: Rc<RefCell<Vec<String>>>,
}

impl Render for OverlayHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let events_close = self.events.clone();
        let events_trap = self.events.clone();
        let entity = cx.entity().downgrade();

        let overlay = self.open.then(|| {
            Overlay::new(
                "test-overlay",
                div()
                    .p_4()
                    .debug_selector(|| "overlay-inner".to_owned())
                    .child("Overlay content"),
            )
            .placement(OverlayPlacement::Center)
            .width(px(300.0))
            .focus_handle(self.focus_handle.clone())
            .backdrop_selector("overlay-backdrop")
            .surface_selector("overlay-surface")
            .on_focus_trap(move |event, _, _| {
                events_trap
                    .borrow_mut()
                    .push(format!("trap:{}", event.keystroke.key));
            })
            .on_close(move |_, cx| {
                events_close.borrow_mut().push("close".to_owned());
                let _ = entity.update(cx, |this, cx| {
                    this.open = false;
                    cx.notify();
                });
            })
        });

        div().relative().size_full().children(overlay)
    }
}

fn click_point(vcx: &mut VisualTestContext, pt: gpui::Point<gpui::Pixels>) {
    vcx.simulate_click(pt, Modifiers::default());
    vcx.run_until_parked();
}

#[gpui::test]
fn overlay_handles_surface_click_backdrop_click_tab_trap_and_escape(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        MotionSettings::set_reduced(cx, true);
    });

    let events = Rc::new(RefCell::new(Vec::<String>::new()));
    let events_clone = events.clone();
    let (host, vcx) = cx.add_window_view(|window, cx| {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        OverlayHost {
            open: true,
            focus_handle,
            events: events_clone,
        }
    });

    vcx.run_until_parked();
    let surface_bounds = vcx
        .debug_bounds("overlay-surface")
        .expect("surface must be drawn");
    let backdrop_bounds = vcx
        .debug_bounds("overlay-backdrop")
        .expect("backdrop must be drawn");

    // Clicking inside the surface does not close the overlay.
    click_point(vcx, surface_bounds.center());
    assert!(events.borrow().is_empty());
    vcx.read(|cx| assert!(host.read(cx).open));

    // Pressing Tab triggers the focus trap hook rather than escaping.
    vcx.simulate_keystrokes("tab");
    vcx.run_until_parked();
    assert_eq!(events.borrow().as_slice(), ["trap:tab"]);

    // Pressing Escape invokes on_close and closes the overlay.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(events.borrow().as_slice(), ["trap:tab", "close"]);
    vcx.read(|cx| assert!(!host.read(cx).open));

    // Re-open and test clicking on the scrim backdrop outside the surface.
    vcx.update(|window, cx| {
        host.update(cx, |this, cx| {
            this.open = true;
            window.focus(&this.focus_handle, cx);
            cx.notify();
        });
    });
    vcx.run_until_parked();

    // Top-left corner of the backdrop is outside the centred surface.
    let scrim_pt = gpui::point(
        backdrop_bounds.origin.x + px(4.0),
        backdrop_bounds.origin.y + px(4.0),
    );
    click_point(vcx, scrim_pt);
    assert_eq!(events.borrow().as_slice(), ["trap:tab", "close", "close"]);
    vcx.read(|cx| assert!(!host.read(cx).open));
}
