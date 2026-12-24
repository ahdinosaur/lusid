//! Concrete mutations executed against a target machine. See the crate
//! README for the [`OperationType`] trait shape and the `merge` / `apply`
//! contract.

use async_trait::async_trait;
use core::task;
use lusid_ctx::Context;
use pin_project::pin_project;
use serde::{Deserialize, Serialize};
use std::{
    fmt::{Debug, Display},
    future::Future,
    pin::Pin,
    task::Poll,
};
use thiserror::Error;
use tokio::io::AsyncRead;

pub mod offline;
pub mod openpgp;
pub mod operations;
pub mod spawn;
pub mod sudo;
pub mod waiting;

pub use crate::offline::{Left, LeftPackage, LeftReason, Offline};
pub use crate::waiting::Waiting;

use crate::operations::{
    apt::{Apt, AptOperation},
    apt_repo::{AptRepo, AptRepoOperation},
    aur::{Aur, AurOperation},
    brew::{Brew, BrewOperation},
    command::{Command, CommandOperation},
    defaults::{Defaults, DefaultsOperation},
    directory::{Directory, DirectoryOperation},
    file::{File, FileOperation},
    flatpak::{Flatpak, FlatpakOperation},
    git::{Git, GitOperation},
    group::{Group, GroupOperation},
    launchd::{Launchd, LaunchdOperation},
    pacman::{Pacman, PacmanOperation},
    podman::{Podman, PodmanOperation},
    registry::{Registry, RegistryOperation},
    scheduled_task::{ScheduledTask, ScheduledTaskOperation},
    systemd::{Systemd, SystemdOperation},
    user::{User, UserOperation},
    windows_service::{WindowsService, WindowsServiceOperation},
    winget::{Winget, WingetOperation},
};

/// One family of operations (apt, pacman, file, …). Implementors are zero-sized
/// markers; the real data lives in `Operation`.
#[async_trait]
pub trait OperationType {
    /// The concrete operation value (e.g. `AptOperation::Install { packages }`).
    type Operation;

    /// What `operation` does on a machine that is not booted, read from
    /// the operation alone. The worker asks it of each `on_change`
    /// operation its run can fire, before any probe. An operation of a
    /// resource's change is never asked: its atom has answered.
    fn offline(operation: &Self::Operation) -> Offline;

    /// Coalesce a batch of same-type operations scheduled in one epoch.
    ///
    /// For package managers this unions install sets. For side-effecting operations
    /// (file, command, git) the order matters, so `merge` is a no-op.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation>;

    /// Failure returned when `apply`'s future resolves.
    type ApplyError;

    /// Stdout stream of the running operation - polled by the TUI.
    type ApplyStdout: AsyncRead;

    /// Stderr stream of the running operation - polled by the TUI.
    type ApplyStderr: AsyncRead;

    /// Future that resolves when the operation finishes.
    type ApplyOutput: Future<Output = Result<(), Self::ApplyError>>;

    /// Kick off the operation and return its completion future plus live
    /// stdout/stderr streams. The caller drives all three concurrently so output
    /// is streamed in real time.
    async fn apply(
        ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError>;
}

/// Dispatcher over every operation family. Every leaf of the per-epoch causality
/// tree is an `Operation`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Operation {
    Apt(AptOperation),
    AptRepo(AptRepoOperation),
    Aur(AurOperation),
    Pacman(PacmanOperation),
    Podman(PodmanOperation),
    Brew(BrewOperation),
    Defaults(DefaultsOperation),
    Registry(RegistryOperation),
    Winget(WingetOperation),
    WindowsService(WindowsServiceOperation),
    ScheduledTask(ScheduledTaskOperation),
    Launchd(LaunchdOperation),
    Flatpak(FlatpakOperation),
    File(FileOperation),
    Directory(DirectoryOperation),
    Command(CommandOperation),
    Git(GitOperation),
    Systemd(SystemdOperation),
    User(UserOperation),
    Group(GroupOperation),
}

