/* -------------------------------------------------------------------------- */
/*                                  main.rs                                   */
/* -------------------------------------------------------------------------- */

mod acp;
mod agent;
mod backend;
mod browser;
mod budget;
mod checkpoint;
mod client;
mod clipboard;
mod clipboard_tool;
mod closest;
mod compaction;
mod config;
mod control;
mod copilot;
mod desktop_notification;
mod edit_many;
mod file_tools;
mod focus;
mod fsio;
mod gate;
mod goal;
mod headless;
mod hooks;
mod host;
mod input;
mod instructions;
mod lenient;
#[cfg(any(unix, windows))]
mod local_worker;
mod log;
mod machine_runner;
mod mcp;
mod media;
mod memory;
mod mention;
mod mirror;
mod models;
mod move_many;
mod naming;
mod notes;
mod notify;
mod notify_tool;
mod pdf;
mod pdf_media;
mod permissions;
mod preamble;
mod processes;
mod program_status;
mod progress_guard;
mod project_sync;
mod projects;
mod projects_tool;
mod protocol;
mod push;
mod read_many;
mod recovery;
mod render;
mod repl;
mod request_context;
mod results;
mod retry;
mod route;
mod server;
mod sessions;
mod sh;
mod shell_guard;
mod skills;
mod steer;
mod stock;
mod subagents;
mod sync;
mod table;
mod terminal;
mod token;
mod toolbox;
mod tools;
mod transcript;
mod turn;
mod ui;
mod wake;
mod web;
mod workbench;
mod workos_auth;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use yansi::Paint;

use backend::Backend;
use client::Client;
use config::Config;
use host::Host;
use preamble::Hosting;
use protocol::Machine;
use repl::Repl;
use sessions::SessionId;
use workbench::Workbench;

/// A minimal command-line agent.
#[derive(Parser, Debug)]
#[command(version)]
struct Args {
    /// Run a machine runner with this local enrollment file
    #[arg(long, value_name = "FILE", exclusive = true)]
    machine_runner: Option<PathBuf>,

    /// Enable machine runners on a served host using this enrollment registry
    #[arg(long, value_name = "FILE", requires = "serve")]
    runner_registry: Option<PathBuf>,

    /// Read the system prompt from this file
    #[arg(long, short)]
    prompt_path: Option<PathBuf>,

    /// Use this model, as `vendor/model`, instead of the configured one
    #[arg(long, short)]
    model: Option<String>,

    /// Thinking level: off, minimal, low, medium, high, xhigh or max
    #[arg(long, short)]
    think: Option<config::Thinking>,

    /// Read this config file instead of the default one
    #[arg(long)]
    config: Option<PathBuf>,

    /// Load the config, report whether it is valid, and exit
    #[arg(long, conflicts_with_all = ["resume", "threads", "memories", "interactive", "remote", "local", "serve", "login", "print", "json", "yes", "plan", "message"])]
    check_config: bool,

    /// Continue the most recent conversation that is not archived
    #[arg(long, short)]
    resume: bool,

    /// List conversations and what they are doing, to open, archive,
    /// delete or fork them
    #[arg(long, short = 'l', conflicts_with_all = ["resume", "interactive", "message"])]
    threads: bool,

    /// List what hey remembers, to write, edit or forget memories
    #[arg(long, conflicts_with_all = ["resume", "threads", "interactive", "message"])]
    memories: bool,

    /// Stay in the REPL after answering MESSAGE, as `interactive` configures
    #[arg(long, short)]
    interactive: bool,

    /// Start in plan mode: only tools that change nothing run, until you
    /// approve the agent's plan
    #[arg(long)]
    plan: bool,

    /// Run the agent on NAME from `[remotes]`, which keeps the conversations
    #[arg(long, value_name = "NAME")]
    remote: Option<String>,

    /// Run the agent here, even when `remote` is configured
    #[arg(long, conflicts_with = "remote")]
    local: bool,

    /// Submit MESSAGE (or stdin), print the thread ID and exit without following it
    #[arg(long, conflicts_with_all = ["threads", "memories", "interactive", "serve", "login", "print", "json", "yes", "acp", "check_config"])]
    background: bool,

    /// With --background, don't alert the phone when the answer ends, as when a
    /// script sends its own alert; a question still alerts
    #[arg(long, requires = "background")]
    no_alert: bool,

