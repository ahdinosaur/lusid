//! The `lusid` CLI. See the crate README for the subcommand surface.
//!
//! Architecture: the CLI doesn't run the apply pipeline in-process. It
//! spawns [`lusid-apply`](lusid_apply) (locally, in a dev VM, or over SSH
//! to a remote machine) and pipes its stdout JSON into the [`tui`] module
//! to render a live pipeline view. stderr is buffered into a separate pane.
//!
//! Stdout is the terminal UI's, or under `--json` the worker's stream and
//! nothing else. Every other line of an apply or a parse goes to stderr:
//! the plain digest, the worker's stderr, and this crate's own log.
//!
//! `lusid mcp` serves a project to an agent over the Model Context
//! Protocol, see [`mcp`]. A tool of it that runs a worker reads the
//! worker's events itself, through [`Renderer::Events`].

mod config;
mod embedded;
mod mcp;
#[cfg(test)]
mod test_stream;
mod tui;
mod worker;

use std::{
    borrow::Cow,
    env,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use clap::{Args, Parser, Subcommand};
use comfy_table::Table;
use lusid_apply_stdio::AppUpdate;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::{Context, ContextError};
use lusid_machine::Remote;
use lusid_secrets::cli::{CliEnv as SecretsCliEnv, CliError as SecretsCliError, SecretsCommand};
use lusid_secrets::{
    RecipientsError, ReencryptForTargetError, reencrypt_for_declared_machine, reencrypt_for_target,
};
use lusid_ssh::{
    HostKeyVerification, Ssh, SshConnectOptions, SshConnectRetry, SshError, SshKeypairError,
    SshVolume, load_private_key,
};
use lusid_system::Arch;
use lusid_vm::{Vm, VmError, VmOptions};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

pub use crate::config::DEFAULT_LOG;
use crate::config::{Config, ConfigError, ListedMachine, ListedRemote, MachineConfig};
use crate::embedded::EmbeddedError;
use crate::mcp::McpError;
use crate::tui::{TuiError, collect, is_tty_stdout, pass_through, plain, tui};
use crate::worker::WorkerFailure;

/// Parsed CLI. The `lusid-apply` worker is baked into this binary at build
/// time for each supported target arch (see [`crate::embedded`] /
/// [`build.rs`](../../build.rs)) - there is no runtime override.
#[derive(Parser, Debug)]
#[command(name = "lusid", version, about = "Lusid CLI")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Cmd,

    #[arg(long = "config", env = "LUSID_CONFIG", global = true)]
    pub config_path: Option<PathBuf>,

    #[arg(long = "log", env = "LUSID_LOG", global = true)]
    pub log: Option<String>,

    /// Override `<root>/secrets` as the secrets directory (location of
    /// `lusid-secrets.toml` and `*.age` ciphertexts).
    #[arg(long = "secrets-dir", env = "LUSID_SECRETS_DIR", global = true)]
    pub secrets_dir: Option<PathBuf>,

    /// Path to an SSH private key for decrypting project secrets. Defaults
    /// to `~/.ssh/id_ed25519` when that file exists. Required by `local
    /// apply`, `secrets cat`, `secrets edit`, and `secrets rekey`; ignored
    /// by `secrets ls` and `secrets check`.
    #[arg(long = "identity", env = "LUSID_IDENTITY", global = true)]
    pub identity: Option<PathBuf>,

    /// Skip the ratatui TUI even when stdout is a terminal. Emits a line-
    /// buffered digest to stderr instead. Always implied when stdout is not
    /// a terminal (CI, pipes, redirects). An `apply` or a `parse` under
    /// `--json` does neither.
    #[arg(long = "no-tui", env = "LUSID_NO_TUI", global = true)]
    pub no_tui: bool,
}

/// How a command that runs a worker writes what the worker reports. Each
/// `apply` and `parse` takes it. `machines list` has a `--json` of its own,
/// and no other command takes one, so `--json` is refused where it would do
/// nothing.
#[derive(Args, Debug, Clone, Copy)]
pub struct OutputArgs {
    /// Write the worker's event stream on stdout, one JSON object per line,
    /// and nothing else there. Draws no TUI and prints no digest. Logs go
    /// to stderr. An apply needs --yes with it.
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    #[doc = " Manage machine definitions"]
    Machines {
        #[command(subcommand)]
        command: MachinesCmd,
    },
    #[doc = " Manage local machine"]
    Local {
        #[command(subcommand)]
        command: LocalCmd,
    },
    #[doc = " Manage remote machines"]
    Remote {
        #[command(subcommand)]
        command: RemoteCmd,
    },
    #[doc = " Develop using virtual machines"]
    Dev {
        #[command(subcommand)]
        command: DevCmd,
    },
    #[doc = " Manage age-encrypted project secrets"]
    Secrets {
        #[command(subcommand)]
        command: SecretsCommand,
    },
    /// Serve the project to an agent over the Model Context Protocol, on
    /// stdin and stdout. Its tools change nothing a plan manages.
    Mcp,
}

