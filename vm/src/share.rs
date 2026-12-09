//! A VM's share: one directory of this machine that the guest mounts at
//! the path it has here, read-only, by virtiofs.
//!
//! - **The daemon.** One `virtiofsd` serves the directory, started before
//!   QEMU as the user who starts the VM. It refuses every write on this
//!   machine's side (`--readonly`), so a guest that mounts the share again
//!   as writable still writes nothing. It shows this user's files as those
//!   of the guest's uid and gid 1000, which is the login of a VM
//!   ([`GUEST_ID`]). It leads a process group of its own, so a signal to
//!   `lusid`'s group does not reach it, and it outlives `lusid` as QEMU
//!   does.
//! - **It ends with its QEMU.** `virtiofsd` serves one connection and ends
//!   when that closes, so a QEMU that is killed, and a guest that powers
//!   off, take it along. [`end_daemon`] ends one that is still there.
//! - **Whether it runs** is read from the process `fs.pid` names:
//!   it is the daemon where its command line holds the instance's socket.
//!   The number alone does not say so, as with `qemu.pid`.
//! - **The mount** is made over SSH, as the VM's login, at each run: a
//!   guest that was started again has lost it. It is made where it is not
//!   there, and never over a directory that holds files.
//!
//! What `virtiofsd` does is what Debian's 1.13.2-1+deb13u1 was seen to do
//! and what its `--help` says, on Linux 6.12 with QEMU 10.0.13. The guests
//! it was seen with are Debian 13's and Arch's, whose kernels have virtiofs
//! built in.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::{Gid, Pid, Uid, getgid, getuid};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::sleep;

use lusid_fs::{self as fs, FsError};
use lusid_ssh::{
    ChannelExit, HostKeyVerification, Ssh, SshConnectOptions, SshConnectRetry, SshError,
    SshKeypair, SshKeypairError,
};

use crate::instance::{Vm, VmPaths};

/// The name the guest mounts the share by.
pub(crate) const TAG: &str = "share";

/// The uid and the gid whose files the guest sees this user's as: those of
/// a VM's login. The daemon is told before the guest is up, so the number
/// is fixed here and held in the guest by the mount, which refuses a login
/// with another uid.
///
/// Seen in Debian 13's image, with cloud-init 25.1.4, and in Arch's, with
/// cloud-init 26.2: the image's own login is 1000 and 1000, and so is a
/// login the seed names with a primary group the image lacks. A login whose
/// primary group the image holds already, as `users`, has the uid 1000 and
/// that group's gid: it owns the files, and reads their group as the number
/// 1000.
pub(crate) const GUEST_ID: u32 = 1000;

/// How long the mount waits for the VM's SSH server.
const SSH_TIMEOUT: Duration = Duration::from_secs(180);

