//! What a tool call is about, read from its arguments once: the [`ToolKind`] its name falls under and a
//! [`ToolInput`] with the fields the pane shows. Each field's argument names (omp's tools and their aliases) are
//! written here once.

use serde_json::Value;

use crate::model::ToolRun;

/// The families of tool call, each shown its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    /// `bash`, `shell`, `exec`: a shell command and its output.
    Bash,
    /// `read`: a file read.
    Read,
    /// `edit`, `ast_edit`, `multiedit`: a change shown as a diff.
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
    /// `web_search`, `fetch`, `web_fetch`, `browser`: the web.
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

    /// Whether calls of this kind change files (`edit` or `write`).
    pub fn edits_files(self) -> bool {
        matches!(self, ToolKind::Edit | ToolKind::Write)
    }
}

/// The file a call touches.
const PATH: &[&str] = &["path", "file_path", "file"];
/// A shell command.
const COMMAND: &[&str] = &["command", "cmd"];
/// What a search looks for.
const PATTERN: &[&str] = &["pattern", "query", "glob", "symbol"];
/// Code for a kernel.
const CODE: &[&str] = &["code", "input", "source"];
/// The kernel's language.
const LANGUAGE: &[&str] = &["language", "lang"];
/// What a web call asks for.
const WEB_TARGET: &[&str] = &["query", "url"];
/// A task call without named tasks: the agent, or what it is for.
const TASK_FALLBACK: &[&str] = &["agent", "description"];
/// The list a todo call changes.
const TODO_LISTS: &[&str] = &["todos", "ops", "tasks"];

/// A tool call's arguments, read once. A text field comes from the first of its argument names that holds a
/// string, and is `None` when none does or that string is empty.
#[derive(Debug, Clone, Copy)]
pub struct ToolInput<'a> {
    /// What kind of call it is.
    pub kind: ToolKind,
    /// The file it touches.
    pub path: Option<&'a str>,
    /// The shell command.
    pub command: Option<&'a str>,
    /// The content a write puts in the file.
    pub content: Option<&'a str>,
    /// What a search looks for.
    pub pattern: Option<&'a str>,
    /// Code for a kernel.
    pub code: Option<&'a str>,
    /// The kernel's language.
    pub language: Option<&'a str>,
    /// What a web call asks for: the query or the URL.
    pub web_target: Option<&'a str>,
    /// For a task call without named tasks, the agent or the description.
    pub task_fallback: Option<&'a str>,
    /// The arguments as the model gave them.
    pub args: &'a Value,
}

fn text<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

impl<'a> ToolInput<'a> {
    /// Read `run`'s arguments.
    pub fn of(run: &'a ToolRun) -> ToolInput<'a> {
        let args = &run.args;
        ToolInput {
            kind: ToolKind::of(&run.name),
            path: text(args, PATH),
            command: text(args, COMMAND),
            content: text(args, &["content"]),
            pattern: text(args, PATTERN),
            code: text(args, CODE),
            language: text(args, LANGUAGE),
            web_target: text(args, WEB_TARGET),
            task_fallback: text(args, TASK_FALLBACK),
            args,
        }
    }

    /// The names of the tasks a task call starts, in order.
    pub fn task_names(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.args
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
    }

    /// How many items a todo call changes.
    pub fn todo_changes(&self) -> usize {
        TODO_LISTS
            .iter()
            .find_map(|k| self.args.get(*k).and_then(Value::as_array))
            .map_or(0, Vec::len)
    }

    /// How many lines a write puts in the file, when it has content.
    pub fn content_lines(&self) -> Option<usize> {
        self.content.map(|c| c.lines().count())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::ToolState;

    fn run(name: &str, args: Value) -> ToolRun {
        ToolRun {
            id: "t".into(),
            name: name.into(),
            args,
            state: ToolState::Done,
            output: String::new(),
            details: Value::Null,
        }
    }

    #[test]
    fn names_map_to_kinds() {
        assert_eq!(ToolKind::of("shell"), ToolKind::Bash);
        assert_eq!(ToolKind::of("multiedit"), ToolKind::Edit);
        assert_eq!(ToolKind::of("grep"), ToolKind::Search);
        assert_eq!(ToolKind::of("todo_write"), ToolKind::Todo);
        assert_eq!(ToolKind::of("fetch"), ToolKind::Web);
        assert_eq!(ToolKind::of("ask"), ToolKind::Other);
        assert!(ToolKind::Write.edits_files() && !ToolKind::Read.edits_files());
    }

    #[test]
    fn each_field_takes_the_first_alias_that_has_text() {
        let r = run("read", json!({"file_path": "src/a.rs"}));
        assert_eq!(ToolInput::of(&r).path, Some("src/a.rs"));
        let r = run("read", json!({"path": "", "file": "b.rs"}));
        assert_eq!(
            ToolInput::of(&r).path,
            None,
            "the first alias present wins, even empty"
        );
        let r = run("bash", json!({"cmd": "ls", "timeout": 5}));
        let input = ToolInput::of(&r);
        assert_eq!((input.kind, input.command), (ToolKind::Bash, Some("ls")));
        assert_eq!(input.path, None);
        let r = run("grep", json!({"symbol": "main", "path": "src"}));
        assert_eq!(ToolInput::of(&r).pattern, Some("main"));
        let r = run("python", json!({"source": "x = 1", "lang": "py"}));
        let input = ToolInput::of(&r);
        assert_eq!((input.code, input.language), (Some("x = 1"), Some("py")));
        let r = run("fetch", json!({"url": "https://x"}));
        assert_eq!(ToolInput::of(&r).web_target, Some("https://x"));
        let r = run("write", json!({"path": "a.md", "content": "one\ntwo\n"}));
        assert_eq!(ToolInput::of(&r).content_lines(), Some(2));
    }

    #[test]
    fn tasks_and_todos_are_counted_from_their_lists() {
        let r = run(
            "task",
            json!({"tasks": [{"name": "A"}, {"x": 1}, {"name": "B"}]}),
        );
        assert_eq!(
            ToolInput::of(&r).task_names().collect::<Vec<_>>(),
            ["A", "B"]
        );
        let r = run("task", json!({"agent": "scout"}));
        let input = ToolInput::of(&r);
        assert_eq!(input.task_names().count(), 0);
        assert_eq!(input.task_fallback, Some("scout"));
        let r = run("todo", json!({"ops": [1, 2, 3]}));
        assert_eq!(ToolInput::of(&r).todo_changes(), 3);
        let r = run("todo", Value::Null);
        assert_eq!(ToolInput::of(&r).todo_changes(), 0);
    }
}