#[derive(Subcommand, Debug)]
pub enum MachinesCmd {
    #[doc = " List machines from lusid.toml"]
    List {
        /// Print the machines as one JSON array on stdout, and nothing else
        /// there.
        #[arg(long = "json")]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum LocalCmd {
    Apply {
        /// Skip the per-epoch confirm prompt; auto-accept every epoch.
        /// Required in non-TTY environments (CI, pipes, --no-tui) since the
        /// prompt has nowhere to display.
        #[arg(long = "yes", short = 'y')]
        yes: bool,
        #[command(flatten)]
        output: OutputArgs,
    },
    #[doc = " Parse + validate the plan without probing or mutating state"]
    Parse {
        #[command(flatten)]
        output: OutputArgs,
    },
}

#[derive(Subcommand, Debug)]
pub enum RemoteCmd {
    Apply {
        #[doc = " Machine identifier"]
        #[arg(long = "machine")]
        machine_id: String,
        /// Skip the per-epoch confirm prompt; auto-accept every epoch.
        /// Required in non-TTY environments (CI, pipes, --no-tui) since the
        /// prompt has nowhere to display.
        #[arg(long = "yes", short = 'y')]
        yes: bool,
        #[command(flatten)]
        output: OutputArgs,
    },
    #[doc = " Parse + validate the plan on the target without probing or mutating state"]
    Parse {
        #[doc = " Machine identifier"]
        #[arg(long = "machine")]
        machine_id: String,
        #[command(flatten)]
        output: OutputArgs,
    },
    Ssh {
        #[arg(long = "machine")]
        machine_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum DevCmd {
    Apply {
        #[doc = " Machine identifier"]
        #[arg(long = "machine")]
        machine_id: String,
        /// Skip the per-epoch confirm prompt; auto-accept every epoch.
        /// Required in non-TTY environments (CI, pipes, --no-tui) since the
        /// prompt has nowhere to display.
        #[arg(long = "yes", short = 'y')]
        yes: bool,
        #[command(flatten)]
        output: OutputArgs,
    },
    #[doc = " Parse + validate the plan in the dev VM without probing or mutating state"]
    Parse {
        #[doc = " Machine identifier"]
        #[arg(long = "machine")]
        machine_id: String,
        #[command(flatten)]
        output: OutputArgs,
    },
    Ssh {
        #[arg(long = "machine")]
        machine_id: String,
    },
}

#[derive(Error, Debug)]
pub enum AppError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    Vm(#[from] VmError),

    #[error(transparent)]
    Ssh(#[from] SshError),

    #[error("failed to convert params toml to json: {0}")]
    ParamsTomlToJson(#[from] serde_json::Error),

    #[error(transparent)]
    Tui(#[from] TuiError),

    #[error(transparent)]
    Secrets(#[from] SecretsCliError),

    #[error("failed to re-encrypt secrets for target: {0}")]
    ReencryptSecrets(#[from] ReencryptForTargetError),

    #[error("failed to serialize VM SSH keypair: {0}")]
    SshKeypair(#[from] SshKeypairError),

    #[error(transparent)]
    Embedded(#[from] EmbeddedError),

    /// `dev apply` or `dev ssh` could not find lusid's own directories on
    /// this machine, where a VM is kept, or could not make its HTTP client.
    #[error("failed to set up lusid's directories and HTTP client for the dev VM: {0}")]
    DevContext(#[source] ContextError),

    /// `lusid mcp` ended, and not by its client closing stdin.
    #[error("failed to serve MCP: {0}")]
    Mcp(#[source] McpError),

    #[error("failed to read output from remote SSH command: {0}")]
    ReadSshOutput(#[source] tokio::io::Error),

    #[error(
        "machine {machine_id:?} is not configured for remote management - \
         add a [machines.{machine_id}] `remote = {{ host = \"...\" }}` block"
    )]
    NoRemoteConfig { machine_id: String },

    #[error("HOME env var is unset and no `ssh_key` configured for remote machine")]
    HomeUnset,

    #[error("failed to ensure SSH config directory exists at {}: {source}", path.display())]
    EnsureSshDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "cannot expand leading `~` in {path}: only `~` and `~/...` are supported \
         (no `~user` syntax)",
        path = path.display()
    )]
    UnsupportedTildePath { path: PathBuf },

    #[error(
        "invalid `remote.user`: {user:?} (must be 1..=32 ASCII alphanumeric/underscore/dash; \
         first character must be alphanumeric or underscore, not a dash)"
    )]
    InvalidSshUser { user: String },

    #[error(
        "failed to load operator SSH private key from {}: {source}",
        path.display()
    )]
    LoadOperatorKey {
        path: PathBuf,
        #[source]
        source: SshKeypairError,
    },

    #[error(
        "operator SSH private key at {} is passphrase-protected, which is \
         not supported; decrypt with `ssh-keygen -p -f <path>` or use an \
         unencrypted key",
        path.display()
    )]
    LoadOperatorKeyEncrypted { path: PathBuf },

    #[error("failed to bootstrap /var/lib/lusid on target (sudo -n exit {exit:?}): {stderr}")]
    BootstrapRemoteDir { exit: Option<u32>, stderr: String },

    #[error("failed to install lusid-apply on target (sudo -n exit {exit:?}): {stderr}")]
    InstallApplyBinary { exit: Option<u32>, stderr: String },

    /// `machines list --json` could not encode the machines, as when a
    /// plan path is not valid UTF-8, which JSON cannot hold.
    #[error("failed to encode the machines as JSON: {0}")]
    MachinesJson(#[source] serde_json::Error),

    /// A line could not be written to stdout, as when its reader has gone.
    #[error("failed to write to stdout: {0}")]
    WriteStdout(#[source] std::io::Error),

    #[error(
        "interactive confirmation requires a TTY; pass --yes / -y to auto-accept \
         every epoch, or run from a terminal without --no-tui or --json"
    )]
    NeedsYesForNonTty,
}

impl AppError {
    /// The code `lusid` exits with for this error: a worker's failure gives
    /// `WorkerFailure::exit_code`, and every other error gives 1.
    pub fn exit_code(&self) -> i32 {
        match self {
            AppError::Tui(TuiError::Worker(failure)) => failure.exit_code(),
            _ => 1,
        }
    }
}

/// Resolve the config path (CLI flag → `LUSID_CONFIG` env → CWD → `.`) and
/// load `lusid.toml` from it.
pub async fn get_config(cli: &Cli) -> Result<Config, AppError> {
    let config_path = cli
        .config_path
        .clone()
        .or_else(|| env::var("LUSID_CONFIG").ok().map(PathBuf::from))
        .or_else(|| env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let config = Config::load(&config_path, cli).await?;
    Ok(config)
}

/// What `lusid` does with a worker's stream, picked once per command at
/// dispatch.
#[derive(Debug)]
enum Renderer<'events, Out> {
    /// Draw the terminal UI on stdout.
    Tui,

    /// Print a digest on stderr, a line per event.
    Plain,

    /// Pass the stream on as it is to `Out`: stdout, or a test's stand-in
    /// for it.
    Json(Out),

    /// Hand each event to a caller that reads the run itself, as an MCP
    /// tool does, and say no to an epoch that asks to be applied. Nothing
    /// goes to stdout, so `Out` is only a placeholder.
    Events(&'events mut Vec<AppUpdate>),
}

impl Renderer<'static, tokio::io::Stdout> {
    /// `--json` asks for the stream itself, whatever stdout is. Without it
    /// the TUI is drawn only when the operator did not opt out and stdout
    /// is a real terminal, so that a pipe never gets ratatui's escape
    /// sequences.
    fn pick(json: bool, no_tui: bool, stdout_is_tty: bool) -> Self {
        if json {
            Renderer::Json(tokio::io::stdout())
        } else if !no_tui && stdout_is_tty {
            Renderer::Tui
        } else {
            Renderer::Plain
        }
    }
}

impl<Out> Renderer<'_, Out> {
    fn is_tui(&self) -> bool {
        matches!(self, Renderer::Tui)
    }
}

/// Dispatch on the parsed subcommand.
pub async fn run(cli: Cli, config: Config) -> Result<(), AppError> {
    let secrets_dir = resolve_secrets_dir(&cli, &config);
    let identity_path = resolve_identity_path(cli.identity.as_deref());
    let no_tui = cli.no_tui;
    let pick = |output: OutputArgs| Renderer::pick(output.json, no_tui, is_tty_stdout());
    match cli.command {
        Cmd::Machines { command } => match command {
            MachinesCmd::List { json } => cmd_machines_list(config, json).await,
        },
        Cmd::Local { command } => match command {
            LocalCmd::Apply { yes, output } => {
                let renderer = pick(output);
                require_yes_when_non_tui(renderer.is_tui(), yes)?;
                let machine = config.local_machine()?;
                cmd_local_apply(
                    config,
                    machine,
                    secrets_dir,
                    identity_path,
                    false,
                    renderer,
                    yes,
                )
                .await
            }
            LocalCmd::Parse { output } => {
                let machine = config.local_machine()?;
                cmd_local_apply(
                    config,
                    machine,
                    secrets_dir,
                    identity_path,
                    true,
                    pick(output),
                    true,
                )
                .await
            }
        },
        Cmd::Remote { command } => match command {
            RemoteCmd::Apply {
                machine_id,
                yes,
                output,
            } => {
                let renderer = pick(output);
                require_yes_when_non_tui(renderer.is_tui(), yes)?;
                cmd_remote_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    false,
                    renderer,
                    yes,
                )
                .await
            }
            RemoteCmd::Parse { machine_id, output } => {
                cmd_remote_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    true,
                    pick(output),
                    true,
                )
                .await
            }
            RemoteCmd::Ssh { machine_id } => cmd_remote_ssh(config, machine_id).await,
        },
        Cmd::Dev { command } => match command {
            DevCmd::Apply {
                machine_id,
                yes,
                output,
            } => {
                let renderer = pick(output);
                require_yes_when_non_tui(renderer.is_tui(), yes)?;
                cmd_dev_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    false,
                    renderer,
                    yes,
                )
                .await
            }
            DevCmd::Parse { machine_id, output } => {
                cmd_dev_apply(
                    config,
                    machine_id,
                    secrets_dir,
                    identity_path,
                    true,
                    pick(output),
                    true,
                )
                .await
            }
            DevCmd::Ssh { machine_id } => cmd_dev_ssh(config, machine_id).await,
        },
        Cmd::Secrets { command } => cmd_secrets(command, secrets_dir, identity_path).await,
        Cmd::Mcp => mcp::serve(config, secrets_dir, identity_path)
            .await
            .map_err(AppError::Mcp),
    }
}

/// CLI flag wins over `<root>/secrets` default. No `lusid.toml` field for
/// this yet - add one only once a real project needs to override.
fn resolve_secrets_dir(cli: &Cli, config: &Config) -> PathBuf {
    cli.secrets_dir
        .clone()
        .unwrap_or_else(|| config.root().join("secrets"))
}

/// Pick the SSH private key used to decrypt project secrets.
///
/// Order: explicit `--identity` / `LUSID_IDENTITY` wins; otherwise we fall
/// back to `~/.ssh/id_ed25519` if it exists on disk. `None` means "no
/// identity supplied" - `Secrets::load` then returns an empty bundle, and
/// plans that reference `@resource/secret` fail at apply time with a clear
/// missing-secret error.
///
/// The auto-selection is logged so the operator sees which key was picked
/// when no flag was passed; without that, a CI runner with an unrelated
/// ed25519 key would silently fail later with "no alias for identity".
fn resolve_identity_path(explicit: Option<&Path>) -> Option<PathBuf> {
    let home = env::var_os("HOME").filter(|h| !h.is_empty());
    let resolved = resolve_identity_path_with_home(explicit, home.as_deref(), |p| {
        std::fs::metadata(p).is_ok()
    });
    if explicit.is_none()
        && let Some(path) = &resolved
    {
        tracing::info!(
            path = %path.display(),
            "auto-selected SSH identity for secrets decryption",
        );
    }
    resolved
}