impl Operation {
    /// What this operation does on a machine that is not booted:
    /// [`OperationType::offline`], asked of its family.
    pub fn offline(&self) -> Offline {
        match self {
            Operation::Apt(operation) => Apt::offline(operation),
            Operation::AptRepo(operation) => AptRepo::offline(operation),
            Operation::Aur(operation) => Aur::offline(operation),
            Operation::Pacman(operation) => Pacman::offline(operation),
            Operation::Podman(operation) => Podman::offline(operation),
            Operation::Brew(operation) => Brew::offline(operation),
            Operation::Defaults(operation) => Defaults::offline(operation),
            Operation::Registry(operation) => Registry::offline(operation),
            Operation::Winget(operation) => Winget::offline(operation),
            Operation::WindowsService(operation) => WindowsService::offline(operation),
            Operation::ScheduledTask(operation) => ScheduledTask::offline(operation),
            Operation::Launchd(operation) => Launchd::offline(operation),
            Operation::Flatpak(operation) => Flatpak::offline(operation),
            Operation::File(operation) => File::offline(operation),
            Operation::Directory(operation) => Directory::offline(operation),
            Operation::Command(operation) => Command::offline(operation),
            Operation::Git(operation) => Git::offline(operation),
            Operation::Systemd(operation) => Systemd::offline(operation),
            Operation::User(operation) => User::offline(operation),
            Operation::Group(operation) => Group::offline(operation),
        }
    }

    /// Whether this operation starts `sudo` on a live machine: a run that
    /// may run it has a privileged step, and authenticates to `sudo` as it
    /// starts. Read from the operation alone, and an exhaustive `match`, so
    /// that a new family says which it is on purpose. An AUR install is
    /// one: its helper calls `sudo` itself.
    pub fn under_sudo(&self) -> bool {
        match self {
            Operation::Apt(_)
            | Operation::AptRepo(_)
            | Operation::Aur(_)
            | Operation::Pacman(_)
            | Operation::User(_)
            | Operation::Group(_) => true,
            Operation::Brew(_) | Operation::Git(_) => false,
            Operation::Command(operation) => operation.sudo,
            Operation::Defaults(operation) => operation.under_sudo(),
            Operation::Registry(operation) => operation.under_sudo(),
            Operation::Winget(operation) => operation.under_sudo(),
            Operation::WindowsService(operation) => operation.under_sudo(),
            Operation::ScheduledTask(operation) => operation.under_sudo(),
            Operation::Launchd(operation) => operation.under_sudo(),
            Operation::Podman(operation) => operation.under_sudo(),
            Operation::Flatpak(operation) => operation.under_sudo(),
            Operation::File(operation) => operation.under_sudo(),
            Operation::Directory(operation) => operation.under_sudo(),
            Operation::Systemd(operation) => operation.under_sudo(),
        }
    }

    /// Partition `operations` by family, merge each family via its [`OperationType::merge`]
    /// impl, and re-wrap in family order (apt, pacman, file, command, git).
    ///
    /// Called once per epoch before `apply` - the whole point is to collapse e.g. 20
    /// separate `apt install` operations into one multi-package install.
    pub fn merge(operations: impl IntoIterator<Item = Operation>) -> Vec<Operation> {
        let OperationsByType {
            apt,
            apt_repo,
            aur,
            pacman,
            podman,
            brew,
            defaults,
            registry,
            winget,
            windows_service,
            scheduled_task,
            launchd,
            flatpak,
            file,
            directory,
            command,
            git,
            systemd,
            user,
            group,
        } = partition_by_type(operations);

        std::iter::empty()
            .chain(Apt::merge(apt).into_iter().map(Operation::Apt))
            .chain(AptRepo::merge(apt_repo).into_iter().map(Operation::AptRepo))
            .chain(Aur::merge(aur).into_iter().map(Operation::Aur))
            .chain(Pacman::merge(pacman).into_iter().map(Operation::Pacman))
            .chain(Podman::merge(podman).into_iter().map(Operation::Podman))
            .chain(Brew::merge(brew).into_iter().map(Operation::Brew))
            .chain(
                Defaults::merge(defaults)
                    .into_iter()
                    .map(Operation::Defaults),
            )
            .chain(
                Registry::merge(registry)
                    .into_iter()
                    .map(Operation::Registry),
            )
            .chain(Winget::merge(winget).into_iter().map(Operation::Winget))
            .chain(
                WindowsService::merge(windows_service)
                    .into_iter()
                    .map(Operation::WindowsService),
            )
            .chain(
                ScheduledTask::merge(scheduled_task)
                    .into_iter()
                    .map(Operation::ScheduledTask),
            )
            .chain(Launchd::merge(launchd).into_iter().map(Operation::Launchd))
            .chain(Flatpak::merge(flatpak).into_iter().map(Operation::Flatpak))
            .chain(File::merge(file).into_iter().map(Operation::File))
            .chain(
                Directory::merge(directory)
                    .into_iter()
                    .map(Operation::Directory),
            )
            .chain(Command::merge(command).into_iter().map(Operation::Command))
            .chain(Git::merge(git).into_iter().map(Operation::Git))
            .chain(Systemd::merge(systemd).into_iter().map(Operation::Systemd))
            .chain(User::merge(user).into_iter().map(Operation::User))
            .chain(Group::merge(group).into_iter().map(Operation::Group))
            .collect()
    }
}

