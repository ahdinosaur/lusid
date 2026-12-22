//! The way to a strict box: a machine whose sshd allows the key that
//! reaches it one command, the box's own worker, `lusid-apply --session`.
//!
//! Nothing is staged there and no other command is started. Every start
//! is a session of that one command, and what the start is goes on its
//! stdin, the session's opening: lusid's version of the stream, the
//! request, which stands where the worker's command line stood
//! ([`Job::request`]), each file the remote way would have staged, and the
//! line that begins. `lusid-apply/README.md`, "A session", has the
//! opening, and `lusid-apply/src/opening.rs` reads one.
//!
//! The box's worker writes its own version first, before it reads
//! anything. So a session is opened in two steps: the box's version is
//! read and held to this lusid's, and only then is anything sent. A box
//! of another version is refused with both numbers and is sent nothing,
//! and so is a box that is not strict, whose shell finds no such command.
//!
//! [`Forced`] stands where sshd stands for a test of the `lusid` binary.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use lusid_apply_stdio::{LINE_MAX, RunEnding, STREAM_VERSION, StreamError, StreamReader};
use lusid_secrets::ReencryptedSecret;
use lusid_system::NoWindowsCase;

use crate::leave::Watched;
use crate::reach::{
    CHANGE_SET_FILE, Job, Ran, Session, Volume, Way, Worker, WorkerCommand, end, exit_of,
};
use crate::{AppError, Forwarding, followed_through_its_record};

/// The mode of the file `found` is of, its nine permission bits among
/// it.
#[cfg(unix)]
fn mode_of(found: &std::fs::Metadata) -> Result<u32, NoWindowsCase> {
    use std::os::unix::fs::PermissionsExt as _;

    Ok(found.permissions().mode())
}

/// Windows's case: refused, by name. A file there has no mode.
#[cfg(windows)]
fn mode_of(_found: &std::fs::Metadata) -> Result<u32, NoWindowsCase> {
    Err(NoWindowsCase {
        piece: "a file's mode",
    })
}

/// The request's name among a session's files, the first of them, and the
/// two directories its other files lie under: as the box's worker names
/// them (`lusid-apply/src/opening.rs`).
const REQUEST_FILE: &str = "request.json";
const PROJECT_DIR: &str = "project";
const SECRETS_DIR: &str = "secrets";

/// The mode of the request, of a secret and of the change set among a
/// session's files: their owner's alone, as the remote way stages them.
const OWNERS_ALONE: u32 = 0o600;

/// The mode of each directory a session sends. An upload makes a
/// directory with the machine's default and keeps none of its bits, so a
/// session sends each one the same.
const DIRECTORY_MODE: u32 = 0o755;

/// How much of what a box wrote on its stderr a refusal quotes.
const QUOTED_LOG_MAX: u64 = 4096;

/// A test's door, which nothing a person is told of opens: the variable
/// of `lusid`'s own environment that holds a command line to start on
/// this machine wherever an entry with a `remote` would be reached over
/// SSH, as sshd starts a key's forced command ([`Forced`]). No connection
/// is made.
pub(crate) const FORCED_COMMAND: &str = "LUSID_FORCED_COMMAND";

/// The command a session asks sshd for. A strict box ignores what is
/// asked of it and starts this from its own image, with its own words. A
/// box that is not strict hands it to the login's shell, which finds no
/// such command, or finds a worker of the remote way's that knows no
/// `--session`.
pub(crate) fn session_command() -> WorkerCommand {
    WorkerCommand::new("lusid-apply", vec!["--session".to_owned()])
}

/// Start a session on the box of the machine `machine_id` names, and
/// read the first line its worker writes, the worker's version, which it
/// writes before it reads anything. The worker is handed back with
/// nothing sent, and its stdout at the line after.
///
/// A box of another version is refused with both numbers, and one whose
/// first line is no version is refused as no strict box, with how its
/// command ended and what it said. Either is sent nothing: its stdin is
/// ended.
async fn open<S: Session>(session: &mut S, machine_id: &str) -> Result<Worker, AppError> {
    let mut worker = session.start(&session_command()).await?;
    let mut stdout = BufReader::new(worker.stdout);
    // A version's line is under a hundred bytes. No more than a line of
    // an opening is held of a box that writes anything else.
    let mut first = Vec::new();
    let read = (&mut stdout)
        .take(LINE_MAX as u64)
        .read_until(b'\n', &mut first)
        .await;
    let version = match read {
        Ok(_) => StreamReader::new().read(&first),
        // A stdout that cannot be read says nothing of what the box is.
        Err(unread) => {
            end(&mut worker.stdin).await;
            return Err(AppError::ReadSshOutput(unread));
        }
    };
    let other = match version {
        Ok(Some(_)) => {
            worker.stdout = Box::pin(stdout);
            return Ok(worker);
        }
        Err(StreamError::UnknownVersion { read, known }) => Some((read, known)),
        Ok(None) | Err(_) => None,
    };
    // Nothing of an opening is written: the stdin's end is all the box
    // is sent.
    end(&mut worker.stdin).await;
    if let Some((box_version, lusid_version)) = other {
        return Err(AppError::BoxOfAnotherVersion {
            machine_id: machine_id.to_owned(),
            box_version,
            lusid_version,
        });
    }
    let mut said = String::from_utf8_lossy(&first).into_owned();
    // Both streams are read to their end, so that a command that writes
    // much is not held at a full buffer, and no more of its log is kept
    // than a refusal quotes.
    let mut log = Vec::new();
    let mut stderr = worker.stderr;
    let logged = async {
        let _ = (&mut stderr)
            .take(QUOTED_LOG_MAX)
            .read_to_end(&mut log)
            .await;
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    };
    let mut nowhere = tokio::io::sink();
    let written = tokio::io::copy(&mut stdout, &mut nowhere);
    let _ = tokio::join!(logged, written);
    said.push_str(&String::from_utf8_lossy(&log));
    let exit = match worker.ended.await {
        Ok(end) => exit_of(&end),
        Err(_) => None,
    };
    Err(AppError::NotAStrictBox {
        machine_id: machine_id.to_owned(),
        exit,
        said: said.trim_end().to_owned(),
    })
}

