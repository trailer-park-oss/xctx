<p align="center"><img src="macos/xctx.svg" alt="xctx icon: two leaves crossing to form an x on a sunrise tile" width="128"></p>

# xctx

xctx is a terminal multiplexer for macOS, built with Rust and GPUI: tabs of split panes, where a pane is a
terminal or a web page. Panes and tabs drag anywhere: onto a pane's edge to split, onto a tab to join it, or between tabs to become one. See
[`docs/architecture.md`](docs/architecture.md) for how it is put together.

## Coding agent

Every terminal has `harness`, the [xctx-harness](https://github.com/trailer-park-oss/xctx-harness) coding agent,
bundled with the app. Type `harness` in any pane to start a session in that folder; sign in from the chat with
`/login` or `/key`. Tab completes its commands and options.
Harness Markdown tables render as aligned terminal boxes; fenced SVG and Mermaid diagrams render inline.

## Keys

| Keys | Does |
| --- | --- |
| `⌘T` | New tab with a shell |
| `⌘D` / `⌘⇧D` | Split right / down with a shell |
| `⌘⇧B` | Split with a browser |
| `⌘W` / `⌘⌥W` / `⌘⇧W` | Close the pane / the tab / the window |
| `⌘⌥←→↑↓`, `⌘[` `⌘]` | Move focus between panes |
| `⌘⌃←→↑↓` | Resize the focused pane |
| `⌘⇧Z` | Zoom the focused pane |
| `⌘1`–`⌘9`, `⌘⇧[` `⌘⇧]`, `⌃Tab` | Show a tab, the previous or the next one |
| `⌘L` / `⌘R` | Browser: focus the address / reload |
| `⌘K` | Command palette (`>` actions, `#` tabs) |

## Prerequisites

- macOS 13.0 or later
- Xcode (or Xcode Command Line Tools)
- [mise](https://mise.jdx.dev/)

Install the pinned Rust toolchain (`rustfmt` and `clippy` included):

```sh
mise trust
mise install
```

## Tasks

| Task | Description |
| --- | --- |
| `mise run dev` | Run the app in debug mode |
| `mise run build` | Build the app in release mode |
| `mise run bundle` | Assemble the release build into `xctx.app` at the repo root |
| `mise run dmg` | Build `xctx.dmg`; signed and notarized when configured (see [`docs/release.md`](docs/release.md)) |
| `mise run test` | Run tests across the workspace |
| `mise run fmt` / `mise run fmt:check` | Format, or check formatting |
| `mise run lint` | Run Clippy on every target with warnings as errors |
| `mise run ci` | `fmt:check`, `lint` and `test` together; must pass before every commit |
| `mise run clean` | Remove build artifacts, `xctx.app` and `xctx.dmg` |

To try a build without touching your preferences, give it its own data directory:
`XCTX_DATA_DIR=/tmp/xctx-try mise run dev`.

## Tests

`mise run ci` runs everything. To run one area:

```sh
mise exec -- cargo test -p xctx-layout     # the pane tree and drops
mise exec -- cargo test -p xctx-term       # terminal sessions and input
mise exec -- cargo test -p xctx            # tabs: reorder, merge, move panes
```

Tests use temporary directories and never touch your real data or repositories.

## Releasing

Pushing a `v*` tag builds a signed, notarized `xctx.dmg` and attaches it to a GitHub release
(`git tag v0.1.0 && git push origin v0.1.0`). Setup, local builds and secret rotation are in
[`docs/release.md`](docs/release.md).
