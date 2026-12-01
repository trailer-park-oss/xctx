//! Tool calls as cards: one line per call while collapsed (the kind, what it touched, how it ended), the call's
//! output, diff or content when expanded.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{AnyElement, App, ClickEvent, FontWeight, SharedString, Window, div, prelude::*, px};
use serde_json::Value;
use xctx_omp::{ToolRun, ToolState};
use xctx_ui::{
    Badge, Button, ButtonSize, ButtonVariant, Icon, IconName, IconSize, Theme, Tone, Tooltip,
};

use crate::changes::CopyCallback;
use crate::markdown::{code_block_selectable, code_block_selectable_lang};
use crate::selectable::{SegmentId, SelectContext, selectable_plain};

/// Callback invoked when the user clicks to open a file referenced by a tool card or change entry.
pub type OpenFileHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// The kinds of tool card, each with its own summary and body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    /// `bash`: a shell command and its output.
    Bash,
    /// `read`: a file read.
    Read,
    /// `edit`: a change shown as a diff.
    Edit,
    /// `write`: a file written whole.
    Write,
    /// `find`, `grep`, `glob`, `search`, `ast_grep`, `lsp`: a search and its hits.
    Search,
    /// `eval`, `python`: code run in a kernel.
    Eval,
    /// `task`: subagents started.
    Task,
    /// `todo`, `todo_write`: the todo list changed.
    Todo,
    /// `web_search`, `fetch`, `browser`: the web.
    Web,
    /// Anything else, shown by name with its arguments.
    Other,
}

impl ToolKind {
    /// The kind of tool `name`.
    pub fn of(name: &str) -> ToolKind {
        match name {
            "bash" | "shell" | "exec" => ToolKind::Bash,
            "read" => ToolKind::Read,
            "edit" | "ast_edit" | "multiedit" => ToolKind::Edit,
            "write" => ToolKind::Write,
            "find" | "grep" | "glob" | "search" | "ast_grep" | "lsp" => ToolKind::Search,
            "eval" | "python" => ToolKind::Eval,
            "task" => ToolKind::Task,
            "todo" | "todo_write" => ToolKind::Todo,
            "web_search" | "fetch" | "web_fetch" | "browser" => ToolKind::Web,
            _ => ToolKind::Other,
        }
    }

    /// The stable name used in the card's test selector (`omp-tool-<slug>`).
    pub fn slug(self) -> &'static str {
        match self {
            ToolKind::Bash => "bash",
            ToolKind::Read => "read",
            ToolKind::Edit => "edit",
            ToolKind::Write => "write",
            ToolKind::Search => "search",
            ToolKind::Eval => "eval",
            ToolKind::Task => "task",
            ToolKind::Todo => "todo",
            ToolKind::Web => "web",
            ToolKind::Other => "other",
        }
    }

    fn icon(self) -> IconName {
        match self {
            ToolKind::Bash => IconName::Terminal,
            ToolKind::Read | ToolKind::Write => IconName::FileText,
            ToolKind::Edit => IconName::PenTool,
            ToolKind::Search => IconName::Search,
            ToolKind::Eval => IconName::Command,
            ToolKind::Task => IconName::Orchestrator,
            ToolKind::Todo => IconName::Check,
            ToolKind::Web => IconName::Globe,
            ToolKind::Other => IconName::Plugin,
        }
    }

    fn icon_color(self, failed: bool, theme: &Theme) -> gpui::Hsla {
        if failed {
            theme.danger
        } else {
            match self {
                ToolKind::Edit | ToolKind::Write | ToolKind::Task => theme.accent,
                ToolKind::Bash | ToolKind::Eval => theme.meta,
                _ => theme.text_muted,
            }
        }
    }
}

/// Whether tool `name` modifies files (`edit`, `ast_edit`, `multiedit`, `write`) and participates in
/// grouped file-edit cards.
pub fn is_file_edit_tool(name: &str) -> bool {
    matches!(ToolKind::of(name), ToolKind::Edit | ToolKind::Write)
}

/// The longest summary a collapsed card shows, in characters.
pub const SUMMARY_CHARS: usize = 120;

/// The most lines an expanded card shows; the rest are counted.
pub const BODY_LINES: usize = 400;

fn arg<'a>(run: &'a ToolRun, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| run.args.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

/// The diff an edit produced (`details.diff`), when omp reported one.
pub fn edit_diff(run: &ToolRun) -> Option<&str> {
    run.details
        .get("diff")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
}

/// Lines added and removed in a unified diff, not counting the `+++`/`---` file headers.
pub fn diffstat(diff: &str) -> (usize, usize) {
    diff.lines().fold((0, 0), |(add, del), line| {
        if line.starts_with("+++") || line.starts_with("---") {
            (add, del)
        } else if line.starts_with('+') {
            (add + 1, del)
        } else if line.starts_with('-') {
            (add, del + 1)
        } else {
            (add, del)
        }
    })
}