/// What a box's own worker said, where `stdout` is what a short command
/// of the remote way wrote and a worker wrote it: a strict box answers
/// any command with its worker, which opens its stdout with its version,
/// of whatever number, and then refuses a session that has no opening.
/// The words are that refusal's, from the stream of the run that never
/// began. `None` where no worker answered.
pub(crate) fn answered_by_a_worker(stdout: &str) -> Option<String> {
    let mut lines = stdout.lines();
    let first = lines.next()?;
    if let Ok(None) | Err(StreamError::NoVersion { .. }) =
        StreamReader::new().read(first.as_bytes())
    {
        return None;
    }
    let mut refused = StreamReader::new();
    for line in lines {
        if refused.read(line.as_bytes()).is_err() {
            break;
        }
    }
    Some(match refused.ending() {
        Some(RunEnding::Failed { error }) => error.message.clone(),
        _ => "nothing this lusid reads".to_owned(),
    })
}

/// Why an opening was not sent whole.
enum NotSent {
    /// What was to be sent could not be read on this machine. The start
    /// fails with it.
    Here(AppError),

    /// The box took no more: its worker refused the session at a part it
    /// had read, and ended. The worker's own stream says why.
    Refused(std::io::Error),
}

impl From<AppError> for NotSent {
    fn from(error: AppError) -> Self {
        NotSent::Here(error)
    }
}

/// A session's opening as it is written on a worker's stdin, part by
/// part, a file at a time: no more of a session than one file is held
/// here.
struct Opening<'a> {
    stdin: &'a mut Pin<Box<dyn AsyncWrite + Send>>,

    /// The names sent so far. The box's worker refuses a name twice, and
    /// two parts of what a plan reads may hold one file: a directory and
    /// a file below it.
    sent: BTreeSet<String>,
}

impl<'a> Opening<'a> {
    /// An opening on `stdin` that has said this lusid's version and sent
    /// `request` as its first file.
    async fn asking(
        stdin: &'a mut Pin<Box<dyn AsyncWrite + Send>>,
        request: &[u8],
    ) -> Result<Self, NotSent> {
        let mut opening = Self {
            stdin,
            sent: BTreeSet::new(),
        };
        let version = serde_json::json!({ "version": STREAM_VERSION });
        opening.write(format!("{version}\n").as_bytes()).await?;
        opening.file(REQUEST_FILE, OWNERS_ALONE, request).await?;
        Ok(opening)
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), NotSent> {
        self.stdin.write_all(bytes).await.map_err(NotSent::Refused)
    }

    /// Send the file `name`, of the mode `mode`, with `content`. A name
    /// that was sent is not sent again.
    async fn file(&mut self, name: &str, mode: u32, content: &[u8]) -> Result<(), NotSent> {
        if !self.sent.insert(name.to_owned()) {
            return Ok(());
        }
        let header = serde_json::json!({
            "put": name,
            "mode": format!("{:04o}", mode & 0o777),
            "bytes": content.len(),
        });
        self.write(format!("{header}\n").as_bytes()).await?;
        self.write(content).await
    }

    /// Send the directory `name`, with no file: the box's worker makes it
    /// where no file's name has passed through it.
    async fn directory(&mut self, name: &str) -> Result<(), NotSent> {
        let name = format!("{name}/");
        if !self.sent.insert(name.clone()) {
            return Ok(());
        }
        let header = serde_json::json!({
            "put": name,
            "mode": format!("{DIRECTORY_MODE:04o}"),
        });
        self.write(format!("{header}\n").as_bytes()).await
    }

    /// Send the file at `local` on this machine as `name`, with the nine
    /// permission bits it has here, so a script keeps its execute bit.
    async fn file_at(&mut self, local: &Path, name: &str) -> Result<(), NotSent> {
        let unread = |source| AppError::ReadToSend {
            path: local.to_path_buf(),
            source,
        };
        let content = tokio::fs::read(local).await.map_err(unread)?;
        let found = tokio::fs::metadata(local).await.map_err(unread)?;
        let mode = mode_of(&found).map_err(|refused| unread(refused.into()))?;
        self.file(name, mode, &content).await
    }