    /// Stop the local background worker; its work can resume the next time hey runs
    #[arg(long, conflicts_with_all = ["prompt_path", "model", "think", "resume", "threads", "memories", "interactive", "remote", "serve", "login", "print", "json", "yes", "plan", "message", "acp", "check_config", "background"])]
    stop_local: bool,

    #[arg(long, hide = true, conflicts_with_all = ["serve", "stop_local", "background", "message"])]
    local_worker: bool,

    /// Host the agent for remote clients, as `[server]` configures
    #[arg(
        long,
        conflicts_with_all = ["prompt_path", "model", "think", "resume", "threads", "memories", "interactive", "remote", "local", "plan", "message"],
    )]
    serve: bool,

    /// Sign in to a vendor whose models need it, on this machine
    #[arg(
        long,
        value_name = "VENDOR",
        conflicts_with_all = ["prompt_path", "model", "think", "resume", "threads", "memories", "interactive", "remote", "local", "serve", "plan", "message"],
    )]
    login: Option<Login>,

    /// Sign in to an OAuth MCP server on this machine
    #[arg(long, value_name = "SERVER", conflicts_with_all = ["mcp_logout", "login", "serve", "remote", "machine_runner", "local_worker", "stop_local", "check_config", "interactive", "message", "resume", "threads", "memories", "print", "json", "yes", "plan", "acp", "background"])]
    mcp_login: Option<String>,

    /// Remove locally stored OAuth credentials for an MCP server
    #[arg(long, value_name = "SERVER", conflicts_with_all = ["login", "serve", "remote", "machine_runner", "local_worker", "stop_local", "check_config", "interactive", "message", "resume", "threads", "memories", "print", "json", "yes", "plan", "acp", "background"])]
    mcp_logout: Option<String>,

    /// Bind the OAuth loopback callback to a specific port (for SSH forwarding)
    #[arg(long, requires = "mcp_login", value_name = "PORT")]
    mcp_callback_port: Option<u16>,

    /// Answer MESSAGE (or stdin) without the terminal: print only the
    /// final reply, and decline tool calls that would ask
    #[arg(long, short = 'P', conflicts_with_all = ["threads", "memories", "interactive", "serve", "login"])]
    print: bool,

    /// With --print, write every event of the run as a line of JSON
    #[arg(long, conflicts_with_all = ["threads", "memories", "interactive", "serve", "login"])]
    json: bool,

    /// With --print, allow every tool call that would ask
    #[arg(long, short = 'y', conflicts_with_all = ["threads", "memories", "interactive", "serve", "login"])]
    yes: bool,

    /// Speak the Agent Client Protocol on stdin and stdout, to be an
    /// external agent in an editor such as Zed
    #[arg(
        long,
        conflicts_with_all = ["resume", "threads", "memories", "interactive", "serve", "login", "print", "json", "yes", "plan", "message", "check_config"],
    )]
    acp: bool,

    /// Message to send; without one, hey starts a REPL
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    message: Vec<String>,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum Login {
    /// GitHub Copilot, with a device code
    Copilot,
}