/// What a collapsed card says about `run`: the command, path, pattern, query or tasks, at most
/// [`SUMMARY_CHARS`] characters.
pub fn summary(run: &ToolRun) -> String {
    let path = || arg(run, &["path", "file_path", "file"]);
    let text = match ToolKind::of(&run.name) {
        ToolKind::Bash => arg(run, &["command", "cmd"])
            .map(first_line)
            .unwrap_or_default()
            .to_owned(),
        ToolKind::Read => path().unwrap_or_default().to_owned(),
        ToolKind::Edit => {
            let stat = edit_diff(run).map(diffstat);
            match (path(), stat) {
                (Some(p), Some((a, d))) => format!("{p}  +{a} −{d}"),
                (None, Some((a, d))) => format!("+{a} −{d}"),
                (Some(p), None) => p.to_owned(),
                (None, None) => String::new(),
            }
        }
        ToolKind::Write => {
            let lines = arg(run, &["content"]).map(|c| c.lines().count());
            match (path(), lines) {
                (Some(p), Some(n)) => format!("{p}  {n} lines"),
                (Some(p), None) => p.to_owned(),
                (None, _) => String::new(),
            }
        }
        ToolKind::Search => {
            let what = arg(run, &["pattern", "query", "glob", "symbol"]).unwrap_or_default();
            match path() {
                Some(p) => format!("{what}  in {p}"),
                None => what.to_owned(),
            }
        }
        ToolKind::Eval => arg(run, &["code", "input", "source"])
            .map(first_line)
            .unwrap_or_default()
            .to_owned(),
        ToolKind::Task => {
            let names: Vec<&str> = run
                .args
                .get("tasks")
                .and_then(Value::as_array)
                .map(|tasks| {
                    tasks
                        .iter()
                        .filter_map(|t| t.get("name").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            if names.is_empty() {
                arg(run, &["agent", "description"])
                    .unwrap_or_default()
                    .to_owned()
            } else {
                names.join(", ")
            }
        }
        ToolKind::Todo => {
            let count = ["todos", "ops", "tasks"]
                .iter()
                .find_map(|k| run.args.get(*k).and_then(Value::as_array))
                .map_or(0, Vec::len);
            if count == 0 {
                "update the todo list".to_owned()
            } else {
                format!("{count} changes")
            }
        }
        ToolKind::Web => arg(run, &["query", "url"]).unwrap_or_default().to_owned(),
        ToolKind::Other => match &run.args {
            Value::Object(map) if map.is_empty() => String::new(),
            Value::Null => String::new(),
            args => args.to_string(),
        },
    };
    clip(&text, SUMMARY_CHARS)
}

/// The card's title: the tool's name as omp's terminal UI labels the kind.
pub fn title(run: &ToolRun) -> SharedString {
    match ToolKind::of(&run.name) {
        ToolKind::Bash => "Bash".into(),
        ToolKind::Read => "Read".into(),
        ToolKind::Edit => "Edit".into(),
        ToolKind::Write => "Write".into(),
        ToolKind::Search => SharedString::from(capitalise(&run.name)),
        ToolKind::Eval => "Python".into(),
        ToolKind::Task => "Task".into(),
        ToolKind::Todo => "Todo".into(),
        ToolKind::Web => SharedString::from(capitalise(&run.name.replace('_', " "))),
        ToolKind::Other if run.name.is_empty() => "Tool".into(),
        ToolKind::Other => SharedString::from(run.name.clone()),
    }
}

fn capitalise(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `text` cut to [`BODY_LINES`] lines, with how many were left out.
pub fn clip_lines(text: &str) -> (&str, usize) {
    match text.match_indices('\n').nth(BODY_LINES - 1) {
        Some((cut, _)) => (&text[..cut], text[cut + 1..].lines().count()),
        None => (text, 0),
    }
}

fn state_indicator(state: ToolState, theme: &Theme) -> AnyElement {
    match state {
        ToolState::Done => Icon::new(IconName::Check)
            .size(IconSize::Xs)
            .color(theme.success.alpha(0.85))
            .into_any_element(),
        ToolState::Running => Badge::new("running").tone(Tone::Accent).into_any_element(),
        ToolState::Pending => div()
            .flex_none()
            .text_size(Theme::TEXT_XS)
            .text_color(theme.text_subtle)
            .child("queued")
            .into_any_element(),
        ToolState::Failed => Badge::new("failed").tone(Tone::Danger).into_any_element(),
    }
}

fn next_sel<'a>(
    select: &mut Option<(&'a SelectContext, usize, &mut usize)>,
) -> Option<(&'a SelectContext, SegmentId)> {
    select.as_mut().map(|(ctx, row, ix)| {
        let seg = SegmentId::new(*row, **ix);
        **ix += 1;
        (*ctx, seg)
    })
}

fn body(
    run: &ToolRun,
    select: Option<(&SelectContext, usize, &mut usize)>,
    theme: &Theme,
) -> AnyElement {
    let kind = ToolKind::of(&run.name);
    let failed = run.state == ToolState::Failed;
    let file_lang = arg(run, &["path", "file_path", "file"])
        .and_then(xctx_ui::language_for_path)
        .unwrap_or("");
    let mut parts: Vec<AnyElement> = Vec::new();
    let mut select = select;
    match kind {
        ToolKind::Bash => {
            if let Some(command) = arg(run, &["command", "cmd"]) {
                parts.push(code_block_selectable_lang(
                    "sh",
                    &format!("$ {command}"),
                    false,
                    next_sel(&mut select),
                    theme,
                ));
            }
        }
        ToolKind::Eval => {
            if let Some(code) = arg(run, &["code", "input", "source"]) {
                let eval_lang = arg(run, &["language", "lang"]).unwrap_or("py");
                parts.push(code_block_selectable_lang(
                    eval_lang,
                    clip_lines(code).0,
                    false,
                    next_sel(&mut select),
                    theme,
                ));
            }
        }
        ToolKind::Write if !failed => {
            if let Some(content) = arg(run, &["content"]) {
                let (shown, more) = clip_lines(content);
                parts.push(code_block_selectable_lang(
                    file_lang,
                    shown,
                    false,
                    next_sel(&mut select),
                    theme,
                ));
                if more > 0 {
                    parts.push(more_lines(more, theme));
                }
                return column(parts);
            }
        }
        ToolKind::Edit if !failed => {
            if let Some(diff) = edit_diff(run) {
                let (shown, more) = clip_lines(diff);
                parts.push(code_block_selectable(
                    shown,
                    true,
                    next_sel(&mut select),
                    theme,
                ));
                if more > 0 {
                    parts.push(more_lines(more, theme));
                }
                return column(parts);
            }
        }
        _ => {}
    }
    if !run.output.is_empty() {
        let (shown, more) = clip_lines(&run.output);
        let block = if failed {
            let content: AnyElement = if let Some((ctx, seg)) = next_sel(&mut select) {
                selectable_plain(seg, shown.to_owned(), ctx, theme)
            } else {
                shown.to_owned().into_any_element()
            };
            div()
                .debug_selector(|| "omp-tool-error".to_owned())
                .w_full()
                .px(Theme::SPACE_3)
                .py(Theme::SPACE_2)
                .rounded(Theme::RADIUS_MD)
                .bg(theme.tone(Tone::Danger).bg)
                .font_family("Menlo")
                .text_size(Theme::TEXT_SM)
                .line_height(px(19.0))
                .text_color(theme.danger)
                .child(content)
                .into_any_element()
        } else {
            let out_lang = if kind == ToolKind::Read {
                file_lang
            } else {
                ""
            };
            code_block_selectable_lang(out_lang, shown, false, next_sel(&mut select), theme)
        };
        parts.push(block);
        if more > 0 {
            parts.push(more_lines(more, theme));
        }
    } else if kind == ToolKind::Other || parts.is_empty() {
        let args = serde_json::to_string_pretty(&run.args).unwrap_or_default();
        if !run.args.is_null() {
            parts.push(code_block_selectable_lang(
                "json",
                &args,
                false,
                next_sel(&mut select),
                theme,
            ));
        }
    }
    column(parts)
}

fn more_lines(count: usize, theme: &Theme) -> AnyElement {
    div()
        .text_size(Theme::TEXT_XS)
        .text_color(theme.text_subtle)
        .child(format!("… {count} more lines"))
        .into_any_element()
}

fn column(parts: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(Theme::SPACE_1)
        .w_full()
        .children(parts)
        .into_any_element()
}

/// The most useful text to copy from `run` (unified diff for `edit`, file content for `write`, command/output for
/// `bash`, output or JSON args for others). Returns `None` when nothing meaningful is available yet.
pub fn copyable_text(run: &ToolRun) -> Option<String> {
    let kind = ToolKind::of(&run.name);
    let failed = run.state == ToolState::Failed;
    match kind {
        ToolKind::Edit if !failed => {
            if let Some(diff) = edit_diff(run) {
                return Some(diff.to_owned());
            }
        }
        ToolKind::Write if !failed => {
            if let Some(content) = arg(run, &["content"]) {
                return Some(content.to_owned());
            }
        }
        ToolKind::Bash => {
            let cmd = arg(run, &["command", "cmd"]);
            return match (cmd, run.output.is_empty()) {
                (Some(c), false) => Some(format!("$ {c}\n{}", run.output)),
                (Some(c), true) => Some(c.to_owned()),
                (None, false) => Some(run.output.clone()),
                (None, true) => None,
            };
        }
        ToolKind::Eval => {
            if !run.output.is_empty() {
                return Some(run.output.clone());
            }
            if let Some(code) = arg(run, &["code", "input", "source"]) {
                return Some(code.to_owned());
            }
        }
        _ => {}
    }
    if !run.output.is_empty() {
        return Some(run.output.clone());
    }
    if !run.args.is_null() {
        let pretty = serde_json::to_string_pretty(&run.args).unwrap_or_default();
        if !pretty.is_empty() && pretty != "{}" {
            return Some(pretty);
        }
    }
    None
}

/// Short tooltip label describing what the Copy button copies for `run`.
pub fn copy_tooltip(run: &ToolRun) -> &'static str {
    match ToolKind::of(&run.name) {
        ToolKind::Edit if edit_diff(run).is_some() => "Copy diff",
        ToolKind::Write if arg(run, &["content"]).is_some() => "Copy written content",
        ToolKind::Bash if run.output.is_empty() => "Copy command",
        ToolKind::Bash => "Copy command and output",
        _ => "Copy tool output",
    }
}

type Toggle = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A card for `run`: a header row (icon, title, summary, state) that toggles `expanded` through `on_toggle`, and
/// the body when expanded. Failed calls are outlined in the danger colour. Test selectors: `omp-tool-<slug>` on
/// the header, `omp-tool-expanded` on an open body, `omp-tool-error` on a failed call's output.
pub fn card(run: &ToolRun, expanded: bool, on_toggle: Toggle, theme: &Theme) -> AnyElement {
    card_with_copy(run, expanded, on_toggle, None, None, theme)
}

/// Like [`card`], plus a one-click Copy button in the header (copies diff, written content, command, or output
/// without toggling expansion).
pub fn card_with_copy(
    run: &ToolRun,
    expanded: bool,
    on_toggle: Toggle,
    copied: Option<&str>,
    on_copy: Option<CopyCallback>,
    theme: &Theme,
) -> AnyElement {
    let mut seg_ix = 0usize;
    card_interactive(
        run,
        expanded,
        on_toggle,
        copied,
        on_copy,
        None,
        None,
        0,
        &mut seg_ix,
        theme,
    )
}

/// Shorten a file or directory path for tool card headers by stripping `worktree_root` when present,
/// collapsing `$HOME` to `~`, and trimming a redundant leading `./`.
pub fn shorten_path(raw: &str, worktree_root: Option<&str>) -> String {
    let home = std::env::var("HOME").ok();
    shorten_path_with_home(raw, worktree_root, home.as_deref())
}

fn shorten_path_with_home(raw: &str, worktree_root: Option<&str>, home: Option<&str>) -> String {
    let trimmed = raw.trim();
    if let Some(root) = worktree_root
        .map(|r| r.trim_end_matches('/'))
        .filter(|r| !r.is_empty())
    {
        if trimmed == root {
            return ".".to_owned();
        }
        if let Some(rest) = trimmed.strip_prefix(root)
            && let Some(rel) = rest.strip_prefix('/')
        {
            return if rel.is_empty() {
                ".".to_owned()
            } else {
                rel.to_owned()
            };
        }
    }
    if let Some(home) = home
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
    {
        if trimmed == home {
            return "~".to_owned();
        }
        if let Some(rest) = trimmed.strip_prefix(home)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    if let Some(rel) = trimmed.strip_prefix("./")
        && !rel.is_empty()
    {
        return rel.to_owned();
    }
    trimmed.to_owned()
}

/// Left-elide deep directory prefixes (keeping the trailing 3 segments) so the meaningful local folder
/// stays legible instead of truncating away at the right edge on narrow panes.
pub fn compact_dir(dir: &str) -> String {
    let trimmed = dir.trim();
    if trimmed.len() <= 36 {
        return trimmed.to_owned();
    }
    let has_trailing = trimmed.ends_with('/');
    let segments: Vec<&str> = trimmed
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() <= 3 {
        return trimmed.to_owned();
    }
    let tail = segments[segments.len() - 3..].join("/");
    if has_trailing {
        format!("…/{tail}/")
    } else {
        format!("…/{tail}")
    }
}

/// Longest shared directory prefix (ending in `/`) across two or more shortened paths. Returns an empty
/// string when fewer than two paths are provided or they share no meaningful directory segment.
pub fn common_dir_prefix(paths: &[String]) -> String {
    if paths.len() < 2 {
        return String::new();
    }
    fn dir_of(p: &str) -> &str {
        match p.rfind('/') {
            Some(ix) => &p[..=ix],
            None => "",
        }
    }
    let first_dir = dir_of(&paths[0]);
    if first_dir.is_empty() {
        return String::new();
    }
    let first_segs: Vec<&str> = first_dir.trim_end_matches('/').split('/').collect();
    let mut shared = first_segs.len();
    for path in &paths[1..] {
        let d = dir_of(path);
        if d.is_empty() {
            return String::new();
        }
        let segs: Vec<&str> = d.trim_end_matches('/').split('/').collect();
        let mut matched = 0;
        while matched < shared && matched < segs.len() && first_segs[matched] == segs[matched] {
            matched += 1;
        }
        shared = matched;
        if shared == 0 {
            return String::new();
        }
    }
    let prefix_segs = &first_segs[..shared];
    // Ignore bare root (`/`) or bare home (`~/`).
    if prefix_segs.iter().all(|s| s.is_empty() || *s == "~") {
        return String::new();
    }
    format!("{}/", prefix_segs.join("/"))
}

fn compact_prefix_label(prefix: &str) -> String {
    let trimmed = prefix.trim_end_matches('/');
    if trimmed.len() <= 34 {
        return trimmed.to_owned();
    }
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() <= 2 {
        return trimmed.to_owned();
    }
    format!("…/{}", segments[segments.len() - 2..].join("/"))
}

fn split_dir_name(path: &str) -> (Option<String>, String) {
    match path.rfind('/') {
        Some(ix) if ix + 1 < path.len() => {
            (Some(path[..=ix].to_owned()), path[ix + 1..].to_owned())
        }
        _ => (None, path.to_owned()),
    }
}

fn parse_hunk_start_line(line: &str) -> Option<usize> {
    if let Some(rest) = line.strip_prefix("@@") {
        let plus = rest.split('+').nth(1)?;
        let digits: String = plus.chars().take_while(char::is_ascii_digit).collect();
        return digits.parse().ok();
    }
    let rest = line.strip_prefix('+').or_else(|| line.strip_prefix('-'))?;
    let trimmed = rest.trim_start();
    let bar = trimmed.find('|')?;
    let num = trimmed[..bar].trim();
    if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
        return num.parse().ok();
    }
    None
}

fn strip_numbered_diff_prefix(s: &str) -> &str {
    let trimmed = s.trim_start();
    if let Some(bar) = trimmed.find('|')
        && bar > 0
        && trimmed[..bar].chars().all(|c| c.is_ascii_digit())
    {
        return &trimmed[bar + 1..];
    }
    s
}

/// Extract `(first_changed_line, first_changed_code_snippet)` for an edit run so collapsed hunk lists
/// and single edit headers let the user tell edits apart at a glance.
pub fn edit_change_preview(run: &ToolRun) -> (Option<usize>, Option<String>) {
    let explicit_line = run.details.get("firstChangedLine").and_then(|v| {
        v.as_u64()
            .map(|n| n as usize)
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    });
    let Some(diff) = edit_diff(run) else {
        return (explicit_line, None);
    };
    let mut parsed_line: Option<usize> = None;
    let mut first_add: Option<String> = None;
    let mut first_del: Option<String> = None;
    for line in diff.lines() {
        if parsed_line.is_none() {
            parsed_line = parse_hunk_start_line(line);
        }
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if first_add.is_none()
            && let Some(rest) = line.strip_prefix('+')
        {
            let cleaned = strip_numbered_diff_prefix(rest).trim();
            if !cleaned.is_empty() {
                first_add = Some(clip(cleaned, 72));
            }
        } else if first_del.is_none()
            && let Some(rest) = line.strip_prefix('-')
        {
            let cleaned = strip_numbered_diff_prefix(rest).trim();
            if !cleaned.is_empty() {
                first_del = Some(clip(cleaned, 72));
            }
        }
        if parsed_line.is_some() && first_add.is_some() {
            break;
        }
    }
    (explicit_line.or(parsed_line), first_add.or(first_del))
}

fn render_path_summary(
    raw_path: &str,
    worktree_root: Option<&str>,
    suffix: Option<String>,
    theme: &Theme,
) -> AnyElement {
    let short = shorten_path(raw_path, worktree_root);
    let (dir, name) = split_dir_name(&short);
    let dir = dir.map(|d| compact_dir(&d));
    let name = clip(&name, 64);
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(6.0))
        .overflow_hidden()
        .font_family("Menlo")
        .text_size(Theme::TEXT_XS)
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text.alpha(0.95))
                .child(name),
        )
        .children(dir.map(|d| {
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme.text_subtle)
                .child(d)
        }))
        .children(suffix.map(|s| div().flex_none().text_color(theme.text_subtle).child(s)))
        .into_any_element()
}

