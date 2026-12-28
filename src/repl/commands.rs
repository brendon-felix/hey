/* -------------------------------------------------------------------------- */
/*                              repl/commands.rs                              */
/* -------------------------------------------------------------------------- */

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    New,
    Threads,
    Resume(Option<String>),
    /// Hold the answer in progress.
    Pause,
    /// Go on with the paused answer.
    Unpause,
    /// Stop the answer in progress.
    Stop,
    Fork,
    /// Pick a message sent earlier to edit, in a fork or in place.
    Edit,
    /// Outline this conversation full-screen, or the subagent of it named.
    View(Option<String>),
    Copy(Scope),
    /// Write this conversation as a Markdown file and open it in the
    /// editor, or only write it to the path given.
    Open(Option<String>),
    /// Compact the conversation, with what its summary should keep above
    /// all.
    Compact(Option<String>),
    /// Put back the files the latest answer changed.
    Undo,
    /// Enter plan mode, or leave it.
    Plan,
    /// Work toward a condition, judged after each answer; none clears it.
    Goal(Option<String>),
    Model(Option<String>),
    /// Show the host the agent runs on, or switch to another.
    Host(Option<String>),
    Think(Option<String>),
    Theme(Option<String>),
    Tools,
    McpLogin(Option<String>),
    Skills,
    Agents,
    Memories,
    Projects,
    /// Ask the model to write or update the project's AGENTS.md.
    Init,
    Clear,
    /// Attach the clipboard's image to the next message.
    Paste,
    Exit,
}

/// How much of the conversation a copy takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Reply,
    Thread,
}

/// What a command's argument names, which decides how it completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    Model,
    Host,
    Thinking,
    Theme,
    Thread,
    /// A subagent of the conversation, by id or label.
    Agent,
    /// Free text, which completes to nothing.
    Focus,
    Condition,
    Path,
    McpServer,
}

impl Arg {
    pub fn placeholder(self) -> &'static str {
        match self {
            Arg::Model => "vendor/model",
            Arg::Host => "host",
            Arg::Thinking => "level",
            Arg::Theme => "theme",
            Arg::Thread => "thread",
            Arg::Agent => "agent",
            Arg::Focus => "focus",
            Arg::Condition => "condition",
            Arg::Path => "path",
            Arg::McpServer => "server",
        }
    }
}

pub struct Spec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub arg: Option<Arg>,
    pub about: &'static str,
    build: fn(Option<String>) -> Command,
}

impl Spec {
    pub fn usage(&self) -> String {
        match self.arg {
            Some(arg) => format!("/{} [{}]", self.name, arg.placeholder()),
            None => format!("/{}", self.name),
        }
    }
}

