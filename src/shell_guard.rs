/* -------------------------------------------------------------------------- */
/*                               shell_guard.rs                               */
/* -------------------------------------------------------------------------- */

//! Steers the agent off a shell command that a built-in tool does better:
//! `grep` for `search`, `cat` for `read`, `rm` for `delete` and so on. The
//! call is skipped with a message that shows the equivalent tool call.
//!
//! Only a lone, plain command is paused, one the tool can replace whole. A
//! script, a pipeline, a redirection, an expansion or an option the tool has
//! no counterpart for runs as it is: pausing those costs a turn and leaves
//! the agent nothing better to call. An `allow-shell` comment lets any
//! command through.

use std::sync::Arc;

use rig_agent::agent::{AgentHook, DispatchAction, DispatchEvent, HookContext};
use serde_json::Value;

use crate::permissions::Reporter;
use crate::protocol::Event;

/// The comment that lets a command through, as in `grep x f # allow-shell: exact output`.
pub const OVERRIDE: &str = "allow-shell";

const SEARCH: (&str, &str) = (
    "search",
    r#"search {"pattern": "fn main", "path": "src", "glob": "*.rs"} (use `files: true` for just paths)"#,
);
const READ: (&str, &str) = (
    "read",
    r#"read {"path": "src/a.rs", "offset": 1, "limit": 50}"#,
);
const LIST: (&str, &str) = (
    "list",
    r#"list {"path": "src", "glob": "*.rs", "depth": 1}"#,
);
const EDIT: (&str, &str) = (
    "edit",
    r#"edit {"path": "src/a.rs", "edits": [{"old_text": "old", "new_text": "new"}]}"#,
);
const DELETE: (&str, &str) = (
    "delete",
    r#"delete {"path": "old.txt"} (if you do not have it yet, `tool_search` for `delete` activates it)"#,
);
const MOVE: (&str, &str) = (
    "move",
    r#"move {"from": "a.txt", "to": "b/a.txt"} (if you do not have it yet, `tool_search` for `move` activates it)"#,
);
const FETCH: (&str, &str) = ("fetch", r#"fetch {"url": "https://example.com"}"#);

/// A shell command's reply when it should have used a built-in tool, or
/// `None` when it may run.
pub fn advice(command: &str) -> Option<String> {
    if command.contains(OVERRIDE) {
        return None;
    }
    let words = lone_command(command)?;
    let (program, args) = words.split_first()?;
    let program = program.rsplit('/').next().unwrap_or(program);
    let (tool, example) = equivalent(program, args)?;
    Some(format!(
        "Paused: do not run `{program}` through the shell, the built-in `{tool}` tool does \
         this better and shows the user what changed. Call it instead, for example: \
         {example}. If the shell `{program}` MUST be used (a flag or behaviour the tool \
         lacks), run the command again with the comment `# {OVERRIDE}: <why>` at the end."
    ))
}

/// The tool that does all `program` would with `args`, and an example call.
fn equivalent(program: &str, args: &[String]) -> Option<(&'static str, &'static str)> {
    let flags = || {
        args.iter()
            .filter(|arg| arg.len() > 1 && arg.starts_with('-'))
    };
    let operands = || {
        args.iter()
            .filter(|arg| arg.len() < 2 || !arg.starts_with('-'))
    };
    // Whether every option is a cluster of these one-letter ones.
    let only = |letters: &str| {
        flags()
            .all(|flag| !flag.starts_with("--") && flag[1..].chars().all(|c| letters.contains(c)))
    };
    match program {
        // Without a path `grep` reads stdin, which is empty.
        "grep" | "egrep" | "fgrep" if only("rRnHiEFIsl") => Some(SEARCH),
        "rg" if args.iter().any(|arg| arg == "--files") => (flags().count() == 1).then_some(LIST),
        "rg" | "ag" | "ack" if only("nHil") => Some(SEARCH),
        "cat" | "less" | "more" | "bat" | "nl" if flags().count() == 0 && !args.is_empty() => {
            Some(READ)
        }
        "head"
            if flags().all(|flag| {
                flag[1..]
                    .trim_start_matches('n')
                    .chars()
                    .all(|c| c.is_ascii_digit())
            }) && !args.is_empty() =>
        {
            Some(READ)
        }
        "sed" if flags().any(|flag| flag.starts_with("-i") || flag == "--in-place") => Some(EDIT),
        // `sed -n 10,20p file` reads lines.
        "sed"
            if args.len() == 3
                && args[0] == "-n"
                && args[1]
                    .strip_suffix('p')
                    .is_some_and(|range| range.chars().all(|c| c.is_ascii_digit() || c == ',')) =>
        {
            Some(READ)
        }
        "ls" if only("aA1R") => Some(LIST),
        "tree" | "fd" if flags().count() == 0 => Some(LIST),
        "find" if flags().all(|flag| matches!(flag.as_str(), "-name" | "-maxdepth")) => Some(LIST),
        // `delete` and `move` take one file, not a directory.
        "rm" | "unlink" if only("fv") && operands().count() == 1 => Some(DELETE),
        "mv" if only("fnv") && operands().count() == 2 => Some(MOVE),
        "curl" if only("sSfL") && operands().count() == 1 && operands().all(|url| public(url)) => {
            Some(FETCH)
        }
        _ => None,
    }
}

/// Whether `url` is a page on the web, not a service on this machine whose
/// raw answer a health check is after.
fn public(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    !(host.starts_with("localhost")
        || host.starts_with("127.")
        || host.starts_with("0.0.0.0")
        || host.starts_with('['))
}

/// The words of `command` when it is one plain command. `None` when it is a
/// script, a pipeline or has a redirection, and when the shell would expand
/// something in it (a variable, a substitution, a glob, a brace list), which
/// a tool's arguments do not.
fn lone_command(command: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = command.trim().chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            match c {
                _ if c == q => quote = None,
                '$' | '`' if q == '"' => return None,
                '\\' if q == '"' => word.extend(chars.next()),
                c => word.push(c),
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_word = true;
            }
            '\\' => {
                word.extend(chars.next());
                in_word = true;
            }
            '#' if !in_word => {
                // A comment, after which only another line could follow.
                if chars.any(|c| c == '\n') {
                    return None;
                }
                break;
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}' | '<' | '>' | '$' | '`' | '*' | '?'
            | '[' => return None,
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

/// Checks the shell tool's calls with [`advice`].
pub struct ShellGuard<R> {
    reporter: Arc<R>,
}

impl<R: Reporter> ShellGuard<R> {
    pub fn new(reporter: Arc<R>) -> Self {
        Self { reporter }
    }
}

impl<R: Reporter> AgentHook for ShellGuard<R> {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let Some(name) = event
            .tool_name()
            .filter(|name| matches!(*name, "shell" | "bash"))
        else {
            return DispatchAction::proceed();
        };
        let command = event
            .tool_args()
            .and_then(|args| serde_json::from_str::<Value>(args).ok())
            .and_then(|args| args.get("command")?.as_str().map(str::to_owned));
        match command.as_deref().and_then(advice) {
            Some(reply) => {
                self.reporter
                    .emit(Event::Notice {
                        text: format!("paused a `{name}` call that a built-in tool covers"),
                    })
                    .await;
                DispatchAction::skip(reply)
            }
            None => DispatchAction::proceed(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flagged(command: &str) -> Option<String> {
        advice(command).map(|reply| reply.split('`').nth(1).unwrap().to_owned())
    }

    #[test]
    fn a_lone_command_with_an_equivalent_is_paused() {
        for (command, program, tool) in [
            ("grep -rn foo src", "grep", "search"),
            ("rg -n 'a|b' src", "rg", "search"),
            ("rg --files src", "rg", "list"),
            ("ls -a src", "ls", "list"),
            ("find . -name '*.rs'", "find", "list"),
            ("cat src/a.rs", "cat", "read"),
            ("head -n 20 a.txt", "head", "read"),
            ("sed -n 10,20p a.txt", "sed", "read"),
            ("sed -i s/a/b/ f\n", "sed", "edit"),
            ("/usr/bin/rm -f a", "rm", "delete"),
            ("mv a b", "mv", "move"),
            ("curl -s https://example.com/a", "curl", "fetch"),
        ] {
            assert_eq!(flagged(command).as_deref(), Some(program), "{command}");
            assert!(
                advice(command)
                    .unwrap()
                    .contains(&format!("built-in `{tool}`")),
                "{command}"
            );
        }
    }

    #[test]
    fn scripts_and_what_a_tool_cannot_do_run() {
        for command in [
            "cargo build",
            "cargo test 2>&1 | grep FAIL",
            "git commit -m \"fix; cat bug\"",
            "echo grep",
            "",
            // Part of a script, which one tool call does not replace.
            "cd x && ls",
            "cargo build; ls -la",
            "git status\nrg -n foo src",
            "ls # why\ngit status",
            "cat a | wc -l",
            // Writes a file; a here-document's body is not commands.
            "cat > a.py <<'EOF'\nls\nrm x\nEOF",
            "cat a b > c",
            // The shell expands these, a tool does not.
            "cat \"$HOME/a\"",
            "rm $(mktemp)",
            "rm *.log",
            // Options without a counterpart.
            "grep -c x f",
            "rg -A3 foo src",
            "ls -la",
            "tail -n 5 a.log",
            "tail -f a.log",
            "head -c 100 a",
            "find . -mtime -1",
            "awk '{print $1}' a",
            "rm -rf target",
            "rm a b",
            "sudo cat /etc/shadow",
            "curl -I https://example.com",
            "curl -s http://127.0.0.1:7700/health",
            "curl localhost:3000",
            "curl -X POST https://example.com",
            "curl -o a https://example.com",
        ] {
            assert_eq!(flagged(command), None, "{command}");
        }
    }

    #[test]
    fn override_comment_allows_it() {
        assert_eq!(flagged("grep x f # allow-shell: exact output"), None);
    }

    #[test]
    fn advice_shows_an_example() {
        let reply = advice("grep x f").unwrap();
        assert!(reply.contains("search {"));
        assert!(reply.contains("allow-shell"));
    }
}