fn render_header_summary(
    run: &ToolRun,
    kind: ToolKind,
    worktree_root: Option<&str>,
    has_edit_stat: bool,
    theme: &Theme,
) -> AnyElement {
    let path = || arg(run, &["path", "file_path", "file"]);
    match kind {
        ToolKind::Read => {
            if let Some(p) = path() {
                return render_path_summary(p, worktree_root, None, theme);
            }
        }
        ToolKind::Edit => {
            if let Some(p) = path() {
                return render_path_summary(p, worktree_root, None, theme);
            }
            if has_edit_stat {
                return div().flex_1().into_any_element();
            }
        }
        ToolKind::Write => {
            if let Some(p) = path() {
                let suffix = arg(run, &["content"]).map(|c| {
                    let n = c.lines().count();
                    if n == 1 {
                        "1 line".to_owned()
                    } else {
                        format!("{n} lines")
                    }
                });
                return render_path_summary(p, worktree_root, suffix, theme);
            }
        }
        ToolKind::Search => {
            let what = clip(
                arg(run, &["pattern", "query", "glob", "symbol"]).unwrap_or_default(),
                SUMMARY_CHARS,
            );
            let scope = path()
                .map(|p| shorten_path(p, worktree_root))
                .filter(|p| !p.is_empty() && p != ".")
                .map(|p| clip(&p, 64));
            return div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.0))
                .overflow_hidden()
                .font_family("Menlo")
                .text_size(Theme::TEXT_XS)
                .when(!what.is_empty(), |row| {
                    row.child(
                        div()
                            .flex_shrink(1.0)
                            .min_w_0()
                            .truncate()
                            .text_color(theme.text_muted)
                            .child(what),
                    )
                })
                .children(scope.map(|p| {
                    div()
                        .flex_none()
                        .max_w(px(260.0))
                        .truncate()
                        .text_color(theme.text_subtle)
                        .child(format!("in {p}"))
                }))
                .into_any_element();
        }
        _ => {}
    }

    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_family("Menlo")
        .text_size(Theme::TEXT_XS)
        .text_color(theme.text_muted)
        .child(summary(run))
        .into_any_element()
}

/// Full interactive tool card: expandable, copyable, open-file button for file tools, and selectable output/diff.
#[allow(clippy::too_many_arguments)]
pub fn card_interactive(
    run: &ToolRun,
    expanded: bool,
    on_toggle: Toggle,
    copied: Option<&str>,
    on_copy: Option<CopyCallback>,
    on_open_file: Option<OpenFileHandler>,
    select: Option<&SelectContext>,
    row_ix: usize,
    seg_ix: &mut usize,
    theme: &Theme,
) -> AnyElement {
    card_in_worktree(
        run,
        expanded,
        on_toggle,
        copied,
        on_copy,
        on_open_file,
        None,
        select,
        row_ix,
        seg_ix,
        theme,
    )
}