pub const COMMANDS: &[Spec] = &[
    Spec {
        name: "help",
        aliases: &["h"],
        arg: None,
        about: "Show commands and shortcuts",
        build: |_| Command::Help,
    },
    Spec {
        name: "new",
        aliases: &["reset", "r"],
        arg: None,
        about: "Start a new conversation",
        build: |_| Command::New,
    },
    Spec {
        name: "threads",
        aliases: &["load", "l"],
        arg: None,
        about: "Browse conversations",
        build: |_| Command::Threads,
    },
    Spec {
        name: "resume",
        aliases: &[],
        arg: Some(Arg::Thread),
        about: "Continue the previous conversation, or the one named",
        build: Command::Resume,
    },
    Spec {
        name: "fork",
        aliases: &[],
        arg: None,
        about: "Continue in a copy of this conversation",
        build: |_| Command::Fork,
    },
    Spec {
        name: "edit",
        aliases: &["rewind"],
        arg: None,
        about: "Edit an earlier message",
        build: |_| Command::Edit,
    },
    Spec {
        name: "outline",
        aliases: &["o", "view", "v"],
        arg: Some(Arg::Agent),
        about: "Show the full conversation, or a subagent's",
        build: Command::View,
    },
    Spec {
        name: "copy",
        aliases: &[],
        arg: None,
        about: "Copy the latest reply as Markdown",
        build: |_| Command::Copy(Scope::Reply),
    },
    Spec {
        name: "copy-all",
        aliases: &[],
        arg: None,
        about: "Copy this conversation as Markdown",
        build: |_| Command::Copy(Scope::Thread),
    },
    Spec {
        name: "open",
        aliases: &["export"],
        arg: Some(Arg::Path),
        about: "Open as Markdown in your editor, or save to path",
        build: Command::Open,
    },
    Spec {
        name: "compact",
        aliases: &[],
        arg: Some(Arg::Focus),
        about: "Summarize older messages, keeping focus",
        build: Command::Compact,
    },
    Spec {
        name: "undo",
        aliases: &[],
        arg: None,
        about: "Put back the files the latest answer changed",
        build: |_| Command::Undo,
    },
    Spec {
        name: "plan",
        aliases: &[],
        arg: None,
        about: "Toggle plan mode: no changes until you approve a plan",
        build: |_| Command::Plan,
    },
    Spec {
        name: "goal",
        aliases: &[],
        arg: Some(Arg::Condition),
        about: "Keep working until condition is met, or clear it",
        build: Command::Goal,
    },
    Spec {
        name: "model",
        aliases: &["m"],
        arg: Some(Arg::Model),
        about: "Switch model",
        build: Command::Model,
    },
    Spec {
        name: "host",
        aliases: &[],
        arg: Some(Arg::Host),
        about: "Show or switch host",
        build: Command::Host,
    },
    Spec {
        name: "think",
        aliases: &[],
        arg: Some(Arg::Thinking),
        about: "Set thinking level",
        build: Command::Think,
    },
    Spec {
        name: "theme",
        aliases: &["t"],
        arg: Some(Arg::Theme),
        about: "Switch highlighting theme",
        build: Command::Theme,
    },
    Spec {
        name: "mcp-login",
        aliases: &[],
        arg: Some(Arg::McpServer),
        about: "Sign in to an MCP server",
        build: Command::McpLogin,
    },
    Spec {
        name: "tools",
        aliases: &[],
        arg: None,
        about: "List tools and permissions",
        build: |_| Command::Tools,
    },
    Spec {
        name: "skills",
        aliases: &[],
        arg: None,
        about: "List skills; /name runs one",
        build: |_| Command::Skills,
    },
    Spec {
        name: "agents",
        aliases: &[],
        arg: None,
        about: "List subagent types",
        build: |_| Command::Agents,
    },
    Spec {
        name: "memories",
        aliases: &["mem"],
        arg: None,
        about: "Manage memories",
        build: |_| Command::Memories,
    },
    Spec {
        name: "projects",
        aliases: &["proj"],
        arg: None,
        about: "Manage projects",
        build: |_| Command::Projects,
    },
    Spec {
        name: "init",
        aliases: &[],
        arg: None,
        about: "Write or update AGENTS.md",
        build: |_| Command::Init,
    },
    Spec {
        name: "paste",
        aliases: &[],
        arg: None,
        about: "Attach the clipboard's image",
        build: |_| Command::Paste,
    },
    Spec {
        name: "clear",
        aliases: &["c"],
        arg: None,
        about: "Clear the screen",
        build: |_| Command::Clear,
    },
    Spec {
        name: "exit",
        aliases: &["quit", "q", "x"],
        arg: None,
        about: "Exit hey",
        build: |_| Command::Exit,
    },
];

/// The commands there are only while an answer is in progress, each in place
/// of one in [`COMMANDS`] with the same name.
pub const ANSWERING: &[Spec] = &[
    Spec {
        name: "pause",
        aliases: &[],
        arg: None,
        about: "Pause the response",
        build: |_| Command::Pause,
    },
    Spec {
        name: "resume",
        aliases: &[],
        arg: Some(Arg::Thread),
        about: "Resume the paused response, or open the conversation named",
        build: |thread| match thread {
            Some(_) => Command::Resume(thread),
            None => Command::Unpause,
        },
    },
    Spec {
        name: "stop",
        aliases: &[],
        arg: None,
        about: "Stop the response",
        build: |_| Command::Stop,
    },
];

/// The commands as `/help` groups them.
pub const GROUPS: &[(&str, &[&str])] = &[
    (
        "Conversation",
        &[
            "new", "threads", "resume", "fork", "edit", "outline", "compact", "undo",
        ],
    ),
    ("Share", &["copy", "copy-all", "open", "paste"]),
    (
        "Agent",
        &[
            "model", "think", "plan", "goal", "tools", "skills", "agents",
        ],
    ),
    (
        "Workspace",
        &["host", "projects", "memories", "init", "mcp-login", "theme"],
    ),
    ("Terminal", &["clear", "help", "exit"]),
];

/// The commands there are now, `answering` saying whether an answer is in
/// progress.
pub fn available(answering: bool) -> impl Iterator<Item = &'static Spec> {
    let now = if answering { ANSWERING } else { &[] };
    let replaced = |spec: &&Spec| !now.iter().any(|other| other.name == spec.name);
    now.iter().chain(COMMANDS.iter().filter(replaced))
}