/// Pure helper for [`resolve_identity_path`]: `home` and the existence probe
/// are injected so the resolution is testable without touching the
/// environment or filesystem.
fn resolve_identity_path_with_home(
    explicit: Option<&Path>,
    home: Option<&std::ffi::OsStr>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let home = home?;
    let candidate = PathBuf::from(home).join(".ssh/id_ed25519");
    exists(&candidate).then_some(candidate)
}

/// Refuse to start an apply that would block on a per-epoch confirm we
/// cannot display: plain-log mode, `--json` and CI pipes have no
/// interactive prompt. The operator must either run in a real terminal or
/// pass `--yes` to auto-accept. Parse mode never prompts, so it never calls
/// this.
fn require_yes_when_non_tui(use_tui: bool, yes: bool) -> Result<(), AppError> {
    if !use_tui && !yes {
        Err(AppError::NeedsYesForNonTty)
    } else {
        Ok(())
    }
}

async fn cmd_machines_list(config: Config, json: bool) -> Result<(), AppError> {
    let machines = config.machines_list();
    let out = if json {
        serde_json::to_string(&machines).map_err(AppError::MachinesJson)?
    } else {
        machines_table(&machines).to_string()
    };
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.write_all(b"\n"))
        .and_then(|()| stdout.flush())
        .map_err(AppError::WriteStdout)
}

/// The machines as a table for a person to read, a row each.
fn machines_table(machines: &[ListedMachine]) -> Table {
    let mut table = Table::new();
    table
        .load_preset(comfy_table::presets::UTF8_FULL)
        .apply_modifier(comfy_table::modifiers::UTF8_ROUND_CORNERS)
        .set_content_arrangement(comfy_table::ContentArrangement::Dynamic)
        .set_header(vec!["id", "plan", "hostname", "arch", "os", "remote"]);
    for machine in machines {
        let ListedMachine {
            id,
            plan,
            hostname,
            arch,
            os,
            remote,
        } = machine;
        let remote = match remote {
            Some(ListedRemote { user, host, port }) => format!("{user}@{host}:{port}"),
            None => "-".to_owned(),
        };
        table.add_row(vec![
            id.clone(),
            plan.to_string_lossy().into_owned(),
            hostname.to_string(),
            arch.to_string(),
            os.to_string(),
            remote,
        ]);
    }
    table
}

async fn cmd_secrets(
    command: SecretsCommand,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
) -> Result<(), AppError> {
    let env = SecretsCliEnv {
        secrets_dir,
        identity_path,
    };
    lusid_secrets::cli::run(command, env).await?;
    Ok(())
}

/// `local apply` and `local parse`: run the worker on this machine, over
/// the plan of `machine`, which the caller has found to be this machine.
async fn cmd_local_apply<Out>(
    config: Config,
    machine: MachineConfig,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    parse_only: bool,
    renderer: Renderer<'_, Out>,
    yes: bool,
) -> Result<(), AppError>
where
    Out: AsyncWrite + Unpin,
{
    let MachineConfig { plan, params, .. } = machine;

    let apply_bin = embedded::resolve_or_extract_for_arch(Arch::get()).await?;

    let mut command = Command::new(&apply_bin);
    command
        .args(["--root", &config.root().to_string_lossy()])
        .args(["--plan", &plan.to_string_lossy()])
        .args(["--log", &config.log])
        .args(["--secrets-dir", &secrets_dir.to_string_lossy()]);

    if let Some(identity_path) = identity_path.as_deref() {
        command.args(["--identity", &identity_path.to_string_lossy()]);
    }

    if parse_only {
        command.arg("--parse-only");
    }
    if yes {
        command.arg("--yes");
    }

    if let Some(params) = params {
        let params_json = serde_json::to_string(&params)?;
        command.args(["--params", &params_json]);
    }

    let subcommand = if parse_only {
        "local parse"
    } else {
        "local apply"
    };
    run_local_worker(command, subcommand, renderer).await
}

