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
        /// Open a new tab with a browser (no key; in the command palette).
        NewBrowserTab,
        /// Open a new tab running Hypomnema, the agent-history search (no key; in the command palette).
        NewHypomnemaTab,
        /// Open a new tab that installs Homebrew, if missing, and the recommended tools (no key; in the command
        /// palette).
        InstallTools,
        /// Copy the cookies of the other browsers on this Mac into the browser pane, so its sites start signed
        /// in (no key; in the command palette).
        ImportBrowserData,
        /// Fan the active tab's subagent Deck and step to the next card (hold Ctrl, tap `, release to peek).
        DeckCycleNext,
        /// Fan the active tab's subagent Deck and step to the previous card.
        DeckCyclePrev,
        /// Toggle the Done pile of finished subagents in the active tab's Deck.
        ToggleDonePile,
        /// Pin the highlighted or peeked subagent card as a split pane.
        PinDeckCard,
        /// Close the open subagent peek sheet and return focus to the active pane.
        CloseDeckPeek,
    ]
);

/// Show the tab in slot `0` (zero-based); bound to Cmd+1 to Cmd+9.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = xctx, no_json)]
pub struct ActivateTab(pub usize);

/// Peek subagent card `0` (zero-based) in the active tab's Deck; bound to Alt+1 to Alt+9.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = xctx, no_json)]
pub struct PeekDeckCard(pub usize);

/// The keys that show tabs 1 to 9.
const TAB_KEYS: [&str; 9] = [
    "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
];

/// The keys that peek Deck cards 1 to 9.
const DECK_CARD_KEYS: [&str; 9] = [
    "alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6", "alt-7", "alt-8", "alt-9",
];

/// Register every key binding.
pub fn bind_keys(cx: &mut App) {
    let ws = Some(WORKSPACE_CONTEXT);
    let mut bindings = vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", ClosePane, ws),
        KeyBinding::new("cmd-shift-w", CloseWindow, None),
        KeyBinding::new("cmd-t", NewTab, ws),
        KeyBinding::new("cmd-shift-b", NewBrowserSplit, ws),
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
        KeyBinding::new("ctrl-`", DeckCycleNext, ws),
        KeyBinding::new("ctrl-shift-`", DeckCyclePrev, ws),
        KeyBinding::new("alt-0", ToggleDonePile, ws),
    ];
    for (index, key) in TAB_KEYS.into_iter().enumerate() {
        bindings.push(KeyBinding::new(key, ActivateTab(index), ws));
    }
    for (index, key) in DECK_CARD_KEYS.into_iter().enumerate() {
        bindings.push(KeyBinding::new(key, PeekDeckCard(index), ws));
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