/// Like [`card_interactive`], shortening displayed file and search paths relative to `worktree_root`.
#[allow(clippy::too_many_arguments)]
pub fn card_in_worktree(
    run: &ToolRun,
    expanded: bool,
    on_toggle: Toggle,
    copied: Option<&str>,
    on_copy: Option<CopyCallback>,
    on_open_file: Option<OpenFileHandler>,
    worktree_root: Option<&str>,
    select: Option<&SelectContext>,
    row_ix: usize,
    seg_ix: &mut usize,
    theme: &Theme,
) -> AnyElement {
    let kind = ToolKind::of(&run.name);
    let failed = run.state == ToolState::Failed;
    let selector = format!("omp-tool-{}", kind.slug());
    let hover = theme.hover;
    let edit_stat = (kind == ToolKind::Edit)
        .then(|| edit_diff(run).map(diffstat))
        .flatten();
    let edit_line = (kind == ToolKind::Edit)
        .then(|| edit_change_preview(run).0)
        .flatten();
    let file_path = matches!(kind, ToolKind::Read | ToolKind::Edit | ToolKind::Write)
        .then(|| arg(run, &["path", "file_path", "file"]).map(str::to_owned))
        .flatten();
    let path_tip: Option<SharedString> = file_path.as_deref().map(|p| p.to_owned().into());
    let header_summary =
        render_header_summary(run, kind, worktree_root, edit_stat.is_some(), theme);
    let open_button = on_open_file.zip(file_path).map(|(open, path)| {
        let sel = format!("omp-open-tool-{}", run.id);
        Button::new(SharedString::from(format!("omp-tool-open-{}", run.id)), "")
            .icon(IconName::ExternalLink)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .tooltip("Open file in side panel")
            .selector(sel)
            .on_click(move |_, window, cx| open(&path, window, cx))
    });
    let copy_key = format!("tool-{}", run.id);
    let is_copied = copied == Some(copy_key.as_str());
    let copy_button = on_copy.and_then(|cb| {
        let payload = copyable_text(run)?;
        let tip = copy_tooltip(run);
        let sel = format!("omp-copy-tool-{}", run.id);
        let key = copy_key.clone();
        Some(
            Button::new(
                SharedString::from(format!("omp-tool-copy-{}", run.id)),
                if is_copied { "Copied" } else { "" },
            )
            .icon(if is_copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .tooltip(tip)
            .selector(sel)
            .on_click(move |_, _, cx| cb(key.clone(), payload.clone(), cx)),
        )
    });

    let group_name: SharedString = format!("omp-tool-group-{}", run.id).into();
    let has_actions = open_button.is_some() || copy_button.is_some();

    let toggle_area = div()
        .id(SharedString::from(format!("omp-tool-header-{}", run.id)))
        .debug_selector(move || selector)
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(7.0))
        .h(px(30.0))
        .px(px(10.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .when_some(path_tip, |el, tip| {
            el.tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
        })
        .on_click(on_toggle)
        .child(
            Icon::new(if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(IconSize::Xs)
            .color(theme.text_subtle),
        )
        .child(
            Icon::new(kind.icon())
                .size(IconSize::Xs)
                .color(kind.icon_color(failed, theme)),
        )
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .text_size(Theme::TEXT_SM)
                .text_color(if failed { theme.danger } else { theme.text })
                .child(title(run)),
        )
        .child(header_summary)
        .children(edit_line.map(|line| {
            div()
                .flex_none()
                .px(px(5.0))
                .py(px(0.5))
                .rounded(px(4.0))
                .bg(theme.glass(theme.raised, 0.45))
                .font_family("Menlo")
                .text_size(px(10.5))
                .text_color(theme.text_subtle)
                .child(format!("L{line}"))
        }))
        .children(
            edit_stat
                .filter(|&(a, r)| a > 0 || r > 0)
                .map(|(added, removed)| render_diffstat_pill(added, removed, true, theme)),
        );

    let actions = has_actions.then(|| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .when(!is_copied && !expanded, |row| {
                row.opacity(0.0)
                    .group_hover(group_name.clone(), |s| s.opacity(1.0))
            })
            .children(open_button)
            .children(copy_button)
    });

    let header = div()
        .flex()
        .items_center()
        .w_full()
        .child(toggle_area)
        .children(actions)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .pl(px(4.0))
                .pr(px(10.0))
                .child(state_indicator(run.state, theme)),
        );

    let expanded_body = expanded.then(|| {
        div()
            .debug_selector(|| "omp-tool-expanded".to_owned())
            .w_full()
            .px(px(10.0))
            .pt(Theme::SPACE_2)
            .pb(px(10.0))
            .border_t_1()
            .border_color(theme.border_subtle.alpha(0.5))
            .child(body(run, select.map(|ctx| (ctx, row_ix, seg_ix)), theme))
    });

    let card_bg = if failed {
        theme.danger.alpha(0.10)
    } else if expanded {
        if theme.is_translucent() {
            theme.raised.alpha(0.46)
        } else {
            theme.raised.alpha(0.65)
        }
    } else if theme.is_translucent() {
        theme.raised.alpha(0.24)
    } else {
        theme.raised.alpha(0.32)
    };
    let card_border = if failed {
        theme.tone(Tone::Danger).border
    } else if expanded {
        theme
            .border
            .alpha(if theme.is_translucent() { 0.72 } else { 1.0 })
    } else {
        theme
            .border_subtle
            .alpha(if theme.is_translucent() { 0.48 } else { 0.70 })
    };

    div()
        .group(group_name)
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(8.0))
        .border_1()
        .border_color(card_border)
        .bg(card_bg)
        .overflow_hidden()
        .child(header)
        .children(expanded_body)
        .into_any_element()
}

fn render_diffstat_pill(added: usize, removed: usize, boxed: bool, theme: &Theme) -> AnyElement {
    let mut row = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.0))
        .font_family("Menlo")
        .text_size(Theme::TEXT_XS);
    if boxed {
        row = row
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(theme.glass(theme.surface, 0.55));
    }
    row.when(added > 0, |r| {
        r.child(div().text_color(theme.success).child(format!("+{added}")))
    })
    .when(removed > 0, |r| {
        r.child(div().text_color(theme.danger).child(format!("−{removed}")))
    })
    .into_any_element()
}

fn aggregate_state_indicator(state: ToolState, failed_count: usize, theme: &Theme) -> AnyElement {
    if state == ToolState::Failed && failed_count > 1 {
        return Badge::new(format!("{failed_count} failed"))
            .tone(Tone::Danger)
            .into_any_element();
    }
    state_indicator(state, theme)
}

fn merge_tool_state(current: ToolState, next: ToolState) -> ToolState {
    use ToolState::{Done, Failed, Pending, Running};
    match (current, next) {
        (Failed, _) | (_, Failed) => Failed,
        (Running, _) | (_, Running) => Running,
        (Pending, _) | (_, Pending) => Pending,
        (Done, Done) => Done,
    }
}

/// Consecutive file-modifying tool calls (`edit`/`write`) coalesced under one unique file path.
#[derive(Debug)]
pub struct FileEditGroup<'a> {
    /// Normalized display path (shortened relative to worktree or `$HOME`), or `"file"` while pathless.
    pub display_path: String,
    /// Original raw path from the first call, used for `OpenFileHandler` and full-path tooltips.
    pub raw_path: Option<String>,
    /// Chronological list of tool calls touching this file within the contiguous edit run.
    pub runs: Vec<&'a ToolRun>,
    /// Total added lines summed across `Edit` calls in this file.
    pub added: usize,
    /// Total removed lines summed across `Edit` calls in this file.
    pub removed: usize,
    /// Total lines written across `Write` calls in this file.
    pub write_lines: usize,
    /// Whether every call in this file is a `Write` (rather than `Edit`).
    pub only_writes: bool,
    /// Aggregate execution state across `runs` (`Failed` > `Running` > `Pending` > `Done`).
    pub state: ToolState,
    /// Number of failed calls in `runs`.
    pub failed_count: usize,
}

/// Coalesce a slice of consecutive `Edit`/`Write` tool runs by normalized file path while preserving
/// first-touched file order.
pub fn group_edits_by_file<'a>(
    runs: &[&'a ToolRun],
    worktree_root: Option<&str>,
) -> Vec<FileEditGroup<'a>> {
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<FileEditGroup<'a>> = Vec::new();
    for &run in runs {
        let raw_path = arg(run, &["path", "file_path", "file"]).map(str::to_owned);
        let (key, display_path) = match &raw_path {
            Some(p) => {
                let short = shorten_path(p, worktree_root);
                (short.clone(), short)
            }
            None => (format!("__anon:{}", run.id), "file".to_owned()),
        };
        let kind = ToolKind::of(&run.name);
        let is_write = kind == ToolKind::Write;
        let (a, r) = if kind == ToolKind::Edit {
            edit_diff(run).map(diffstat).unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        let w_lines = if is_write {
            arg(run, &["content"]).map_or(0, |c| c.lines().count())
        } else {
            0
        };
        let is_failed = run.state == ToolState::Failed;

        if let Some(&ix) = index_by_key.get(&key) {
            let group = &mut groups[ix];
            group.runs.push(run);
            group.added += a;
            group.removed += r;
            group.write_lines += w_lines;
            group.only_writes &= is_write;
            group.state = merge_tool_state(group.state, run.state);
            if is_failed {
                group.failed_count += 1;
            }
        } else {
            let ix = groups.len();
            index_by_key.insert(key, ix);
            groups.push(FileEditGroup {
                display_path,
                raw_path,
                runs: vec![run],
                added: a,
                removed: r,
                write_lines: w_lines,
                only_writes: is_write,
                state: run.state,
                failed_count: usize::from(is_failed),
            });
        }
    }
    groups
}