/// Start the worker `command` names on this machine, render its stream to
/// its end, and fail with a [`WorkerFailure`] when it ended any way but
/// cleanly, or with the refusal of a stream its reader would not take
/// ([`TuiError::Stream`]).
async fn run_local_worker<Out>(
    mut command: Command,
    subcommand: &str,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: AsyncWrite + Unpin,
{
    let output = command.output().await?;

    let wait = Box::pin(async move {
        let status = output.status.await?;
        WorkerFailure::from_status(status)?;
        Ok::<_, TuiError>(())
    });
    render(
        subcommand,
        renderer,
        output.stdin,
        output.stdout,
        output.stderr,
        wait,
    )
    .await?;

    Ok(())
}

/// Hand a started worker's three streams to `renderer`, to the worker's
/// end. `wait` resolves with how the worker ended. Every path that starts a
/// worker renders through here.
async fn render<Stdin, Stdout, Stderr, Wait, Out>(
    subcommand: &str,
    renderer: Renderer<'_, Out>,
    stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), TuiError>>,
    Out: AsyncWrite + Unpin,
{
    match renderer {
        Renderer::Tui => tui(subcommand, stdin, stdout, stderr, wait).await,
        Renderer::Plain => plain(stdin, stdout, stderr, wait).await,
        Renderer::Json(out) => {
            pass_through(stdin, stdout, stderr, wait, out, tokio::io::stderr()).await
        }
        Renderer::Events(events) => {
            collect(stdin, stdout, stderr, wait, events, tokio::io::stderr()).await
        }
    }
}

/// Render the stream of a worker started over SSH to its end, then run
/// `after`, and fail with a [`WorkerFailure`] when the worker ended any way
/// but cleanly, or with the refusal of a stream its reader would not take
/// ([`TuiError::Stream`]). It is `dev apply` and `remote apply` from the
/// started worker to the result.
///
/// `exit` resolves with what the worker's channel reports once it closes:
/// the exit status, or `None` when it closed with none. `after` is what the
/// path does once the worker has ended, with the session the worker ran in.
/// It runs however the run ended, since it gives back what the path took:
/// the session, and the secrets it staged on the target.
///
/// Neither names the SSH types, so a test stands in for both with no
/// connection.
async fn run_ssh_worker<Stdin, Stdout, Stderr, Exit, After, Out>(
    subcommand: &str,
    renderer: Renderer<'_, Out>,
    stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    exit: Exit,
    after: After,
) -> Result<(), AppError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Exit: Future<Output = Result<Option<u32>, SshError>>,
    After: Future<Output = ()>,
    Out: AsyncWrite + Unpin,
{
    let wait = Box::pin(async move {
        WorkerFailure::from_channel_exit(exit.await?)?;
        Ok::<_, TuiError>(())
    });
    let result = render(subcommand, renderer, stdin, stdout, stderr, wait).await;

    after.await;

    result?;
    Ok(())
}

/// Working directory on the target for `remote apply`. Persistent across
/// applies. Holds the uploaded `lusid-apply` binary, the uploaded plan dir,
/// and (transiently) the per-apply re-encrypted secrets ciphertexts.
const REMOTE_ROOT: &str = "/var/lib/lusid";

/// `remote apply`: connect to the target over SSH, ship the plan + binary
/// (+ optionally re-encrypted secrets), then exec `lusid-apply` and stream
/// its output through the TUI. Mirrors `cmd_dev_apply` but without VM
/// bring-up; the guest's age identity is the target's existing
/// `/etc/ssh/ssh_host_ed25519_key`.
///
/// Note(cc): `cmd_dev_apply` and `cmd_remote_apply` share most of what
/// they stage over SSH before the worker starts. From the started worker on
/// they are one function, `run_ssh_worker`. Once both settle, extract a
/// shared helper for the staging too.
async fn cmd_remote_apply<Out>(
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    parse_only: bool,
    renderer: Renderer<'_, Out>,
    yes: bool,
) -> Result<(), AppError>
where
    Out: AsyncWrite + Unpin,
{
    let MachineConfig {
        plan,
        machine,
        params,
    } = config.get_machine(&machine_id)?;
    let remote = machine
        .remote
        .as_ref()
        .ok_or_else(|| AppError::NoRemoteConfig {
            machine_id: machine_id.clone(),
        })?;
    validate_ssh_user(remote.user())?;

    let mut ssh = connect_remote(remote).await?;

    let guest_secrets_dir = format!("{REMOTE_ROOT}/secrets");
    let guest_plan_dir = format!("{REMOTE_ROOT}/plan");
    let guest_apply_path = format!("{REMOTE_ROOT}/lusid-apply");

    // 1. Bootstrap (non-root only): create dirs and chown them so SFTP can write.
    if !remote.is_root() {
        bootstrap_remote_dirs(&mut ssh, remote.user(), REMOTE_ROOT).await?;
    }

    // 2. Pre-cleanup: drop any leftover ciphertexts from a previous run.
    //    Best-effort - never fail the apply over this. We log either way so a
    //    silent failure doesn't strand stale `.age` files alongside whatever
    //    we're about to upload; if we know we're about to forward secrets,
    //    escalate to `warn!` because we'd be writing into a dir whose state
    //    we couldn't confirm.
    if let Err(err) = clear_remote_secrets_dir(&mut ssh, &guest_secrets_dir, remote.is_root()).await
    {
        if identity_path.is_some() {
            tracing::warn!(
                ?err,
                "pre-apply secrets dir cleanup failed; new ciphertexts may \
                 land alongside leftovers from a previous run"
            );
        } else {
            tracing::debug!(?err, "pre-apply secrets dir cleanup failed");
        }
    }

    // 3. Re-encrypt secrets per-target if --identity supplied AND machine is
    //    listed in lusid-secrets.toml. Missing toml or absent [machines]
    //    entry both fall through to "no secrets forwarded" - operators can
    //    set --identity globally and only configure machines that need
    //    secrets. Plans that reference @core/secret will fail at apply time
    //    with a clear missing-secret error.
    let forward_secrets = if let Some(host_identity_path) = identity_path.as_deref() {
        match reencrypt_for_declared_machine(host_identity_path, &secrets_dir, &machine_id).await {
            Ok(reencrypted) => {
                for secret in reencrypted.iter() {
                    ssh.sync(SshVolume::FileBytes {
                        local: Cow::Owned(secret.ciphertext.clone()),
                        permissions: Some(0o600),
                        remote: format!("{guest_secrets_dir}/{}.age", secret.stem),
                    })
                    .await?;
                }
                !reencrypted.is_empty()
            }
            Err(ReencryptForTargetError::Recipients(RecipientsError::Missing { .. })) => false,
            Err(ReencryptForTargetError::UnknownMachine { machine_id }) => {
                tracing::warn!(
                    machine_id,
                    "machine not in [machines] in lusid-secrets.toml; \
                     proceeding without secrets (check --machine for typos)"
                );
                false
            }
            Err(other) => return Err(other.into()),
        }
    } else {
        false
    };

    // 4. Upload plan dir.
    let plan_local_dir = plan.parent().unwrap();
    let plan_filename = plan.file_name().unwrap().to_string_lossy().to_string();
    ssh.sync(SshVolume::DirPath {
        local: plan_local_dir.to_path_buf(),
        remote: guest_plan_dir.clone(),
    })
    .await?;

    // 5. Upload binary. For non-root, install root-owned via sudo to defend
    //    against between-SFTP-and-exec swaps. The embedded bytes are a
    //    `&'static [u8]` so `Cow::Borrowed` ships them to SFTP without a copy.
    let apply_bytes = Cow::Borrowed(embedded::embedded_lusid_apply(machine.arch)?);
    if remote.is_root() {
        ssh.sync(SshVolume::FileBytes {
            local: apply_bytes,
            permissions: Some(0o755),
            remote: guest_apply_path.clone(),
        })
        .await?;
    } else {
        let upload_path = format!("{REMOTE_ROOT}/lusid-apply.upload");
        ssh.sync(SshVolume::FileBytes {
            local: apply_bytes,
            permissions: Some(0o755),
            remote: upload_path.clone(),
        })
        .await?;
        let install_cmd = format!(
            "sudo -n install -m 0755 -o root -g root {} {} && rm -f {}",
            shell_words::quote(&upload_path),
            shell_words::quote(&guest_apply_path),
            shell_words::quote(&upload_path),
        );
        let (exit, _, stderr) = ssh_run(&mut ssh, &install_cmd).await?;
        if exit != Some(0) {
            return Err(AppError::InstallApplyBinary { exit, stderr });
        }
    }

    // 6. Build the apply command.
    //
    // TODO(cc): audit `--root` semantics for remote/dev apply. We pass the
    // operator's local path, but `lusid-apply` uses it on the guest to
    // anchor relative `host-path` resolution and the cache dir - and plans
    // typically anchor host-paths on the source span (the uploaded plan
    // file's location), making the operator-side path largely ineffective.
    let log = &config.log;
    let mut command = format!(
        "{} --root {} --plan {}/{} --log {}",
        shell_words::quote(&guest_apply_path),
        shell_words::quote(&config.root().to_string_lossy()),
        shell_words::quote(&guest_plan_dir),
        shell_words::quote(&plan_filename),
        shell_words::quote(log),
    );
    if forward_secrets {
        command.push_str(&format!(
            " --guest-mode --identity /etc/ssh/ssh_host_ed25519_key --secrets-dir {}",
            shell_words::quote(&guest_secrets_dir),
        ));
    }
    if parse_only {
        command.push_str(" --parse-only");
    }
    if yes {
        command.push_str(" --yes");
    }
    if let Some(params) = params {
        let params_json = serde_json::to_string(&params)?;
        command.push_str(&format!(" --params {}", shell_words::quote(&params_json)));
    }
    if !remote.is_root() {
        command = format!("sudo -n {command}");
    }

    // 7. Stream apply output through the renderer. The `async move {
    //    handle.channel.wait()... }` future field-captures
    //    `handle.channel`, leaving `handle.stdout`/`handle.stderr`
    //    borrowable in the surrounding scope. `stdin` is grabbed before
    //    that move so the renderer keeps a writer for confirm acks
    //    while the exit future owns the channel.
    let mut handle = ssh.command(&command).await?;
    let stdin = Box::pin(handle.channel.stdin());
    let exit = async move { handle.channel.wait().await };
    let subcommand = if parse_only {
        "remote parse"
    } else {
        "remote apply"
    };

    // 8. Best-effort post-cleanup, run whether the apply failed or not.
    //    Never shadows the apply's result.
    let after = async {
        if forward_secrets
            && let Err(err) =
                clear_remote_secrets_dir(&mut ssh, &guest_secrets_dir, remote.is_root()).await
        {
            tracing::debug!(?err, "post-apply secrets dir cleanup failed");
        }
        if let Err(err) = ssh.disconnect().await {
            tracing::debug!(?err, "ssh disconnect failed");
        }
    };

    run_ssh_worker(
        subcommand,
        renderer,
        stdin,
        &mut handle.stdout,
        &mut handle.stderr,
        exit,
        after,
    )
    .await
}

/// `remote ssh`: open an interactive shell on the target over SSH.
async fn cmd_remote_ssh(config: Config, machine_id: String) -> Result<(), AppError> {
    let MachineConfig { machine, .. } = config.get_machine(&machine_id)?;
    let remote = machine
        .remote
        .as_ref()
        .ok_or_else(|| AppError::NoRemoteConfig {
            machine_id: machine_id.clone(),
        })?;
    validate_ssh_user(remote.user())?;

    let mut ssh = connect_remote(remote).await?;
    let _exit_code = ssh.terminal().await?;
    if let Err(err) = ssh.disconnect().await {
        tracing::debug!(?err, "ssh disconnect failed");
    }

    Ok(())
}

// -- remote-apply helpers --------------------------------------------------

/// Connect to the remote SSH endpoint using the operator's private key.
async fn connect_remote(remote: &Remote) -> Result<Ssh, AppError> {
    let key_path = resolve_ssh_key_path(remote)?;
    // Classify a passphrase-protected key separately from generic load
    // failures. The hint about `ssh-keygen -p` is actionable only in that
    // specific case; surfacing it on file-not-found or garbage-bytes would
    // mislead the operator.
    let private_key = match load_private_key(&key_path).await {
        Ok(k) => k,
        Err(source) if source.is_encrypted() => {
            return Err(AppError::LoadOperatorKeyEncrypted { path: key_path });
        }
        Err(source) => {
            return Err(AppError::LoadOperatorKey {
                path: key_path,
                source,
            });
        }
    };
    let known_hosts_path = resolve_known_hosts_path()?;
    ensure_known_hosts_parent(&known_hosts_path)?;
    let host = remote.host.clone();
    let port = remote.port();
    let ssh = Ssh::connect(SshConnectOptions {
        private_key,
        addrs: (host.clone(), port),
        username: remote.user().to_owned(),
        config: Arc::new(Default::default()),
        timeout: Duration::from_secs(10),
        retry: SshConnectRetry::Transient,
        host_key_verification: HostKeyVerification::Tofu {
            host,
            port,
            known_hosts_path,
        },
    })
    .await?;
    Ok(ssh)
}

/// `~/.ssh/known_hosts` - OpenSSH's canonical location. No CLI override for
/// now; operators who need one can shadow `HOME` or symlink. Errors when
/// `HOME` is unset since we have nowhere sensible to default to.
fn resolve_known_hosts_path() -> Result<PathBuf, AppError> {
    let home = env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or(AppError::HomeUnset)?;
    Ok(PathBuf::from(home).join(".ssh/known_hosts"))
}

/// Ensure `~/.ssh/` exists at mode `0700` so russh's `learn_known_hosts_path`
/// (which would otherwise `create_dir_all` at umask-default `0755`) doesn't
/// leave the operator with a too-permissive directory on first run. Idempotent:
/// `DirBuilder::create` with `recursive(true)` no-ops on an existing path
/// without mutating its mode, so an operator who has intentionally set a
/// different mode (e.g. `0750` for a shared system) keeps it.
fn ensure_known_hosts_parent(known_hosts_path: &Path) -> Result<(), AppError> {
    use std::os::unix::fs::DirBuilderExt;
    let Some(parent) = known_hosts_path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|source| AppError::EnsureSshDir {
            path: parent.to_path_buf(),
            source,
        })
}

