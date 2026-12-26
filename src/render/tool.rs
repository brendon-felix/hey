/* -------------------------------------------------------------------------- */
/*                               render/tool.rs                               */
/* -------------------------------------------------------------------------- */

use rig_core::message::ToolResult;
use rig_tools::{EditArgs, split_status};
use yansi::Paint;

use crate::file_tools::WriteArgs;

use super::{link::one_line, palette, tool_args};

/// Lines a preview keeps of what a call wrote, printed or gave back.
pub(super) const PREVIEW_LINES: usize = 5;

/// Whether calls to `name` show what they change in a file, rather than
/// what they give back.
pub(super) fn shows_changes(name: &str) -> bool {
    matches!(name, "write" | "edit" | "edit_many")
}

/// The lines a call to `write` or `edit` adds and removes in its file, for
/// each place it changes. Those of `edit_many` follow a [`Mark::Printed`]
/// line naming their file.
pub(super) fn changes(name: &str, args: &str) -> Option<Vec<Vec<(Mark, String)>>> {
    let args = serde_json::Value::Object(tool_args(args)?);
    let edited = |edit: &EditArgs| -> Vec<Vec<(Mark, String)>> {
        edit.edits
            .iter()
            .map(|edit| {
                diff(&edit.old_text, &edit.new_text)
                    .into_iter()
                    .map(|(mark, line)| (mark, line.to_owned()))
                    .collect()
            })
            .collect()
    };
    let hunks = match name {
        "write" => {
            let write = serde_json::from_value::<WriteArgs>(args).ok()?;
            let lines = write.content.lines();
            vec![lines.map(|line| (Mark::Added, line.to_owned())).collect()]
        }
        "edit" => edited(&serde_json::from_value(args).ok()?),
        "edit_many" => {
            let batch = serde_json::from_value::<crate::edit_many::Args>(args).ok()?;
            batch
                .files
                .iter()
                .flat_map(|file| {
                    let name = vec![(Mark::Printed, file.path.clone())];
                    std::iter::once(name).chain(edited(file))
                })
                .collect()
        }
        _ => return None,
    };
    Some(hunks)
}

/// The lines a call to `todo` shows: its list, each item marked.
pub(super) fn todos(name: &str, args: &str) -> Option<Vec<String>> {
    if name != crate::tools::TODO {
        return None;
    }
    let todos = tool_args(args)?.remove("todos")?;
    let todos: Vec<crate::notes::Todo> = serde_json::from_value(todos).ok()?;
    let palette = palette();
    let lines = todos.iter().map(|todo| {
        let mark = todo.status.mark();
        // A checklist item is one line, not terminal input. Tabs and cursor
        // controls would make the prompt painter miscount where it landed.
        let text = todo.text.replace(char::is_control, " ");
        match todo.status {
            crate::notes::TodoStatus::Done => {
                format!("  {}", palette.muted.paint(&format!("{mark} {text}")))
            }
            crate::notes::TodoStatus::InProgress => {
                format!("  {} {}", palette.accent.paint(mark), text.bold())
            }
            crate::notes::TodoStatus::Pending => format!("  {mark} {text}"),
        }
    });
    Some(lines.collect())
}

/// A result's text, whatever else it holds left out.
pub(super) fn text(result: &ToolResult) -> String {
    let text: Vec<_> = result
        .content
        .iter()
        .filter_map(|content| content.as_text())
        .collect();
    text.join("\n")
}

/// The tool's first text block, before any hook or steering context added
/// to the result. A shell's final status belongs to this block.
pub(crate) fn primary_text(result: &ToolResult) -> &str {
    result
        .content
        .iter()
        .find_map(|block| block.as_text())
        .unwrap_or_default()
}

/// What a result's marker says of it: its only line, or how many it has.
pub(super) fn summary(text: &str) -> String {
    match text.lines().count() {
        0 => "done".to_owned(),
        1 => text.trim().to_owned(),
        lines => format!("{lines} lines"),
    }
}

/// Commands and file changes deserve an outcome, not just a call count.
pub(super) fn keeps_outcome(name: &str) -> bool {
    matches!(
        name,
        "shell" | "bash" | "edit" | "edit_many" | "write" | "move" | "delete"
    )
}

/// The shell reports process failures as ordinary tool results. Use its
/// terminal status line, not text that the command itself printed.
pub(crate) fn command_outcome(name: &str, text: &str) -> Option<(String, bool)> {
    if !matches!(name, "shell" | "bash") {
        return None;
    }
    let (printed, status) = split_status(text);
    let status = status?.strip_prefix('[')?.strip_suffix(']')?;
    let (mut summary, failed) = if let Some(code) = status.strip_prefix("exit code ") {
        let code: i32 = code.parse().ok()?;
        (format!("exit {code}"), code != 0)
    } else if let Some(timeout) = status.strip_prefix("timed out after ") {
        let duration = timeout.split_whitespace().next()?;
        (format!("timed out after {duration}"), true)
    } else if status.starts_with("stopped after printing more than ") {
        ("stopped at output limit".into(), true)
    } else {
        (one_line(status.split(',').next()?), true)
    };
    if failed && let Some(diagnostic) = diagnostic(printed) {
        summary.push_str(" — ");
        summary.push_str(&diagnostic);
    }
    Some((summary, failed))
}