pub fn find(word: &str, answering: bool) -> Option<&'static Spec> {
    available(answering).find(|spec| {
        std::iter::once(&spec.name)
            .chain(spec.aliases)
            .any(|name| name.eq_ignore_ascii_case(word))
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Empty,
    Message(String),
    Command(Command),
    Invalid(String),
}

/// `line` as typed: a command, or a message, which may start with `/name`
/// to invoke a skill that `is_skill` knows of. Commands win over skills of
/// the same name, which `@skill:name` still invokes. `answering` says whether
/// an answer is in progress.
pub fn parse(line: &str, answering: bool, is_skill: impl Fn(&str) -> bool) -> Input {
    let line = line.trim();
    let Some(rest) = line.strip_prefix('/') else {
        return match line {
            "" => Input::Empty,
            message => Input::Message(message.to_owned()),
        };
    };
    let (word, arg) = match rest.split_once(char::is_whitespace) {
        Some((word, arg)) => (word, Some(arg.trim()).filter(|arg| !arg.is_empty())),
        None => (rest, None),
    };
    match (find(word, answering), arg) {
        (None, _) if word.is_empty() => Input::Command(Command::Help),
        (None, _) if is_skill(word) => Input::Message(line.to_owned()),
        (None, _) if find(word, true).is_some() => Input::Invalid(format!(
            "/{word} is only available while a response is in progress"
        )),
        (None, _) => Input::Invalid(format!("unknown command /{word}")),
        (Some(spec), Some(_)) if spec.arg.is_none() => {
            Input::Invalid(format!("/{} takes no argument", spec.name))
        }
        (Some(spec), arg) => Input::Command((spec.build)(arg.map(str::to_owned))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_every_command_once() {
        let mut grouped: Vec<_> = GROUPS.iter().flat_map(|(_, names)| *names).collect();
        let mut all: Vec<_> = COMMANDS.iter().map(|spec| &spec.name).collect();
        grouped.sort();
        all.sort();
        assert_eq!(grouped, all);
    }

    #[test]
    fn pause_resume_and_stop_act_on_a_response_only_while_there_is_one() {
        let idle = |line| parse(line, false, |_| false);
        let answering = |line| parse(line, true, |_| false);
        for (line, command) in [
            ("/pause", Command::Pause),
            ("/resume", Command::Unpause),
            ("/stop", Command::Stop),
        ] {
            assert_eq!(answering(line), Input::Command(command));
        }
        for line in ["/pause", "/stop"] {
            assert_eq!(
                idle(line),
                Input::Invalid(format!(
                    "{line} is only available while a response is in progress"
                ))
            );
        }
        assert_eq!(idle("/resume"), Input::Command(Command::Resume(None)));
        assert_eq!(
            answering("/resume auth bug"),
            Input::Command(Command::Resume(Some("auth bug".into())))
        );

        let named = |answering, name| {
            available(answering)
                .filter(|spec| spec.name == name)
                .count()
        };
        assert_eq!((named(false, "pause"), named(true, "pause")), (0, 1));
        assert_eq!((named(false, "stop"), named(true, "stop")), (0, 1));
        assert_eq!((named(false, "resume"), named(true, "resume")), (1, 1));
    }

    #[test]
    fn parses_messages_commands_skills_and_mistakes() {
        let parse = |line| parse(line, false, |word| ["deploy", "new"].contains(&word));
        assert_eq!(parse("  "), Input::Empty);
        assert_eq!(parse(" hi there "), Input::Message("hi there".into()));
        assert_eq!(parse("/"), Input::Command(Command::Help));
        assert_eq!(parse("/Q"), Input::Command(Command::Exit));
        assert_eq!(parse("/model"), Input::Command(Command::Model(None)));
        assert_eq!(
            parse("/m  openai/gpt-5.5 "),
            Input::Command(Command::Model(Some("openai/gpt-5.5".into())))
        );
        assert_eq!(
            parse("/new now"),
            Input::Invalid("/new takes no argument".into())
        );
        assert_eq!(
            parse("/resume auth bug"),
            Input::Command(Command::Resume(Some("auth bug".into())))
        );
        assert_eq!(
            parse("/nope"),
            Input::Invalid("unknown command /nope".into())
        );
        assert_eq!(
            parse(" /deploy to staging"),
            Input::Message("/deploy to staging".into())
        );
        assert_eq!(parse("/new"), Input::Command(Command::New), "commands win");
        assert_eq!(parse("/init"), Input::Command(Command::Init));
        assert_eq!(
            parse("/mcp-login workos"),
            Input::Command(Command::McpLogin(Some("workos".into())))
        );
        assert_eq!(parse("/undo"), Input::Command(Command::Undo));
        assert_eq!(parse("/plan"), Input::Command(Command::Plan));
        assert_eq!(
            parse("/goal  all tests pass "),
            Input::Command(Command::Goal(Some("all tests pass".into())))
        );
        assert_eq!(parse("/goal"), Input::Command(Command::Goal(None)));
        assert_eq!(parse("/view"), Input::Command(Command::View(None)));
        assert_eq!(parse("/outline"), Input::Command(Command::View(None)));
        assert_eq!(parse("/o"), Input::Command(Command::View(None)));
        assert_eq!(
            parse("/v a1b2c3"),
            Input::Command(Command::View(Some("a1b2c3".into())))
        );
        assert_eq!(
            parse("/history"),
            Input::Invalid("unknown command /history".into())
        );
        assert_eq!(
            parse("/compact the parser work"),
            Input::Command(Command::Compact(Some("the parser work".into())))
        );
    }
}