    /// Send the directory at `local` on this machine as `name`, and all
    /// below it, as an upload does (`sftp_upload_dir` in
    /// `ssh/src/sync.rs`): each directory, an empty one too, and each
    /// file, and no symlink and no other kind of file inside it. `local`
    /// itself is read through a symlink.
    async fn directory_at(&mut self, local: &Path, name: &str) -> Result<(), NotSent> {
        let mut left: Vec<(PathBuf, String)> = vec![(local.to_path_buf(), name.to_owned())];
        while let Some((dir, name)) = left.pop() {
            let unread = |source| AppError::ReadToSend {
                path: dir.clone(),
                source,
            };
            self.directory(&name).await?;
            let mut entries = tokio::fs::read_dir(&dir).await.map_err(unread)?;
            // Sorted, so that one project is one opening.
            let mut found = Vec::new();
            while let Some(entry) = entries.next_entry().await.map_err(unread)? {
                found.push((entry.file_name(), entry.file_type().await.map_err(unread)?));
            }
            found.sort_by(|(one, _), (other, _)| one.cmp(other));
            for (file_name, kind) in found {
                let path = dir.join(&file_name);
                let Some(file_name) = file_name.to_str() else {
                    return Err(AppError::NameToSend { path }.into());
                };
                let name = format!("{name}/{file_name}");
                if kind.is_dir() {
                    left.push((path, name));
                } else if kind.is_file() {
                    self.file_at(&path, &name).await?;
                } else {
                    tracing::warn!(
                        path = %path.display(),
                        "a symlink or a special file inside a directory is not sent to the box"
                    );
                }
            }
        }
        Ok(())
    }

    /// Send what a way that stages puts on a machine for `volume`, whose
    /// place there is its name in the session.
    async fn volume(&mut self, volume: Volume) -> Result<(), NotSent> {
        match volume {
            Volume::DirPath { local, remote } => self.directory_at(&local, &remote).await,
            Volume::FilePath { local, remote } => self.file_at(&local, &remote).await,
            Volume::FileBytes {
                local,
                permissions,
                remote,
            } => {
                let mode = permissions.unwrap_or(OWNERS_ALONE);
                self.file(&remote, mode, &local).await
            }
        }
    }

    /// End the opening with the line that begins. The stdin stays open:
    /// after this line it is where answers are written.
    async fn begin(mut self) -> Result<(), NotSent> {
        self.write(b"{\"begin\":true}\n").await?;
        self.stdin.flush().await.map_err(NotSent::Refused)
    }
}

/// Send on `stdin` the opening of a session that asks for a read of the
/// records, which holds `request` and no file.
///
/// A box that takes no more of it has refused the session, and its own
/// stream says why, so that is no failure here.
async fn send_read(stdin: &mut Pin<Box<dyn AsyncWrite + Send>>, request: &[u8]) {
    let sent = async { Opening::asking(stdin, request).await?.begin().await };
    if let Err(NotSent::Refused(error)) = sent.await {
        tracing::debug!(?error, "the box took no more of a session's opening");
    }
}

/// The way in to a strict box, over SSH: a run is one session of the
/// box's own worker, handed everything on its stdin, and so is the read
/// that follows it, a listing, a record and a cancel.
///
/// It stages nothing and starts no other command. The session's files
/// are what the remote way would have staged, under the names a run's
/// directory gives them: each file of [`Job::staged`] under `project/`,
/// each secret re-encrypted for the box's host key under `secrets/`, and
/// the change set of an apply held to one. The box's worker lands them in
/// a directory of its own in memory and removes it at the run's end, so
/// the way gives back its session and nothing else.
///
/// The run carries on by the box's own rule, and `lusid` follows it by a
/// second session, as the remote way does by a second start.
pub(crate) struct StrictWay<'a, S> {
    pub session: S,

    pub job: Job<'a>,

    /// The machine's id in `lusid.toml`, for a refusal to name.
    pub machine_id: &'a str,

    pub secrets: Forwarding<'a, Vec<ReencryptedSecret>>,

    /// What this process knows of the run it watches.
    pub watched: Arc<Watched>,
}