/// What went wrong with a VM's share: its daemon could not be started or
/// ended, or its guest did not mount it.
#[derive(Error, Debug)]
pub enum ShareError {
    /// The daemon's directory in the instance could not be removed or
    /// read: its mode or its owner is not this user's to change.
    #[error("failed to prepare the directory of the share's daemon: {0}")]
    Fs(#[from] FsError),

    /// A VM with a share was started by a context that looked for no
    /// daemon. A fault of this crate's: the context of a VM with a share
    /// looks for one.
    #[error("the VM has a share, and no `virtiofsd` was looked for to serve it")]
    DaemonNotLookedFor,

    /// A file of the daemon's could not be made or read.
    #[error("failed to make or read {}, a file of the share's daemon: {source}", path.display())]
    DaemonFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The program that was found could not be run, as one whose mode
    /// lets another user run it and not this one, or could not be asked
    /// whether it still runs.
    #[error("failed to start `virtiofsd`, {}: {source}", program.display())]
    StartDaemon {
        program: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The daemon ended before it listened, so the VM was not started.
    /// What it wrote says why.
    #[error("`virtiofsd` ended before it listened for the VM, {status}, and wrote: {}", said(.log))]
    DaemonEnded { status: ExitStatus, log: String },

    /// The daemon's processes could not be signaled. They are this
    /// user's, so this is no refusal of the system's a person can mend.
    #[error("failed to end the share's `virtiofsd`: {0}")]
    EndDaemon(#[source] Errno),

    /// The share's path is no text, so no shell line in the guest can
    /// name it.
    #[error("the directory {} cannot be mounted in a VM: its path is not UTF-8", .0.display())]
    PathNotText(PathBuf),

    /// The key in the instance's directory could not be read.
    #[error("failed to load the VM's key, to mount its share: {0}")]
    Keypair(#[source] SshKeypairError),

    /// No session into the VM could be opened, or its command not
    /// started: the VM may still be booting past the wait, or be gone.
    #[error("failed to reach the VM over SSH, to mount its share: {0}")]
    Ssh(#[from] SshError),

    /// The session went while the mount was run, so whether the share
    /// is mounted is not known. The next run looks again.
    #[error("failed to read what the mount of the share wrote: {0}")]
    ReadMount(#[source] std::io::Error),

    /// The guest did not mount the share, so nothing is run in the VM.
    #[error(
        "the VM `{id}` did not mount this machine's {} at that path, read-only ({}): {}",
        share.display(),
        ended(*.exit),
        said(.stderr)
    )]
    NotMounted {
        id: String,
        share: PathBuf,
        exit: Option<u32>,
        stderr: String,
    },
}

fn said(words: &str) -> &str {
    if words.is_empty() { "nothing" } else { words }
}

fn ended(exit: Option<u32>) -> String {
    match exit {
        Some(status) => format!("the mount exited {status}"),
        None => "the mount ended with no exit status".to_owned(),
    }
}

/// The arguments of the daemon that serves `share` on `socket`, as the
/// user `host`.
///
/// `--cache never`: under the default, `auto`, the guest read a file that
/// was renamed over, which is how an editor saves, as it was before, for
/// up to two seconds: stale at once, new two seconds on. Under `never` it
/// reads the new file at once.
pub(crate) fn daemon_args(share: &Path, socket: &Path, host: (Uid, Gid)) -> Vec<OsString> {
    let (uid, gid) = host;
    let mut args: Vec<OsString> = vec!["--shared-dir".into(), share.into()];
    args.extend(["--socket-path".into(), socket.into()]);
    args.push("--readonly".into());
    args.extend(["--cache".into(), "never".into()]);
    args.extend([
        "--translate-uid".into(),
        format!("map:{GUEST_ID}:{uid}:1").into(),
    ]);
    args.extend([
        "--translate-gid".into(),
        format!("map:{GUEST_ID}:{gid}:1").into(),
    ]);
    args
}

/// The first process of the instance's daemon where the daemon runs: the
/// process `fs.pid` names, where its command line holds the
/// instance's socket. A process that ended and was not waited for has no
/// command line, and is none.
pub(crate) fn running_daemon(paths: &VmPaths<'_>) -> Option<Pid> {
    let pid: i32 = std::fs::read_to_string(paths.share_pid_path())
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let command_line = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let socket = paths.share_socket_path();
    command_line
        .split(|byte| *byte == 0)
        .any(|arg| arg == socket.as_os_str().as_bytes())
        .then(|| Pid::from_raw(pid))
}

/// End the instance's daemon where it runs, each process of its group,
/// and return once it is gone.
pub(crate) async fn end_daemon(paths: &VmPaths<'_>) -> Result<(), ShareError> {
    while let Some(leader) = running_daemon(paths) {
        match killpg(leader, Signal::SIGKILL) {
            // Gone between the look and the signal.
            Ok(()) | Err(Errno::ESRCH) => {}
            Err(errno) => return Err(ShareError::EndDaemon(errno)),
        }
        sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// Start the daemon that serves `share` to the instance, and return once
/// it listens on the instance's socket. A daemon of the instance that is
/// still there is ended first, and what it left removed.
///
/// The daemon's directory is its owner's alone, made so before anything
/// is in it: whoever reaches the socket reads the share.
pub(crate) async fn start_daemon(
    virtiofsd: &Path,
    paths: &VmPaths<'_>,
    share: &Path,
) -> Result<(), ShareError> {
    end_daemon(paths).await?;
    let dir = paths.share_dir();
    fs::remove_path(&dir).await?;
    let file = |path: PathBuf| move |source| ShareError::DaemonFile { path, source };
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(file(dir.clone()))?;
    let log_path = paths.share_log_path();
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(file(log_path.clone()))?;
    let socket = paths.share_socket_path();

    let mut command = Command::new(virtiofsd);
    command
        .args(daemon_args(share, &socket, (getuid(), getgid())))
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(file(log_path.clone()))?)
        .stderr(log)
        .process_group(0);
    tracing::debug!(cmd = ?command, "starting the share's virtiofsd");
    let mut daemon = command.spawn().map_err(|source| ShareError::StartDaemon {
        program: virtiofsd.to_path_buf(),
        source,
    })?;
    if let Some(pid) = daemon.id() {
        let pid_path = paths.share_pid_path();
        std::fs::write(&pid_path, format!("{pid}\n")).map_err(file(pid_path.clone()))?;
    }

    loop {
        if fs::path_exists(&socket).await? {
            return Ok(());
        }
        let ended = daemon
            .try_wait()
            .map_err(|source| ShareError::StartDaemon {
                program: virtiofsd.to_path_buf(),
                source,
            })?;
        if let Some(status) = ended {
            let log = std::fs::read_to_string(&log_path).map_err(file(log_path.clone()))?;
            return Err(ShareError::DaemonEnded {
                status,
                log: log.trim_end().to_owned(),
            });
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// What root runs in the guest to mount the share at `$1`. It holds no
/// single quote: it is handed to `sh -c` inside a pair.
const MOUNT_AS_ROOT: &str = r#"set -eu
if findmnt -n -t virtiofs -M "$1" >/dev/null; then exit 0; fi
if [ -d "$1" ] && [ -n "$(ls -A -- "$1")" ]; then
  echo "$1 holds files in the VM, which a mount there would hide" >&2
  exit 1
fi
mkdir -p -- "$1"
mount -t virtiofs -o ro share "$1""#;

/// The shell line the VM's login runs to mount the share at `share`, the
/// path the directory has on this machine.
///
/// - A login whose uid is not the one the daemon shows this user's files
///   as is refused: it would not own them.
/// - Where the path lies under the login's `home`, the login makes the
///   directories above the mount, so they are its own. Any other is made
///   by root.
/// - `sudo` is asked with no password, or with the login's on its stdin
///   where `asks` says the login has one.
pub(crate) fn mount_line(share: &str, home: &Path, asks: bool) -> String {
    debug_assert!(!MOUNT_AS_ROOT.contains('\''));
    let share_path = Path::new(share);
    let share = shell_words::quote(share);
    let as_login = if share_path != home && share_path.starts_with(home) {
        format!("mkdir -p -- {share} && ")
    } else {
        String::new()
    };
    let sudo = if asks { "sudo -S -p ''" } else { "sudo -n" };
    format!(
        "uid=$(id -u) && if [ \"$uid\" != {GUEST_ID} ]; then echo \"the VM's login has the uid \
         $uid, and the share shows this machine's files as those of the uid {GUEST_ID}\" >&2; \
         exit 1; fi && {as_login}{sudo} sh -c '{MOUNT_AS_ROOT}' sh {share}"
    )
}

/// Mount the VM's `share` in its guest where it is not mounted, over a
/// session of its own as the VM's login. A guest that does not mount it
/// fails the run by name.
pub(crate) async fn mount(vm: &Vm, share: &Path) -> Result<(), ShareError> {
    let Some(share_text) = share.to_str() else {
        return Err(ShareError::PathNotText(share.to_path_buf()));
    };
    let keypair = SshKeypair::load_or_create(&vm.dir)
        .await
        .map_err(ShareError::Keypair)?;
    let mut ssh = Ssh::connect(SshConnectOptions {
        private_key: keypair.private_key,
        addrs: (std::net::Ipv4Addr::LOCALHOST, vm.ssh_port),
        username: vm.user.clone(),
        timeout: SSH_TIMEOUT,
        retry: SshConnectRetry::Booting,
        // The VM's QEMU holds this port for as long as it runs (the
        // crate's README, "Another user of the machine").
        host_key_verification: HostKeyVerification::Disabled,
    })
    .await?;

    let line = mount_line(share_text, &vm.login().home, vm.login_password.is_some());
    let mut handle = ssh.command(&line).await?;
    {
        // The password where `sudo` asks, and the end of its stdin.
        let mut stdin = handle.channel.stdin();
        if let Some(password) = &vm.login_password {
            let line = format!("{password}\n");
            stdin
                .write_all(line.as_bytes())
                .await
                .map_err(ShareError::ReadMount)?;
        }
        stdin.shutdown().await.map_err(ShareError::ReadMount)?;
    }
    let (mut stdout, mut stderr) = (String::new(), String::new());
    tokio::try_join!(
        handle.stdout.read_to_string(&mut stdout),
        handle.stderr.read_to_string(&mut stderr)
    )
    .map_err(ShareError::ReadMount)?;
    let exit = handle.channel.wait().await?;
    if let Err(error) = ssh.disconnect().await {
        tracing::debug!(
            ?error,
            "the session that mounted the share did not disconnect"
        );
    }

    let exit = exit.as_ref().and_then(ChannelExit::status);
    if exit != Some(0) {
        return Err(ShareError::NotMounted {
            id: vm.id.clone(),
            share: share.to_path_buf(),
            exit,
            stderr: stderr.trim_end().to_owned(),
        });
    }
    tracing::info!(share = %share.display(), "the VM has its share mounted, read-only");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daemon_s_command_line_has_the_share_the_socket_readonly_no_cache_and_the_host_user_s_ids_as_the_login_s()
     {
        let args = daemon_args(
            Path::new("/home/mikey/repos/desk"),
            Path::new("/data/vm/instances/desk/share/fs.sock"),
            (Uid::from_raw(1001), Gid::from_raw(1002)),
        );

        assert_eq!(
            args,
            [
                "--shared-dir",
                "/home/mikey/repos/desk",
                "--socket-path",
                "/data/vm/instances/desk/share/fs.sock",
                "--readonly",
                "--cache",
                "never",
                "--translate-uid",
                "map:1000:1001:1",
                "--translate-gid",
                "map:1000:1002:1",
            ]
        );
    }

    #[test]
    fn the_mount_is_made_read_only_at_the_host_s_path_by_the_daemon_s_tag_where_it_is_not_there_and_never_over_files()
     {
        let line = mount_line("/srv/it's here/desk", Path::new("/home/mikey"), false);

        assert!(
            line.ends_with(r"' sh '/srv/it'\''s here/desk'"),
            "the path is one word of the line: {line}"
        );
        assert!(line.contains("sudo -n sh -c 'set -eu\n"), "{line}");
        assert!(
            line.contains(&format!("mount -t virtiofs -o ro {TAG} \"$1\"")),
            "{line}"
        );
        assert!(
            line.contains("if findmnt -n -t virtiofs -M \"$1\" >/dev/null; then exit 0; fi"),
            "a mount that is there is left: {line}"
        );
        assert!(line.contains("holds files in the VM"), "{line}");
        assert!(
            line.starts_with("uid=$(id -u) && if [ \"$uid\" != 1000 ]"),
            "{line}"
        );
    }

    #[test]
    fn the_directories_above_a_mount_under_the_login_s_home_are_made_by_the_login_and_any_other_by_root()
     {
        let home = Path::new("/home/mikey");
        let made_by_login = |share: &str| {
            mount_line(share, home, false).contains(&format!("fi && mkdir -p -- {share} && sudo"))
        };

        assert!(made_by_login("/home/mikey/repos/desk"));
        assert!(!made_by_login("/home/mikey-williams/repos/desk"));
        assert!(!made_by_login("/srv/desk"));
        // The home itself holds files, and is refused by root's part.
        assert!(!made_by_login("/home/mikey"));
    }

    #[test]
    fn a_login_with_a_password_has_sudo_read_it_from_its_stdin_and_the_line_holds_none() {
        let line = mount_line("/srv/desk", Path::new("/home/mikey"), true);

        assert!(line.contains("&& sudo -S -p '' sh -c '"), "{line}");
        assert!(!line.contains("sudo -n"), "{line}");
    }
}