/// Join the diffs (or written content) of every run in a single file into one clipboard payload.
pub fn combined_edit_diff(runs: &[&ToolRun]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for &run in runs {
        if let Some(text) = copyable_text(run) {
            let trimmed = text.trim_end();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_owned());
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Join diffs across all files in an edit group with `# <path>` headers for one-click copying.
pub fn combined_group_diff(groups: &[FileEditGroup<'_>]) -> Option<String> {
    let mut sections: Vec<String> = Vec::new();
    for group in groups {
        if let Some(body) = combined_edit_diff(&group.runs) {
            sections.push(format!("# {}\n{body}", group.display_path));
        }
    }
    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n\n"))
    }
}

/// Default whether a multi-file edit group starts with its file list visible: open for 2..=8 files or
/// when any edit failed, collapsed for very large batches so the transcript stays scannable.
pub fn edit_group_default_open(file_count: usize, any_failed: bool) -> bool {
    file_count >= 2 && (file_count <= 8 || any_failed)
}

/// Callback for toggling a multi-file edit group's header to `next_open`.
pub type ToggleEditGroupCallback = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Callback for toggling a multi-edit file row: `(first_run_id, all_run_ids, auto_open_ids, window, cx)`.
pub type ToggleEditFileCallback =
    Rc<dyn Fn(String, Vec<String>, Vec<String>, &mut Window, &mut App)>;

/// Callback for toggling an individual edit hunk by tool call id.
pub type ToggleHunkCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Callback for expanding or collapsing all hunks belonging to one file.
pub type SetFileHunksCallback = Rc<dyn Fn(Vec<String>, bool, &mut Window, &mut App)>;

/// Inputs for rendering a grouped card of consecutive `Edit`/`Write` tool calls.
pub struct EditGroupProps<'a> {
    /// Stable identifier for this group (the first tool call's id).
    pub group_id: &'a str,
    /// Consecutive `Edit`/`Write` tool runs in transcript order.
    pub runs: &'a [&'a ToolRun],
    /// Explicit open/closed override for a multi-file group, if the user toggled its header.
    pub group_open_override: Option<bool>,
    /// Set of expanded multi-edit file keys (keyed by each file's first tool call id).
    pub open_files: &'a HashSet<String>,
    /// Set of expanded individual tool call ids.
    pub open_tools: &'a HashSet<String>,
    /// Toggle a multi-file group's header open/closed.
    pub on_toggle_group: ToggleEditGroupCallback,
    /// Toggle a multi-edit file row open/closed.
    pub on_toggle_file: ToggleEditFileCallback,
    /// Toggle an individual edit hunk's diff open/closed.
    pub on_toggle_hunk: ToggleHunkCallback,
    /// Bulk expand or collapse every hunk in one file.
    pub on_set_file_hunks: SetFileHunksCallback,
    /// Active "Copied" feedback key.
    pub copied: Option<&'a str>,
    /// One-click Copy callback.
    pub on_copy: Option<CopyCallback>,
    /// One-click Open-file callback.
    pub on_open_file: Option<OpenFileHandler>,
    /// Worktree root used to shorten file paths cleanly.
    pub worktree_root: Option<&'a str>,
    /// Mouse-drag text selection context.
    pub select: Option<&'a SelectContext>,
    /// Transcript row index for `SegmentId` registration.
    pub row_ix: usize,
}

fn edit_count_label(count: usize, only_writes: bool) -> String {
    match (count, only_writes) {
        (1, true) => "1 write".to_owned(),
        (n, true) => format!("{n} writes"),
        (1, false) => "1 edit".to_owned(),
        (n, false) => format!("{n} edits"),
    }
}

fn write_lines_label(lines: usize) -> String {
    if lines == 1 {
        "1 line".to_owned()
    } else {
        format!("{lines} lines")
    }
}