impl<S: Session> Way for StrictWay<'_, S> {
    async fn start(&mut self) -> Result<Worker, AppError> {
        // The request and the change set are written before any session
        // is opened, so a job that cannot be asked for reaches no box.
        let request = self.job.request()?;
        let change_set = self.job.change_set_file()?;
        let mut worker = open(&mut self.session, self.machine_id).await?;
        if self.job.mode.reads_the_records() {
            send_read(&mut worker.stdin, &request).await;
            return Ok(worker);
        }

        // The secrets are decrypted only once the box has said its
        // version, as the remote way decrypts them only where it stages
        // them.
        let secrets = match (&mut self.secrets).await {
            Ok(secrets) => secrets,
            Err(error) => {
                end(&mut worker.stdin).await;
                return Err(error);
            }
        };
        let mut files = self.job.staged(PROJECT_DIR);
        files.extend(secrets.into_iter().map(|secret| Volume::FileBytes {
            local: secret.ciphertext.into(),
            permissions: Some(OWNERS_ALONE),
            remote: format!("{SECRETS_DIR}/{}.age", secret.stem),
        }));
        files.extend(change_set.map(|bytes| Volume::FileBytes {
            local: bytes.into(),
            permissions: Some(OWNERS_ALONE),
            remote: CHANGE_SET_FILE.to_owned(),
        }));

        let Worker {
            mut stdin,
            stdout,
            stderr,
            ended,
            process,
        } = worker;
        // The opening is written while the worker's stream is read: the
        // run's first lines come once the box has read the line that
        // begins, and a box that refuses the session writes its refusal
        // and takes no more.
        let sent = {
            let mut sending = Box::pin(async {
                let mut opening = Opening::asking(&mut stdin, &request).await?;
                for file in files {
                    opening.volume(file).await?;
                }
                opening.begin().await
            });
            let (job, session, machine_id) = (&self.job, &mut self.session, self.machine_id);
            let unanswered = Worker {
                stdin: Box::pin(tokio::io::sink()),
                stdout,
                stderr,
                ended,
                process,
            };
            let mut following = Box::pin(followed_through_its_record(
                unanswered,
                &self.watched,
                async |run| {
                    let request = job.following_job(run).request()?;
                    let mut reader = open(session, machine_id).await?;
                    send_read(&mut reader.stdin, &request).await;
                    Ok(reader)
                },
            ));
            let mut sent: Option<Result<(), NotSent>> = None;
            let followed = loop {
                tokio::select! {
                    biased;
                    result = &mut sending, if sent.is_none() => {
                        let here = matches!(result, Err(NotSent::Here(_)));
                        sent = Some(result);
                        if here {
                            break None;
                        }
                    }
                    followed = &mut following => break Some(followed),
                }
            };
            // A run that was named began, so its box read the opening to
            // its last line, and what is left of the write is its flush.
            // Any other box has ended, and takes nothing more.
            if sent.is_none() && self.watched.named().is_some() {
                sent = Some(sending.await);
            }
            (followed, sent)
        };
        match sent {
            // What could not be read here was never sent, and neither was
            // the line that begins: the stdin's end tells the box so.
            (None, Some(Err(NotSent::Here(error)))) => {
                end(&mut stdin).await;
                Err(error)
            }
            (Some(followed), sent) => {
                if let Some(Err(NotSent::Refused(error))) = &sent {
                    tracing::debug!(?error, "the box took no more of a session's opening");
                }
                match followed {
                    Ok(followed) => Ok(Worker { stdin, ..followed }),
                    // The read that follows the run could not be started.
                    Err(error) => {
                        end(&mut stdin).await;
                        Err(error)
                    }
                }
            }
            (None, _) => unreachable!("the wait ends early only on what could not be read here"),
        }
    }

    /// The session alone: the box's worker gives back what it landed.
    async fn give_back(&mut self) {
        self.session.close().await;
    }
}

/// A [`Session`] that stands where sshd's forced command stands, on this
/// machine, with no connection: whatever it is asked to run or to start,
/// it starts the one command line it holds, as sshd starts a key's forced
/// command whatever a sender asks for, and it takes no upload, as a key
/// held to one command is given no SFTP. A test of the `lusid` binary
/// hands it the worker's binary through [`FORCED_COMMAND`], with the
/// words a box's image would write.
pub(crate) struct Forced {
    command: WorkerCommand,
}

impl Forced {
    /// The session the door asks for, where `lusid`'s environment opens
    /// it. A value that is no command line of a shell's, or holds no
    /// word, is refused by name.
    pub fn asked_for() -> Result<Option<Self>, AppError> {
        let Some(line) = std::env::var_os(FORCED_COMMAND) else {
            return Ok(None);
        };
        let refused = || AppError::ForcedCommand {
            line: line.to_string_lossy().into_owned(),
        };
        let words = shell_words::split(&line.to_string_lossy()).map_err(|_| refused())?;
        let (program, args) = words.split_first().ok_or_else(refused)?;
        Ok(Some(Self {
            command: WorkerCommand::new(program, args.to_vec()),
        }))
    }

    /// Start the forced command. Its process is not named to the caller:
    /// a worker on a box is no child `lusid` knows of.
    async fn started(&self) -> Result<Worker, AppError> {
        let worker = crate::reach::start_here(&self.command).await?;
        Ok(Worker {
            process: None,
            ..worker
        })
    }
}

impl Session for Forced {
    async fn run(&mut self, _command: &str) -> Result<Ran, AppError> {
        crate::reach::ran(self.started().await?).await
    }

    async fn put(&mut self, _volume: Volume) -> Result<(), AppError> {
        let refused = std::io::Error::other("a key held to one command is given no SFTP");
        Err(AppError::PutRefused(refused))
    }

    async fn start(&mut self, _command: &WorkerCommand) -> Result<Worker, AppError> {
        self.started().await
    }

    async fn hold(&mut self, _command: &WorkerCommand) -> Result<Worker, AppError> {
        self.started().await
    }

    async fn close(&mut self) {}
}