fn diagnostic(printed: &str) -> Option<String> {
    for row in printed.lines() {
        let row = one_line(row);
        if row.is_empty() || row.starts_with('[') {
            continue;
        }
        let lower = row.to_ascii_lowercase();
        if lower.starts_with("error")
            || lower.starts_with("fatal")
            || lower.starts_with("fail:")
            || [
                "failed",
                "panicked at",
                "not found",
                "permission denied",
                "no such file",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
        {
            return Some(row);
        }
    }
    None
}

/// The file tool's own result knows what actually changed (including edits
/// that matched more than once). The call line already names the path.
pub(crate) fn file_outcome(name: &str, path: Option<&str>, text: &str) -> Option<String> {
    let first = text.lines().next().unwrap_or_default();
    let outcome = match name {
        "edit" => first
            .strip_prefix("Edited ")
            .and_then(|rest| rest.strip_prefix(path?))
            .and_then(|rest| rest.strip_prefix(": "))
            .unwrap_or("edited"),
        "edit_many" => first.strip_prefix("Edited ").unwrap_or("edited"),
        "write" if first.starts_with("Created ") => "created",
        "write" if first.starts_with("Replaced ") => {
            if let Some(had) = first
                .strip_prefix("Replaced ")
                .and_then(|rest| rest.strip_prefix(path?))
                .and_then(|rest| rest.strip_prefix(", which had "))
            {
                return Some(format!(
                    "replaced · had {}",
                    one_line(had.trim_end_matches('.'))
                ));
            }
            "replaced"
        }
        "write" => "written",
        "move" => "moved",
        "delete" => "deleted",
        _ => return None,
    };
    Some(one_line(outcome.trim_end_matches('.')))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    Printed,
    Added,
    Removed,
}

impl Mark {
    /// How a preview's lines mark it.
    pub(super) fn sign(self) -> &'static str {
        match self {
            Mark::Printed => "",
            Mark::Added => "+ ",
            Mark::Removed => "- ",
        }
    }
}

/// The lines an edit removes and adds, without those it keeps at either end.
fn diff<'a>(old: &'a str, new: &'a str) -> Vec<(Mark, &'a str)> {
    let old: Vec<_> = old.lines().collect();
    let new: Vec<_> = new.lines().collect();
    let same = |(a, b): (&&str, &&str)| a == b;
    let prefix = old.iter().zip(&new).take_while(|&pair| same(pair)).count();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|&pair| same(pair))
        .count();
    let removed = old[..old.len() - suffix]
        .iter()
        .map(|line| (Mark::Removed, *line));
    let added = new[..new.len() - suffix]
        .iter()
        .map(|line| (Mark::Added, *line));
    removed.chain(added).collect()
}

/// A line under a call, shown in full: what it printed or gave back, or
/// what it writes to a file.
pub(super) fn line(mark: Mark, text: &str) -> String {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let muted = palette().muted;
    match mark {
        Mark::Printed => format!("  {} {}", muted.paint("│"), muted.paint(text)),
        Mark::Added => format!("  {}{text}", mark.sign().green()),
        Mark::Removed => format!("  {}{text}", mark.sign().red()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_leave_out_the_lines_an_edit_keeps() {
        use Mark::{Added, Removed};
        assert_eq!(diff("a\nb\nc", "a\nB\nc"), [(Removed, "b"), (Added, "B")]);
        assert_eq!(
            diff("fn f() {\n}", "fn f() {\n    x\n}"),
            [(Added, "    x")]
        );
        assert_eq!(diff("a\na", "a"), [(Removed, "a")]);
        assert_eq!(diff("same", "same"), []);
    }

    #[test]
    fn command_outcomes_use_the_tool_status_and_keep_one_diagnostic() {
        assert_eq!(
            command_outcome("shell", "[exit code 1]\nignored\n[exit code 0]"),
            Some(("exit 0".into(), false))
        );
        assert_eq!(
            command_outcome(
                "shell",
                "Building\n\x1b[31merror: cannot compile\x1b[0m\nextra context\n[exit code 101]"
            ),
            Some(("exit 101 — error: cannot compile".into(), true))
        );
        assert_eq!(
            command_outcome(
                "shell",
                "[timed out after 5s and stopped. It printed nothing]"
            ),
            Some(("timed out after 5s".into(), true))
        );
        assert_eq!(
            command_outcome(
                "shell",
                "[killed by SIGINT (signal 2), which this tool did not send]"
            ),
            Some(("killed by SIGINT (signal 2)".into(), true))
        );
        assert_eq!(command_outcome("read", "[exit code 1]"), None);
        assert_eq!(
            command_outcome("shell", "ordinary output\n[exit code 1]"),
            Some(("exit 1".into(), true))
        );
        assert_eq!(command_outcome("shell", "no status\n"), None);
    }

    #[test]
    fn file_outcomes_use_actual_locations_and_dont_repeat_paths() {
        assert_eq!(
            file_outcome(
                "edit",
                Some("a:b.rs"),
                "Edited a:b.rs: 3 replacements, lines 1, 3, 5 (+2 lines).\n[lines 1-5]\nbody"
            ),
            Some("3 replacements, lines 1, 3, 5 (+2 lines)".into())
        );
        assert_eq!(
            file_outcome("edit_many", None, "Edited 2 files.\n\nEdited a: line 1."),
            Some("2 files".into())
        );
        assert_eq!(
            file_outcome("write", Some("new.rs"), "Created new.rs."),
            Some("created".into())
        );
        assert_eq!(
            file_outcome(
                "write",
                Some("old.rs"),
                "Replaced old.rs, which had 7 lines."
            ),
            Some("replaced · had 7 lines".into())
        );
    }

    #[test]
    fn changes_show_for_calls_routed_to_a_machine() {
        let args = r#"{"path": "a.md", "content": "hi\n", "machine": "turing"}"#;
        assert_eq!(
            changes("write", args),
            Some(vec![vec![(Mark::Added, "hi".to_owned())]])
        );
        let explicit = r#"{"path":"a.md","content":"hi\n","mode":"overwrite","machine":"turing"}"#;
        assert_eq!(changes("write", explicit), changes("write", args));
    }
}