/// Dispatcher over any per-family `ApplyError`.
#[derive(Error, Debug)]
pub enum OperationApplyError {
    #[error("apt operation failed: {0}")]
    Apt(<Apt as OperationType>::ApplyError),

    #[error("apt-repo operation failed: {0}")]
    AptRepo(<AptRepo as OperationType>::ApplyError),

    #[error("aur operation failed: {0}")]
    Aur(<Aur as OperationType>::ApplyError),

    #[error("pacman operation failed: {0}")]
    Pacman(<Pacman as OperationType>::ApplyError),

    #[error("podman operation failed: {0}")]
    Podman(<Podman as OperationType>::ApplyError),

    #[error("brew operation failed: {0}")]
    Brew(<Brew as OperationType>::ApplyError),

    #[error("defaults operation failed: {0}")]
    Defaults(<Defaults as OperationType>::ApplyError),

    #[error("registry operation failed: {0}")]
    Registry(<Registry as OperationType>::ApplyError),

    #[error("winget operation failed: {0}")]
    Winget(<Winget as OperationType>::ApplyError),

    #[error("windows-service operation failed: {0}")]
    WindowsService(<WindowsService as OperationType>::ApplyError),

    #[error("scheduled-task operation failed: {0}")]
    ScheduledTask(<ScheduledTask as OperationType>::ApplyError),

    #[error("launchd operation failed: {0}")]
    Launchd(<Launchd as OperationType>::ApplyError),

    #[error("flatpak operation failed: {0}")]
    Flatpak(<Flatpak as OperationType>::ApplyError),

    #[error("file operation failed: {0}")]
    File(<File as OperationType>::ApplyError),

    #[error("directory operation failed: {0}")]
    Directory(<Directory as OperationType>::ApplyError),

    #[error("command operation failed: {0}")]
    Command(<Command as OperationType>::ApplyError),

    #[error("git operation failed: {0}")]
    Git(<Git as OperationType>::ApplyError),

    #[error("systemd operation failed: {0}")]
    Systemd(<Systemd as OperationType>::ApplyError),

    #[error("user operation failed: {0}")]
    User(<User as OperationType>::ApplyError),

    #[error("group operation failed: {0}")]
    Group(<Group as OperationType>::ApplyError),
}

