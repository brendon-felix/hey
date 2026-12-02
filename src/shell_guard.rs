/* -------------------------------------------------------------------------- */
/*                               shell_guard.rs                               */
/* -------------------------------------------------------------------------- */

//! Steers the agent off shell commands that a built-in tool does better:
//! `grep` for `search`, `sed` for `edit`, `rm` for `delete` and so on. The
//! call is skipped with a message that shows the equivalent tool call. A
//! command that really needs the shell program can say so by carrying an
//! `allow-shell` comment, and the call then runs.

use std::sync::Arc;

use rig_agent::agent::{AgentHook, DispatchAction, DispatchEvent, HookContext};
use serde_json::Value;

use crate::permissions::Reporter;
use crate::protocol::Event;

/// The comment that lets a command through, as in `grep -c x f # allow-shell: needs -c`.
pub const OVERRIDE: &str = "allow-shell";

/// Shell programs and what to use instead: program names, the tool, and an
/// example call.
const EQUIVALENTS: &[(&[&str], &str, &str)] = &[
    (
        &["grep", "egrep", "fgrep", "rg", "ag", "ack"],
        "search",
        r#"search {"pattern": "fn main", "path": "src", "glob": "*.rs"} (use `files: true` for just paths)"#,
    ),
    (
        &["sed", "awk", "perl", "ed"],
        "edit",
        r#"edit {"path": "src/a.rs", "old_text": "old", "new_text": "new"} (or `read` with offset/limit to look at lines)"#,
    ),
    (
        &["cat", "head", "tail", "less", "more", "bat", "nl"],
        "read",
        r#"read {"path": "src/a.rs", "offset": 1, "limit": 50}"#,
    ),
    (
        &["tee", "dd"],
        "write",
        r#"write {"path": "notes.txt", "content": "..."}"#,
    ),
    (
        &["ls", "find", "fd", "tree"],
        "list",
        r#"list {"path": "src", "glob": "*.rs", "depth": 1}"#,
    ),
    (&["rm", "unlink"], "delete", r#"delete {"path": "old.txt"}"#),
    (
        &["mv"],
        "move",
        r#"move {"from": "a.txt", "to": "b/a.txt"}"#,
    ),
    (
        &["curl", "wget"],
        "fetch",
        r#"fetch {"url": "https://example.com"}"#,
    ),
];

/// A shell command's reply when it should have used a built-in tool, or
/// `None` when it may run.
pub fn advice(command: &str) -> Option<String> {
    if command.contains(OVERRIDE) {
        return None;
    }
    for program in leading_programs(command) {
        let Some((names, tool, example)) = EQUIVALENTS
            .iter()
            .find(|(names, ..)| names.contains(&program.as_str()))
        else {
            continue;
        };
        let _ = names;
        return Some(format!(
            "Paused: do not run `{program}` through the shell, the built-in `{tool}` tool does \
             this better and shows the user what changed. Call it instead, for example: \
             {example}. If the shell `{program}` MUST be used (a flag or behaviour the tool \
             lacks), run the command again with the comment `# {OVERRIDE}: <why>` at the end."
        ));
    }
    None
}

/// The program each command of a script starts with. A command that follows
/// a pipe is left out, since filtering another command's output is what the
/// shell is for.
fn leading_programs(command: &str) -> Vec<String> {
    let mut programs = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut piped = false;
    let mut chars = command.chars().peekable();

    // Ends the command being read, noting its program unless a pipe fed it.
    let mut finish = |words: &mut Vec<String>, piped: bool| {
        if !piped && let Some(program) = program(words) {
            programs.push(program);
        }
        words.clear();
    };

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                word.extend(chars.next());
            } else {
                word.push(c);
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
            '#' if !in_word => break,
            c if c.is_whitespace() && c != '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}' if !in_word || !is_word_char(c) => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
                let doubled = matches!(c, '&' | '|') && chars.peek() == Some(&c);
                if doubled {
                    chars.next();
                }
                // `>&2` and `2>&1` are redirections, not separators.
                if c == '&' && !doubled && words.last().is_some_and(|w| w.ends_with('>')) {
                    continue;
                }
                finish(&mut words, piped);
                piped = c == '|' && !doubled;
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
    finish(&mut words, piped);
    programs
}

fn is_word_char(c: char) -> bool {
    !matches!(c, ';' | '&' | '|' | '\n' | '(' | ')' | '{' | '}')
}

/// The program a command's words run, past assignments and wrappers.
fn program(words: &[String]) -> Option<String> {
    let word = words.iter().find(|w| {
        let assignment = w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_')
        });
        !assignment
            && !matches!(
                w.as_str(),
                "sudo" | "env" | "command" | "time" | "nice" | "exec"
            )
    })?;
    let name = word.rsplit('/').next().unwrap_or(word);
    Some(name.to_owned())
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
    fn flags_leading_commands() {
        assert_eq!(flagged("grep -rn foo src").as_deref(), Some("grep"));
        assert_eq!(flagged("cd x && sed -i s/a/b/ f").as_deref(), Some("sed"));
        assert_eq!(flagged("FOO=1 /usr/bin/rm -f a").as_deref(), Some("rm"));
        assert_eq!(flagged("cargo build; ls -la").as_deref(), Some("ls"));
    }

    #[test]
    fn lets_other_commands_run() {
        assert_eq!(flagged("cargo test 2>&1 | grep FAIL"), None);
        assert_eq!(flagged("git log | head -5"), None);
        assert_eq!(flagged("git commit -m \"fix; cat bug\""), None);
        assert_eq!(flagged("echo grep"), None);
        assert_eq!(flagged("cargo build 2>&1"), None);
    }

    #[test]
    fn override_comment_allows_it() {
        assert_eq!(flagged("grep -c x f # allow-shell: needs -c"), None);
    }

    #[test]
    fn advice_shows_an_example() {
        let reply = advice("grep x f").unwrap();
        assert!(reply.contains("search {"));
        assert!(reply.contains("allow-shell"));
    }
}