/// Render an expanded file's hunks inside an edit group card.
#[allow(clippy::too_many_arguments)]
fn render_file_edit_body(
    group_id: &str,
    file_ix: usize,
    file: &FileEditGroup<'_>,
    open_tools: &HashSet<String>,
    on_toggle_hunk: &ToggleHunkCallback,
    on_set_file_hunks: &SetFileHunksCallback,
    copied: Option<&str>,
    on_copy: Option<&CopyCallback>,
    select: Option<&SelectContext>,
    row_ix: usize,
    seg_ix: &mut usize,
    theme: &Theme,
) -> AnyElement {
    let border_hairline =
        theme
            .border_subtle
            .alpha(if theme.is_translucent() { 0.30 } else { 0.48 });
    let body_bg = theme.glass(theme.surface, 0.20);

    // Single edit in this file: show its diff/content directly with zero extra chrome.
    if file.runs.len() == 1 {
        let run = file.runs[0];
        return div()
            .debug_selector(|| "omp-tool-expanded".to_owned())
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .border_t_1()
            .border_color(border_hairline)
            .bg(body_bg)
            .child(body(run, select.map(|ctx| (ctx, row_ix, seg_ix)), theme))
            .into_any_element();
    }

    // Multiple edits to this file: sleek hunk index with line numbers, change previews, and bulk toggle.
    let all_ids: Vec<String> = file.runs.iter().map(|r| r.id.clone()).collect();
    let open_count = file
        .runs
        .iter()
        .filter(|r| open_tools.contains(&r.id))
        .count();
    let all_open = open_count == file.runs.len();
    let bulk_cb = on_set_file_hunks.clone();
    let bulk_ids = all_ids.clone();
    let hover = theme.hover;

    let sub_toolbar = div()
        .flex()
        .items_center()
        .gap(Theme::SPACE_2)
        .w_full()
        .h(px(26.0))
        .px(px(12.0))
        .bg(theme
            .raised
            .alpha(if theme.is_translucent() { 0.14 } else { 0.22 }))
        .child(
            div()
                .flex_1()
                .text_size(px(11.0))
                .text_color(theme.text_subtle)
                .child(format!(
                    "{} · {} expanded",
                    edit_count_label(file.runs.len(), file.only_writes),
                    open_count
                )),
        )
        .child(
            Button::new(
                SharedString::from(format!("omp-edit-hunks-btn-{group_id}-{file_ix}")),
                if all_open {
                    "Hide diffs"
                } else {
                    "Show all diffs"
                },
            )
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .selector(format!("omp-edit-hunks-toggle-{file_ix}"))
            .on_click(move |_, window, cx| bulk_cb(bulk_ids.clone(), !all_open, window, cx)),
        );

    let mut hunk_rows: Vec<AnyElement> = Vec::with_capacity(file.runs.len());
    for (hunk_ix, &run) in file.runs.iter().enumerate() {
        let is_open = open_tools.contains(&run.id);
        let failed = run.state == ToolState::Failed;
        let kind = ToolKind::of(&run.name);
        let stat = (kind == ToolKind::Edit)
            .then(|| edit_diff(run).map(diffstat))
            .flatten();
        let (line_no, snippet) = if kind == ToolKind::Edit {
            edit_change_preview(run)
        } else {
            let lines = arg(run, &["content"]).map(|c| write_lines_label(c.lines().count()));
            (None, lines)
        };
        let hunk_group: SharedString = format!("omp-edit-hunk-row-{}", run.id).into();
        let copy_key = format!("tool-{}", run.id);
        let is_copied = copied == Some(copy_key.as_str());
        let copy_btn = on_copy.and_then(|cb| {
            let payload = copyable_text(run)?;
            let tip = copy_tooltip(run);
            let sel = format!("omp-copy-tool-{}", run.id);
            let cb = cb.clone();
            let key = copy_key.clone();
            Some(
                Button::new(
                    SharedString::from(format!("omp-edit-hunk-copy-{}", run.id)),
                    if is_copied { "Copied" } else { "" },
                )
                .icon(if is_copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .tooltip(tip)
                .selector(sel)
                .on_click(move |_, _, cx| cb(key.clone(), payload.clone(), cx)),
            )
        });

        let toggle_hunk = on_toggle_hunk.clone();
        let run_id = run.id.clone();
        let sel_id = format!("omp-edit-hunk-{}", run.id);
        let hunk_header = div()
            .group(hunk_group.clone())
            .flex()
            .items_center()
            .w_full()
            .border_t_1()
            .border_color(border_hairline)
            .when(failed, |r| r.bg(theme.danger.alpha(0.06)))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "omp-edit-hunk-toggle-{}",
                        run.id
                    )))
                    .debug_selector(move || sel_id)
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(26.0))
                    .pl(px(14.0))
                    .pr(px(6.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(move |_, window, cx| toggle_hunk(run_id.clone(), window, cx))
                    .child(
                        Icon::new(if is_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::Xs)
                        .color(theme.text_subtle),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(theme.text_subtle)
                            .child(format!("#{}", hunk_ix + 1)),
                    )
                    .when(kind == ToolKind::Write, |r| {
                        r.child(
                            div()
                                .flex_none()
                                .px(px(4.5))
                                .py(px(0.5))
                                .rounded(px(3.0))
                                .bg(theme.glass(theme.raised, 0.45))
                                .font_family("Menlo")
                                .text_size(px(10.5))
                                .text_color(theme.text_muted)
                                .child("write"),
                        )
                    })
                    .children(line_no.map(|line| {
                        div()
                            .flex_none()
                            .px(px(4.5))
                            .py(px(0.5))
                            .rounded(px(3.0))
                            .bg(theme.glass(theme.raised, 0.45))
                            .font_family("Menlo")
                            .text_size(px(10.5))
                            .text_color(theme.accent.alpha(0.9))
                            .child(format!("L{line}"))
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family("Menlo")
                            .text_size(Theme::TEXT_XS)
                            .text_color(if failed {
                                theme.danger
                            } else {
                                theme.text_muted
                            })
                            .child(snippet.unwrap_or_default()),
                    )
                    .children(
                        stat.filter(|&(a, r)| a > 0 || r > 0)
                            .map(|(a, r)| render_diffstat_pill(a, r, false, theme)),
                    ),
            )
            .children(copy_btn.map(|btn| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .when(!is_copied && !is_open, |row| {
                        row.opacity(0.0).group_hover(hunk_group, |s| s.opacity(1.0))
                    })
                    .child(btn)
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .pl(px(4.0))
                    .pr(px(10.0))
                    .child(state_indicator(run.state, theme)),
            );

        let hunk_body = if is_open {
            Some(
                div()
                    .debug_selector(|| "omp-tool-expanded".to_owned())
                    .w_full()
                    .px(px(12.0))
                    .pt(px(4.0))
                    .pb(px(8.0))
                    .child(body(
                        run,
                        select.map(|ctx| (ctx, row_ix, &mut *seg_ix)),
                        theme,
                    )),
            )
        } else {
            None
        };

        hunk_rows.push(
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(hunk_header)
                .children(hunk_body)
                .into_any_element(),
        );
    }

    div()
        .flex()
        .flex_col()
        .w_full()
        .border_t_1()
        .border_color(border_hairline)
        .bg(body_bg)
        .child(sub_toolbar)
        .children(hunk_rows)
        .into_any_element()
}

/// Render a contiguous run of 2+ `Edit`/`Write` tool calls as one compact, frosted-glass file changes
/// card. Single-file multi-edits collapse into one header row (`Edited view.rs · 15 edits · +253 −109`);
/// multi-file runs show a clean one-row-per-file summary with shared path factoring and inline diffs.
pub fn edit_group_card(props: EditGroupProps<'_>, seg_ix: &mut usize, theme: &Theme) -> AnyElement {
    let files = group_edits_by_file(props.runs, props.worktree_root);
    let total_edits = props.runs.len();
    let total_added: usize = files.iter().map(|f| f.added).sum();
    let total_removed: usize = files.iter().map(|f| f.removed).sum();
    let total_failed: usize = files.iter().map(|f| f.failed_count).sum();
    let any_failed = total_failed > 0;
    let only_writes = !files.is_empty() && files.iter().all(|f| f.only_writes);
    let group_state = files
        .iter()
        .fold(ToolState::Done, |acc, f| merge_tool_state(acc, f.state));
    let any_diff_open = props.runs.iter().any(|r| props.open_tools.contains(&r.id));
    let hover = theme.hover;

    let card_bg = if any_failed {
        theme.danger.alpha(0.08)
    } else if any_diff_open {
        if theme.is_translucent() {
            theme.raised.alpha(0.36)
        } else {
            theme.raised.alpha(0.50)
        }
    } else if theme.is_translucent() {
        theme.raised.alpha(0.24)
    } else {
        theme.raised.alpha(0.32)
    };
    let card_border = if any_failed {
        theme.tone(Tone::Danger).border
    } else if any_diff_open {
        theme
            .border
            .alpha(if theme.is_translucent() { 0.72 } else { 1.0 })
    } else {
        theme
            .border_subtle
            .alpha(if theme.is_translucent() { 0.50 } else { 0.72 })
    };

    // Case 1: All edits touch a single unique file — collapse into one direct file card with no redundant wrapper.
    if files.len() == 1 {
        let file = &files[0];
        let first_id = file.runs[0].id.clone();
        let file_open = props.open_files.contains(&first_id)
            || file.runs.iter().any(|r| props.open_tools.contains(&r.id));
        let (dir, name) = split_dir_name(&file.display_path);
        let dir = dir.map(|d| compact_dir(&d));
        let name = clip(&name, 64);
        let path_tip: Option<SharedString> = file.raw_path.as_ref().map(|p| p.clone().into());
        let header_group: SharedString = format!("omp-edit-group-hdr-{}", props.group_id).into();

        let open_btn = props
            .on_open_file
            .clone()
            .zip(file.raw_path.clone())
            .map(|(open, path)| {
                let sel = format!("omp-open-tool-{first_id}");
                Button::new(
                    SharedString::from(format!("omp-edit-file-open-{first_id}")),
                    "",
                )
                .icon(IconName::ExternalLink)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .tooltip("Open file in side panel")
                .selector(sel)
                .on_click(move |_, window, cx| open(&path, window, cx))
            });

        let copy_key = format!("tool-{first_id}");
        let is_copied = props.copied == Some(copy_key.as_str());
        let copy_btn = props.on_copy.as_ref().and_then(|cb| {
            let payload = combined_edit_diff(&file.runs)?;
            let cb = cb.clone();
            let key = copy_key.clone();
            let sel = format!("omp-copy-tool-{first_id}");
            Some(
                Button::new(
                    SharedString::from(format!("omp-edit-group-copy-{}", props.group_id)),
                    if is_copied { "Copied" } else { "" },
                )
                .icon(if is_copied {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .tooltip("Copy combined diff for this file")
                .selector(sel)
                .on_click(move |_, _, cx| cb(key.clone(), payload.clone(), cx)),
            )
        });
        let has_actions = open_btn.is_some() || copy_btn.is_some();

        let all_ids: Vec<String> = file.runs.iter().map(|r| r.id.clone()).collect();
        let auto_open_ids: Vec<String> = if file.runs.len() <= 3 {
            all_ids.clone()
        } else {
            file.runs
                .iter()
                .filter(|r| r.state == ToolState::Failed)
                .map(|r| r.id.clone())
                .collect()
        };
        let on_toggle_file = props.on_toggle_file.clone();
        let file_key = first_id.clone();

        let header = div()
            .group(header_group.clone())
            .flex()
            .items_center()
            .w_full()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "omp-edit-group-hdr-toggle-{}",
                        props.group_id
                    )))
                    .debug_selector(|| "omp-edit-group-header".to_owned())
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .h(px(32.0))
                    .px(px(10.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .when_some(path_tip, |el, tip| {
                        el.tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                    })
                    .on_click(move |_, window, cx| {
                        on_toggle_file(
                            file_key.clone(),
                            all_ids.clone(),
                            auto_open_ids.clone(),
                            window,
                            cx,
                        );
                    })
                    .child(
                        Icon::new(if file_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(IconSize::Xs)
                        .color(theme.text_subtle),
                    )
                    .child(
                        Icon::new(if only_writes {
                            IconName::FileText
                        } else {
                            IconName::PenTool
                        })
                        .size(IconSize::Xs)
                        .color(if any_failed {
                            theme.danger
                        } else {
                            theme.accent
                        }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(Theme::TEXT_SM)
                            .text_color(if any_failed { theme.danger } else { theme.text })
                            .child(if only_writes { "Wrote" } else { "Edited" }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family("Menlo")
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(Theme::TEXT_XS)
                            .text_color(theme.text.alpha(0.95))
                            .child(name),
                    )
                    .child(match dir {
                        Some(d) => div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family("Menlo")
                            .text_size(Theme::TEXT_XS)
                            .text_color(theme.text_subtle)
                            .child(d),
                        None => div().flex_1(),
                    })
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(theme.glass(theme.raised, 0.44))
                            .text_size(px(10.5))
                            .text_color(theme.text_muted)
                            .child(edit_count_label(file.runs.len(), file.only_writes)),
                    )
                    .when(file.only_writes && file.write_lines > 0, |r| {
                        r.child(
                            div()
                                .flex_none()
                                .font_family("Menlo")
                                .text_size(Theme::TEXT_XS)
                                .text_color(theme.text_subtle)
                                .child(write_lines_label(file.write_lines)),
                        )
                    })
                    .when(total_added > 0 || total_removed > 0, |r| {
                        r.child(render_diffstat_pill(
                            total_added,
                            total_removed,
                            true,
                            theme,
                        ))
                    }),
            )
            .when(has_actions, |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.0))
                        .when(!is_copied && !file_open, |act| {
                            act.opacity(0.0)
                                .group_hover(header_group, |s| s.opacity(1.0))
                        })
                        .children(open_btn)
                        .children(copy_btn),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .pl(px(4.0))
                    .pr(px(10.0))
                    .child(aggregate_state_indicator(group_state, total_failed, theme)),
            );

        let expanded = file_open.then(|| {
            render_file_edit_body(
                props.group_id,
                0,
                file,
                props.open_tools,
                &props.on_toggle_hunk,
                &props.on_set_file_hunks,
                props.copied,
                props.on_copy.as_ref(),
                props.select,
                props.row_ix,
                seg_ix,
                theme,
            )
        });

        return div()
            .debug_selector(|| "omp-edit-group".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .rounded(px(10.0))
            .border_1()
            .border_color(card_border)
            .bg(card_bg)
            .overflow_hidden()
            .child(header)
            .children(expanded)
            .into_any_element();
    }

    // Case 2: Multiple unique files — unified header + compact hairline-separated file list.
    let group_open = props
        .group_open_override
        .unwrap_or_else(|| edit_group_default_open(files.len(), any_failed));
    let display_paths: Vec<String> = files.iter().map(|f| f.display_path.clone()).collect();
    let shared_prefix = common_dir_prefix(&display_paths);
    let prefix_label = (!shared_prefix.is_empty()).then(|| compact_prefix_label(&shared_prefix));
    let prefix_tip: Option<SharedString> =
        (!shared_prefix.is_empty()).then(|| shared_prefix.trim_end_matches('/').to_owned().into());

    let header_title = if only_writes {
        format!("Wrote {} files", files.len())
    } else {
        format!("Edited {} files", files.len())
    };
    let show_edit_count = total_edits > files.len();
    let header_group: SharedString = format!("omp-edit-group-hdr-{}", props.group_id).into();
    let group_copy_key = format!("edit-group-{}", props.group_id);
    let is_group_copied = props.copied == Some(group_copy_key.as_str());
    let group_copy_btn = props.on_copy.as_ref().and_then(|cb| {
        let payload = combined_group_diff(&files)?;
        let cb = cb.clone();
        let key = group_copy_key.clone();
        Some(
            Button::new(
                SharedString::from(format!("omp-edit-group-copy-{}", props.group_id)),
                if is_group_copied { "Copied" } else { "" },
            )
            .icon(if is_group_copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .tooltip("Copy combined diffs for all files in this batch")
            .selector("omp-copy-edit-group")
            .on_click(move |_, _, cx| cb(key.clone(), payload.clone(), cx)),
        )
    });

    let header = div()
        .group(header_group.clone())
        .flex()
        .items_center()
        .w_full()
        .when(group_open, |h| {
            h.bg(theme
                .raised
                .alpha(if theme.is_translucent() { 0.14 } else { 0.22 }))
        })
        .child(
            div()
                .id(SharedString::from(format!(
                    "omp-edit-group-hdr-toggle-{}",
                    props.group_id
                )))
                .debug_selector(|| "omp-edit-group-header".to_owned())
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(7.0))
                .h(px(32.0))
                .px(px(10.0))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .when_some(prefix_tip, |el, tip| {
                    el.tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                })
                .on_click({
                    let on_toggle_group = props.on_toggle_group.clone();
                    let next_open = !group_open;
                    move |_, window, cx| on_toggle_group(next_open, window, cx)
                })
                .child(
                    Icon::new(if group_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(IconSize::Xs)
                    .color(theme.text_subtle),
                )
                .child(
                    Icon::new(if only_writes {
                        IconName::FileText
                    } else {
                        IconName::PenTool
                    })
                    .size(IconSize::Xs)
                    .color(if any_failed {
                        theme.danger
                    } else {
                        theme.accent
                    }),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(Theme::TEXT_SM)
                        .text_color(if any_failed { theme.danger } else { theme.text })
                        .child(header_title),
                )
                .when(show_edit_count, |r| {
                    r.child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(theme.glass(theme.surface, 0.45))
                            .text_size(px(10.5))
                            .text_color(theme.text_muted)
                            .child(edit_count_label(total_edits, only_writes)),
                    )
                })
                .child(match prefix_label {
                    Some(label) => div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family("Menlo")
                        .text_size(Theme::TEXT_XS)
                        .text_color(theme.text_subtle.alpha(0.85))
                        .child(label),
                    None => div().flex_1(),
                })
                .when(total_added > 0 || total_removed > 0, |r| {
                    r.child(render_diffstat_pill(
                        total_added,
                        total_removed,
                        true,
                        theme,
                    ))
                }),
        )
        .children(group_copy_btn.map(|btn| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .when(!is_group_copied, |act| {
                    act.opacity(0.0)
                        .group_hover(header_group, |s| s.opacity(1.0))
                })
                .child(btn)
        }))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .pl(px(4.0))
                .pr(px(10.0))
                .child(aggregate_state_indicator(group_state, total_failed, theme)),
        );

    let row_hairline = theme
        .border_subtle
        .alpha(if theme.is_translucent() { 0.32 } else { 0.50 });

    let file_rows = group_open.then(|| {
        let mut rows_el: Vec<AnyElement> = Vec::with_capacity(files.len());
        for (file_ix, file) in files.iter().enumerate() {
            let first_id = file.runs[0].id.clone();
            let is_single_run = file.runs.len() == 1;
            let file_open = if is_single_run {
                props.open_tools.contains(&first_id)
            } else {
                props.open_files.contains(&first_id)
                    || file.runs.iter().any(|r| props.open_tools.contains(&r.id))
            };
            let file_failed = file.state == ToolState::Failed;
            let rel_path = file
                .display_path
                .strip_prefix(shared_prefix.as_str())
                .unwrap_or(&file.display_path);
            let (dir, name) = split_dir_name(rel_path);
            let dir = dir.map(|d| compact_dir(&d));
            let name = clip(&name, 56);
            let path_tip: Option<SharedString> = file.raw_path.as_ref().map(|p| p.clone().into());
            let row_group: SharedString =
                format!("omp-edit-file-row-{}-{file_ix}", props.group_id).into();

            let open_btn =
                props
                    .on_open_file
                    .clone()
                    .zip(file.raw_path.clone())
                    .map(|(open, path)| {
                        let sel = format!("omp-open-tool-{first_id}");
                        Button::new(
                            SharedString::from(format!("omp-edit-file-open-{first_id}")),
                            "",
                        )
                        .icon(IconName::ExternalLink)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Compact)
                        .tooltip("Open file in side panel")
                        .selector(sel)
                        .on_click(move |_, window, cx| open(&path, window, cx))
                    });

            let copy_key = format!("edit-file-{}-{file_ix}", props.group_id);
            let is_copied = props.copied == Some(copy_key.as_str());
            let copy_btn = props.on_copy.as_ref().and_then(|cb| {
                let payload = combined_edit_diff(&file.runs)?;
                let cb = cb.clone();
                let key = copy_key.clone();
                let sel = format!("omp-copy-edit-file-{file_ix}");
                Some(
                    Button::new(
                        SharedString::from(format!(
                            "omp-edit-file-copy-{}-{file_ix}",
                            props.group_id
                        )),
                        if is_copied { "Copied" } else { "" },
                    )
                    .icon(if is_copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Compact)
                    .tooltip(if is_single_run {
                        copy_tooltip(file.runs[0])
                    } else {
                        "Copy combined diff for this file"
                    })
                    .selector(sel)
                    .on_click(move |_, _, cx| cb(key.clone(), payload.clone(), cx)),
                )
            });
            let has_actions = open_btn.is_some() || copy_btn.is_some();

            let toggle_hunk = props.on_toggle_hunk.clone();
            let toggle_file = props.on_toggle_file.clone();
            let single_id = first_id.clone();
            let file_key = first_id.clone();
            let all_ids: Vec<String> = file.runs.iter().map(|r| r.id.clone()).collect();
            let auto_open_ids: Vec<String> = if file.runs.len() <= 3 {
                all_ids.clone()
            } else {
                file.runs
                    .iter()
                    .filter(|r| r.state == ToolState::Failed)
                    .map(|r| r.id.clone())
                    .collect()
            };
            let single_line = (is_single_run && ToolKind::of(&file.runs[0].name) == ToolKind::Edit)
                .then(|| edit_change_preview(file.runs[0]).0)
                .flatten();

            let file_header = div()
                .group(row_group.clone())
                .flex()
                .items_center()
                .w_full()
                .border_t_1()
                .border_color(row_hairline)
                .when(file_open, |r| {
                    r.bg(theme
                        .raised
                        .alpha(if theme.is_translucent() { 0.16 } else { 0.24 }))
                })
                .when(file_failed && !file_open, |r| {
                    r.bg(theme.danger.alpha(0.05))
                })
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "omp-edit-file-toggle-{}-{file_ix}",
                            props.group_id
                        )))
                        .debug_selector(move || format!("omp-edit-file-{file_ix}"))
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(7.0))
                        .h(px(29.0))
                        .pl(px(16.0))
                        .pr(px(6.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .when_some(path_tip, |el, tip| {
                            el.tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                        })
                        .on_click(move |_, window, cx| {
                            if is_single_run {
                                toggle_hunk(single_id.clone(), window, cx);
                            } else {
                                toggle_file(
                                    file_key.clone(),
                                    all_ids.clone(),
                                    auto_open_ids.clone(),
                                    window,
                                    cx,
                                );
                            }
                        })
                        .child(
                            Icon::new(if file_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(IconSize::Xs)
                            .color(theme.text_subtle),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family("Menlo")
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(Theme::TEXT_XS)
                                .text_color(if file_failed {
                                    theme.danger
                                } else {
                                    theme.text.alpha(0.95)
                                })
                                .child(name),
                        )
                        .child(match dir {
                            Some(d) => div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family("Menlo")
                                .text_size(Theme::TEXT_XS)
                                .text_color(theme.text_subtle)
                                .child(d),
                            None => div().flex_1(),
                        })
                        .when(file.runs.len() > 1, |r| {
                            r.child(
                                div()
                                    .flex_none()
                                    .px(px(5.5))
                                    .py(px(0.5))
                                    .rounded_full()
                                    .bg(theme.glass(theme.raised, 0.40))
                                    .text_size(px(10.5))
                                    .text_color(theme.text_muted)
                                    .child(edit_count_label(file.runs.len(), file.only_writes)),
                            )
                        })
                        .children(single_line.map(|line| {
                            div()
                                .flex_none()
                                .font_family("Menlo")
                                .text_size(px(10.5))
                                .text_color(theme.text_subtle)
                                .child(format!("L{line}"))
                        }))
                        .when(file.only_writes && file.write_lines > 0, |r| {
                            r.child(
                                div()
                                    .flex_none()
                                    .font_family("Menlo")
                                    .text_size(Theme::TEXT_XS)
                                    .text_color(theme.text_subtle)
                                    .child(write_lines_label(file.write_lines)),
                            )
                        })
                        .when(file.added > 0 || file.removed > 0, |r| {
                            r.child(render_diffstat_pill(file.added, file.removed, false, theme))
                        }),
                )
                .when(has_actions, |row| {
                    row.child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.0))
                            .when(!is_copied && !file_open, |act| {
                                act.opacity(0.0).group_hover(row_group, |s| s.opacity(1.0))
                            })
                            .children(open_btn)
                            .children(copy_btn),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .pl(px(4.0))
                        .pr(px(10.0))
                        .child(aggregate_state_indicator(
                            file.state,
                            file.failed_count,
                            theme,
                        )),
                );

            let file_body = if file_open {
                Some(render_file_edit_body(
                    props.group_id,
                    file_ix,
                    file,
                    props.open_tools,
                    &props.on_toggle_hunk,
                    &props.on_set_file_hunks,
                    props.copied,
                    props.on_copy.as_ref(),
                    props.select,
                    props.row_ix,
                    &mut *seg_ix,
                    theme,
                ))
            } else {
                None
            };

            rows_el.push(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(file_header)
                    .children(file_body)
                    .into_any_element(),
            );
        }
        div().flex().flex_col().w_full().children(rows_el)
    });

    div()
        .debug_selector(|| "omp-edit-group".to_owned())
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(10.0))
        .border_1()
        .border_color(card_border)
        .bg(card_bg)
        .overflow_hidden()
        .child(header)
        .children(file_rows)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(name: &str, args: Value, details: Value) -> ToolRun {
        ToolRun {
            id: "t1".into(),
            name: name.into(),
            args,
            state: ToolState::Done,
            output: String::new(),
            details,
        }
    }

    #[test]
    fn each_kind_summarises_what_it_touched() {
        assert_eq!(
            summary(&run(
                "bash",
                json!({"command": "echo hi\necho there", "timeout": 5}),
                Value::Null
            )),
            "echo hi"
        );
        assert_eq!(
            summary(&run("read", json!({"path": "/tmp/a.txt:raw"}), Value::Null)),
            "/tmp/a.txt:raw"
        );
        assert_eq!(
            summary(&run(
                "edit",
                json!({"path": "src/x.rs"}),
                json!({"diff": "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n+more"})
            )),
            "src/x.rs  +2 −1"
        );
        assert_eq!(
            summary(&run(
                "write",
                json!({"path": "a.md", "content": "one\ntwo\n"}),
                Value::Null
            )),
            "a.md  2 lines"
        );
        assert_eq!(
            summary(&run(
                "grep",
                json!({"pattern": "fn main", "path": "src"}),
                Value::Null
            )),
            "fn main  in src"
        );
        assert_eq!(
            summary(&run(
                "task",
                json!({"tasks": [{"name": "ReadAB"}, {"name": "Scan"}]}),
                Value::Null
            )),
            "ReadAB, Scan"
        );
        assert_eq!(
            summary(&run(
                "web_search",
                json!({"query": "gpui list"}),
                Value::Null
            )),
            "gpui list"
        );
        assert_eq!(
            summary(&run("eval", json!({"code": "x = 1\ny = 2"}), Value::Null)),
            "x = 1"
        );
        assert_eq!(summary(&run("wait", json!({}), Value::Null)), "");
        assert_eq!(
            summary(&run("mystery", json!({"a": 1}), Value::Null)),
            r#"{"a":1}"#
        );
    }

    #[test]
    fn names_map_to_kinds_and_titles() {
        assert_eq!(ToolKind::of("grep"), ToolKind::Search);
        assert_eq!(ToolKind::of("todo_write"), ToolKind::Todo);
        assert_eq!(ToolKind::of("fetch"), ToolKind::Web);
        assert_eq!(ToolKind::of("ask"), ToolKind::Other);
        assert_eq!(
            title(&run("web_search", Value::Null, Value::Null)).as_ref(),
            "Web search"
        );
        assert_eq!(title(&run("ask", Value::Null, Value::Null)).as_ref(), "ask");
    }

    #[test]
    fn long_text_is_clipped_with_a_count() {
        let long = "x".repeat(SUMMARY_CHARS + 10);
        let s = summary(&run("bash", json!({"command": long}), Value::Null));
        assert_eq!(s.chars().count(), SUMMARY_CHARS + 1);
        let body: String = (0..BODY_LINES + 5).map(|i| format!("{i}\n")).collect();
        let (shown, more) = clip_lines(&body);
        assert_eq!(shown.lines().count(), BODY_LINES);
        assert_eq!(more, 5);
        assert_eq!(clip_lines("a\nb"), ("a\nb", 0));
    }

    #[test]
    fn copyable_text_picks_diff_content_command_or_output() {
        let edit = run(
            "edit",
            json!({"path": "a.rs"}),
            json!({"diff": "-old\n+new\n"}),
        );
        assert_eq!(copyable_text(&edit).as_deref(), Some("-old\n+new\n"));

        let write = run(
            "write",
            json!({"path": "b.rs", "content": "fn main() {}\n"}),
            Value::Null,
        );
        assert_eq!(copyable_text(&write).as_deref(), Some("fn main() {}\n"));

        let mut bash = run("bash", json!({"command": "cargo test"}), Value::Null);
        assert_eq!(copyable_text(&bash).as_deref(), Some("cargo test"));
        bash.output = "ok".into();
        assert_eq!(copyable_text(&bash).as_deref(), Some("$ cargo test\nok"));
    }

    #[test]
    fn shorten_path_strips_worktree_home_and_dot_slash() {
        let root = Some("/Users/dev/worktrees/my-space/");
        let home = Some("/Users/dev");
        assert_eq!(
            shorten_path_with_home("/Users/dev/worktrees/my-space/docs/m6-theme.md", root, home),
            "docs/m6-theme.md"
        );
        assert_eq!(
            shorten_path_with_home("/Users/dev/worktrees/my-space", root, home),
            "."
        );
        assert_eq!(
            shorten_path_with_home("/Users/dev/other/file.rs:10-20", root, home),
            "~/other/file.rs:10-20"
        );
        assert_eq!(
            shorten_path_with_home("./**/crates/**/*", root, home),
            "**/crates/**/*"
        );
        assert_eq!(shorten_path_with_home(".", root, home), ".");
    }

    #[test]
    fn compact_dir_elides_only_deep_long_directories() {
        assert_eq!(
            compact_dir("crates/xctx-omp-view/src/"),
            "crates/xctx-omp-view/src/"
        );
        assert_eq!(compact_dir("~/proj/src/"), "~/proj/src/");
        assert_eq!(
            compact_dir(
                "~/Documents/h-tiwari-dev/mac-setup-staging/projects/pixel-workspace-mac/crates/xctx-omp-view/src/"
            ),
            "…/crates/xctx-omp-view/src/"
        );
    }

    #[test]
    fn common_dir_prefix_extracts_shared_folder_across_files() {
        let paths = vec![
            "~/Documents/dev/pixel-workspace-mac/crates/xctx-omp-view/src/view.rs".to_owned(),
            "~/Documents/dev/pixel-workspace-mac/crates/xctx-ui/src/split_view.rs".to_owned(),
            "~/Documents/dev/pixel-workspace-mac/crates/xctx-omp-view/tests/render.rs".to_owned(),
        ];
        assert_eq!(
            common_dir_prefix(&paths),
            "~/Documents/dev/pixel-workspace-mac/crates/"
        );
        assert_eq!(
            compact_prefix_label(&common_dir_prefix(&paths)),
            "…/pixel-workspace-mac/crates"
        );
        // Unrelated root paths share no meaningful prefix.
        assert_eq!(
            common_dir_prefix(&["Cargo.toml".to_owned(), "src/main.rs".to_owned()]),
            ""
        );
        assert_eq!(
            common_dir_prefix(&["~/a.rs".to_owned(), "~/b.rs".to_owned()]),
            ""
        );
    }

    #[test]
    fn edit_change_preview_reads_first_changed_line_and_clean_snippet() {
        let omp_edit = run(
            "edit",
            json!({"path": "src/view.rs"}),
            json!({
                "firstChangedLine": "194",
                "diff": " 193|        div()\n-194|            .text_size(Theme::TEXT_SM)\n+194|            .font_family(\"Menlo\")\n"
            }),
        );
        assert_eq!(
            edit_change_preview(&omp_edit),
            (Some(194), Some(".font_family(\"Menlo\")".to_owned()))
        );

        let unified = run(
            "edit",
            json!({"path": "src/lib.rs"}),
            json!({"diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -40,2 +42,3 @@\n-let old = 1;\n+let new = 2;\n"}),
        );
        assert_eq!(
            edit_change_preview(&unified),
            (Some(42), Some("let new = 2;".to_owned()))
        );
    }

    #[test]
    fn group_edits_by_file_coalesces_same_file_and_sums_diffstats() {
        let mut e1 = run(
            "edit",
            json!({"path": "/repo/crates/a/src/view.rs"}),
            json!({"diff": "-1|a\n+1|b\n+2|c\n"}),
        );
        e1.id = "e1".into();
        let mut e2 = run(
            "edit",
            json!({"path": "crates/a/src/view.rs"}),
            json!({"diff": "-9|x\n+9|y\n"}),
        );
        e2.id = "e2".into();
        e2.state = ToolState::Failed;
        let mut w1 = run(
            "write",
            json!({"path": "/repo/crates/b/src/new.rs", "content": "one\ntwo\nthree\n"}),
            Value::Null,
        );
        w1.id = "w1".into();
        let mut anon = run("edit", json!({}), Value::Null);
        anon.id = "anon".into();
        anon.state = ToolState::Running;

        let runs = vec![&e1, &e2, &w1, &anon];
        let grouped = group_edits_by_file(&runs, Some("/repo"));
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].display_path, "crates/a/src/view.rs");
        assert_eq!(grouped[0].runs.len(), 2);
        assert_eq!((grouped[0].added, grouped[0].removed), (3, 2));
        assert_eq!(grouped[0].state, ToolState::Failed);
        assert_eq!(grouped[0].failed_count, 1);

        assert_eq!(grouped[1].display_path, "crates/b/src/new.rs");
        assert!(grouped[1].only_writes);
        assert_eq!(grouped[1].write_lines, 3);
        assert_eq!(grouped[1].state, ToolState::Done);

        assert_eq!(grouped[2].display_path, "file");
        assert_eq!(grouped[2].state, ToolState::Running);
    }
}
