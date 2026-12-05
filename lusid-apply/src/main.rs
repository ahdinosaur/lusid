//! `lusid-apply` CLI entry point. Tracing goes to stderr so stdout stays
//! clean for the [`AppUpdate`](lusid_apply_stdio::AppUpdate) JSON stream,
//! whose final event says how the run ended. The error of a failed run is
//! in that event, and logged here after it.
//!
//! Exit codes:
//! - `0` on a clean run (apply, `--preview` or `--parse-only`). A preview
//!   exits `0` whether or not its change set holds a change.
//! - `1` on plan / validation / cycle / secrets / host-path errors - the
//!   plan or its declared targets are wrong.
//! - `2` on IO / context / system / JSON-parameter errors - the operator's
//!   environment is wrong - and on a `--select` name that names no atom of
//!   the plan, as on a command line that does not read. A `--plan` that
//!   lies outside the project at `--root` is such a command line, and
//!   writes no stream.
//! - `3` where the change set of `--change-set` was not applied in full:
//!   it was refused before any probe, or the run stopped at an epoch that
//!   is not as it approved: the machine or the plan has changed since the
//!   preview, or the preview could not know or predict what the epoch
//!   holds. A fresh preview gives a change set that fits.
//! - `130` on user abort at a per-epoch confirm prompt (mirrors the SIGINT
//!   convention so shells / CI can distinguish "operator said no" from
//!   "something broke").

use clap::Parser;
use lusid_plan::SelectionName;
use std::path::PathBuf;
use tracing::{debug, error};
use tracing_subscriber::{EnvFilter, fmt};

use lusid_apply::{ApplyError, ApplyOptions, Approval, Mode, apply, plan_in_project};

#[derive(Parser, Debug)]
#[command(name = "lusid-apply", about = "Apply a Lusid plan.", version)]
struct Cli {
    /// Absolute or relative path to the project's directory on this
    /// machine: the one that holds `lusid.toml`, or where its plan files
    /// were staged.
    #[arg(long = "root")]
    root_path: PathBuf,

    /// Absolute or relative path to the .lusid plan file, which lies in
    /// the root. Its location relative to the root is its name, which is
    /// what an error and the stream call it. A nested plan is named the
    /// same way, by its `module` string resolved against the name of the
    /// file that calls it.
    #[arg(long = "plan")]
    plan_path: PathBuf,

    /// Parameters as a JSON string (top-level object).
    ///
    /// SECURITY: this string lands in the process's `argv[]` and is
    /// visible to any UID on the host via `/proc/<pid>/cmdline` (and
    /// `ps`). Do NOT pass secret values here. For sensitive material,
    /// use the `@resource/secret` resource - it resolves plaintext from
    /// the decrypted bundle on `Context`, which never crosses an
    /// argv boundary.
    #[arg(long = "params")]
    params_json: Option<String>,

    /// Path to the SSH private key used to decrypt project secrets. Omit
    /// to run without secrets (plans referencing `@resource/secret` will
    /// fail at apply time).
    #[arg(long = "identity")]
    identity_path: Option<PathBuf>,

    /// Directory containing `lusid-secrets.toml` and `*.age` ciphertexts.
    /// Defaults to `<root>/secrets`.
    #[arg(long = "secrets-dir")]
    secrets_dir: Option<PathBuf>,

    /// Decrypt every `*.age` under `--secrets-dir` with `--identity`,
    /// ignoring `lusid-secrets.toml`. Used on remote / dev-apply targets
    /// where the host has already filtered the ciphertext set to exactly
    /// what this guest should decrypt. Requires `--identity`.
    #[arg(long = "guest-mode")]
    guest_mode: bool,

    /// Parse and validate the plan without probing target state or running
    /// any operation. Emits the resource-params and atoms tree to stdout,
    /// runs `compute_epochs` to catch cyclic dependencies, then exits.
    #[arg(long = "parse-only")]
    parse_only: bool,

    /// Probe every atom of the plan and change nothing: no confirm is
    /// asked and no operation is run. Emits what the whole plan would
    /// change as one `ChangeSet` event, with its digest, before the final
    /// event. A probe is a read, but for a `@resource/command` item, whose
    /// probe runs the plan's own `is_installed`.
    #[arg(long = "preview", conflicts_with_all = ["parse_only", "yes"])]
    preview: bool,

    /// Skip the per-epoch confirm prompt; auto-ack every epoch as Apply.
    /// Without this flag, the apply pauses before each non-empty epoch
    /// emits `EpochReady` and reads one line of [`AckAction`] JSON from
    /// stdin to decide whether to proceed.
    #[arg(long = "yes", short = 'y')]
    yes: bool,