/// Resolve the operator's SSH private key path: `remote.ssh_key` (with `~`
/// expansion) or default to `${HOME}/.ssh/id_ed25519`. Errors when the path
/// would expand to a tilde-prefixed value (i.e. configured `~/...` but
/// `HOME` is unset or empty), or when no key is configured at all and HOME
/// is missing.
fn resolve_ssh_key_path(remote: &Remote) -> Result<PathBuf, AppError> {
    let home = env::var_os("HOME").filter(|h| !h.is_empty());
    let configured = remote.ssh_key.as_deref();
    let raw = match (configured, home.as_deref()) {
        (Some(path), home) => expand_tilde(path, home),
        (None, Some(home)) => PathBuf::from(home).join(".ssh/id_ed25519"),
        (None, None) => return Err(AppError::HomeUnset),
    };
    // A literal `~` survived `expand_tilde` - either HOME was unset (only
    // bare `~`/`~/...` can need HOME) or the form is `~user/...` which we
    // don't expand. Distinguish the two so the error tells the operator
    // what to fix; otherwise the tilde would flow through to
    // `load_private_key` as a relative path and fail with a confusing
    // not-found.
    if raw.to_string_lossy().starts_with('~') {
        return Err(if home.is_some() {
            AppError::UnsupportedTildePath { path: raw }
        } else {
            AppError::HomeUnset
        });
    }
    Ok(raw)
}

/// Manual tilde-expansion (no `shellexpand` in the workspace; not worth a
/// new dep). Treats both bare `~` and `~/...`. Pure - `home` is passed in
/// rather than read from the environment so the function is trivially
/// testable and parallel-safe. When `home` is `None`, returns the input
/// unchanged; the caller is responsible for surfacing a clear error.
fn expand_tilde(path: &Path, home: Option<&std::ffi::OsStr>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    let s = path.to_string_lossy();
    if s.as_ref() == "~" {
        PathBuf::from(home)
    } else if let Some(rest) = s.strip_prefix("~/") {
        PathBuf::from(home).join(rest)
    } else {
        path.to_path_buf()
    }
}

/// Validate `<ssh-user>` against shell-injection. First character must be
/// ASCII alphanumeric or underscore (NOT dash - `chown -x` would treat the
/// value as a flag); subsequent characters add dash; total length 1..=32.
///
/// More permissive than shadow-utils' `useradd` regex (we allow uppercase and
/// leading digits) but strictly a subset of shell-safe characters: no
/// metacharacters can survive validation, so the validated string is safe to
/// interpolate raw into a shell command. Callers still apply
/// `shell_words::quote` as belt-and-suspenders defense in depth.
fn validate_ssh_user(user: &str) -> Result<(), AppError> {
    let mut chars = user.chars();
    let first_ok = matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric() || c == '_');
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !first_ok || !rest_ok || user.len() > 32 {
        return Err(AppError::InvalidSshUser {
            user: user.to_owned(),
        });
    }
    Ok(())
}

/// Run a remote command, return (exit_code, stdout, stderr). For short
/// **one-shot** commands where the caller wants to inspect the output
/// (bootstrap, install, cleanup). Drains both streams concurrently so a
/// stuck buffer can't deadlock waiting on the other.
///
/// Don't use this for long-running or self-daemonizing commands: it blocks
/// until both stdout and stderr hit EOF, which only happens when the remote
/// process closes its file descriptors. For streaming apply use the same
/// pattern as `cmd_remote_apply` (handle.stdout/stderr + a wait future).
async fn ssh_run(ssh: &mut Ssh, command: &str) -> Result<(Option<u32>, String, String), AppError> {
    let mut handle = ssh.command(command).await?;
    let mut stdout = String::new();
    let mut stderr = String::new();
    let stdout_fut = handle.stdout.read_to_string(&mut stdout);
    let stderr_fut = handle.stderr.read_to_string(&mut stderr);
    tokio::try_join!(stdout_fut, stderr_fut).map_err(AppError::ReadSshOutput)?;
    let exit = handle.channel.wait().await?;
    Ok((exit, stdout, stderr))
}

/// Run the per-image `ready_check` snippet over SSH and block on its exit.
///
/// Bridges between "guest port 22 answers" (what `Vm::run` waits for) and
/// "guest is done with first-boot races". The Arch cloud image, for
/// example, runs cloud-init's package module and `reflector.service` after
/// sshd is already listening; both take pacman's db lock, so a plan that
/// starts with `pacman -Sy` would race them.
///
/// Non-zero exit is logged but not propagated: cloud-init's `--wait` exits
/// 1 on warnings, 2 on errors, and aborting here would mask the more
/// useful failure that the subsequent apply will surface.
async fn wait_for_vm_ready(ssh: &mut Ssh, ready_check: Option<&str>) -> Result<(), AppError> {
    let Some(snippet) = ready_check else {
        return Ok(());
    };
    tracing::info!(snippet, "running VM ready_check");
    let (exit, stdout, stderr) = ssh_run(ssh, snippet).await?;
    if exit != Some(0) {
        tracing::warn!(
            exit = ?exit,
            stdout,
            stderr,
            "VM ready_check exited non-zero; continuing"
        );
    }
    Ok(())
}

/// Create `/var/lib/lusid` and its `plan` / `secrets` subdirs on the target
/// and chown them to the SSH user. Idempotent. Only called when `user` is
/// non-root; root SFTP can mkdir directly via `sftp_mkdirs`.
///
/// `user` is expected to be validated by `validate_ssh_user`; we still apply
/// `shell_words::quote` as defense in depth so the shell command remains safe
/// if the validator is ever relaxed.
async fn bootstrap_remote_dirs(ssh: &mut Ssh, user: &str, root: &str) -> Result<(), AppError> {
    let cmd = format!(
        "sudo -n mkdir -p {root} {root}/plan {root}/secrets \
         && sudo -n chown {user} {root} {root}/plan {root}/secrets",
        root = shell_words::quote(root),
        user = shell_words::quote(user),
    );
    let (exit, _stdout, stderr) = ssh_run(ssh, &cmd).await?;
    if exit != Some(0) {
        return Err(AppError::BootstrapRemoteDir { exit, stderr });
    }
    Ok(())
}

/// Best-effort: clear the secrets dir on the target and recreate it empty.
/// Idempotent. Errors are not propagated (caller uses `let _ = ...`).
async fn clear_remote_secrets_dir(ssh: &mut Ssh, dir: &str, is_root: bool) -> Result<(), AppError> {
    let dir_q = shell_words::quote(dir).into_owned();
    let cmd = if is_root {
        format!("rm -rf {dir_q} && mkdir -p {dir_q}")
    } else {
        // `$(id -un)` runs in the remote login shell (NOT under sudo), so
        // it expands to the SSH user's name, restoring write access to the
        // recreated dir.
        format!(
            "sudo -n rm -rf {dir_q} && sudo -n mkdir -p {dir_q} && sudo -n chown $(id -un) {dir_q}"
        )
    };
    let (_exit, _stdout, _stderr) = ssh_run(ssh, &cmd).await?;
    Ok(())
}