#[tokio::main]
async fn main() -> ExitCode {
    let ran = run(Args::parse()).await;
    // Background processes the agent started end with hey.
    processes::kill_all();
    match ran {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{} {error:#}", "Error:".red());
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<ExitCode> {
    anyhow::ensure!(
        args.runner_registry.is_none() || args.serve,
        "--runner-registry requires --serve"
    );
    if let Some(path) = &args.machine_runner {
        #[cfg(any(unix, windows))]
        {
            let _ = tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .try_init();
            tokio::select! {
                ran = machine_runner::client::run(path) => ran?,
                stopped = shutdown() => stopped?,
            }
            return Ok(ExitCode::SUCCESS);
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            anyhow::bail!("machine runners require macOS, Linux, or Windows");
        }
    }
    if args.print || args.json || args.acp || args.background {
        render::screen::to_stderr();
    }
    let config = Config::load(args.config.as_deref())?;
    if let Some(name) = args.mcp_login.as_deref() {
        mcp::oauth::login(&config, name, args.mcp_callback_port).await?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(name) = args.mcp_logout.as_deref() {
        mcp::oauth::logout(&config, name).await?;
        return Ok(ExitCode::SUCCESS);
    }
    if args.check_config {
        match &config.file {
            Some(file) if file.exists() => println!("config OK: {}", file.display()),
            _ => println!("config OK: defaults"),
        }
        return Ok(ExitCode::SUCCESS);
    }
    render::configure(&config.display);
    input::configure(&config.editor);
    let _logging = log::init(&config.log)
        .inspect_err(|error| render::notice(&format!("not logging: {error:#}")))
        .ok();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        serve = args.serve,
        "hey started"
    );
    // Recorded here, while the log is open: it closes as this returns.
    dispatch(args, config)
        .await
        .inspect_err(|error| tracing::error!(error = format!("{error:#}"), "hey failed"))
}

/// Resolves on Ctrl+C, or on Unix also on the SIGTERM service managers send.
async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

async fn dispatch(args: Args, config: Config) -> Result<ExitCode> {
    if args.local_worker || args.stop_local {
        #[cfg(any(unix, windows))]
        {
            if args.stop_local {
                local_worker::stop(&config).await?;
            } else {
                local_worker::run(&config).await?;
            }
            return Ok(ExitCode::SUCCESS);
        }
        #[cfg(not(any(unix, windows)))]
        anyhow::bail!("the local background worker is not supported on this platform");
    }
    if let Some(login) = args.login {
        match login {
            Login::Copilot => copilot::login().await?,
        }
        return Ok(ExitCode::SUCCESS);
    }
    if args.serve {
        if let Some(path) = &args.runner_registry {
            machine_runner::configure(path, &token::host(&config.server.token)?)?;
        }
        #[cfg(any(unix, windows))]
        let _lock = local_worker::lock_host(&config)?;
        let hosting = Hosting::Served {
            listen: config.server.listen,
        };
        let host = Arc::new(Host::new(&config, hosting).await?);
        host.start_maintenance(config.sessions.auto_retention);
        // Conversations the last restart cut off go on by themselves.
        tokio::spawn({
            let host = host.clone();
            async move { host.resume_interrupted().await }
        });
        tokio::select! {
            served = server::serve(host.clone(), &config.server) => served?,
            stopped = shutdown() => stopped?,
        }
        // A restart must not lose the turns in progress.
        host.wind_down(std::time::Duration::from_secs(20)).await;
        return Ok(ExitCode::SUCCESS);
    }

    let system_prompt = match &args.prompt_path {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("cannot read system prompt {}", path.display()))?,
        ),
        None => None,
    };
    protocol::Surface::set(if args.acp {
        protocol::Surface::Acp
    } else if args.background {
        protocol::Surface::Background
    } else if args.json {
        protocol::Surface::Json
    } else if args.print {
        protocol::Surface::Print
    } else if !args.message.is_empty() && !(args.interactive || config.interactive) {
        protocol::Surface::Once
    } else {
        protocol::Surface::Repl
    });
    let remote = match args.local {
        true => None,
        // A configured remote that is this machine, in a file shared with
        // its clients, is the host itself: run here.
        false => args.remote.as_deref().or(config
            .remote
            .as_deref()
            .filter(|name| *name != toolbox::machine_name())),
    };
    let backend = connect(remote, &config, args.config.as_deref()).await?;
    if args.memories {
        browser::memories::browse(&backend).await?;
        return Ok(ExitCode::SUCCESS);
    }
    let defaults = backend.defaults().await?;
    let model = backend
        .model(args.model.as_deref().unwrap_or(&defaults.model))
        .await?;
    let thinking = args.think.or(defaults.thinking);
    if args.acp {
        let served = acp::serve(backend.clone(), model.reference, thinking, system_prompt).await;
        backend.settle().await;
        served?;
        return Ok(ExitCode::SUCCESS);
    }
    let message = (!args.message.is_empty()).then(|| args.message.join(" "));
    if args.print || args.json || args.background {
        if args.background && !backend.keeps_running() {
            anyhow::bail!("--background needs a local worker or a configured remote");
        }
        let prompt = match message {
            Some(prompt) => prompt,
            None => std::io::read_to_string(std::io::stdin())
                .context("cannot read the message from stdin")?,
        };
        if prompt.trim().is_empty() {
            anyhow::bail!(
                "{} needs a message, as arguments or on stdin",
                if args.background {
                    "--background"
                } else {
                    "--print"
                }
            );
        }
        let thread = if args.resume {
            latest(&backend).await?
        } else if args.background {
            SessionId::background()
        } else {
            SessionId::new()
        };
        let mut request = turn::request(
            String::new(),
            protocol::RunOptions {
                model: model.reference,
                thinking,
                system_prompt,
            },
        );
        request.attachments = headless::attachments(&prompt);
        request.prompt = prompt;
        request.no_alert = args.no_alert;
        if args.background {
            if args.plan {
                backend.set_plan(&thread, true).await?;
            }
            // Start acknowledges only once the host owns the run. Dropping
            // its stream does not cancel it or grant any tool approvals.
            drop(backend.start(&thread, request).await?);
            println!("{}", thread.as_str());
            return Ok(ExitCode::SUCCESS);
        }
        let options = headless::Options {
            json: args.json,
            yes: args.yes,
        };
        let ran = headless::run(&backend, &thread, request, options).await;
        backend.settle().await;
        ran?;
        return Ok(ExitCode::SUCCESS);
    }
    let launch = match message {
        Some(prompt) if !(args.interactive || config.interactive) => Launch::Once(prompt),
        first => Launch::Repl(first),
    };
    let style = render::Style::from(&config.display);
    focus::follow(backend.clone());
    // A message edited in the viewer of `--threads`, to send in the REPL.
    let mut draft = None;
    let thread = match (args.threads, args.resume) {
        (true, _) => {
            let browsed =
                browser::threads::browse(&backend, None, &style, config.editor.outline_edit)
                    .await?;
            draft = browsed.draft;
            match browsed.open {
                Some(thread) => thread,
                None => {
                    focus::leave(&backend).await;
                    return Ok(ExitCode::SUCCESS);
                }
            }
        }
        (false, true) => latest(&backend).await?,
        (false, false) => match launch {
            Launch::Once(_) => terminal::thread(),
            Launch::Repl(_) => SessionId::new(),
        },
    };

    match launch {
        Launch::Once(prompt) => {
            if args.plan {
                backend.set_plan(&thread, true).await?;
            }
            let request = turn::request(
                prompt,
                protocol::RunOptions {
                    model: model.reference,
                    thinking,
                    system_prompt,
                },
            );
            focus::show(Some(thread.clone()));
            let turn = turn::run(&backend, &thread, request, &style).await;
            focus::leave(&backend).await;
            backend.settle().await;
            Ok(match turn.outcome {
                turn::Outcome::Answered => ExitCode::SUCCESS,
                turn::Outcome::Interrupted | turn::Outcome::Failed => ExitCode::FAILURE,
            })
        }
        Launch::Repl(first) => {
            let repl = Repl::new(repl::Setup {
                backend,
                thread,
                model,
                thinking,
                system_prompt,
                style,
                greetings: config.greetings,
                welcome_message: config.welcome_message,
                config_file: config.file,
                editor: config.editor,
                colors: config.display.colors,
                plan: args.plan,
                config_path: args.config.clone(),
                draft,
            })
            .await;
            repl.run(first).await?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// What hey was launched to do with the conversation.
enum Launch {
    /// Answer a message given on the command line, then exit.
    Once(String),
    /// Start the REPL, sending a message given on the command line first.
    Repl(Option<String>),
}

/// The newest conversation that is not archived, else a new one.
async fn latest(backend: &Backend) -> Result<SessionId> {
    let latest = backend
        .threads()
        .await?
        .into_iter()
        .find(|thread| !thread.archived)
        .map(|thread| thread.summary.id);
    Ok(latest.unwrap_or_else(|| {
        render::notice("no saved conversation; starting a new one");
        SessionId::new()
    }))
}

/// The remote that `--remote` or the config names, unless `--local`;
/// otherwise the host on this machine.
async fn connect(
    remote: Option<&str>,
    config: &Config,
    config_path: Option<&std::path::Path>,
) -> Result<Backend> {
    match remote {
        Some(name) => {
            let remote = config
                .remotes
                .get(name)
                .with_context(|| format!("no remote `{name}` in `[remotes]`"))?;
            let workbench = Workbench::new(config)?;
            let machine = Machine::here(config.file.as_deref());
            let client = Client::connect(name, remote, machine, workbench.lent()).await?;
            client.spawn_project_sync();
            if !config.sync.paths.is_empty() {
                let entries = sync::entries(&config.sync.paths)?;
                sync::spawn(client.clone(), entries, config.sync.interval());
            }
            Ok(Backend::Connected(client, Some(Arc::new(workbench))))
        }
        #[cfg(any(unix, windows))]
        None => Ok(Backend::Connected(
            local_worker::connect(config, config_path).await?,
            None,
        )),
        #[cfg(not(any(unix, windows)))]
        None => {
            let _ = config_path;
            let host = Arc::new(Host::new(config, Hosting::Local).await?);
            host.start_maintenance(config.sessions.auto_retention);
            Ok(Backend::Local(host))
        }
    }
}
