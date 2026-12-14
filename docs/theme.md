# Theme

Every colour xctx draws comes from `Theme` (`crates/xctx-ui/src/theme.rs`): `Theme::dark()` and `Theme::light()` follow
the system appearance and switch at runtime. The values are final; when one looks wrong on screen, change it here and
in `theme.rs` together.

The palette follows omp's default dark theme (`titanium`): one cool blue-grey family for every neutral, three surface
levels (`chrome` around the content, `surface` for it, `raised` above it), a second accent (`meta`) for numbers so
read-outs never compete with buttons, state shown as a tinted background rather than only as text, and an intensity
ramp for "how much" (grey, lighter grey, accent, gold). omp's own status colours are tuned for
thin terminal glyphs; used as fills they glare, so the palette keeps their structure and lowers their saturation.

## Tokens

`Theme` in `crates/xctx-ui/src/theme.rs` gets these fields. `Theme::dark()` and a new `Theme::light()` return the
two columns.

### Surfaces and borders

| Field | Dark | Light | Use |
| --- | --- | --- | --- |
| `chrome` | `#0f1216` | `#eceef2` | Window background, the tab bar, split gaps |
| `surface` | `#151820` | `#f8f9fb` | Panes, the terminal background, cards |
| `raised` | `#1c2029` | `#ffffff` | Pane headers, inputs, resting buttons, hovered rows |
| `overlay` | `#232834` | `#ffffff` | Dialogs, the palette, menus, the drag card |
| `border_subtle` | `#1f252d` | `#e4e7ec` | Dividers inside a surface, split dividers at rest |
| `border` | `#2a3038` | `#d3d8e0` | Outlines of cards, inputs, panes |
| `border_strong` | `#3b424d` | `#b4bac6` | Outlines of overlays, hovered inputs |
| `scrim` | `#000000` at 50% | `#1a1e26` at 30% | Behind an overlay |

### Text

| Field | Dark | Light | Use | Contrast on `surface` |
| --- | --- | --- | --- | --- |
| `text` | `#e8ecf4` | `#1a1e26` | Primary text | 15.0 / 15.9 |
| `text_muted` | `#9ca3b0` | `#545b69` | Labels, inactive rows, secondary lines | 7.0 / 6.5 |
| `text_subtle` | `#6b7280` | `#737a89` | Placeholders, key hints, timestamps only | 3.7 / 4.1 |

`text_subtle` is below 4.5:1 on purpose. Never use it for anything the user must read to act.

### Accent, read-outs and status

| Field | Dark | Light | Use |
| --- | --- | --- | --- |
| `accent` | `#2ea8ff` | `#006db3` | Primary buttons, links, the focus ring, the caret, the selected item's marker |
| `accent_hover` | `#47b2ff` | `#005f9c` | A primary button under the mouse |
| `on_accent` | `#0f1216` | `#ffffff` | Text on an `accent`, `success` or `danger` fill |
| `selection` | `accent` at 16% | `accent` at 14% | Selected row background, text selection |
| `meta` | `#d4c090` | `#7a6118` | Read-outs: counts, key chords in the palette |
| `success` | `#3ddc84` | `#157a46` | Running, passed, agreed |
| `warning` | `#ffb347` | `#9a5a00` | Needs you, paused, waiting for approval |
| `danger` | `#ff5c6a` | `#c6283a` | Failed, blocked, production, destructive actions |

Tinted elements (badges, gate rows, banners) keep the existing rule in `Theme::tone`, with new alphas: text is the
tone colour, fill is the tone colour at 12%, outline is the tone colour at 40%. `Tone::Neutral` is `text_muted` on
`raised` with a `border` outline.

### Agent colours

| Field | Dark | Light |
| --- | --- | --- |
| `agent[0]` | `#b392f0` | `#6f42c1` |
| `agent[1]` | `#39d0c4` | `#0b7d76` |
| `agent[2]` | `#f47fb8` | `#b83280` |
| `agent[3]` | `#a8d672` | `#4d7c0f` |
| `agent[4]` | `#8aa4ff` | `#3b5bdb` |
| `agent[5]` | `#ff9e64` | `#b45309` |

The six agent colours feed `gpui-component`'s chart and list palette (`crates/xctx-ui/src/kit.rs`). Red is never one
of them, because it means error, and each is at least 3:1 against every surface it is drawn on.

### Terminal

`TerminalTheme` (`crates/xctx-term-view/src/theme.rs`) keeps its shape. `xctx-term-view` must not depend on
`xctx-ui`, so `Theme` carries the 16 ANSI colours and `crates/xctx` builds the `TerminalTheme` from the `Theme`.

| `TerminalTheme` field | From `Theme` |
| --- | --- |
| `background` | `surface` |
| `foreground` | `text` |
| `cursor` | `text` |
| `cursor_text` | `surface` |
| `selection` | `accent` at 33% |
| `scrollback_indicator` | `text_muted` at 40% |
| `ansi` | `ansi` (below) |

| ANSI | Dark | Light | | ANSI | Dark | Light |
| --- | --- | --- | --- | --- | --- | --- |
| 0 black | `#3b424d` | `#1a1e26` | | 8 bright black | `#6b7280` | `#737a89` |
| 1 red | `#ff5c6a` | `#c6283a` | | 9 bright red | `#ff8a94` | `#e0465a` |
| 2 green | `#3ddc84` | `#157a46` | | 10 bright green | `#7dedb0` | `#1f9d5c` |
| 3 yellow | `#f0c040` | `#8a6a00` | | 11 bright yellow | `#fddb72` | `#a67c00` |
| 4 blue | `#2ea8ff` | `#0073bd` | | 12 bright blue | `#6ec9ff` | `#2a8fd6` |
| 5 magenta | `#d06fed` | `#9b36b7` | | 13 bright magenta | `#e69dfc` | `#b65fd0` |
| 6 cyan | `#13d1cd` | `#0b7d86` | | 14 bright cyan | `#75efea` | `#1397a1` |
| 7 white | `#c3c9d3` | `#545b69` | | 15 bright white | `#f7f9fc` | `#9aa1ae` |

## App icon

The icon (`macos/xctx.svg`, also shown on the empty window and in the README) is the one place outside `Theme`: its
colours are its own, chosen to be bright rather than to match the window.

| Part | Colours |
| --- | --- |
| Tile, a sunrise gradient from top left to bottom right | `#ffb38a` to `#ffe07a` |
| Front leaf, top to bottom | `#4ade80` to `#15803d` |
| Back leaf, top to bottom | `#2dd4bf` to `#0f766e` |
| Leaf veins | `#ffffff` at 60% |