/// How long `dev apply` and `dev ssh` wait for a dev VM's SSH server. A new
/// VM's first boot runs cloud-init before SSH listens, which took under a
/// minute for a Debian 13 cloud image under KVM.
const DEV_VM_SSH_TIMEOUT: Duration = Duration::from_secs(180);

// `dev apply`: boot a local QEMU VM matching the machine spec, upload the
// plan directory and a prebuilt `lusid-apply` binary over SFTP, then run
// apply remotely and stream its stdout/stderr through the TUI just like
// local apply. The VM's SSH keypair lives inside its instance dir (see
// `lusid_vm`).
//
// Secrets are forwarded via per-target re-encryption: when `identity_path`
// is set, the host decrypts every `*.age` with the operator identity,
// re-encrypts each plaintext to the VM's SSH keypair alone, ships the
// ciphertexts to `<dev_dir>/secrets/`, and points the guest's
// `lusid-apply` at `<dev_dir>/identity` (the same VM keypair in OpenSSH
// PEM form) via `--identity --guest-mode`. The operator identity never
// leaves the host.
async fn cmd_dev_apply<Out>(
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    parse_only: bool,
    renderer: Renderer<'_, Out>,
    yes: bool,
) -> Result<(), AppError>
where
    Out: AsyncWrite + Unpin,
{
    let MachineConfig {
        plan,
        machine,
        params,
    } = config.get_machine(&machine_id)?;

    let root = config.root();
    let mut ctx = Context::create(root).map_err(AppError::DevContext)?;

    let instance_id = &machine_id;
    let ports = vec![];
    let options = VmOptions {
        instance_id,
        machine: &machine,
        ports,
    };
    let vm = Vm::run(&mut ctx, options).await?;

    let vm_keypair = vm.ssh_keypair().await?;

    let mut ssh = Ssh::connect(SshConnectOptions {
        private_key: vm_keypair.private_key.clone(),
        addrs: (Ipv4Addr::LOCALHOST, vm.ssh_port),
        username: vm.user.clone(),
        config: Arc::new(Default::default()),
        timeout: DEV_VM_SSH_TIMEOUT,
        retry: SshConnectRetry::Booting,
        // Dev VM: ephemeral host key regenerated each boot, no point pinning.
        host_key_verification: HostKeyVerification::Disabled,
    })
    .await?;

    wait_for_vm_ready(&mut ssh, vm.ready_check.as_deref()).await?;

    let dev_dir = format!("/home/{}", vm.user);
    let plan_dir = plan.parent().unwrap();
    let plan_filename = plan.file_name().unwrap().to_string_lossy();

    let mut volumes = vec![
        SshVolume::FileBytes {
            local: Cow::Borrowed(embedded::embedded_lusid_apply(machine.arch)?),
            permissions: Some(0o755),
            remote: format!("{dev_dir}/lusid-apply"),
        },
        SshVolume::DirPath {
            local: plan_dir.to_path_buf(),
            remote: format!("{dev_dir}/plan"),
        },
    ];

    // Secrets forwarding. The dev VM SHADOWS the production target named
    // by `--machine`: it should see exactly the [files]-scoped subset
    // that `lusid remote apply --machine <id>` would ship, just under
    // the VM's ephemeral keypair. Same scoping as remote, different
    // cryptographic recipient (the VM's own pubkey).
    //
    // Gracefully fall through to "no secrets" when:
    //   - no --identity supplied,
    //   - lusid-secrets.toml absent (no project secrets at all).
    // Plans referencing `@resource/secret` will fail at apply time with a
    // clear missing-secret error.
    //
    // Unknown-machine is warn-logged and treated as no-secrets - a
    // typo'd --machine would otherwise silently produce a successful VM
    // boot with no secrets and an opaque plan failure later.
    let guest_identity_path = format!("{dev_dir}/identity");
    let guest_secrets_dir = format!("{dev_dir}/secrets");
    let forward_secrets = if let Some(identity_path) = identity_path.as_deref() {
        // The VM keypair: the encryption recipient (host side) AND the
        // guest's decryption identity (guest side). Re-using it avoids
        // a second keygen and a separate cloud-init injection path.
        let vm_pubkey = vm_keypair.public_openssh()?;
        match reencrypt_for_target(identity_path, &secrets_dir, &machine_id, &vm_pubkey).await {
            Ok(reencrypted) if !reencrypted.is_empty() => {
                let private_pem = vm_keypair.private_openssh()?;
                volumes.push(SshVolume::FileBytes {
                    local: Cow::Owned(private_pem.into_bytes()),
                    permissions: Some(0o600),
                    remote: guest_identity_path.clone(),
                });
                for secret in reencrypted {
                    volumes.push(SshVolume::FileBytes {
                        local: Cow::Owned(secret.ciphertext),
                        permissions: None,
                        remote: format!("{guest_secrets_dir}/{}.age", secret.stem),
                    });
                }
                true
            }
            // Machine declared but on no [files] entry - nothing to ship.
            Ok(_) => false,
            Err(ReencryptForTargetError::Recipients(RecipientsError::Missing { .. })) => false,
            Err(ReencryptForTargetError::UnknownMachine { machine_id }) => {
                tracing::warn!(
                    machine_id,
                    "machine not in [machines] in lusid-secrets.toml; \
                     proceeding without secrets (check --machine for typos)"
                );
                false
            }
            Err(other) => return Err(other.into()),
        }
    } else {
        false
    };

    // TODO(cc): quote each word for the guest's shell, as `cmd_remote_apply`
    // does. A root or a plan file name with a space splits into two
    // arguments here.
    let log = &config.log;
    let mut command = format!(
        "{dev_dir}/lusid-apply --root {} --plan {dev_dir}/plan/{plan_filename} --log {log}",
        root.display()
    );
    if forward_secrets {
        command.push_str(&format!(
            " --guest-mode --identity {guest_identity_path} --secrets-dir {guest_secrets_dir}"
        ));
    }
    if parse_only {
        command.push_str(" --parse-only");
    }
    if yes {
        command.push_str(" --yes");
    }
    if let Some(params) = params {
        let params_json = serde_json::to_string(&params)?;
        // `shell_words::quote` correctly POSIX-escapes embedded single quotes;
        // serde_json doesn't.
        command.push_str(&format!(" --params {}", shell_words::quote(&params_json)));
    }

    for volume in volumes {
        ssh.sync(volume).await?;
    }

    let mut handle = ssh.command(&command).await?;
    let stdin = Box::pin(handle.channel.stdin());
    let exit = async move { handle.channel.wait().await };
    let subcommand = if parse_only { "dev parse" } else { "dev apply" };

    // Run whether the apply failed or not, so a failed run leaves no
    // session open.
    let after = async {
        if let Err(err) = ssh.disconnect().await {
            tracing::debug!(?err, "ssh disconnect failed");
        }
    };

    run_ssh_worker(
        subcommand,
        renderer,
        stdin,
        &mut handle.stdout,
        &mut handle.stderr,
        exit,
        after,
    )
    .await
}