/// Unified completion future for any operation. `Future::poll` forwards to the active
/// variant via `pin_project`, avoiding a per-operation boxing allocation.
#[pin_project(project = OperationApplyOutputProject)]
pub enum OperationApplyOutput {
    Apt(#[pin] <Apt as OperationType>::ApplyOutput),
    AptRepo(#[pin] <AptRepo as OperationType>::ApplyOutput),
    Aur(#[pin] <Aur as OperationType>::ApplyOutput),
    Pacman(#[pin] <Pacman as OperationType>::ApplyOutput),
    Podman(#[pin] <Podman as OperationType>::ApplyOutput),
    Brew(#[pin] <Brew as OperationType>::ApplyOutput),
    Defaults(#[pin] <Defaults as OperationType>::ApplyOutput),
    Registry(#[pin] <Registry as OperationType>::ApplyOutput),
    Winget(#[pin] <Winget as OperationType>::ApplyOutput),
    WindowsService(#[pin] <WindowsService as OperationType>::ApplyOutput),
    ScheduledTask(#[pin] <ScheduledTask as OperationType>::ApplyOutput),
    Launchd(#[pin] <Launchd as OperationType>::ApplyOutput),
    Flatpak(#[pin] <Flatpak as OperationType>::ApplyOutput),
    File(#[pin] <File as OperationType>::ApplyOutput),
    Directory(#[pin] <Directory as OperationType>::ApplyOutput),
    Command(#[pin] <Command as OperationType>::ApplyOutput),
    Git(#[pin] <Git as OperationType>::ApplyOutput),
    Systemd(#[pin] <Systemd as OperationType>::ApplyOutput),
    User(#[pin] <User as OperationType>::ApplyOutput),
    Group(#[pin] <Group as OperationType>::ApplyOutput),
}

impl Future for OperationApplyOutput {
    type Output = Result<(), OperationApplyError>;

    fn poll(self: Pin<&mut Self>, cx: &mut task::Context<'_>) -> Poll<Self::Output> {
        use OperationApplyOutputProject::*;
        match self.project() {
            Apt(fut) => fut.poll(cx).map_err(OperationApplyError::Apt),
            AptRepo(fut) => fut.poll(cx).map_err(OperationApplyError::AptRepo),
            Aur(fut) => fut.poll(cx).map_err(OperationApplyError::Aur),
            Pacman(fut) => fut.poll(cx).map_err(OperationApplyError::Pacman),
            Podman(fut) => fut.poll(cx).map_err(OperationApplyError::Podman),
            Brew(fut) => fut.poll(cx).map_err(OperationApplyError::Brew),
            Defaults(fut) => fut.poll(cx).map_err(OperationApplyError::Defaults),
            Registry(fut) => fut.poll(cx).map_err(OperationApplyError::Registry),
            Winget(fut) => fut.poll(cx).map_err(OperationApplyError::Winget),
            WindowsService(fut) => fut.poll(cx).map_err(OperationApplyError::WindowsService),
            ScheduledTask(fut) => fut.poll(cx).map_err(OperationApplyError::ScheduledTask),
            Launchd(fut) => fut.poll(cx).map_err(OperationApplyError::Launchd),
            Flatpak(fut) => fut.poll(cx).map_err(OperationApplyError::Flatpak),
            File(fut) => fut.poll(cx).map_err(OperationApplyError::File),
            Directory(fut) => fut.poll(cx).map_err(OperationApplyError::Directory),
            Command(fut) => fut.poll(cx).map_err(OperationApplyError::Command),
            Git(fut) => fut.poll(cx).map_err(OperationApplyError::Git),
            Systemd(fut) => fut.poll(cx).map_err(OperationApplyError::Systemd),
            User(fut) => fut.poll(cx).map_err(OperationApplyError::User),
            Group(fut) => fut.poll(cx).map_err(OperationApplyError::Group),
        }
    }
}

/// Unified stdout stream for any running operation. Implements [`AsyncRead`] by
/// forwarding to the active variant.
#[pin_project(project = OperationApplyStdoutProject)]
pub enum OperationApplyStdout {
    Apt(#[pin] <Apt as OperationType>::ApplyStdout),
    AptRepo(#[pin] <AptRepo as OperationType>::ApplyStdout),
    Aur(#[pin] <Aur as OperationType>::ApplyStdout),
    Pacman(#[pin] <Pacman as OperationType>::ApplyStdout),
    Podman(#[pin] <Podman as OperationType>::ApplyStdout),
    Brew(#[pin] <Brew as OperationType>::ApplyStdout),
    Defaults(#[pin] <Defaults as OperationType>::ApplyStdout),
    Registry(#[pin] <Registry as OperationType>::ApplyStdout),
    Winget(#[pin] <Winget as OperationType>::ApplyStdout),
    WindowsService(#[pin] <WindowsService as OperationType>::ApplyStdout),
    ScheduledTask(#[pin] <ScheduledTask as OperationType>::ApplyStdout),
    Launchd(#[pin] <Launchd as OperationType>::ApplyStdout),
    Flatpak(#[pin] <Flatpak as OperationType>::ApplyStdout),
    File(#[pin] <File as OperationType>::ApplyStdout),
    Directory(#[pin] <Directory as OperationType>::ApplyStdout),
    Command(#[pin] <Command as OperationType>::ApplyStdout),
    Git(#[pin] <Git as OperationType>::ApplyStdout),
    Systemd(#[pin] <Systemd as OperationType>::ApplyStdout),
    User(#[pin] <User as OperationType>::ApplyStdout),
    Group(#[pin] <Group as OperationType>::ApplyStdout),
}

impl AsyncRead for OperationApplyStdout {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        use OperationApplyStdoutProject::*;
        match self.project() {
            Apt(stream) => stream.poll_read(cx, buf),
            AptRepo(stream) => stream.poll_read(cx, buf),
            Aur(stream) => stream.poll_read(cx, buf),
            Pacman(stream) => stream.poll_read(cx, buf),
            Podman(stream) => stream.poll_read(cx, buf),
            Brew(stream) => stream.poll_read(cx, buf),
            Defaults(stream) => stream.poll_read(cx, buf),
            Registry(stream) => stream.poll_read(cx, buf),
            Winget(stream) => stream.poll_read(cx, buf),
            WindowsService(stream) => stream.poll_read(cx, buf),
            ScheduledTask(stream) => stream.poll_read(cx, buf),
            Launchd(stream) => stream.poll_read(cx, buf),
            Flatpak(stream) => stream.poll_read(cx, buf),
            File(stream) => stream.poll_read(cx, buf),
            Directory(stream) => stream.poll_read(cx, buf),
            Command(stream) => stream.poll_read(cx, buf),
            Git(stream) => stream.poll_read(cx, buf),
            Systemd(stream) => stream.poll_read(cx, buf),
            User(stream) => stream.poll_read(cx, buf),
            Group(stream) => stream.poll_read(cx, buf),
        }
    }
}

/// Unified stderr stream for any running operation. Implements [`AsyncRead`] by
/// forwarding to the active variant.
#[pin_project(project = OperationApplyStderrProject)]
pub enum OperationApplyStderr {
    Apt(#[pin] <Apt as OperationType>::ApplyStderr),
    AptRepo(#[pin] <AptRepo as OperationType>::ApplyStderr),
    Aur(#[pin] <Aur as OperationType>::ApplyStderr),
    Pacman(#[pin] <Pacman as OperationType>::ApplyStderr),
    Podman(#[pin] <Podman as OperationType>::ApplyStderr),
    Brew(#[pin] <Brew as OperationType>::ApplyStderr),
    Defaults(#[pin] <Defaults as OperationType>::ApplyStderr),
    Registry(#[pin] <Registry as OperationType>::ApplyStderr),
    Winget(#[pin] <Winget as OperationType>::ApplyStderr),
    WindowsService(#[pin] <WindowsService as OperationType>::ApplyStderr),
    ScheduledTask(#[pin] <ScheduledTask as OperationType>::ApplyStderr),
    Launchd(#[pin] <Launchd as OperationType>::ApplyStderr),
    Flatpak(#[pin] <Flatpak as OperationType>::ApplyStderr),
    File(#[pin] <File as OperationType>::ApplyStderr),
    Directory(#[pin] <Directory as OperationType>::ApplyStderr),
    Command(#[pin] <Command as OperationType>::ApplyStderr),
    Git(#[pin] <Git as OperationType>::ApplyStderr),
    Systemd(#[pin] <Systemd as OperationType>::ApplyStderr),
    User(#[pin] <User as OperationType>::ApplyStderr),
    Group(#[pin] <Group as OperationType>::ApplyStderr),
}

impl AsyncRead for OperationApplyStderr {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        use OperationApplyStderrProject::*;
        match self.project() {
            Apt(stream) => stream.poll_read(cx, buf),
            AptRepo(stream) => stream.poll_read(cx, buf),
            Aur(stream) => stream.poll_read(cx, buf),
            Pacman(stream) => stream.poll_read(cx, buf),
            Podman(stream) => stream.poll_read(cx, buf),
            Brew(stream) => stream.poll_read(cx, buf),
            Defaults(stream) => stream.poll_read(cx, buf),
            Registry(stream) => stream.poll_read(cx, buf),
            Winget(stream) => stream.poll_read(cx, buf),
            WindowsService(stream) => stream.poll_read(cx, buf),
            ScheduledTask(stream) => stream.poll_read(cx, buf),
            Launchd(stream) => stream.poll_read(cx, buf),
            Flatpak(stream) => stream.poll_read(cx, buf),
            File(stream) => stream.poll_read(cx, buf),
            Directory(stream) => stream.poll_read(cx, buf),
            Command(stream) => stream.poll_read(cx, buf),
            Git(stream) => stream.poll_read(cx, buf),
            Systemd(stream) => stream.poll_read(cx, buf),
            User(stream) => stream.poll_read(cx, buf),
            Group(stream) => stream.poll_read(cx, buf),
        }
    }
}

impl Operation {
    /// Start the operation on the target machine. Returns a completion future plus
    /// streaming stdout/stderr. The caller (typically `lusid-apply`) should drive the
    /// future and both streams concurrently so output is surfaced in real time.
    pub async fn apply(
        &self,
        ctx: &mut Context,
    ) -> Result<
        (
            OperationApplyOutput,
            OperationApplyStdout,
            OperationApplyStderr,
        ),
        OperationApplyError,
    > {
        match self {
            Operation::Apt(op) => {
                let (output, stdout, stderr) = Apt::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Apt)?;
                Ok((
                    OperationApplyOutput::Apt(output),
                    OperationApplyStdout::Apt(stdout),
                    OperationApplyStderr::Apt(stderr),
                ))
            }
            Operation::AptRepo(op) => {
                let (output, stdout, stderr) = AptRepo::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::AptRepo)?;
                Ok((
                    OperationApplyOutput::AptRepo(output),
                    OperationApplyStdout::AptRepo(stdout),
                    OperationApplyStderr::AptRepo(stderr),
                ))
            }
            Operation::Aur(op) => {
                let (output, stdout, stderr) = Aur::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Aur)?;
                Ok((
                    OperationApplyOutput::Aur(output),
                    OperationApplyStdout::Aur(stdout),
                    OperationApplyStderr::Aur(stderr),
                ))
            }
            Operation::Pacman(op) => {
                let (output, stdout, stderr) = Pacman::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Pacman)?;
                Ok((
                    OperationApplyOutput::Pacman(output),
                    OperationApplyStdout::Pacman(stdout),
                    OperationApplyStderr::Pacman(stderr),
                ))
            }
            Operation::Podman(op) => {
                let (output, stdout, stderr) = Podman::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Podman)?;
                Ok((
                    OperationApplyOutput::Podman(output),
                    OperationApplyStdout::Podman(stdout),
                    OperationApplyStderr::Podman(stderr),
                ))
            }
            Operation::Brew(op) => {
                let (output, stdout, stderr) = Brew::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Brew)?;
                Ok((
                    OperationApplyOutput::Brew(output),
                    OperationApplyStdout::Brew(stdout),
                    OperationApplyStderr::Brew(stderr),
                ))
            }
            Operation::Defaults(op) => {
                let (output, stdout, stderr) = Defaults::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Defaults)?;
                Ok((
                    OperationApplyOutput::Defaults(output),
                    OperationApplyStdout::Defaults(stdout),
                    OperationApplyStderr::Defaults(stderr),
                ))
            }
            Operation::Registry(op) => {
                let (output, stdout, stderr) = Registry::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Registry)?;
                Ok((
                    OperationApplyOutput::Registry(output),
                    OperationApplyStdout::Registry(stdout),
                    OperationApplyStderr::Registry(stderr),
                ))
            }
            Operation::Winget(op) => {
                let (output, stdout, stderr) = Winget::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Winget)?;
                Ok((
                    OperationApplyOutput::Winget(output),
                    OperationApplyStdout::Winget(stdout),
                    OperationApplyStderr::Winget(stderr),
                ))
            }
            Operation::WindowsService(op) => {
                let (output, stdout, stderr) = WindowsService::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::WindowsService)?;
                Ok((
                    OperationApplyOutput::WindowsService(output),
                    OperationApplyStdout::WindowsService(stdout),
                    OperationApplyStderr::WindowsService(stderr),
                ))
            }
            Operation::ScheduledTask(op) => {
                let (output, stdout, stderr) = ScheduledTask::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::ScheduledTask)?;
                Ok((
                    OperationApplyOutput::ScheduledTask(output),
                    OperationApplyStdout::ScheduledTask(stdout),
                    OperationApplyStderr::ScheduledTask(stderr),
                ))
            }
            Operation::Launchd(op) => {
                let (output, stdout, stderr) = Launchd::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Launchd)?;
                Ok((
                    OperationApplyOutput::Launchd(output),
                    OperationApplyStdout::Launchd(stdout),
                    OperationApplyStderr::Launchd(stderr),
                ))
            }
            Operation::Flatpak(op) => {
                let (output, stdout, stderr) = Flatpak::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Flatpak)?;
                Ok((
                    OperationApplyOutput::Flatpak(output),
                    OperationApplyStdout::Flatpak(stdout),
                    OperationApplyStderr::Flatpak(stderr),
                ))
            }
            Operation::File(op) => {
                let (output, stdout, stderr) = File::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::File)?;
                Ok((
                    OperationApplyOutput::File(output),
                    OperationApplyStdout::File(stdout),
                    OperationApplyStderr::File(stderr),
                ))
            }
            Operation::Directory(op) => {
                let (output, stdout, stderr) = Directory::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Directory)?;
                Ok((
                    OperationApplyOutput::Directory(output),
                    OperationApplyStdout::Directory(stdout),
                    OperationApplyStderr::Directory(stderr),
                ))
            }
            Operation::Command(op) => {
                let (output, stdout, stderr) = Command::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Command)?;
                Ok((
                    OperationApplyOutput::Command(output),
                    OperationApplyStdout::Command(stdout),
                    OperationApplyStderr::Command(stderr),
                ))
            }
            Operation::Git(op) => {
                let (output, stdout, stderr) = Git::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Git)?;
                Ok((
                    OperationApplyOutput::Git(output),
                    OperationApplyStdout::Git(stdout),
                    OperationApplyStderr::Git(stderr),
                ))
            }
            Operation::Systemd(op) => {
                let (output, stdout, stderr) = Systemd::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Systemd)?;
                Ok((
                    OperationApplyOutput::Systemd(output),
                    OperationApplyStdout::Systemd(stdout),
                    OperationApplyStderr::Systemd(stderr),
                ))
            }
            Operation::User(op) => {
                let (output, stdout, stderr) = User::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::User)?;
                Ok((
                    OperationApplyOutput::User(output),
                    OperationApplyStdout::User(stdout),
                    OperationApplyStderr::User(stderr),
                ))
            }
            Operation::Group(op) => {
                let (output, stdout, stderr) = Group::apply(ctx, op)
                    .await
                    .map_err(OperationApplyError::Group)?;
                Ok((
                    OperationApplyOutput::Group(output),
                    OperationApplyStdout::Group(stdout),
                    OperationApplyStderr::Group(stderr),
                ))
            }
        }
    }
}

impl Display for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use Operation::*;
        match self {
            Apt(op) => Display::fmt(op, f),
            AptRepo(op) => Display::fmt(op, f),
            Aur(op) => Display::fmt(op, f),
            Pacman(op) => Display::fmt(op, f),
            Podman(op) => Display::fmt(op, f),
            Brew(op) => Display::fmt(op, f),
            Defaults(op) => Display::fmt(op, f),
            Registry(op) => Display::fmt(op, f),
            Winget(op) => Display::fmt(op, f),
            WindowsService(op) => Display::fmt(op, f),
            ScheduledTask(op) => Display::fmt(op, f),
            Launchd(op) => Display::fmt(op, f),
            Flatpak(op) => Display::fmt(op, f),
            File(op) => Display::fmt(op, f),
            Directory(op) => Display::fmt(op, f),
            Command(op) => Display::fmt(op, f),
            Git(op) => Display::fmt(op, f),
            Systemd(op) => Display::fmt(op, f),
            User(op) => Display::fmt(op, f),
            Group(op) => Display::fmt(op, f),
        }
    }
}

/// Operations grouped by family, ready to be fed to each family's `merge`.
#[derive(Debug, Clone)]
pub struct OperationsByType {
    apt: Vec<AptOperation>,
    apt_repo: Vec<AptRepoOperation>,
    aur: Vec<AurOperation>,
    pacman: Vec<PacmanOperation>,
    podman: Vec<PodmanOperation>,
    brew: Vec<BrewOperation>,
    defaults: Vec<DefaultsOperation>,
    registry: Vec<RegistryOperation>,
    winget: Vec<WingetOperation>,
    windows_service: Vec<WindowsServiceOperation>,
    scheduled_task: Vec<ScheduledTaskOperation>,
    launchd: Vec<LaunchdOperation>,
    flatpak: Vec<FlatpakOperation>,
    file: Vec<FileOperation>,
    directory: Vec<DirectoryOperation>,
    command: Vec<CommandOperation>,
    git: Vec<GitOperation>,
    systemd: Vec<SystemdOperation>,
    user: Vec<UserOperation>,
    group: Vec<GroupOperation>,
}

/// Bucket a mixed iterator of operations into per-family vectors.
fn partition_by_type(operations: impl IntoIterator<Item = Operation>) -> OperationsByType {
    let mut apt: Vec<AptOperation> = Vec::new();
    let mut apt_repo: Vec<AptRepoOperation> = Vec::new();
    let mut aur: Vec<AurOperation> = Vec::new();
    let mut pacman: Vec<PacmanOperation> = Vec::new();
    let mut podman: Vec<PodmanOperation> = Vec::new();
    let mut brew: Vec<BrewOperation> = Vec::new();
    let mut defaults: Vec<DefaultsOperation> = Vec::new();
    let mut registry: Vec<RegistryOperation> = Vec::new();
    let mut winget: Vec<WingetOperation> = Vec::new();
    let mut windows_service: Vec<WindowsServiceOperation> = Vec::new();
    let mut scheduled_task: Vec<ScheduledTaskOperation> = Vec::new();
    let mut launchd: Vec<LaunchdOperation> = Vec::new();
    let mut flatpak: Vec<FlatpakOperation> = Vec::new();
    let mut file: Vec<FileOperation> = Vec::new();
    let mut directory: Vec<DirectoryOperation> = Vec::new();
    let mut command: Vec<CommandOperation> = Vec::new();
    let mut git: Vec<GitOperation> = Vec::new();
    let mut systemd: Vec<SystemdOperation> = Vec::new();
    let mut user: Vec<UserOperation> = Vec::new();
    let mut group: Vec<GroupOperation> = Vec::new();
    for operation in operations.into_iter() {
        match operation {
            Operation::Apt(op) => apt.push(op),
            Operation::AptRepo(op) => apt_repo.push(op),
            Operation::Aur(op) => aur.push(op),
            Operation::Pacman(op) => pacman.push(op),
            Operation::Podman(op) => podman.push(op),
            Operation::Brew(op) => brew.push(op),
            Operation::Defaults(op) => defaults.push(op),
            Operation::Registry(op) => registry.push(op),
            Operation::Winget(op) => winget.push(op),
            Operation::WindowsService(op) => windows_service.push(op),
            Operation::ScheduledTask(op) => scheduled_task.push(op),
            Operation::Launchd(op) => launchd.push(op),
            Operation::Flatpak(op) => flatpak.push(op),
            Operation::File(op) => file.push(op),
            Operation::Directory(op) => directory.push(op),
            Operation::Command(op) => command.push(op),
            Operation::Git(op) => git.push(op),
            Operation::Systemd(op) => systemd.push(op),
            Operation::User(op) => user.push(op),
            Operation::Group(op) => group.push(op),
        }
    }
    OperationsByType {
        apt,
        apt_repo,
        aur,
        pacman,
        podman,
        brew,
        defaults,
        registry,
        winget,
        windows_service,
        scheduled_task,
        launchd,
        flatpak,
        file,
        directory,
        command,
        git,
        systemd,
        user,
        group,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn operation(written: serde_json::Value) -> Operation {
        serde_json::from_value(written).expect("the test's operation reads")
    }

    /// A run that may run one of these authenticates to `sudo` as it
    /// starts: each family's answer, and each side of a family that has
    /// two.
    #[test]
    fn an_operation_says_whether_it_starts_sudo() {
        let under_sudo = [
            json!({ "Apt": "Update" }),
            json!({ "Pacman": "RefreshAndUpgrade" }),
            json!({ "Pacman": { "Upgrade": { "packages": [] } } }),
            json!({ "Aur": { "Install": { "packages": ["paru-bin"] } } }),
            json!({ "AptRepo": { "EnsureKeyringsDir": { "path": "/etc/apt/keyrings" } } }),
            json!({ "User": { "Delete": { "name": "deploy", "remove_home": false } } }),
            json!({ "User": { "EndProcesses": { "name": "deploy" } } }),
            json!({ "Group": { "Delete": { "name": "deploy" } } }),
            json!({ "Command": { "command": "true", "executor": "shell", "sudo": true } }),
            json!({ "Podman": { "Start": { "name": "redis", "sudo": true } } }),
            json!({ "Flatpak": { "RemoveRemote": { "name": "flathub", "user": false } } }),
            json!({ "File": { "Remove": { "path": "/etc/motd", "sudo": true } } }),
            json!({ "Directory": { "Remove": { "path": "/etc/app", "sudo": true } } }),
            json!({ "Systemd": { "Restart": { "name": "nginx.service", "user": false } } }),
            json!({ "Defaults": { "Delete": { "setting": { "domain": "com.apple.loginwindow", "key": "DisableFDEAutoLogin", "sudo": true } } } }),
            json!({ "Registry": { "Delete": { "place": { "hive": "Machine", "key": "SOFTWARE\\Policies\\Example", "name": "level" } } } }),
            json!({ "Winget": { "Uninstall": { "package": { "id": "jqlang.jq", "scope": "Machine" } } } }),
            json!({ "Winget": { "Upgrade": { "scope": "Machine", "packages": [] } } }),
            json!({ "WindowsService": { "Stop": { "name": "lusid-test" } } }),
            json!({ "ScheduledTask": { "Delete": { "name": "lusid-test", "sudo": true } } }),
            json!({ "Launchd": { "Bootout": { "job": { "name": "com.example.backup", "user": false } } } }),
        ];
        for written in under_sudo {
            assert!(operation(written.clone()).under_sudo(), "{written}");
        }

        let as_the_worker = [
            json!({ "Git": { "Fetch": { "path": "/srv/app" } } }),
            json!({ "Command": { "command": "true", "executor": "shell" } }),
            json!({ "Podman": { "Start": { "name": "redis" } } }),
            json!({ "Flatpak": { "RemoveRemote": { "name": "flathub", "user": true } } }),
            json!({ "ScheduledTask": { "Delete": { "name": "lusid-test", "sudo": false } } }),
            json!({ "File": { "Remove": { "path": "/home/me/.profile" } } }),
            json!({ "Directory": { "Remove": { "path": "/home/me/app" } } }),
            json!({ "Systemd": { "Restart": { "name": "syncthing.service", "user": true } } }),
            json!({ "Defaults": { "Write": { "setting": { "domain": "com.apple.dock", "key": "autohide", "sudo": false }, "value": { "Bool": true } } } }),
            json!({ "Registry": { "Write": { "place": { "hive": "User", "key": "Software\\Example", "name": "level" }, "data": { "Dword": 2 } } } }),
            json!({ "Winget": { "Install": { "package": { "id": "jqlang.jq", "scope": "User" } } } }),
            json!({ "Winget": { "Upgrade": { "scope": "User", "packages": [] } } }),
            json!({ "Launchd": { "Bootout": { "job": { "name": "com.example.sync", "user": true } } } }),
        ];
        for written in as_the_worker {
            assert!(!operation(written.clone()).under_sudo(), "{written}");
        }
    }
}