#[cfg(test)]
mod tests {
    // Rests on a mode, as the tests that use it do.
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    use lusid_apply::{EntryList, Read, Request, RequestedApproval, What};
    use lusid_apply_stdio::{ChangeSet, RunName};
    use lusid_machine::Machine;
    use lusid_plan::PlanId;

    use super::*;
    use crate::reach::stand_in::StandIn;
    use crate::reach::{Approval, Beside, Mode, run_worker};
    use crate::test_stream::{clean_stream, succeeded_line, version_line};
    use crate::tests::STAND_IN_BUDGET;
    use crate::worker::WorkerEnd;
    use crate::{Renderer, check};

    /// The one command a session is.
    const SESSION: &str = "start lusid-apply --session";

    /// What a box's worker writes for a session of a run that changed
    /// nothing and named no run: its own version, then the start's stream.
    fn session_of(stream: &str) -> String {
        format!("{}\n{stream}", version_line(STREAM_VERSION))
    }

    fn machine() -> Machine {
        toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
remote = { host = "web-a.invalid", strict = true }
"#,
        )
        .expect("the test's entry is one")
    }

    /// A job over the project at `root`, whose plan file is
    /// `plans/web.lusid`: an apply that answers itself.
    fn job(root: &Path) -> Job<'_> {
        Job {
            root,
            plan: PlanId::Path(PathBuf::from("plans/web.lusid")),
            beside: Vec::new(),
            secrets_place: None,
            log: "info",
            system: check::declared_system(&machine()),
            set: "web".parse().expect("the test's set is a name"),
            lock: None,
            list: EntryList::default(),
            params: None,
            mode: Mode::Apply {
                approval: Approval::Yes {
                    selection: Vec::new(),
                    answers: false,
                },
            },
        }
    }

    fn run_name() -> RunName {
        "20261206-023643-123-apply"
            .parse()
            .expect("the test's name is one")
    }

    /// The way to a strict box over `session`, for `job`, with `secrets`
    /// as what re-encryption gave.
    fn way<'a>(
        session: StandIn,
        job: Job<'a>,
        secrets: Vec<ReencryptedSecret>,
    ) -> StrictWay<'a, StandIn> {
        StrictWay {
            session,
            job,
            machine_id: "web",
            secrets: Box::pin(async move { Ok(secrets) }),
            watched: Watched::of("web"),
        }
    }

    /// Run a worker by `way` to its end, with what it wrote kept. Fails
    /// the test where the run hangs.
    async fn kept_of<W: Way>(way: W, label: &str) -> Result<Vec<u8>, AppError> {
        let mut kept = Vec::new();
        let renderer = Renderer::<tokio::io::Sink>::Kept(&mut kept);
        tokio::time::timeout(STAND_IN_BUDGET, run_worker(way, label, renderer, None))
            .await
            .expect("the stand-in worker ended")?;
        Ok(kept)
    }

    /// What was written on the stdin of each worker `steps` started, in
    /// order.
    fn sent(steps: &[String]) -> Vec<&str> {
        let written = steps.iter().filter_map(|step| step.strip_prefix("stdin "));
        written.collect()
    }

    /// Read `opening` as a box's worker reads a session, with its files
    /// landed in `dir`: the worker's own readers.
    fn landed(opening: &str, dir: &Path) -> Request {
        let mut input = opening.as_bytes();
        lusid_apply::read_version(&mut input).expect("the opening says the worker's version");
        let request = lusid_apply::read_rest(&mut input, dir).expect("the opening reads");
        assert!(input.is_empty(), "nothing follows the line that begins");
        request
    }

    /// A scratch project: the plan file in `plans`, beside it a script
    /// that may be run, an empty directory and a symlink, and outside
    /// that directory a source and the lock.
    // Rests on a mode and a symlink, as the tests that use it do.
    #[cfg(unix)]
    fn project() -> tempfile::TempDir {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        let at = |place: &str| project.path().join(place);
        std::fs::create_dir_all(at("plans/empty")).unwrap();
        std::fs::create_dir(at("files")).unwrap();
        std::fs::write(at("plans/web.lusid"), "the plan").unwrap();
        std::fs::write(at("plans/run.sh"), "#!/bin/sh\n").unwrap();
        let may_run = std::fs::Permissions::from_mode(0o750);
        std::fs::set_permissions(at("plans/run.sh"), may_run).unwrap();
        std::os::unix::fs::symlink("web.lusid", at("plans/link")).unwrap();
        std::fs::write(at("files/motd"), "hello\n").unwrap();
        std::fs::write(at("web.lock"), "the lock").unwrap();
        // Whatever the umask of the test's shell.
        for file in ["plans/web.lusid", "files/motd", "web.lock"] {
            let plain = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(at(file), plain).unwrap();
        }
        project
    }

    /// Every file and directory under `dir`, by its place there, a
    /// directory with a `/` after it, each with its nine permission bits.
    // Rests on a mode and a symlink, as the tests that use it do.
    #[cfg(unix)]
    fn listing(dir: &Path) -> Vec<(String, u32)> {
        fn walk(root: &Path, dir: &Path, found: &mut Vec<(String, u32)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let place = path.strip_prefix(root).unwrap().display().to_string();
                let mode = meta.permissions().mode() & 0o777;
                if meta.is_dir() {
                    found.push((format!("{place}/"), mode));
                    walk(root, &path, found);
                } else {
                    found.push((place, mode));
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, dir, &mut found);
        found.sort();
        found
    }

    // Rests on a mode and a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_way_to_a_strict_entry_stages_nothing_and_starts_one_command_which_is_sent_the_run_whole_on_its_stdin()
     {
        let project = project();
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let job = Job {
            beside: vec![Beside::File(PathBuf::from("files/motd"))],
            lock: Some(PathBuf::from("web.lock")),
            mode: Mode::Apply {
                approval: Approval::ChangeSet {
                    change_set,
                    answers: false,
                    name: "web.json".to_owned(),
                },
            },
            ..job(project.path())
        };
        let secret = ReencryptedSecret {
            stem: "api_token".to_owned(),
            ciphertext: b"sealed".to_vec(),
        };
        let stream = session_of(&clean_stream());
        let session = StandIn::new(&stream, WorkerEnd::Channel(Some(0))).keeping_what_is_sent();
        let steps = session.steps();

        let kept = kept_of(way(session, job, vec![secret]), "apply web").await;

        // The stream after the box's version is the run's, whole.
        assert_eq!(
            kept.expect("the run ended cleanly"),
            clean_stream().as_bytes()
        );
        // One start of the one command, with no word of the run on its
        // line, and nothing run, put or held beside it.
        let steps = steps.taken();
        assert_eq!(steps.len(), 4, "{steps:?}");
        assert_eq!(steps[0], SESSION);
        assert!(steps[1].starts_with("stdin {\"version\":"), "{steps:?}");
        assert_eq!(steps[2..], ["the worker ended", "close"]);

        // What was sent reads as a session, to its last byte, and lands
        // what the remote way stages: the plan's directory with the
        // script's bits and the empty directory and no symlink, the
        // source, the lock, the secret and the change set.
        let dir = tempfile::TempDir::new().expect("create the session's directory");
        let request = landed(sent(&steps)[0], dir.path());
        let Request::Run(request) = request else {
            panic!("the request is a run's: {request:?}");
        };
        assert_eq!(request.plan, Path::new("plans/web.lusid"));
        assert_eq!(request.lock.as_deref(), Some(Path::new("web.lock")));
        assert_eq!(
            listing(dir.path()),
            [
                ("change-set.json", 0o600),
                ("project/", 0o755),
                ("project/files/", 0o755),
                ("project/files/motd", 0o644),
                ("project/plans/", 0o755),
                ("project/plans/empty/", 0o755),
                ("project/plans/run.sh", 0o750),
                ("project/plans/web.lusid", 0o644),
                ("project/web.lock", 0o644),
                ("request.json", 0o600),
                ("secrets/", 0o755),
                ("secrets/api_token.age", 0o600),
            ]
            .map(|(place, mode)| (place.to_owned(), mode))
        );
        let read = |place: &str| std::fs::read(dir.path().join(place)).unwrap();
        assert_eq!(read("project/plans/web.lusid"), b"the plan");
        assert_eq!(read("secrets/api_token.age"), b"sealed");
    }

    /// A run that named itself is followed by a second session of the
    /// same command, whose request is the read that follows it.
    // Rests on a mode and a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_a_strict_box_named_is_followed_by_a_second_session_of_the_one_command() {
        let project = project();
        let stream = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunStarted\":{{\"run\":\"{}\",\"kind\":\"Apply\",\"plan\":\"plans/web.lusid\",\"selection\":[],\"change_set\":null}}}}}}\n\
             {}\n",
            version_line(STREAM_VERSION),
            run_name(),
            succeeded_line(2)
        );
        let session =
            StandIn::new(&session_of(&stream), WorkerEnd::Channel(Some(0))).keeping_what_is_sent();
        let steps = session.steps();

        let kept = kept_of(way(session, job(project.path()), Vec::new()), "apply web").await;

        assert_eq!(kept.expect("the run ended cleanly"), stream.as_bytes());
        let steps = steps.taken();
        let started = steps.iter().filter(|step| step.starts_with("start "));
        assert_eq!(started.collect::<Vec<_>>(), [SESSION, SESSION], "{steps:?}");
        let off_the_session = |step: &&String| {
            ["run ", "put ", "hold "]
                .iter()
                .any(|kind| step.starts_with(kind))
        };
        assert_eq!(steps.iter().filter(off_the_session).count(), 0, "{steps:?}");
        let sent = sent(&steps);
        let dir = tempfile::TempDir::new().expect("create the session's directory");
        assert!(matches!(landed(sent[0], dir.path()), Request::Run(_)));
        let dir = tempfile::TempDir::new().expect("create the session's directory");
        let follows = landed(sent[1], dir.path());
        let expected = Read::Show {
            run: run_name(),
            from: 0,
            within: None,
            follow: true,
            answers: false,
        };
        assert!(
            matches!(&follows, Request::Read { read, .. } if *read == expected),
            "{follows:?}"
        );
    }

    // Rests on a mode and a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_strict_box_of_another_version_is_refused_with_both_versions_and_one_that_is_not_strict_by_name_and_neither_is_sent_anything()
     {
        let project = project();
        let other = STREAM_VERSION + 1;
        let stream = format!("{}\n{}", version_line(other), clean_stream());
        let session = StandIn::new(&stream, WorkerEnd::Channel(Some(0))).keeping_what_is_sent();
        let steps = session.steps();

        let refused = kept_of(way(session, job(project.path()), Vec::new()), "apply web")
            .await
            .expect_err("a box of another version is refused");

        assert!(
            matches!(
                &refused,
                AppError::BoxOfAnotherVersion { machine_id, box_version, lusid_version }
                    if machine_id == "web" && *box_version == other
                        && *lusid_version == STREAM_VERSION
            ),
            "{refused:?}"
        );
        let said = refused.to_string();
        assert!(
            said.contains(&format!("version {other} of the stream")),
            "{said}"
        );
        assert!(
            said.contains(&format!("this lusid speaks version {STREAM_VERSION}")),
            "{said}"
        );
        // The session's stdin was ended with nothing written on it.
        assert_eq!(steps.taken(), [SESSION, "stdin ", "close"]);

        // A box whose shell finds no such command writes no version.
        let session = StandIn::new("", WorkerEnd::Channel(Some(127))).keeping_what_is_sent();
        let steps = session.steps();
        let refused = kept_of(way(session, job(project.path()), Vec::new()), "apply web")
            .await
            .expect_err("a box that is not strict is refused");
        assert!(
            matches!(
                &refused,
                AppError::NotAStrictBox { machine_id, exit: Some(127), .. } if machine_id == "web"
            ),
            "{refused:?}"
        );
        let said = refused.to_string();
        assert!(said.contains("says its box is strict"), "{said}");
        assert!(said.contains("lusid sent it nothing"), "{said}");
        assert_eq!(
            steps.taken(),
            [SESSION, "stdin ", "the worker ended", "close"]
        );
    }

    #[test]
    fn a_short_command_s_stdout_that_opens_with_a_worker_s_version_was_answered_by_a_box_s_own_worker()
     {
        // What a box's worker writes for a session with no opening.
        let refusal = "the session does not open with the sender's version of the stream";
        let refused = format!(
            "{}\n{}\n{{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunEnded\":{{\"Failed\":{{\"error\":{{\"kind\":\"Session\",\"part\":\"Version\",\"message\":\"{refusal}\"}}}}}}}}}}\n",
            version_line(STREAM_VERSION),
            version_line(STREAM_VERSION),
        );
        assert_eq!(answered_by_a_worker(&refused).as_deref(), Some(refusal));
        // A worker of another version answered all the same.
        let other = format!("{}\n", version_line(STREAM_VERSION + 1));
        assert!(answered_by_a_worker(&other).is_some());
        // A command of the remote way's own writes nothing there, and a
        // shell that failed writes no version.
        assert_eq!(answered_by_a_worker(""), None);
        assert_eq!(
            answered_by_a_worker("mkdir: cannot create directory\n"),
            None
        );
    }

    /// A read sends its request and no file, and decrypts no secret.
    // Rests on a mode and a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_of_a_strict_box_s_records_is_a_session_whose_opening_holds_the_request_alone() {
        const LISTING: &str = "{\"runs\":[]}\n";
        let project = project();
        let job = Job {
            mode: Mode::Runs(Read::List),
            ..job(project.path())
        };
        let session =
            StandIn::new(&session_of(LISTING), WorkerEnd::Channel(Some(0))).keeping_what_is_sent();
        let steps = session.steps();
        let way = StrictWay {
            secrets: Box::pin(async { panic!("the project's secrets were asked for") }),
            ..way(session, job, Vec::new())
        };

        let kept = kept_of(way, "runs web").await;

        assert_eq!(kept.expect("the read ended cleanly"), LISTING.as_bytes());
        let steps = steps.taken();
        assert_eq!(
            steps,
            [
                SESSION.to_owned(),
                format!(
                    "stdin {{\"version\":{STREAM_VERSION}}}\n\
                     {{\"bytes\":31,\"mode\":\"0600\",\"put\":\"request.json\"}}\n\
                     {{\"log\":\"info\",\"request\":\"list\"}}{{\"begin\":true}}\n"
                ),
                "the worker ended".to_owned(),
                "close".to_owned(),
            ]
        );
    }

    /// A file that cannot be read here fails the start, with the line
    /// that begins never sent: the box begins no run.
    // Rests on a mode and a symlink, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_of_the_project_that_cannot_be_read_fails_the_start_before_the_line_that_begins()
    {
        let project = project();
        let job = Job {
            beside: vec![Beside::File(PathBuf::from("files/missing"))],
            ..job(project.path())
        };
        let stream = session_of(&clean_stream());
        // The box's worker waits on the rest of the opening.
        let (let_go, held) = tokio::sync::watch::channel(());
        let session = StandIn::new(&stream, WorkerEnd::Channel(Some(2)))
            .keeping_what_is_sent()
            .in_flight_until(held);
        let steps = session.steps();

        let failed = kept_of(way(session, job, Vec::new()), "apply web")
            .await
            .expect_err("the start fails");
        drop(let_go);

        assert!(
            matches!(&failed, AppError::ReadToSend { path, .. } if path.ends_with("files/missing")),
            "{failed:?}"
        );
        let steps = steps.taken();
        let written = sent(&steps)[0];
        assert!(written.contains("project/plans/web.lusid"), "{written}");
        assert!(!written.contains("begin"), "{written}");
    }

    /// The request holds each word the command line hands a worker, less
    /// every word that names a place on the box: each is read here by the
    /// worker's own reader of a request, and held to the job.
    #[test]
    fn the_request_of_each_job_reads_in_the_worker_as_what_its_command_line_says() {
        let root = Path::new("/project");
        let params: toml::Value = toml::from_str("greeting = \"hello\"").unwrap();
        let kinds = r#"[{"key":"file:/etc/motd","change":"modified"}]"#;
        let names = |names: &[&str]| -> Vec<lusid_plan::SelectionName> {
            names.iter().map(|name| name.parse().unwrap()).collect()
        };
        let full = Job {
            secrets_place: Some(PathBuf::from("secrets")),
            lock: Some(PathBuf::from("locks/web.lock")),
            list: EntryList::told(true, Some(kinds)).expect("the kinds read"),
            params: Some(&params),
            log: "debug",
            ..job(root)
        };
        let run_of = |job: &Job| {
            let request = job.request().expect("the request is written");
            match Request::parse(&request).expect("the worker reads the request") {
                Request::Run(run) => *run,
                read => panic!("a run's request: {read:?}"),
            }
        };

        // Every key of a run, as the entry gave it.
        let asked = Job {
            mode: Mode::Apply {
                approval: Approval::Asked {
                    selection: names(&["web", "db"]),
                },
            },
            ..full.clone()
        };
        let read = run_of(&asked);
        assert_eq!(read.plan, Path::new("plans/web.lusid"));
        assert_eq!(read.system, full.system);
        assert_eq!(read.set, full.set);
        assert_eq!(read.params.as_deref(), Some(r#"{"greeting":"hello"}"#));
        assert_eq!(
            EntryList::told(read.listed, read.kinds.as_deref()).expect("the kinds read"),
            full.list
        );
        assert_eq!(read.lock.as_deref(), Some(Path::new("locks/web.lock")));
        assert_eq!(read.secrets.as_deref(), Some(Path::new("secrets")));
        assert_eq!(read.log.as_deref(), Some("debug"));
        // An apply that asks is answered by its starter, always.
        assert!(read.answers);
        let selection = names(&["web", "db"]);
        assert_eq!(
            read.what,
            What::Apply(RequestedApproval::Asked {
                selection: selection.clone()
            })
        );

        // What each other run is, and whether its starter answers.
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let modes = [
            (
                Mode::Apply {
                    approval: Approval::Yes {
                        selection: selection.clone(),
                        answers: true,
                    },
                },
                What::Apply(RequestedApproval::Yes {
                    selection: selection.clone(),
                }),
                true,
            ),
            (
                Mode::Apply {
                    approval: Approval::ChangeSet {
                        change_set,
                        answers: false,
                        name: "web.json".to_owned(),
                    },
                },
                What::Apply(RequestedApproval::ChangeSet {
                    name: Some("web.json".to_owned()),
                }),
                false,
            ),
            (
                Mode::Preview {
                    selection: selection.clone(),
                    answers: true,
                },
                What::Preview { selection },
                true,
            ),
            (Mode::Parse, What::Parse, false),
        ];
        for (mode, what, answers) in modes {
            let read = run_of(&Job {
                mode,
                ..full.clone()
            });
            assert_eq!(read.what, what);
            assert_eq!(read.answers, answers, "{what:?}");
        }
        // The preview that writes a lock is held to none, as `held_lock`
        // hands it none.
        let writes = Job {
            lock: None,
            mode: Mode::WriteLock { answers: true },
            ..full.clone()
        };
        let read = run_of(&writes);
        assert_eq!((read.what, read.answers), (What::WriteLock, true));

        // A job that says the least: no key the entry did not write.
        let least = run_of(&job(root));
        assert_eq!(least.params, None);
        assert_eq!((least.listed, least.kinds), (false, None));
        assert_eq!((least.lock, least.secrets), (None, None));

        // Each read of the records is the read the job holds.
        let show = |from, within, follow, answers| Read::Show {
            run: run_name(),
            from,
            within,
            follow,
            answers,
        };
        let reads = [
            Read::List,
            show(0, None, false, false),
            show(3, None, true, false),
            show(0, None, true, true),
            show(3, Some(40), false, false),
            Read::Cancel { run: run_name() },
        ];
        for read in reads {
            let job = Job {
                mode: Mode::Runs(read.clone()),
                ..full.clone()
            };
            let request = job.request().expect("the request is written");
            let parsed = Request::parse(&request).expect("the worker reads the request");
            assert!(
                matches!(&parsed, Request::Read { read: asked, log } if *asked == read
                    && log.as_deref() == Some("debug")),
                "{read:?}: {parsed:?}"
            );
        }
    }
}
