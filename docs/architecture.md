# Architecture

xctx is a native macOS terminal multiplexer in Rust on GPUI: tabs of split panes, where a pane is a terminal or a web
page.

## Crates

Every directory under `crates/` is a workspace member. Only `xctx` and crates named `-view` or `-ui` may depend on
GPUI; logic that can be tested without a window lives in a crate that does not.

| Crate | GPUI | What it holds |
| --- | --- | --- |
| `xctx` | yes | The app: the window, tabs, panes, key bindings, preferences, the browser pane's glue |
| `xctx-ui` | yes | Theme, icons, motion, the split view, prompt input, command palette, overlays, buttons |
| `xctx-term-view` | yes | The terminal pane: draws a session's grid, turns keys and the mouse into input |
| `xctx-web-view` | yes | A live `WKWebView` placed over the browser pane |
| `xctx-core` | no | The app name, the data directory and atomic writes, the command palette's matching |
| `xctx-layout` | no | The pane tree: split, close, focus, resize, zoom, drop and graft, and the layout of rectangles |
| `xctx-term` | no | Terminal sessions: the PTY, the emulator (alacritty_terminal) and input encoding |
| `xctx-browser` | no | Which pages the browser pane may open, and its errors |

```
xctx ─┬─ xctx-ui ─┬─ xctx-layout
      │           └─ xctx-core
      ├─ xctx-term-view ── xctx-term
      ├─ xctx-web-view ── xctx-browser
      └─ xctx-layout, xctx-core, xctx-term
```

## The completion popup

Tab in a terminal can open a popup of folders and files that the app draws itself, not the shell. The zsh plugin
`shell/plugins/xctx-complete` finds the matches (only when `XCTX_NATIVE_COMPLETION` is set, which the app does for
every shell it starts) and sends them in a private escape sequence, `ESC ] 7770 ; word RS items BEL`.
`xctx-term`'s `PrivateOscFilter` takes that sequence out of the output before the emulator sees it and the session
reports it as `TerminalEvent::Completion`. `TerminalView` shows the popup under the cursor; accepting an item types
one DEL per character of the word, then the item's text, into the shell. No file access happens in the app.

## The Deck (subagents)

A parent `xctx-harness` session reports its live subagents via `ESC ] 7772 ; agents US <standard-base64 UTF-8 JSON> BEL`,
where the JSON array holds snapshots `{id, name, task, state, cost, coding}` (`state` in `running | done | failed |
stopped | needs-you`, `cost` in USD, `coding` distinguishing isolated-checkout coding agents from read-only research
agents). `xctx-term` parses and validates canonical 36-character UUIDs (`is_valid_agent_uuid`), dropping malformed
entries and clamping non-finite/negative costs.

- **Per-tab Deck (`crates/xctx/src/deck.rs`, `deck_ui.rs`)**: each tab aggregates snapshots from its harness panes into
  active cards (`needs-you`, `running`) and a Done pile (`done`, `failed`, `stopped`). Stacked state spines sit on the
  tab itself; hovering fans out the cards with deduplicated title/task, status, coding/research type cue, USD cost,
  and actions.
- **Peek and pin**: clicking a card (or `⌥1`…`⌥9`, or releasing `⌃` after `⌃\``) opens a live attached terminal sheet
  running `harness attach <UUID>` via `TerminalConfig::new("harness").args(["attach", id])` (validated UUID only, no
  shell interpolation). Dragging a card onto `SplitView` (`DraggedAgent`) or clicking Pin promotes the live terminal
  into a split pane without restarting it; dropping onto the tab strip opens a new tab; dragging a pinned agent pane
  onto the tab's spines re-stacks it.
- **Control actions and handoff**: Stop (with confirmation) sends a bracketed-paste message
  `__xctx_agent__:{"action":"stop","id":"<UUID>"}` back to the owning parent harness terminal. Finished agent handoff,
  patch review, and card retirement are managed by the parent harness session rather than manual Deck buttons.
- **Attention and lifecycle**: transitions into `needs-you` surface a non-focus-stealing attention pop (and raise tab
  attention on background tabs). Closing a tab/pane, exiting an attached terminal, or receiving `OSC 7772;clear`
  cleans up the corresponding Deck state.

## Tabs, panes and drag and drop

A tab (`TabId`) is a `PaneTree` (`xctx-layout`) plus what runs in each pane, keyed by `PaneId`. Pane ids are unique
across tabs for the life of the app, so everything addresses a pane by its `PaneId` alone and the workspace finds it
in whichever tab holds it now; a terminal or page keeps working when its pane moves to another tab
(`crates/xctx/src/tabs.rs` holds the window-free rules for reordering, merging and moving, and their tests).

- A pane header drags its pane: onto another pane's edge (split there), its middle (swap), a tab (join it), or the
  gap between two tabs (become a tab there).
- A tab drags itself: along the tab strip (reorder), onto a tab's middle (join it), or onto another tab's panes (join
  that layout at the edge it lands on). Dragging the shown tab brings up its neighbour so its panes can take it, and
  holding a drag over a tab for half a second shows that tab.
- While a drag is over a pane, the panes glide to the layout the drop would make and the space it opens shows what
  is coming. The target is judged on the real layout, never on the preview, so it does not move under the pointer.

## Data

Preferences are kept in `~/Library/Application Support/xctx`, or in `$XCTX_DATA_DIR` when it is set (tests and second
copies of the app use it). Every write goes through a temporary file and a rename.

## Performance and motion

The budget is one frame at 120Hz: 8ms, at p99, while scrolling, resizing a split, dragging or animating. These rules
keep it by construction:

1. **Nothing slow on the main thread.** No file, process or socket call in a `render`, an action or an event
   handler; they go through `cx.background_executor()` and come back with the result.
2. **`render` only reads.** It builds elements from state already in memory.
3. **A notify repaints as little as possible.** State that changes often (a terminal) lives in its own
   entity, drawn as a cached view (`.cached(..)`), so its `cx.notify()` re-renders that view and not the
   workspace or the other panes. A cached view draws stale unless every change to what it shows notifies it.
4. **Terminal output is coalesced** to one snapshot per frame (`TerminalView`'s `wakeup_pending`).
5. **Motion is bold but bounded.** Springs (`crates/xctx-ui/src/motion.rs`), layout glides and glows, up to 500ms for
   big moves and 80 to 200ms for small feedback. Input is never delayed: handlers are live from the first frame.
   Reduced motion snaps everything to its final state with no frames scheduled. Every animation that is not ambient
   ends and stops asking for frames; ambient loops (the loading sweep) pause while the window is
   inactive. Old content never replays its entrance. Animation runs in small elements of its own, never by
   notifying a large view (a terminal, a transcript) each frame.

## History

The design and milestone documents of the agent-orchestration product xctx started as (spaces, worktrees, the
Parent Agent, the Inbox, attempts, plugins) are in git history before this file was added.