    /// Apply exactly the change set in this file, which a `--preview` of
    /// the same plan gave: the value of its `ChangeSet` event, as JSON.
    /// The change set is the approval, so no confirm is asked and stdin is
    /// not read. The run stops before the first operation of an epoch
    /// that is not as the change set holds it. Refused beside `--yes`,
    /// which would approve what the change set does not hold.
    #[arg(long = "change-set", conflicts_with_all = ["parse_only", "preview", "yes"])]
    change_set: Option<PathBuf>,

    /// Cover only the atoms this name selects and every atom they require.
    /// May be given more than once.
    ///
    /// NAME is an atom's key, as `apt:curl`, or a path, as `web/nginx`. A
    /// path names the atoms of the item at it, or every atom under the
    /// plan call at it. An atom that is left out is neither probed nor
    /// changed, what depends on a selected atom among them. A name that
    /// names no atom fails the run before any probe. Refused beside
    /// `--change-set`, which holds the selection of its own preview.
    #[arg(long = "select", value_name = "NAME", conflicts_with_all = ["parse_only", "change_set"])]
    select: Vec<SelectionName>,

    /// Log level (e.g., trace, debug, info, warn, error). Default: info.
    #[arg(long = "log", default_value = "info")]
    log: String,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    install_tracing(&cli.log);
    debug!(cli = ?cli, "parsed cli");

    // A `--plan` that lies outside the project at `--root` is a command
    // line the worker cannot use, so it ends as one that does not read:
    // with no stream.
    let (root_path, plan_id) = match plan_in_project(&cli.root_path, &cli.plan_path) {
        Ok(found) => found,
        Err(err) => {
            error!("{err}");
            std::process::exit(2);
        }
    };
    let options = ApplyOptions {
        root_path,
        plan_id,
        params_json: cli.params_json,
        identity_path: cli.identity_path,
        secrets_dir: cli.secrets_dir,
        guest_mode: cli.guest_mode,
        mode: if cli.parse_only {
            Mode::ParseOnly
        } else if cli.preview {
            Mode::Preview {
                selection: cli.select,
            }
        } else {
            let selection = cli.select;
            let approval = match (cli.change_set, cli.yes) {
                (Some(path), _) => Approval::ChangeSet(path),
                (None, true) => Approval::Yes { selection },
                (None, false) => Approval::Asked { selection },
            };
            Mode::Apply { approval }
        },
    };

    if let Err(err) = apply(options).await {
        error!("{err}");
        std::process::exit(exit_code(&err));
    }
}

/// Map [`ApplyError`] to a process exit code. `1` means the plan or its
/// declared targets are wrong (validation, key conflicts, cycles, missing
/// secrets, bad host-paths, probe / apply failures); `2` means the operator's
/// environment is wrong (IO, context, system inspection, JSON parameters),
/// or what the run was told to select names nothing in the plan;
/// `3` means the run's change set was not applied in full (it was refused,
/// or an epoch is not as it approved), which a fresh preview mends; `130` means the operator aborted the per-epoch confirm prompt
/// (mirrors the SIGINT convention). Kept as an exhaustive `match` so new
/// error variants force a deliberate classification.
fn exit_code(error: &ApplyError) -> i32 {
    match error {
        ApplyError::Context(_)
        | ApplyError::GetSystem(_)
        | ApplyError::JsonParameters(_)
        | ApplyError::SecretsDir(_)
        | ApplyError::RimuParameters(_)
        | ApplyError::JsonOutput(_)
        | ApplyError::ReadOperationStdio(_)
        | ApplyError::WriteStdout(_)
        | ApplyError::FlushStdout(_)
        | ApplyError::Selection(_) => 2,

        ApplyError::Plan(_)
        | ApplyError::KeyConflict(_)
        | ApplyError::MergeCycle(_)
        | ApplyError::Epoch(_)
        | ApplyError::ResourceState { .. }
        | ApplyError::OperationApply { .. }
        | ApplyError::Secrets(_)
        | ApplyError::HostPathValidation(_)
        | ApplyError::ResourcePrepare(_) => 1,

        ApplyError::ChangeSet { .. } | ApplyError::NotAsApproved { .. } => 3,

        ApplyError::AbortedByUser { .. } => 130,
    }
}

fn install_tracing(level: &str) {
    let filter = EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info"));
    fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_level(true)
        .with_ansi(true)
        .with_writer(std::io::stderr)
        .init();
}