// `dev ssh`: boot the VM (idempotent - reuses the instance if it already
// exists) and attach the local TTY to a remote interactive shell via
// `Ssh::terminal`. No TUI, no apply - just a shell inside the guest.
async fn cmd_dev_ssh(config: Config, machine_id: String) -> Result<(), AppError> {
    let MachineConfig {
        plan: _,
        machine,
        params: _,
    } = config.get_machine(&machine_id)?;

    let root = config.path.parent().unwrap();
    let mut ctx = Context::create(root).map_err(AppError::DevContext)?;

    let instance_id = &machine_id;
    let ports = vec![];
    let options = VmOptions {
        instance_id,
        machine: &machine,
        ports,
    };
    let vm = Vm::run(&mut ctx, options).await?;

    let mut ssh = Ssh::connect(SshConnectOptions {
        private_key: vm.ssh_keypair().await?.private_key,
        addrs: (Ipv4Addr::LOCALHOST, vm.ssh_port),
        username: vm.user.clone(),
        config: Arc::new(Default::default()),
        timeout: DEV_VM_SSH_TIMEOUT,
        retry: SshConnectRetry::Booting,
        // Dev VM: ephemeral host key regenerated each boot, no point pinning.
        host_key_verification: HostKeyVerification::Disabled,
    })
    .await?;

    wait_for_vm_ready(&mut ssh, vm.ready_check.as_deref()).await?;

    let _exit_code = ssh.terminal().await?;

    if let Err(err) = ssh.disconnect().await {
        tracing::debug!(?err, "ssh disconnect failed");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::OsStr;

    use lusid_apply_stdio::{STREAM_VERSION, StreamError};

    use super::*;
    use crate::test_stream::{SUCCEEDED_LINE, clean_stream, version_line};

    #[test]
    fn expand_tilde_bare() {
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("~"), Some(home)),
            PathBuf::from("/home/alice")
        );
    }

    #[test]
    fn expand_tilde_with_subpath() {
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("~/.ssh/id_ed25519"), Some(home)),
            PathBuf::from("/home/alice/.ssh/id_ed25519")
        );
    }

    #[test]
    fn expand_tilde_absolute_passthrough() {
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("/etc/keys/k"), Some(home)),
            PathBuf::from("/etc/keys/k")
        );
    }

    #[test]
    fn expand_tilde_no_home_passthrough() {
        // Without home we deliberately return the input unchanged so the
        // call site can surface a clear "HOME unset" error rather than
        // producing a silent relative path.
        assert_eq!(
            expand_tilde(Path::new("~/foo"), None),
            PathBuf::from("~/foo")
        );
    }

    #[test]
    fn validate_ssh_user_accepts_normal() {
        validate_ssh_user("root").unwrap();
        validate_ssh_user("mikey").unwrap();
        validate_ssh_user("user_1").unwrap();
        validate_ssh_user("svc-account").unwrap();
        validate_ssh_user("a").unwrap();
    }

    #[test]
    fn validate_ssh_user_rejects_leading_dash() {
        let err = validate_ssh_user("-x").unwrap_err();
        assert!(matches!(err, AppError::InvalidSshUser { .. }));
    }

    #[test]
    fn validate_ssh_user_rejects_empty() {
        assert!(matches!(
            validate_ssh_user("").unwrap_err(),
            AppError::InvalidSshUser { .. }
        ));
    }

    #[test]
    fn validate_ssh_user_rejects_metachars() {
        for bad in &["mikey;rm", "mikey$x", "mikey ls", "mikey/x", "mikey`"] {
            assert!(validate_ssh_user(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn validate_ssh_user_rejects_too_long() {
        let too_long = "a".repeat(33);
        assert!(matches!(
            validate_ssh_user(&too_long).unwrap_err(),
            AppError::InvalidSshUser { .. }
        ));
    }

    #[test]
    fn expand_tilde_user_form_passthrough() {
        // `~user/...` is not expanded; the call site detects the leading
        // tilde and surfaces `UnsupportedTildePath` so the operator sees a
        // specific error instead of a confusing not-found.
        let home = OsStr::new("/home/alice");
        assert_eq!(
            expand_tilde(Path::new("~bob/.ssh/k"), Some(home)),
            PathBuf::from("~bob/.ssh/k")
        );
    }

    #[test]
    fn resolve_identity_explicit_wins_over_default() {
        // An explicit path is returned as-is even if HOME is set and the
        // default key would also exist; we never silently override the
        // operator's choice.
        let explicit = Path::new("/etc/lusid/operator");
        let resolved = resolve_identity_path_with_home(
            Some(explicit),
            Some(OsStr::new("/home/alice")),
            |_| true,
        );
        assert_eq!(resolved.as_deref(), Some(explicit));
    }

    #[test]
    fn resolve_identity_uses_ssh_key_when_present() {
        let resolved =
            resolve_identity_path_with_home(None, Some(OsStr::new("/home/alice")), |_| true);
        assert_eq!(resolved, Some(PathBuf::from("/home/alice/.ssh/id_ed25519")));
    }

    #[test]
    fn resolve_identity_returns_none_when_default_absent() {
        // No explicit path and the default key doesn't exist: fall through
        // to "no identity", matching today's "no --identity supplied"
        // behaviour.
        let resolved =
            resolve_identity_path_with_home(None, Some(OsStr::new("/home/alice")), |_| false);
        assert!(resolved.is_none());
    }

    #[test]
    fn resolve_identity_returns_none_when_home_unset() {
        let resolved = resolve_identity_path_with_home(None, None, |_| true);
        assert!(resolved.is_none());
    }

    /// How long a stand-in worker may take. Each ends at once, so only a
    /// wait that hangs meets it.
    const STAND_IN_BUDGET: Duration = Duration::from_secs(300);

    /// The plain renderer, which writes nothing to stdout: its type is
    /// only a placeholder.
    const PLAIN: Renderer<tokio::io::Sink> = Renderer::Plain;

    #[test]
    fn json_flag_picks_the_pass_through_whatever_stdout_is() {
        // (--json, --no-tui, stdout is a terminal), then the renderer.
        let cases = [
            ((true, false, true), "json"),
            ((true, false, false), "json"),
            ((true, true, true), "json"),
            ((true, true, false), "json"),
            ((false, false, true), "tui"),
            ((false, false, false), "plain"),
            ((false, true, true), "plain"),
            ((false, true, false), "plain"),
        ];
        for ((json, no_tui, stdout_is_tty), expected) in cases {
            let picked = match Renderer::pick(json, no_tui, stdout_is_tty) {
                Renderer::Tui => "tui",
                Renderer::Plain => "plain",
                Renderer::Json(_) => "json",
                // No flag picks it: a caller inside `lusid` asks for it.
                Renderer::Events(_) => "events",
            };
            assert_eq!(
                picked, expected,
                "--json {json}, --no-tui {no_tui}, a terminal {stdout_is_tty}"
            );
        }
    }

    #[tokio::test]
    async fn local_worker_exit_maps_to_lusid_exit_code() {
        // A shell stands in for the worker. It writes a whole stream, then
        // ends each way a worker can: the four codes `lusid-apply` gives,
        // the code of a Rust panic, and a signal.
        let stream = clean_stream();
        let cases = [
            ("exit 0", None),
            ("exit 1", Some(1)),
            ("exit 2", Some(2)),
            ("exit 130", Some(130)),
            ("exit 101", Some(101)),
            ("kill -TERM $$", Some(128 + 15)),
        ];
        for (script, expected) in cases {
            let mut command = Command::new("sh");
            command.args(["-c", &format!("printf %s '{stream}'; {script}")]);
            let run = run_local_worker(command, "local apply", PLAIN);
            let exit_code = tokio::time::timeout(STAND_IN_BUDGET, run)
                .await
                .expect("the stand-in worker ended")
                .err()
                .map(|error| error.exit_code());
            assert_eq!(exit_code, expected, "a worker that ends by `{script}`");
        }

        // No process on this machine ends with no status, so no stand-in
        // can: the failure is made by hand.
        assert_eq!(WorkerFailure::NoStatus.exit_code(), 1);
    }

    /// The end of one stand-in run: what the run returned, and what
    /// happened in which order.
    struct StandInRun {
        result: Result<(), AppError>,
        order: Vec<&'static str>,
    }

    /// Run `run_ssh_worker`, the part of `dev apply` and of `remote apply`
    /// from the started worker to the result, with no connection: a future
    /// stands in for the SSH channel and resolves with `exit`, and another
    /// stands in for the step that follows the worker. The stand-in worker
    /// writes a whole stream.
    async fn run_stand_in_ssh_worker(exit: Option<u32>) -> StandInRun {
        let order = RefCell::new(Vec::new());
        let stream = clean_stream();
        let run = run_ssh_worker(
            "remote apply",
            PLAIN,
            tokio::io::sink(),
            stream.as_bytes(),
            tokio::io::empty(),
            async {
                order.borrow_mut().push("worker ended");
                Ok(exit)
            },
            async { order.borrow_mut().push("step after the worker") },
        );
        let result = tokio::time::timeout(STAND_IN_BUDGET, run)
            .await
            .expect("the stand-in worker ended");
        StandInRun {
            result,
            order: order.into_inner(),
        }
    }

    #[tokio::test]
    async fn dev_and_remote_worker_exit_maps_to_lusid_exit_code() {
        // The codes `lusid-apply` gives and the code of a Rust panic, as on
        // the local path. Then a channel that closed with no exit status,
        // and two codes no process exits with, which must not reach the
        // shell as a 0.
        let cases = [
            (Some(0), None),
            (Some(1), Some((WorkerFailure::Exited { code: 1 }, 1))),
            (Some(2), Some((WorkerFailure::Exited { code: 2 }, 2))),
            (Some(130), Some((WorkerFailure::Exited { code: 130 }, 130))),
            (Some(101), Some((WorkerFailure::Exited { code: 101 }, 101))),
            (None, Some((WorkerFailure::NoStatus, 1))),
            (Some(256), Some((WorkerFailure::Exited { code: 256 }, 1))),
            (
                Some(u32::MAX),
                Some((WorkerFailure::Exited { code: i32::MAX }, 1)),
            ),
        ];
        for (exit, expected) in cases {
            let run = run_stand_in_ssh_worker(exit).await;
            let failed = run.result.err().map(|error| {
                let exit_code = error.exit_code();
                match error {
                    AppError::Tui(TuiError::Worker(failure)) => (failure, exit_code),
                    other => panic!("a worker that ends by {exit:?} failed with {other}"),
                }
            });
            assert_eq!(failed, expected, "a worker that ends by {exit:?}");
        }
    }

    /// `dev` and `remote` are one function from the started worker on, and
    /// differ there by the label alone, which the pass-through never reads.
    /// So each label stands for its path, as in the tests above.
    #[tokio::test]
    async fn dev_and_remote_json_writes_the_workers_lines_to_stdout_unchanged_and_in_order() {
        // A stream as a worker writes it, with a last line that has no
        // newline.
        let lines = format!(
            "{}\n\
             {{\"seq\":1,\"event\":{{\"ResourcesStart\":{{}}}}}}\n\
             {{\"seq\":2,\"event\":{{\"ResourceStatesNodeStart\":{{\"atom\":\"apt:curl\"}}}}}}\n\
             {{\"seq\":3,\"event\":{{\"RunEnded\":{{\"Succeeded\":{{\"had_changes\":false}}}}}}}}",
            version_line(STREAM_VERSION)
        );
        for subcommand in ["dev apply", "dev parse", "remote apply", "remote parse"] {
            for (exit, expected) in [(Some(0), None), (Some(1), Some(1))] {
                let mut written = Vec::new();
                let run = run_ssh_worker(
                    subcommand,
                    Renderer::Json(&mut written),
                    tokio::io::sink(),
                    lines.as_bytes(),
                    tokio::io::empty(),
                    async { Ok(exit) },
                    async {},
                );
                let exit_code = tokio::time::timeout(STAND_IN_BUDGET, run)
                    .await
                    .expect("the stand-in worker ended")
                    .err()
                    .map(|error| error.exit_code());

                assert_eq!(
                    exit_code, expected,
                    "{subcommand}, a worker that ends by {exit:?}"
                );
                assert_eq!(
                    String::from_utf8_lossy(&written),
                    lines,
                    "{subcommand}, a worker that ends by {exit:?}"
                );
            }
        }
    }

    /// What a stand-in run under one renderer came to: what the run
    /// returned, and what it wrote to the writer that stands for stdout.
    struct RenderedRun {
        renderer: &'static str,
        result: Result<(), AppError>,
        written: String,
    }

    /// Run `run_ssh_worker` once under each renderer a test can drive, the
    /// plain log, the pass-through of `--json` and the one that keeps the
    /// events for a caller, over a stand-in worker that writes `stream` by
    /// hand and then ends by `exit`. The TUI needs a terminal, and its
    /// reading has a test of its own beside it.
    async fn read_by_each_renderer(stream: &str, exit: Option<u32>) -> Vec<RenderedRun> {
        let mut reads = Vec::new();
        for renderer in ["plain", "json", "events"] {
            let mut written = Vec::new();
            let mut events = Vec::new();
            let run = run_ssh_worker(
                "remote apply",
                match renderer {
                    "plain" => Renderer::Plain,
                    "json" => Renderer::Json(&mut written),
                    _ => Renderer::Events(&mut events),
                },
                tokio::io::sink(),
                stream.as_bytes(),
                tokio::io::empty(),
                async { Ok(exit) },
                async {},
            );
            let result = tokio::time::timeout(STAND_IN_BUDGET, run)
                .await
                .expect("the stand-in worker ended");
            reads.push(RenderedRun {
                renderer,
                result,
                written: String::from_utf8_lossy(&written).into_owned(),
            });
        }
        reads
    }

    #[tokio::test]
    async fn a_stream_of_a_version_lusid_does_not_know_is_refused_naming_both_and_fails_the_run() {
        let other = STREAM_VERSION + 1;
        // The stream is whole and its worker exits 0: the version alone
        // is what is wrong with it.
        let stream = format!("{}\n{SUCCEEDED_LINE}\n", version_line(other));

        for read in read_by_each_renderer(&stream, Some(0)).await {
            let renderer = read.renderer;
            let error = read.result.expect_err(renderer);

            assert!(
                matches!(
                    error,
                    AppError::Tui(TuiError::Stream(StreamError::UnknownVersion { read, known }))
                        if read == other && known == STREAM_VERSION
                ),
                "{renderer}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "the worker's stream is version {other}, and this lusid reads version {STREAM_VERSION}"
                ),
                "{renderer}"
            );
            assert_eq!(error.exit_code(), 1, "{renderer}");
            assert_eq!(read.written, "", "{renderer}: nothing of it is passed on");
        }
    }

    #[tokio::test]
    async fn a_stream_that_does_not_open_with_a_version_is_refused_and_fails_the_run() {
        // A stream as a worker of an older build writes it, with no
        // envelope, and one of this version whose first line is not the
        // version.
        let streams = [
            "{\"ResourcesStart\":{}}\n{\"RunEnded\":{\"Succeeded\":{\"had_changes\":false}}}\n",
            &format!("{SUCCEEDED_LINE}\n"),
        ];
        for stream in streams {
            for read in read_by_each_renderer(stream, Some(0)).await {
                let renderer = read.renderer;
                let error = read.result.expect_err(renderer);

                assert!(
                    matches!(
                        &error,
                        AppError::Tui(TuiError::Stream(StreamError::NoVersion { known, .. }))
                            if *known == STREAM_VERSION
                    ),
                    "{renderer}, {stream:?}: {error:?}"
                );
                assert!(
                    error.to_string().starts_with(&format!(
                        "the worker's stream does not open with a version, and this lusid \
                         reads version {STREAM_VERSION}: "
                    )),
                    "{renderer}, {stream:?}: {error}"
                );
                assert_eq!(error.exit_code(), 1, "{renderer}, {stream:?}");
                assert_eq!(read.written, "", "{renderer}, {stream:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_stream_that_ends_with_no_final_event_fails_a_run_whose_worker_exited_0() {
        // A stream with no line, and one that stops after its version.
        let cut = format!("{}\n", version_line(STREAM_VERSION));
        for stream in ["", &cut] {
            for read in read_by_each_renderer(stream, Some(0)).await {
                let renderer = read.renderer;
                let error = read.result.expect_err(renderer);

                assert!(
                    matches!(
                        error,
                        AppError::Tui(TuiError::Stream(StreamError::NoFinalEvent))
                    ),
                    "{renderer}, {stream:?}: {error:?}"
                );
                assert_eq!(error.exit_code(), 1, "{renderer}, {stream:?}");
                // What was read before the end was passed on.
                let passed = if renderer == "json" { stream } else { "" };
                assert_eq!(read.written, passed, "{renderer}, {stream:?}");
            }

            // A worker that failed says more than its stream's end does:
            // its own failure is the run's, with its exit code.
            for read in read_by_each_renderer(stream, Some(2)).await {
                let renderer = read.renderer;
                let error = read.result.expect_err(renderer);

                assert!(
                    matches!(
                        error,
                        AppError::Tui(TuiError::Worker(WorkerFailure::Exited { code: 2 }))
                    ),
                    "{renderer}, {stream:?}: {error:?}"
                );
                assert_eq!(error.exit_code(), 2, "{renderer}, {stream:?}");
            }
        }
    }

    #[tokio::test]
    async fn dev_and_remote_step_after_the_worker_runs_whatever_its_exit() {
        for exit in [Some(0), Some(1), None] {
            let run = run_stand_in_ssh_worker(exit).await;
            assert_eq!(
                run.order,
                ["worker ended", "step after the worker"],
                "a worker that ends by {exit:?}"
            );
        }
    }

    #[test]
    fn require_yes_when_non_tui_only_blocks_the_no_tty_no_yes_case() {
        // TUI is selected: yes is irrelevant, the prompt has a place to
        // render.
        assert!(require_yes_when_non_tui(true, false).is_ok());
        assert!(require_yes_when_non_tui(true, true).is_ok());
        // Plain mode + --yes: prompts get auto-acked, no interaction needed.
        assert!(require_yes_when_non_tui(false, true).is_ok());
        // Plain mode without --yes is the one case we refuse: there's
        // nowhere to display the prompt and stdin isn't a user. `--json`
        // is refused the same way, being no TUI.
        assert!(matches!(
            require_yes_when_non_tui(false, false),
            Err(AppError::NeedsYesForNonTty)
        ));
    }
}
