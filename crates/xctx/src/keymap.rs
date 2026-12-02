//! The app's actions and the keys bound to them.

use gpui::{Action, App, KeyBinding, SharedString, actions};

/// The key context of the main window's root element; every binding below lives in it.
pub const WORKSPACE_CONTEXT: &str = "Workspace";

actions!(
    xctx,
    [
        /// Quit the app.
        Quit,
        /// Close the focused pane; the last pane of a tab closes the tab.
        ClosePane,
        /// Close the window.
        CloseWindow,
        /// Open a new tab with a shell.
        NewTab,
        /// Open a new tab with an omp agent.
        NewOmpTab,
        /// Split the focused pane side by side, with a new omp agent.
        NewOmpSplit,
        /// Split the focused pane side by side, with omp's own terminal UI.
        NewOmpTerminalSplit,
        /// Edit the focused browser's address.
        FocusAddress,
        /// Reload the focused browser's page.
        ReloadPage,
        /// Split the focused pane side by side, with a new browser.
        NewBrowserSplit,
        /// Close the active tab and everything running in it.
        CloseTab,
        /// Show the next tab.
        NextTab,
        /// Show the previous tab.
        PrevTab,
        /// Split the focused pane side by side, with a new shell.
        SplitRight,
        /// Split the focused pane top and bottom, with a new shell.
        SplitDown,
        /// Focus the pane to the left.
        FocusLeft,
        /// Focus the pane to the right.
        FocusRight,
        /// Focus the pane above.
        FocusUp,
        /// Focus the pane below.
        FocusDown,
        /// Focus the next pane in order.
        FocusNext,
        /// Focus the previous pane in order.
        FocusPrev,
        /// Shrink the focused pane sideways.
        ResizeLeft,
        /// Grow the focused pane sideways.
        ResizeRight,
        /// Shrink the focused pane vertically.
        ResizeUp,
        /// Grow the focused pane vertically.
        ResizeDown,
        /// Zoom the focused pane, or end the zoom.
        ToggleZoom,
        /// Open the command palette, or close it.
        TogglePalette,
        /// Make the window translucent (the blurred desktop shows through), or opaque.
        ToggleTranslucency,
        /// Split the focused pane top and bottom, with a new omp agent (no key; in the command palette).
        NewOmpSplitDown,
        /// Move the focused omp pane between the native view and omp's terminal UI (no key; in the command
        /// palette).
        SwitchOmpView,
        /// Open a new tab with a browser (no key; in the command palette).
        NewBrowserTab,
        /// Forget where omp typed in a shell opens, so xctx asks again (no key; in the command palette).
        AskAgainTypedOmp,
    ]
);

/// Show the tab in slot `0` (zero-based); bound to Cmd+1 to Cmd+9.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = xctx, no_json)]
pub struct ActivateTab(pub usize);

/// The keys that show tabs 1 to 9.
const TAB_KEYS: [&str; 9] = [
    "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
];

/// Register every key binding.
pub fn bind_keys(cx: &mut App) {
    let ws = Some(WORKSPACE_CONTEXT);
    let mut bindings = vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", ClosePane, ws),
        KeyBinding::new("cmd-shift-w", CloseWindow, None),
        KeyBinding::new("cmd-t", NewTab, ws),
        KeyBinding::new("cmd-shift-t", NewOmpTab, ws),
        KeyBinding::new("cmd-e", NewOmpSplit, ws),
        KeyBinding::new("cmd-shift-b", NewBrowserSplit, ws),
        KeyBinding::new("cmd-shift-e", NewOmpTerminalSplit, ws),
        KeyBinding::new("cmd-l", FocusAddress, ws),
        KeyBinding::new("cmd-r", ReloadPage, ws),
        KeyBinding::new("cmd-alt-w", CloseTab, ws),
        KeyBinding::new("cmd-shift-]", NextTab, ws),
        KeyBinding::new("cmd-shift-[", PrevTab, ws),
        KeyBinding::new("ctrl-tab", NextTab, ws),
        KeyBinding::new("ctrl-shift-tab", PrevTab, ws),
        KeyBinding::new("cmd-d", SplitRight, ws),
        KeyBinding::new("cmd-shift-d", SplitDown, ws),
        KeyBinding::new("cmd-alt-left", FocusLeft, ws),
        KeyBinding::new("cmd-alt-right", FocusRight, ws),
        KeyBinding::new("cmd-alt-up", FocusUp, ws),
        KeyBinding::new("cmd-alt-down", FocusDown, ws),
        KeyBinding::new("cmd-]", FocusNext, ws),
        KeyBinding::new("cmd-[", FocusPrev, ws),
        KeyBinding::new("cmd-ctrl-left", ResizeLeft, ws),
        KeyBinding::new("cmd-ctrl-right", ResizeRight, ws),
        KeyBinding::new("cmd-ctrl-up", ResizeUp, ws),
        KeyBinding::new("cmd-ctrl-down", ResizeDown, ws),
        KeyBinding::new("cmd-shift-z", ToggleZoom, ws),
        KeyBinding::new("cmd-k", TogglePalette, ws),
    ];
    for (index, key) in TAB_KEYS.into_iter().enumerate() {
        bindings.push(KeyBinding::new(key, ActivateTab(index), ws));
    }
    cx.bind_keys(bindings);
    xctx_ui::command_palette::bind_palette_keys(cx);
}

/// The keys bound to `action` as macOS shows them (such as `⌘⇧]`), or `None` when no key runs it. An action bound
/// to several keys shows the first binding registered in [`bind_keys`], so the choice does not depend on focus.
pub fn key_chord(action: &dyn Action, cx: &App) -> Option<String> {
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let binding = keymap.bindings_for_action(action).next()?;
    let os = cx.platform_info().os;
    let keys: Vec<String> = binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.display(os).to_string())
        .collect();
    Some(keys.join(" "))
}

/// `label` followed by the keys bound to `action`, for a tooltip; just `label` when no key runs it.
pub fn with_key_chord(label: &str, action: &dyn Action, cx: &App) -> SharedString {
    match key_chord(action, cx) {
        Some(keys) => format!("{label} {keys}").into(),
        None => SharedString::from(label.to_owned()),
    }
}
