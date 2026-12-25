mod lock;
mod paths;
mod setup;
mod start;

use self::lock::*;
pub(crate) use self::paths::VmPaths;
use self::setup::*;
use self::start::*;

use lusid_ctx::Context as BaseContext;
use lusid_fs::{self as fs, FsError};
use lusid_machine::{LoginPassword, Machine};
use lusid_ssh::{SshKeypair, SshKeypairError};
use lusid_system::{Arch, CpuCount, DiskSize, Linux, MemorySize, User};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::num::ParseIntError;
use std::time::Duration;
use std::{
    fmt::{self, Display},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    str::FromStr,
};
use thiserror::Error;
use tokio::net::UnixStream;
use tokio::time::sleep;

use crate::{
    context::{Context, ContextError},
    image::{VmImageError, image_user},
    paths::{Paths, Places},
    share::{self, ShareError},
    utils::is_tcp_port_open,
};

/// Inputs for [`Vm::run`]: which instance to (re)use, what [`Machine`] image
/// to run, any additional guest ports to forward beyond SSH, who the
/// VM's login is, the directory of this machine the VM mounts, and the id
/// the VM may still be kept under.
pub struct VmOptions<'a> {
    pub instance_id: &'a str,
    pub machine: &'a Machine,
    pub ports: Vec<VmPort>,
    /// The login the VM is made with, in the place of the image's own: its
    /// name, its home and its primary group. `None` for the image's own
    /// login. A VM that is there already is held to it ([`OtherLogin`]).
    pub login: Option<&'a User>,
    /// The directory of this machine the guest mounts at the path it has
    /// here, read-only: an absolute path. `None` for a VM that mounts
    /// none. A VM that is there already and stopped is started with it,
    /// whatever it mounted before, and one that runs with another is
    /// refused ([`OtherShare`]).
    pub share: Option<&'a Path>,
    /// The id the caller named this VM by before, where it has changed
    /// how it names one: a VM kept there is moved to `instance_id`
    /// ([`FormerId`]). `None` for a caller whose ids never changed.
    pub formerly: Option<FormerId<'a>>,
}

/// An id a caller named its VMs by before, which more than one of its
/// VMs may have had, and what says that the VM kept there is this one.
///
/// A VM kept under `id` is moved to the id asked for now, with every file
/// of it, where no VM is there yet and the kept one mounts `mounts` or
/// nothing: a VM that mounts another directory is another's, and is left
/// as it is. One that runs is not moved, and is refused by name
/// ([`RunsUnderFormerId`]).
#[derive(Debug, Clone, Copy)]
pub struct FormerId<'a> {
    /// The id of before.
    pub id: &'a str,
    /// The directory of this machine a VM kept under `id` mounts where it
    /// is the one asked for and mounts one.
    pub mounts: &'a Path,
}

#[derive(Error, Debug)]
pub enum VmError {
    #[error(transparent)]
    Context(#[from] ContextError),

    #[error(transparent)]
    Setup(#[from] VmSetupError),

    #[error(transparent)]
    Start(#[from] VmStartError),

    #[error("failed to load ssh keypair")]
    LoadSshKeypair(#[source] SshKeypairError),

    /// The start could not take the instance's lock.
    #[error("failed to take the lock a start of the VM holds: {0}")]
    StartLock(#[from] StartLockError),

    /// Whether the instance's `state.json` is there could not be read.
    #[error("failed to check whether the instance's state exists: {0}")]
    StateExists(#[source] fs::FsError),

    /// The directory of an instance that is no made VM could not be removed.
    #[error("failed to remove what a setup that did not end left: {0}")]
    RemoveHalfMade(#[source] fs::FsError),

    /// The files a setup wrote could not be synced to the disk, before the
    /// state that says they are there is written.
    #[error("failed to sync the instance's files to the disk: {0}")]
    SyncInstance(#[source] fs::FsError),

    /// The connect to the QMP socket failed in a way that says neither that
    /// QEMU runs nor that it is gone.
    #[error("failed to ask the QMP socket {path} whether QEMU runs: {source}")]
    QemuSocket {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The QMP socket's path is one a Unix socket cannot have, as one that
    /// is too long. It lies under lusid's data directory, so a shorter data
    /// directory mends it.
    #[error(
        "the VM's QMP socket, {path}, cannot be a Unix socket's path ({source}): \
         a VM is kept under lusid's data directory, so give lusid a shorter one, \
         as by setting `XDG_DATA_HOME` on Linux"
    )]
    QemuSocketPath {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The VM's QEMU had detached, and ended before the VM answered on
    /// SSH. What it wrote then went to `/dev/null`, so the error points at
    /// the debug log, which holds the command it was started with.
    #[error(
        "the QEMU of the VM `{id}` ended before the VM answered on SSH, after it had \
         detached, so what it wrote is lost: lusid's log under `--log debug` holds \
         the command it was started with, to run by hand"
    )]
    QemuEnded { id: String },

    #[error("failed to serialize or deserialize state: {0}")]
    StateSerde(#[source] serde_json::Error),

    #[error("failed to read state: {0}")]
    StateRead(#[source] fs::FsError),

    #[error("failed to write state: {0}")]
    StateWrite(#[source] fs::FsError),

    #[error("failed to remove instance dir")]
    RemoveDir(#[source] fs::FsError),

    /// The directory of a VM kept under its former id could not be given
    /// the name of the id asked for now. The VM is where it was.
    #[error("failed to move the VM kept under its former id: {0}")]
    MoveFormer(#[source] fs::FsError),

    /// The VM is kept under its former id and runs, so it was not moved
    /// to the id asked for now. The refusal is the whole message.
    #[error("{0}")]
    RunsUnderFormerId(#[from] Box<RunsUnderFormerId>),

    #[error("failed to read pid")]
    ReadPid(#[source] FsError),

    #[error("failed to parse pid")]
    ParsePid(#[source] ParseIntError),

    #[error("failed to kill pid")]
    KillPid(#[source] nix::errno::Errno),

    /// The login of the machine's image could not be read, for the check
    /// of a VM that is there against it.
    #[error("failed to read the login of the machine's image: {0}")]
    Image(#[from] VmImageError),

    /// The VM that is there was made with another login than the one asked
    /// for now. The refusal is the whole message.
    #[error("{0}")]
    OtherLogin(#[from] Box<OtherLogin>),

    /// The VM that is there was made with another password for its login
    /// than the one its entry gives now, or with one where the entry gives
    /// none. The refusal is the whole message.
    #[error("{0}")]
    OtherLoginPassword(#[from] Box<OtherLoginPassword>),

    /// The VM that is there runs, and was started to mount another
    /// directory of this machine than the one asked for now, or none where
    /// one is asked, or one where none is. The refusal is the whole message.
    #[error("{0}")]
    OtherShare(#[from] Box<OtherShare>),

    /// The VM runs and the daemon that serves its share does not, so a
    /// read of the share in the guest would never return.
    #[error(
        "the VM `{id}` runs, and the `virtiofsd` that serves it this machine's {} is gone, so \
         a read of that directory in the VM would hang: no session was opened. Stop the VM \
         with `kill {qemu}`, its QEMU process, and run this again: the VM is started with a \
         daemon of its own, and keeps its disk. No command of lusid stops a VM",
        share.display()
    )]
    ShareDaemonGone {
        id: String,
        share: PathBuf,
        qemu: i32,
    },

    /// The share's daemon could not be started or ended, or the guest did
    /// not mount the share.
    #[error(transparent)]
    Share(#[from] ShareError),
}

/// The refusal of a VM that runs with another share than the one asked
/// for now. QEMU is given a VM's share as it starts, and the guest mounts
/// it at each run, so a VM that is stopped is started with the share
/// asked, and one that runs is stopped by a person first: it keeps its
/// disk.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub struct OtherShare {
    /// The instance id of the VM.
    pub id: String,
    /// The directory the VM was started to mount, `None` for none.
    pub kept: Option<PathBuf>,
    /// The directory asked for now, `None` for none.
    pub given: Option<PathBuf>,
    /// The process of the VM's QEMU, which a person ends.
    pub qemu: i32,
}

impl Display for OtherShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            kept,
            given,
            qemu,
        } = self;
        let mounts = |share: &Option<PathBuf>| match share {
            Some(share) => format!("this machine's {}", share.display()),
            None => "no directory of this machine".to_owned(),
        };
        write!(
            f,
            "the VM `{id}` runs, and was started to mount {}, and is now asked to mount {}: \
             what a VM mounts is fixed when the VM is started, and no session was opened. Stop \
             the VM with `kill {qemu}`, its QEMU process, and run this again: the VM is started \
             to mount what is asked, and keeps its disk. No command of lusid stops a VM",
            mounts(kept),
            mounts(given),
        )
    }
}

/// The refusal of a VM that is kept under its former id and runs. A VM
/// is moved to the id asked for now by the name of its directory, which
/// its QEMU and the daemon of its share were started with, so one that
/// runs is stopped by a person first: it keeps its disk.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub struct RunsUnderFormerId {
    /// The id the VM is kept under.
    pub former: String,
    /// The id asked for now.
    pub id: String,
    /// The directory the VM is moved to once it is stopped.
    pub dir: PathBuf,
    /// The process of the VM's QEMU, which a person ends.
    pub qemu: i32,
}

impl Display for RunsUnderFormerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            former,
            id,
            dir,
            qemu,
        } = self;
        write!(
            f,
            "the VM `{former}` runs, and is kept under the id an earlier lusid named it by: it \
             is now named `{id}`, and a VM that runs is not moved, so no session was opened. \
             Stop the VM with `kill {qemu}`, its QEMU process, and run this again: the VM is \
             moved to {}, started there, and keeps its disk. No command of lusid stops a VM",
            dir.display()
        )
    }
}

/// How a person has a VM that is refused made again, the end of the
/// refusal: by the `kill` that ends its QEMU where it runs, then the
/// directory to remove.
fn made_again(f: &mut fmt::Formatter<'_>, qemu: Option<i32>, dir: &Path) -> fmt::Result {
    write!(f, "To have the VM made again, with its disk lost: ")?;
    match qemu {
        Some(pid) => write!(
            f,
            "stop it with `kill {pid}`, its QEMU process, then remove its directory, {}",
            dir.display()
        )?,
        None => write!(
            f,
            "remove its directory, {}, the VM being stopped",
            dir.display()
        )?,
    }
    write!(
        f,
        ", and run this again. No command of lusid stops or removes a VM"
    )
}

/// The refusal of a VM whose login is not the one asked for now. A VM's
/// login is fixed when the VM is made, by its seed, so such a VM is made
/// again or not used: no session is opened as the login it was made with.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub struct OtherLogin {
    /// The instance id of the VM.
    pub id: String,
    /// The VM's directory, which a person removes to have the VM made again.
    pub dir: PathBuf,
    /// The login the VM was made with.
    pub kept: User,
    /// The login asked for now.
    pub given: User,
    /// The process of the VM's QEMU where it runs, which a person ends
    /// before the directory is removed.
    pub qemu: Option<i32>,
}

impl Display for OtherLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            dir,
            kept,
            given,
            qemu,
        } = self;
        let user = |user: &User| {
            let group = match &user.primary_group {
                Some(group) => format!("primary group `{group}`"),
                None => "no primary group".to_owned(),
            };
            format!("`{}` (home `{}`, {group})", user.name, user.home.display())
        };
        write!(
            f,
            "the VM `{id}` was made with the login {}, and its machine's entry now gives {}: \
             a VM's login is fixed when the VM is made, and no session was opened. ",
            user(kept),
            user(given),
        )?;
        made_again(f, *qemu, dir)
    }
}

/// The refusal of a VM whose login was made with another password than its
/// entry gives now. The seed gives the password and the `sudo` rule that
/// goes with it, and is read when the VM is made, so such a VM is made
/// again or not used.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub struct OtherLoginPassword {
    /// The instance id of the VM.
    pub id: String,
    /// The VM's directory, which a person removes to have the VM made again.
    pub dir: PathBuf,
    /// How the password the entry gives now differs from the VM's.
    pub differs: PasswordDiffers,
    /// The process of the VM's QEMU where it runs, which a person ends
    /// before the directory is removed.
    pub qemu: Option<i32>,
}

/// How the login password an entry gives differs from the one its VM was
/// made with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordDiffers {
    /// The VM was made with none, and the entry gives one.
    NowGiven,

    /// The VM was made with one, and the entry gives none.
    NoLongerGiven,

    /// Each has one, and they are two.
    Another,
}

impl PasswordDiffers {
    /// How `given`, the password an entry gives now, differs from `kept`,
    /// the one its VM was made with, or `None` where it does not.
    fn of(kept: Option<&str>, given: Option<&str>) -> Option<Self> {
        match (kept, given) {
            (None, None) => None,
            (None, Some(_)) => Some(Self::NowGiven),
            (Some(_), None) => Some(Self::NoLongerGiven),
            (Some(kept), Some(given)) => (kept != given).then_some(Self::Another),
        }
    }
}

impl Display for OtherLoginPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            dir,
            differs,
            qemu,
        } = self;
        let differs = match differs {
            PasswordDiffers::NowGiven => {
                "with a login whose `sudo` asks nothing, and its machine's entry now gives \
                 the login a password, `vm.login_password`"
            }
            PasswordDiffers::NoLongerGiven => {
                "with a password for its login, and its machine's entry now gives none, \
                 with no `vm.login_password`"
            }
            PasswordDiffers::Another => {
                "with another password for its login than its machine's entry now gives \
                 as `vm.login_password`"
            }
        };
        write!(
            f,
            "the VM `{id}` was made {differs}: a login's password and whether its `sudo` \
             asks for it are fixed when the VM is made, and no session was opened. "
        )?;
        made_again(f, *qemu, dir)
    }
}

/// The login an image makes for itself, by the name `images.toml` gives
/// it: the home is `/home/<name>` and the primary group is named as the
/// user is. cloud-init makes its default user with both where the image's
/// configuration names neither, and no image of `images.toml` names one.
///
/// Note(cc): the group rests on `USERGROUPS_ENAB` in the image's
/// `login.defs`, which was read in neither image. It bears on one case: a
/// VM kept with a name alone whose entry declares the image's login by
/// its name. The trigger to close it: a look inside a booted image.
fn images_login(name: &str) -> User {
    User {
        name: name.to_owned(),
        home: Path::new("/home").join(name),
        primary_group: Some(name.to_owned()),
    }
}

/// The login a caller asks a VM to have: the one it names, or the image's
/// own, whose name is `image_user`.
fn asked_login(login: Option<&User>, image_user: &str) -> User {
    login.cloned().unwrap_or_else(|| images_login(image_user))
}

/// A configured (and usually running) VM instance. Serialized to
/// `<instance_dir>/state.json` so that re-running with the same `instance_id`
/// picks up the same overlay, keypair, and forwarded SSH port.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vm {
    pub id: String,
    pub dir: PathBuf,
    pub arch: Arch,
    pub linux: Linux,
    /// The name of the VM's login, whom a session is opened as: the image's
    /// own (e.g. `debian`), or the one the caller gave when the VM was made.
    pub user: String,
    /// The home of a login the caller gave. `None` where the login is the
    /// image's own, as in the state of a VM made before a caller could give
    /// one. [`Vm::login`] reads either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<PathBuf>,
    /// The primary group of a login the caller gave, `None` as `home` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_group: Option<String>,
    /// The password the login was given when the VM was made, whose `sudo`
    /// then asks for it. `None` for a login whose `sudo` asks nothing, as
    /// in the state of a VM made before a login could be given one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_password: Option<String>,
    /// Host-side TCP port forwarded to the guest's port 22. Chosen once at
    /// setup time via [`get_free_tcp_port`](crate::utils::get_free_tcp_port)
    /// and persisted so reruns stay reachable at the same address.
    pub ssh_port: u16,
    pub memory_size: Option<MemorySize>,
    pub cpu_count: Option<CpuCount>,
    /// Virtual size of the overlay qcow2, applied at first-create time by
    /// `setup_overlay`. `None` falls back to the crate default.
    pub disk_size: Option<DiskSize>,
    pub ports: Vec<VmPort>,
    pub kvm: Option<bool>,
    /// Image-supplied shell snippet to run over SSH after the guest's port 22
    /// opens, before the caller drives the VM. Lets per-image defaults drain
    /// first-boot work (cloud-init's modules, anything that holds the package
    /// lock). Idempotent on re-runs.
    pub ready_check: Option<String>,
    /// The directory of this machine the guest mounts at the path it has
    /// here, read-only. `None` for a VM that mounts none, as in the state
    /// of a VM made before a VM could mount one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<PathBuf>,
}

impl Vm {
    /// Ensure a VM is set up, running, and accepting SSH.
    ///
    /// Idempotent: if `<instance_dir>/state.json` already exists it is loaded
    /// instead of rebuilt, and qemu is only spawned if none answers on the
    /// instance's QMP socket. Blocks until `127.0.0.1:<ssh_port>` answers,
    /// or until the QEMU it started has ended.
    ///
    /// A directory with no `state.json`, or an empty one, is what a setup
    /// that was cut left, by its process ending or its machine going down:
    /// it is removed and the VM made again. One start of an instance runs at
    /// a time, across processes, under a lock on a file of the instance's;
    /// another waits its turn, and then finds the VM the first one made.
    ///
    /// A VM that is there with another login than `options.login` asks for
    /// is refused ([`OtherLogin`]) before it is started or reached, and so
    /// is one whose login was made with another password than the entry's
    /// `vm.login_password`, or with one where the entry gives none
    /// ([`OtherLoginPassword`]).
    ///
    /// A VM that is given a share (`options.share`) is returned with it
    /// mounted in the guest, read-only, at the path it has on this
    /// machine. Its daemon is started before its QEMU, and looked for
    /// before anything is made. A VM that is there and stopped is started
    /// with the share asked, or with none where none is, whatever it
    /// mounted before. One that runs with another share, or with none, or
    /// with one where none is asked, is refused ([`OtherShare`]), and so
    /// is a VM that runs with its daemon gone.
    ///
    /// A VM kept under the id the caller named it by before
    /// (`options.formerly`) is moved to `options.instance_id` first, with
    /// its files, or refused where it runs ([`RunsUnderFormerId`]).
    pub async fn run(ctx: &mut BaseContext, options: VmOptions<'_>) -> Result<Vm, VmError> {
        Self::run_on(ctx, options, &Places::of_this_machine()).await
    }

    /// [`run`](Self::run), with the VM's programs found in `places`. A
    /// test hands its own, so that it runs no program of its machine.
    async fn run_on(
        ctx: &mut BaseContext,
        options: VmOptions<'_>,
        places: &Places,
    ) -> Result<Vm, VmError> {
        let VmOptions {
            instance_id,
            machine,
            ports,
            login,
            share,
            formerly,
        } = options;
        debug_assert!(share.is_none_or(Path::is_absolute));

        let paths = Paths::new(ctx.paths().clone());
        let _lock = StartLock::take(&paths.instance_lock(instance_id)).await?;

        if let Some(former) = formerly {
            Vm::move_from_former_id(&paths, former, instance_id).await?;
        }
        let kept = Vm::load_or_clear(&paths.instance_dir(instance_id)).await?;
        // A kept VM is started as it was made, whatever its entry says now.
        let arch = kept.as_ref().map_or(machine.arch, |vm| vm.arch);
        let mut ctx = Context::create(ctx, arch, places, share.is_some())?;

        let instance = match kept {
            Some(mut instance) => {
                let given = asked_login(login, &image_user(machine).await?);
                if instance.has_another_login_than(&given) {
                    return Err(Box::new(OtherLogin {
                        id: instance.id.clone(),
                        dir: instance.dir.clone(),
                        kept: instance.login(),
                        given,
                        qemu: instance.qemu_pid().await?.map(Pid::as_raw),
                    })
                    .into());
                }
                let given = machine
                    .vm
                    .as_ref()
                    .and_then(|vm| vm.login_password.as_ref())
                    .map(LoginPassword::as_str);
                if let Some(differs) =
                    PasswordDiffers::of(instance.login_password.as_deref(), given)
                {
                    return Err(Box::new(OtherLoginPassword {
                        id: instance.id.clone(),
                        dir: instance.dir.clone(),
                        differs,
                        qemu: instance.qemu_pid().await?.map(Pid::as_raw),
                    })
                    .into());
                }
                if instance.share.as_deref() != share {
                    if let Some(qemu) = instance.qemu_pid().await? {
                        return Err(Box::new(OtherShare {
                            id: instance.id.clone(),
                            kept: instance.share.clone(),
                            given: share.map(Path::to_path_buf),
                            qemu: qemu.as_raw(),
                        })
                        .into());
                    }
                    // QEMU is given the share at each start and the guest
                    // mounts it at each run, so a VM that is stopped takes
                    // the share asked with no change to its disk.
                    tracing::info!(
                        vm = %instance.id,
                        was = ?instance.share,
                        now = ?share,
                        "the VM is stopped, and is started with the share asked for now"
                    );
                    instance.share = share.map(Path::to_path_buf);
                    instance.save().await?;
                }
                instance
            }
            None => {
                let setup_options = VmSetupOptions {
                    instance_id,
                    machine,
                    ports,
                    login,
                    share,
                };
                let inst = Vm::setup(&mut ctx, setup_options).await?;
                inst.save().await?;
                inst
            }
        };

        if !instance.is_qemu_running().await? {
            // Read from the entry at each start, and never kept: an entry
            // set to no window, after a start that found no display, is
            // started so the next time.
            let graphics = machine.vm.as_ref().and_then(|vm| vm.graphics);
            instance.start(&mut ctx, graphics).await?;
        } else if let Some(share) = &instance.share
            && share::running_daemon(&instance.paths()).is_none()
            && let Some(qemu) = instance.qemu_pid().await?
        {
            return Err(VmError::ShareDaemonGone {
                id: instance.id.clone(),
                share: share.clone(),
                qemu: qemu.as_raw(),
            });
        }

        if let Some(share) = &instance.share {
            share::mount(&instance, share).await?;
        }

        Ok(instance)
    }

    /// Wait until the VM answers on its SSH port, for as long as its QEMU
    /// runs. A QEMU that ends once it has detached, as one that is killed,
    /// ends the wait: what it wrote is lost by then, since a QEMU that has
    /// detached writes to `/dev/null`.
    async fn wait_for_ssh(&self) -> Result<(), VmError> {
        loop {
            if self.is_ssh_open() {
                return Ok(());
            }
            if !self.is_qemu_running().await? {
                return Err(VmError::QemuEnded {
                    id: self.id.clone(),
                });
            }

            sleep(Duration::from_millis(100)).await;
        }
    }

    fn paths(&self) -> VmPaths<'_> {
        VmPaths::new(&self.dir)
    }

    /// The login this VM was made with: its name, its home and its primary
    /// group. A VM kept with a name alone was made with an image's own
    /// login, and is read as that login is ([`images_login`]).
    pub fn login(&self) -> User {
        let image = images_login(&self.user);
        User {
            name: image.name,
            home: self.home.clone().unwrap_or(image.home),
            primary_group: self.primary_group.clone().or(image.primary_group),
        }
    }

    /// Whether this VM was made with another login than `given`: another
    /// name, another home or another primary group.
    fn has_another_login_than(&self, given: &User) -> bool {
        self.login() != *given
    }

    async fn setup(ctx: &mut Context, options: VmSetupOptions<'_>) -> Result<Self, VmError> {
        Ok(setup_instance(ctx, options).await?)
    }

    /// Move the VM kept under `former.id` to `instance_id`, with every
    /// file of it, where it is the VM asked for ([`FormerId`]). Call it
    /// under the [`StartLock`] of `instance_id`: the lock of `former.id`
    /// is taken here, against a lusid that still names the VM so.
    ///
    /// Nothing is moved where a VM is there under `instance_id` already,
    /// where none is kept under `former.id`, or where the one kept there
    /// mounts another directory than `former.mounts`. A VM that runs is
    /// refused: its QEMU and its daemon hold the directory's name.
    async fn move_from_former_id(
        paths: &Paths,
        former: FormerId<'_>,
        instance_id: &str,
    ) -> Result<(), VmError> {
        let dir = paths.instance_dir(instance_id);
        if former.id == instance_id || Vm::load(&dir).await?.is_some() {
            return Ok(());
        }
        let _lock = StartLock::take(&paths.instance_lock(former.id)).await?;
        let Some(kept) = Vm::load(&paths.instance_dir(former.id)).await? else {
            return Ok(());
        };
        if kept
            .share
            .as_deref()
            .is_some_and(|share| share != former.mounts)
        {
            return Ok(());
        }
        if let Some(qemu) = kept.qemu_pid().await? {
            return Err(Box::new(RunsUnderFormerId {
                former: kept.id,
                id: instance_id.to_owned(),
                dir,
                qemu: qemu.as_raw(),
            })
            .into());
        }

        share::end_daemon(&kept.paths()).await?;
        // What a setup that was cut left under the new id.
        fs::remove_path(&dir)
            .await
            .map_err(VmError::RemoveHalfMade)?;
        fs::rename_file(&kept.dir, &dir)
            .await
            .map_err(VmError::MoveFormer)?;
        tracing::info!(
            from = %kept.dir.display(),
            to = %dir.display(),
            "the VM was kept under its former id, and is moved to the id asked for now"
        );
        let moved = Vm {
            id: instance_id.to_owned(),
            dir,
            ..kept
        };
        moved.save().await
    }

    /// The VM an instance directory holds. Where it holds none, clears the
    /// directory away and returns `None`.
    ///
    /// A `state.json` that holds bytes says a setup ended, and that all the
    /// setup wrote is on the disk: [`save`](Self::save) says how. A
    /// directory without one is what a setup that was cut left, by its
    /// process ending or by the machine going down, a part-written overlay
    /// among it. It is removed here so that the setup to come starts from
    /// nothing. Call it under the instance's [`StartLock`], or the files
    /// removed may be those of a setup still going.
    ///
    /// An empty `state.json` is read as none. [`save`](Self::save) cannot
    /// leave one. A save that syncs nothing can, where the machine goes
    /// down just after it, and so can a disk that did not keep what it was
    /// told to. The files beside it are no more known to be whole than it
    /// is. A state that holds bytes and does not parse is refused, and
    /// nothing removed: it may be a newer lusid's, with a VM's disk beside
    /// it.
    async fn load_or_clear(instance_dir: &Path) -> Result<Option<Self>, VmError> {
        if let Some(instance) = Vm::load(instance_dir).await? {
            return Ok(Some(instance));
        }
        fs::remove_path(instance_dir)
            .await
            .map_err(VmError::RemoveHalfMade)?;
        Ok(None)
    }

    /// The VM an instance directory holds, or `None` where it holds none:
    /// no `state.json`, or an empty one. Nothing is removed.
    ///
    /// The VM's directory is the one it is read in, and its id that
    /// directory's name, whatever the state holds of either: a directory
    /// that was moved ([`move_from_former_id`](Self::move_from_former_id))
    /// and whose state was not written after holds those of before.
    async fn load(instance_dir: &Path) -> Result<Option<Self>, VmError> {
        let state_path = VmPaths::new(instance_dir).state();
        let saved = fs::path_exists(&state_path)
            .await
            .map_err(VmError::StateExists)?;
        if !saved {
            return Ok(None);
        }
        let state_str = fs::read_file_to_string(&state_path)
            .await
            .map_err(VmError::StateRead)?;
        if state_str.is_empty() {
            tracing::warn!(
                state = %state_path.display(),
                "the VM's state is empty, as after a machine that went down in its setup: \
                 the instance holds no made VM"
            );
            return Ok(None);
        }
        let mut instance: Vm = serde_json::from_str(&state_str).map_err(VmError::StateSerde)?;
        instance.dir = instance_dir.to_path_buf();
        if let Some(id) = instance_dir.file_name().and_then(|name| name.to_str()) {
            instance.id = id.to_owned();
        }
        Ok(Some(instance))
    }

    /// Write `state.json`, the last step of a setup and the one that says
    /// the VM is made.
    ///
    /// Everything the setup wrote into the directory is synced first, then
    /// the state is synced under another name, given its name, and the
    /// directory synced. So the name `state.json` reaches the disk after
    /// the bytes of every file beside it, and after its own: a machine that
    /// goes down at any point comes back with no `state.json`, or with a
    /// whole one beside whole files, or without the directory. This rests
    /// on a sync that holds what it says it does, which no test takes a
    /// machine down to prove.
    async fn save(&self) -> Result<(), VmError> {
        fs::sync_dir_all(&self.dir)
            .await
            .map_err(VmError::SyncInstance)?;
        let state_path = self.paths().state();
        let state = serde_json::to_string_pretty(self).map_err(VmError::StateSerde)?;
        fs::write_file_durable(state_path, state.as_bytes())
            .await
            .map_err(VmError::StateWrite)?;
        Ok(())
    }

    /// Delete the instance directory (overlay, OVMF vars, cloud-init, keypair,
    /// state), once the daemon of its share is ended where one runs. The
    /// caller is responsible for [`stop`](Self::stop)ping qemu first;
    /// removing a running instance's dir is undefined behaviour.
    pub async fn remove(self) -> Result<(), VmError> {
        share::end_daemon(&self.paths()).await?;
        fs::remove_dir(self.dir).await.map_err(VmError::RemoveDir)?;
        Ok(())
    }

    /// Start the VM, and wait until it answers on its SSH port: the
    /// share's daemon first, for a VM with a share, since QEMU connects to
    /// it as it starts. A start that fails ends the daemon it started.
    async fn start(&self, ctx: &mut Context, graphics: Option<bool>) -> Result<(), VmError> {
        let executables = ctx.executables();
        if let Some(share) = &self.share {
            let virtiofsd = executables
                .virtiofsd()
                .ok_or(ShareError::DaemonNotLookedFor)?;
            share::start_daemon(virtiofsd, &self.paths(), share).await?;
        }
        let started = async {
            instance_start(executables, self, graphics).await?;
            self.wait_for_ssh().await
        };
        let started = started.await;
        if started.is_err()
            && let Err(error) = share::end_daemon(&self.paths()).await
        {
            tracing::warn!(%error, "the daemon of a VM that did not start was not ended");
        }
        started
    }

    /// Whether this instance's QEMU process is there: whether something
    /// answers on its QMP socket, which QEMU listens on for as long as it
    /// runs.
    ///
    /// `qemu.pid` does not say so. It outlives its process, as the socket's
    /// file does, and its number may by then be another process's. A
    /// connect to a socket file nobody listens on is refused, whoever left
    /// it.
    async fn is_qemu_running(&self) -> Result<bool, VmError> {
        let path = self.paths().qemu_qmp_socket_path();
        match UnixStream::connect(&path).await {
            Ok(_) => Ok(true),
            // A listener whose queue is full is a listener still.
            Err(source) if source.kind() == ErrorKind::WouldBlock => Ok(true),
            Err(source)
                if matches!(
                    source.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                Ok(false)
            }
            Err(source) if source.kind() == ErrorKind::InvalidInput => {
                Err(VmError::QemuSocketPath { path, source })
            }
            Err(source) => Err(VmError::QemuSocket { path, source }),
        }
    }

    fn is_ssh_open(&self) -> bool {
        is_tcp_port_open(self.ssh_port)
    }

    /// Kill the qemu process via `SIGKILL` on the pid stored in `qemu.pid`.
    /// Does nothing where no QEMU of this instance runs: the pid a dead one
    /// left may be another process's by now. The daemon of the VM's share
    /// is ended too, where one runs: it ends with its QEMU by itself, and
    /// this does not wait on that.
    ///
    /// Note(cc): this is an unconditional hard kill - no `SIGTERM` grace
    /// period, no QMP `system_powerdown`. Fine for the dev workflow (overlay
    /// disk absorbs the damage), but worth revisiting if guests ever carry
    /// state worth flushing.
    pub async fn stop(&self) -> Result<(), VmError> {
        if let Some(pid) = self.qemu_pid().await? {
            kill(pid, Some(Signal::SIGKILL)).map_err(VmError::KillPid)?;
        }
        share::end_daemon(&self.paths()).await?;
        Ok(())
    }

    /// The process of this instance's QEMU, as `qemu.pid` names it, or
    /// `None` where no QEMU of the instance runs: the pid a dead one left
    /// may be another process's by now.
    async fn qemu_pid(&self) -> Result<Option<Pid>, VmError> {
        if !self.is_qemu_running().await? {
            return Ok(None);
        }
        let pid_str = fs::read_file_to_string(&self.paths().qemu_pid_path())
            .await
            .map_err(VmError::ReadPid)?;
        // QEMU ends the number with a newline.
        let pid_int: i32 = FromStr::from_str(pid_str.trim()).map_err(VmError::ParsePid)?;
        Ok(Some(Pid::from_raw(pid_int)))
    }

    /// Load (or create on first call) the instance's ed25519 SSH keypair from
    /// `<dir>/id_ed25519[.pub]`. Matches the public key seeded into the guest
    /// by cloud-init, so SSH connections authenticate out of the box.
    pub async fn ssh_keypair(&self) -> Result<SshKeypair, VmError> {
        SshKeypair::load_or_create(&self.dir)
            .await
            .map_err(VmError::LoadSshKeypair)
    }
}

/// A host→guest TCP forward translated into a QEMU `hostfwd` rule. An omitted
/// `host_ip` binds `0.0.0.0`; an omitted `host_port` reuses `vm_port`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VmPort {
    pub host_ip: Option<Ipv4Addr>,
    pub host_port: Option<u16>,
    pub vm_port: u16,
}

impl Display for VmPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut wrote_left = false;
        if let Some(ip) = self.host_ip {
            write!(f, "{}", ip)?;
            wrote_left = true;
        }
        if let Some(port) = self.host_port {
            if wrote_left {
                write!(f, ":")?;
            }
            write!(f, "{}", port)?;
            wrote_left = true;
        }
        if wrote_left {
            write!(f, "->")?;
        }
        write!(f, "{}/tcp", self.vm_port)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};

    use tokio::net::UnixSocket;

    use super::*;
    use crate::qemu::QemuError;

    /// The test's budget for a wait, so that a wait that hangs fails as a
    /// hang.
    const BUDGET: Duration = Duration::from_secs(300);

    /// The SSH port of a VM that answers on none. A connect to port 0 fails,
    /// and no listener is ever given it. A port that was free a moment ago
    /// will not do: another test may be listening on it by now.
    const NO_PORT: u16 = 0;

    /// A VM as a setup that ended would describe it, in `dir`.
    pub(super) fn vm_in(dir: &Path) -> Vm {
        Vm {
            id: "machine".to_owned(),
            dir: dir.to_path_buf(),
            arch: Arch::X86_64,
            linux: Linux::Debian { version: 13 },
            user: "debian".to_owned(),
            home: None,
            primary_group: None,
            login_password: None,
            ssh_port: 2222,
            memory_size: None,
            cpu_count: None,
            disk_size: None,
            ports: Vec::new(),
            kvm: None,
            ready_check: None,
            share: None,
        }
    }

    fn user(name: &str, home: &str, primary_group: &str) -> User {
        User {
            name: name.to_owned(),
            home: PathBuf::from(home),
            primary_group: Some(primary_group.to_owned()),
        }
    }

    /// A VM made with `login` in the place of the image's own.
    fn vm_made_with(login: &User) -> Vm {
        Vm {
            user: login.name.clone(),
            home: Some(login.home.clone()),
            primary_group: login.primary_group.clone(),
            ..vm_in(Path::new("/data/vm/instances/desk"))
        }
    }

    #[test]
    fn a_vm_kept_under_one_login_whose_entry_now_gives_another_name_another_home_or_another_primary_group_has_another_login()
     {
        let kept = user("mikey", "/srv/people/mikey", "staff");
        let vm = vm_made_with(&kept);

        assert!(!vm.has_another_login_than(&asked_login(Some(&kept), "debian")));
        for given in [
            user("deploy", "/srv/people/mikey", "staff"),
            user("mikey", "/home/mikey", "staff"),
            user("mikey", "/srv/people/mikey", "mikey"),
        ] {
            assert!(
                vm.has_another_login_than(&asked_login(Some(&given), "debian")),
                "{given:?}"
            );
        }
        // An entry that declares no user any more gives the image's login.
        assert!(vm.has_another_login_than(&asked_login(None, "debian")));
    }

    /// The state of a VM made before a caller could give a login holds a
    /// name and neither a home nor a group.
    #[test]
    fn a_vm_kept_with_a_name_alone_whose_entry_gives_the_image_s_login_has_no_other_login() {
        let state = serde_json::to_value(vm_in(Path::new("/data/vm/instances/machine")))
            .expect("the state");
        assert_eq!(state.get("home"), None, "{state}");
        assert_eq!(state.get("primary_group"), None, "{state}");
        let vm: Vm = serde_json::from_value(state).expect("a VM of a state with a name alone");

        assert!(!vm.has_another_login_than(&asked_login(None, "debian")));
    }

    /// An entry may declare the image's login by its name, as `arch` with
    /// the home `/home/arch`. A VM kept with a name alone is that login
    /// where the home and the group are the image's own too, and no other.
    #[test]
    fn a_vm_kept_with_a_name_alone_whose_entry_declares_the_image_s_login_by_name_home_and_group_has_no_other_login()
     {
        let vm = vm_in(Path::new("/data/vm/instances/machine"));

        let declared = user("debian", "/home/debian", "debian");
        assert!(!vm.has_another_login_than(&asked_login(Some(&declared), "debian")));
        for given in [
            user("debian", "/srv/debian", "debian"),
            user("debian", "/home/debian", "users"),
        ] {
            assert!(
                vm.has_another_login_than(&asked_login(Some(&given), "debian")),
                "{given:?}"
            );
        }
    }

    #[test]
    fn the_refusal_of_a_vm_with_another_login_names_the_vm_both_users_how_the_vm_is_stopped_and_the_vm_s_directory()
     {
        let refusal = OtherLogin {
            id: "desk".to_owned(),
            dir: PathBuf::from("/data/vm/instances/desk"),
            kept: user("debian", "/home/debian", "debian"),
            given: user("mikey", "/srv/people/mikey", "staff"),
            qemu: Some(4242),
        };

        assert_eq!(
            refusal.to_string(),
            "the VM `desk` was made with the login `debian` (home `/home/debian`, primary group \
             `debian`), and its machine's entry now gives `mikey` (home `/srv/people/mikey`, \
             primary group `staff`): a VM's login is fixed when the VM is made, and no session \
             was opened. To have the VM made again, with its disk lost: stop it with \
             `kill 4242`, its QEMU process, then remove its directory, \
             /data/vm/instances/desk, and run this again. No command of lusid stops or removes \
             a VM"
        );

        let stopped = OtherLogin {
            qemu: None,
            ..refusal
        };
        assert_eq!(
            stopped.to_string(),
            "the VM `desk` was made with the login `debian` (home `/home/debian`, primary group \
             `debian`), and its machine's entry now gives `mikey` (home `/srv/people/mikey`, \
             primary group `staff`): a VM's login is fixed when the VM is made, and no session \
             was opened. To have the VM made again, with its disk lost: remove its directory, \
             /data/vm/instances/desk, the VM being stopped, and run this again. No command of \
             lusid stops or removes a VM"
        );
    }

    #[test]
    fn the_refusal_of_a_vm_whose_login_password_differs_says_how_it_differs_and_how_the_vm_is_made_again_and_holds_no_password()
     {
        let refusal = |differs, qemu| {
            OtherLoginPassword {
                id: "desk".to_owned(),
                dir: PathBuf::from("/data/vm/instances/desk"),
                differs,
                qemu,
            }
            .to_string()
        };

        assert_eq!(
            refusal(PasswordDiffers::NowGiven, Some(4242)),
            "the VM `desk` was made with a login whose `sudo` asks nothing, and its machine's \
             entry now gives the login a password, `vm.login_password`: a login's password and \
             whether its `sudo` asks for it are fixed when the VM is made, and no session was \
             opened. To have the VM made again, with its disk lost: stop it with `kill 4242`, \
             its QEMU process, then remove its directory, /data/vm/instances/desk, and run this \
             again. No command of lusid stops or removes a VM"
        );
        assert_eq!(
            refusal(PasswordDiffers::NoLongerGiven, None),
            "the VM `desk` was made with a password for its login, and its machine's entry now \
             gives none, with no `vm.login_password`: a login's password and whether its `sudo` \
             asks for it are fixed when the VM is made, and no session was opened. To have the \
             VM made again, with its disk lost: remove its directory, /data/vm/instances/desk, \
             the VM being stopped, and run this again. No command of lusid stops or removes a VM"
        );
        assert_eq!(
            refusal(PasswordDiffers::Another, None),
            "the VM `desk` was made with another password for its login than its machine's \
             entry now gives as `vm.login_password`: a login's password and whether its `sudo` \
             asks for it are fixed when the VM is made, and no session was opened. To have the \
             VM made again, with its disk lost: remove its directory, /data/vm/instances/desk, \
             the VM being stopped, and run this again. No command of lusid stops or removes a VM"
        );
    }

    /// The state of a VM made before a login could be given a password
    /// holds none, and still reads.
    #[test]
    fn a_state_that_holds_no_login_password_reads_as_a_vm_whose_login_has_none() {
        let state = serde_json::to_value(vm_in(Path::new("/data/vm/instances/machine")))
            .expect("the state");
        assert_eq!(state.get("login_password"), None, "{state}");

        let vm: Vm = serde_json::from_value(state).expect("a VM of a state with no password");

        assert_eq!(vm.login_password, None);
    }

    /// What a setup leaves when it is cut after the overlay and before the
    /// state is saved.
    #[tokio::test]
    async fn an_instance_directory_whose_setup_did_not_end_is_not_loaded_as_a_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path().join("machine");
        std::fs::create_dir(&dir).expect("the instance directory");
        std::fs::write(VmPaths::new(&dir).overlay_image_path(), b"half an overlay")
            .expect("a part-written overlay");

        let loaded = Vm::load_or_clear(&dir).await.expect("read the directory");

        assert!(loaded.is_none(), "a half-made instance was loaded as a VM");
        assert!(
            !dir.exists(),
            "what the cut setup left is still there for the next setup to trip on"
        );
    }

    #[tokio::test]
    async fn an_instance_directory_that_is_not_there_holds_no_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");

        let loaded = Vm::load_or_clear(&scratch.path().join("machine"))
            .await
            .expect("read the directory");

        assert!(loaded.is_none());
    }

    #[tokio::test]
    async fn an_instance_whose_state_was_saved_is_loaded_with_its_files_left() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path().join("machine");
        std::fs::create_dir(&dir).expect("the instance directory");
        let overlay = VmPaths::new(&dir).overlay_image_path();
        std::fs::write(&overlay, b"an overlay").expect("the overlay");
        vm_in(&dir).save().await.expect("save the state");

        let loaded = Vm::load_or_clear(&dir)
            .await
            .expect("read the directory")
            .expect("a VM whose setup ended is loaded");

        assert_eq!(loaded.ssh_port, 2222);
        assert!(overlay.exists(), "a made VM lost its overlay");
    }

    /// What a machine that went down leaves of a state that was not synced
    /// before it was given its name, or a disk that did not keep what it
    /// was told to: the name is there and the bytes are not. No save writes
    /// an empty state, so it is no made VM's.
    #[tokio::test]
    async fn an_instance_whose_state_json_is_empty_is_made_again_and_does_not_fail_every_start() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path().join("machine");
        std::fs::create_dir(&dir).expect("the instance directory");
        let paths = VmPaths::new(&dir);
        std::fs::write(paths.overlay_image_path(), b"an overlay, whole or not")
            .expect("the overlay");
        std::fs::write(paths.state(), b"").expect("an empty state");

        let loaded = Vm::load_or_clear(&dir).await.expect("read the directory");

        assert!(loaded.is_none(), "an empty state was loaded as a VM");
        assert!(
            !dir.exists(),
            "the instance is still there for the next setup to trip on"
        );
    }

    /// A state that holds bytes and does not parse may be one a newer lusid
    /// wrote, so nothing says the machine went down. Its VM's disk is not
    /// lusid's to remove.
    #[tokio::test]
    async fn an_instance_whose_state_json_holds_what_does_not_parse_is_refused_with_its_files_left()
    {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path().join("machine");
        std::fs::create_dir(&dir).expect("the instance directory");
        let paths = VmPaths::new(&dir);
        std::fs::write(paths.overlay_image_path(), b"an overlay").expect("the overlay");
        std::fs::write(paths.state(), b"{\"id\": \"machine\"").expect("a state");

        let loaded = Vm::load_or_clear(&dir).await;

        assert!(matches!(loaded, Err(VmError::StateSerde(_))), "{loaded:?}");
        assert!(paths.overlay_image_path().exists(), "the VM lost its disk");
    }

    /// A machine that went down with its VM up leaves both the pid file and
    /// the socket's file. The pid here is of a process that ended and was
    /// waited for.
    ///
    /// The socket's file is left by a socket that is bound and never
    /// listens. A listener this test made and dropped would not do: a
    /// process another test starts holds a copy of every descriptor of the
    /// test process until it execs its program, and a connect in that time
    /// finds the listener there.
    #[tokio::test]
    async fn a_pid_file_whose_process_is_gone_does_not_count_as_a_running_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        let mut gone = Command::new("true").spawn().expect("start a process");
        let pid = gone.id();
        gone.wait().expect("the process ended");
        std::fs::write(vm.paths().qemu_pid_path(), pid.to_string()).expect("the pid file");
        let socket = UnixSocket::new_stream().expect("a socket");
        socket
            .bind(vm.paths().qemu_qmp_socket_path())
            .expect("the socket's file");
        drop(socket);
        assert!(
            vm.paths().qemu_qmp_socket_path().exists(),
            "the socket's file outlives its socket, as it does a QEMU that was killed"
        );

        assert!(!vm.is_qemu_running().await.expect("ask whether QEMU runs"));
    }

    /// The pid of a live process that is not this VM's QEMU, as a pid file
    /// holds once its number is given out again. `stop` must leave that
    /// process be.
    #[tokio::test]
    async fn a_pid_file_that_names_another_live_process_does_not_count_as_a_running_vm() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        // Ends when its stdin does, which is when this test lets go of it.
        let mut other = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start a process");
        std::fs::write(vm.paths().qemu_pid_path(), other.id().to_string()).expect("the pid file");

        let running = vm.is_qemu_running().await.expect("ask whether QEMU runs");
        let stopped = vm.stop().await;
        let still_there = other.try_wait().expect("ask after the process").is_none();
        other.kill().expect("end the process");
        other.wait().expect("the process ended");

        assert!(!running, "another process's pid counted as this VM's QEMU");
        stopped.expect("stopping a VM that does not run");
        assert!(
            still_there,
            "`stop` killed the process a stale pid file names"
        );
    }

    /// A process stands in for QEMU, with a listener on the QMP socket and
    /// its pid in the file as QEMU writes it, a newline after the number.
    #[tokio::test]
    async fn stop_kills_the_running_qemu_its_pid_file_names() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        let _socket = UnixListener::bind(vm.paths().qemu_qmp_socket_path()).expect("the socket");
        // Ends when its stdin does, should `stop` leave it.
        let mut qemu = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start a process");
        std::fs::write(vm.paths().qemu_pid_path(), format!("{}\n", qemu.id()))
            .expect("the pid file");

        let stopped = vm.stop().await;
        drop(qemu.stdin.take());
        let status = qemu.wait().expect("the process ended");

        stopped.expect("stop the VM");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(Signal::SIGKILL as i32),
            "the process ended, and not by `stop`"
        );
    }

    /// A VM whose QEMU is gone, with no listener on its QMP socket, and
    /// whose SSH port nothing listens on.
    #[tokio::test]
    async fn the_wait_for_a_vm_s_ssh_ends_once_its_qemu_has_ended() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let mut vm = vm_in(scratch.path());
        vm.ssh_port = NO_PORT;

        let error = tokio::time::timeout(BUDGET, vm.wait_for_ssh())
            .await
            .expect("the wait ended")
            .expect_err("QEMU is gone");

        assert!(
            matches!(&error, VmError::QemuEnded { id } if id == "machine"),
            "not the end of the VM's QEMU: {error:?}"
        );
    }

    /// A base context whose directories are all under `scratch`.
    fn context_in(scratch: &Path) -> BaseContext {
        let paths = lusid_ctx::Paths::new(
            scratch.join("data"),
            scratch.join("cache"),
            scratch.join("runtime"),
            scratch.join("state"),
        );
        BaseContext::with_paths(scratch, paths)
    }

    /// The entry of a Debian 13 x86-64 machine, whose image `images.toml`
    /// holds.
    fn entry() -> Machine {
        entry_with("")
    }

    /// That entry, with the lines `lines` beside its facts.
    fn entry_with(lines: &str) -> Machine {
        toml::from_str(&format!(
            r#"
hostname = "machine"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
{lines}
"#
        ))
        .expect("the test's entry is one")
    }

    /// The shell script `script` as a program at `file`.
    fn stand_in(file: &Path, script: &str) {
        use std::os::unix::fs::PermissionsExt;

        std::fs::write(file, format!("#!/bin/sh\n{script}\n")).expect("write a stand-in");
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
    }

    /// Places of the test's own: a `PATH` of one directory under
    /// `scratch`, in which the shell script `qemu` stands in for the QEMU
    /// of an x86-64 VM, and an empty one for each other program a VM
    /// needs. No place holds a `virtiofsd`.
    fn path_whose_qemu_is(scratch: &Path, qemu: &str) -> Places {
        let dir = scratch.join("bin");
        std::fs::create_dir(&dir).expect("the directory of the stand-ins");
        for (program, script) in [
            ("qemu-system-x86_64", qemu),
            ("qemu-img", ""),
            ("mkisofs", ""),
        ] {
            stand_in(&dir.join(program), script);
        }
        Places {
            path: Some(dir.into_os_string()),
            virtiofsd: vec![scratch.join("libexec/virtiofsd")],
        }
    }

    /// Put a stand-in for `virtiofsd` at the place of `places` for it,
    /// which is on no `PATH`, as Debian's is. It writes a line into
    /// `<scratch>/order` with its arguments, makes a file where it is told
    /// to listen, and stays, as the daemon does, for the test's budget at
    /// most.
    fn with_a_virtiofsd(scratch: &Path, places: &Places) {
        let file = &places.virtiofsd[0];
        std::fs::create_dir(file.parent().expect("a directory")).expect("the directory");
        let order = scratch.join("order");
        stand_in(
            file,
            &format!(
                "echo \"virtiofsd $*\" >> {order}\n\
                 while [ $# -gt 0 ]; do [ \"$1\" = --socket-path ] && socket=$2; shift; done\n\
                 : > \"$socket\"\n\
                 sleep {budget}",
                order = shell_words::quote(&order.to_string_lossy()),
                budget = BUDGET.as_secs(),
            ),
        );
    }

    /// A QEMU that writes a line into `<scratch>/order`, and is gone once
    /// it has detached, which ends the boot.
    fn qemu_that_says_it_started(scratch: &Path) -> String {
        format!(
            "echo qemu >> {}; exit 0",
            shell_words::quote(&scratch.join("order").to_string_lossy())
        )
    }

    /// What the stand-ins wrote as they started, a line each, in order.
    fn order(scratch: &Path) -> Vec<String> {
        std::fs::read_to_string(scratch.join("order"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// A scratch family of lusid's directories that holds the VM `machine`,
    /// made already and not running, and the `PATH` on which `qemu` stands
    /// in for its QEMU. Nothing listens on the VM's SSH port.
    async fn a_made_vm_whose_qemu_is(qemu: &str) -> (tempfile::TempDir, BaseContext, Places) {
        a_vm_made_with_the_login_password(None, qemu).await
    }

    /// The directory a test's VM mounts. Nothing reads it: no daemon of
    /// the tests serves one.
    const SHARE: &str = "/home/mikey/repos/desk";

    /// A scratch family that holds the VM `machine`, made with `share`
    /// and not running, a QEMU that says it started, and a `virtiofsd`.
    async fn a_vm_made_with_the_share(
        share: Option<&str>,
    ) -> (tempfile::TempDir, BaseContext, Places) {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let ctx = context_in(scratch.path());
        let dir = Paths::new(ctx.paths().clone()).instance_dir("machine");
        std::fs::create_dir_all(&dir).expect("the instance directory");
        let mut vm = vm_in(&dir);
        vm.share = share.map(PathBuf::from);
        vm.ssh_port = NO_PORT;
        vm.save().await.expect("save the state");
        let places = path_whose_qemu_is(scratch.path(), &qemu_that_says_it_started(scratch.path()));
        with_a_virtiofsd(scratch.path(), &places);
        (scratch, ctx, places)
    }

    /// The paths of the VM `machine` of `ctx`.
    fn instance_dir(ctx: &BaseContext) -> PathBuf {
        Paths::new(ctx.paths().clone()).instance_dir("machine")
    }

    /// [`a_made_vm_whose_qemu_is`], for a VM whose login was made with the
    /// password `login_password`.
    async fn a_vm_made_with_the_login_password(
        login_password: Option<&str>,
        qemu: &str,
    ) -> (tempfile::TempDir, BaseContext, Places) {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let ctx = context_in(scratch.path());
        let dir = Paths::new(ctx.paths().clone()).instance_dir("machine");
        std::fs::create_dir_all(&dir).expect("the instance directory");
        let mut vm = vm_in(&dir);
        vm.login_password = login_password.map(str::to_owned);
        vm.ssh_port = NO_PORT;
        vm.save().await.expect("save the state");
        let path = path_whose_qemu_is(scratch.path(), qemu);
        (scratch, ctx, path)
    }

    /// Run the VM `machine`, with its programs found in `path`.
    async fn boot(ctx: &mut BaseContext, path: &Places) -> Result<Vm, VmError> {
        boot_of(&entry(), ctx, path).await
    }

    /// Run the VM `machine` of the entry `machine`, with its programs found
    /// in `path`, and no share.
    async fn boot_of(
        machine: &Machine,
        ctx: &mut BaseContext,
        path: &Places,
    ) -> Result<Vm, VmError> {
        boot_with(machine, None, ctx, path).await
    }

    /// Run the VM `machine` of the entry `machine`, given `share`.
    async fn boot_with(
        machine: &Machine,
        share: Option<&str>,
        ctx: &mut BaseContext,
        places: &Places,
    ) -> Result<Vm, VmError> {
        boot_as("machine", None, machine, share, ctx, places).await
    }

    /// Run the VM `instance_id` of the entry `machine`, given `share`,
    /// which may still be kept under `formerly`.
    async fn boot_as(
        instance_id: &str,
        formerly: Option<FormerId<'_>>,
        machine: &Machine,
        share: Option<&str>,
        ctx: &mut BaseContext,
        places: &Places,
    ) -> Result<Vm, VmError> {
        let options = VmOptions {
            instance_id,
            machine,
            ports: Vec::new(),
            login: None,
            share: share.map(Path::new),
            formerly,
        };

        tokio::time::timeout(BUDGET, Vm::run_on(ctx, options, places))
            .await
            .expect("the boot ended")
    }

    /// The VM `id` of `ctx` as its state holds it.
    async fn kept_as(ctx: &BaseContext, id: &str) -> Option<Vm> {
        Vm::load(&Paths::new(ctx.paths().clone()).instance_dir(id))
            .await
            .expect("read the state")
    }

    /// The daemon is started first, since QEMU connects to it as it
    /// starts, and a kept VM that is started again gets one again. The
    /// stand-in for QEMU is gone at once, which fails the start.
    #[tokio::test]
    async fn a_vm_with_a_share_has_its_daemon_started_before_its_qemu_with_the_share() {
        let (scratch, mut ctx, places) = a_vm_made_with_the_share(Some(SHARE)).await;

        let error = boot_with(&entry(), Some(SHARE), &mut ctx, &places)
            .await
            .expect_err("QEMU is gone");

        assert!(matches!(&error, VmError::QemuEnded { .. }), "{error:?}");
        let order = order(scratch.path());
        let dir = instance_dir(&ctx);
        let socket = VmPaths::new(&dir).share_socket_path();
        assert_eq!(order.len(), 2, "{order:?}");
        assert!(
            order[0].starts_with(&format!(
                "virtiofsd --shared-dir {SHARE} --socket-path {} --readonly ",
                socket.display()
            )),
            "{order:?}"
        );
        assert_eq!(order[1], "qemu");
        let mode = std::fs::metadata(VmPaths::new(&dir).share_dir())
            .expect("the daemon's directory")
            .permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o700,
            "the daemon's directory is its owner's alone"
        );
    }

    /// The stand-in for QEMU is gone at once, which fails the start after
    /// its daemon was started.
    // Rests on `/proc`, where `share::running_daemon` finds the daemon,
    // which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_start_that_fails_ends_the_daemon_of_the_vm_s_share() {
        let (scratch, mut ctx, places) = a_vm_made_with_the_share(Some(SHARE)).await;

        let error = boot_with(&entry(), Some(SHARE), &mut ctx, &places)
            .await
            .expect_err("QEMU is gone");

        assert!(matches!(&error, VmError::QemuEnded { .. }), "{error:?}");
        let order = order(scratch.path());
        assert!(
            order
                .first()
                .is_some_and(|line| line.starts_with("virtiofsd ")),
            "the stand-in for the daemon did not run: {order:?}"
        );
        let dir = instance_dir(&ctx);
        assert_eq!(share::running_daemon(&VmPaths::new(&dir)), None);
    }

    #[tokio::test]
    async fn a_vm_with_no_share_starts_no_daemon() {
        let (scratch, mut ctx, places) = a_vm_made_with_the_share(None).await;

        let error = boot(&mut ctx, &places).await.expect_err("QEMU is gone");

        assert!(matches!(&error, VmError::QemuEnded { .. }), "{error:?}");
        assert_eq!(order(scratch.path()), ["qemu"]);
        assert!(!VmPaths::new(&instance_dir(&ctx)).share_dir().exists());
    }

    /// No VM is there yet, so a setup would come next. The refusal comes
    /// before it: nothing of the instance is made, and no QEMU started.
    #[tokio::test]
    async fn with_no_virtiofsd_where_lusid_looks_a_vm_with_a_share_is_refused_before_its_setup_and_its_qemu_and_a_vm_with_no_share_starts()
     {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let mut ctx = context_in(scratch.path());
        let places = path_whose_qemu_is(scratch.path(), &qemu_that_says_it_started(scratch.path()));

        let error = boot_with(&entry(), Some(SHARE), &mut ctx, &places)
            .await
            .expect_err("no virtiofsd is there");

        let message = error.to_string();
        assert!(
            message.contains("needs `virtiofsd`")
                && message.contains("install the package `virtiofsd`")
                && message.contains(&places.virtiofsd[0].display().to_string()),
            "{message}"
        );
        assert!(!instance_dir(&ctx).exists(), "a part of the VM was made");
        assert!(order(scratch.path()).is_empty(), "QEMU was started");

        let (scratch, mut ctx, places) = a_vm_made_with_the_share(None).await;
        let places = Places {
            virtiofsd: Vec::new(),
            ..places
        };
        let error = boot(&mut ctx, &places).await.expect_err("QEMU is gone");
        assert!(matches!(&error, VmError::QemuEnded { .. }), "{error:?}");
        assert_eq!(order(scratch.path()), ["qemu"]);
    }

    /// Each kept VM is down, as one a lusid of before the mount made, one
    /// whose entry lost its `remote`, and one whose entry gained one. QEMU
    /// is given the share at each start, so the VM takes the one asked: the
    /// stand-in for QEMU is gone at once, which ends the boot.
    #[tokio::test]
    async fn a_stopped_vm_kept_with_another_share_than_the_one_asked_or_with_none_is_started_with_the_share_asked_and_its_files_are_left()
     {
        for (kept, given) in [
            (None, Some(SHARE)),
            (Some("/home/mikey/repos/other"), Some(SHARE)),
            (Some(SHARE), None),
        ] {
            let (scratch, mut ctx, places) = a_vm_made_with_the_share(kept).await;
            let overlay = VmPaths::new(&instance_dir(&ctx)).overlay_image_path();
            std::fs::write(&overlay, b"an overlay").expect("the overlay");

            let error = boot_with(&entry(), given, &mut ctx, &places)
                .await
                .expect_err("QEMU is gone");

            assert!(
                matches!(&error, VmError::QemuEnded { .. }),
                "{kept:?} {given:?}: {error:?}"
            );
            let order = order(scratch.path());
            match given {
                Some(share) => {
                    assert_eq!(order.len(), 2, "{order:?}");
                    assert!(
                        order[0].starts_with(&format!("virtiofsd --shared-dir {share} ")),
                        "{order:?}"
                    );
                    assert_eq!(order[1], "qemu");
                }
                None => assert_eq!(order, ["qemu"], "{kept:?}"),
            }
            let vm = kept_as(&ctx, "machine").await.expect("the VM is kept");
            assert_eq!(vm.share.as_deref(), given.map(Path::new), "{kept:?}");
            assert_eq!(
                std::fs::read(&overlay).expect("the overlay"),
                b"an overlay",
                "the VM lost its disk"
            );
        }
    }

    /// The VM runs. What its QEMU was started with is not changed under
    /// it: nothing is started, no session opened, and its state is left.
    #[tokio::test]
    async fn a_running_vm_whose_share_is_not_the_one_asked_is_refused_by_an_error_that_names_the_vm_both_directories_and_how_the_vm_is_stopped()
     {
        for (kept, given, names) in [
            (
                None,
                Some(SHARE),
                "was started to mount no directory of this machine, and is now asked to mount \
                 this machine's /home/mikey/repos/desk:",
            ),
            (
                Some("/home/mikey/repos/other"),
                Some(SHARE),
                "was started to mount this machine's /home/mikey/repos/other, and is now asked \
                 to mount this machine's /home/mikey/repos/desk:",
            ),
            (
                Some(SHARE),
                None,
                "was started to mount this machine's /home/mikey/repos/desk, and is now asked \
                 to mount no directory of this machine:",
            ),
        ] {
            let (scratch, mut ctx, places) = a_vm_made_with_the_share(kept).await;
            let vm = kept_as(&ctx, "machine").await.expect("the VM");
            let (_socket, mut qemu) = a_running_qemu_of(&vm);

            let error = boot_with(&entry(), given, &mut ctx, &places)
                .await
                .expect_err("the VM runs with another share");
            let pid = qemu.id() as i32;
            drop(qemu.stdin.take());
            qemu.wait().expect("the stand-in for QEMU ended");

            let VmError::OtherShare(refusal) = &error else {
                panic!("{kept:?} {given:?}: not a refusal of the share: {error:?}");
            };
            assert_eq!(
                **refusal,
                OtherShare {
                    id: "machine".to_owned(),
                    kept: kept.map(PathBuf::from),
                    given: given.map(PathBuf::from),
                    qemu: pid,
                }
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "the VM `machine` runs, and {names} what a VM mounts is fixed when the VM \
                     is started, and no session was opened. Stop the VM with `kill {pid}`, its \
                     QEMU process, and run this again: the VM is started to mount what is \
                     asked, and keeps its disk. No command of lusid stops a VM"
                )
            );
            assert!(order(scratch.path()).is_empty(), "{kept:?} {given:?}");
            let vm = kept_as(&ctx, "machine").await.expect("the VM is kept");
            assert_eq!(vm.share.as_deref(), kept.map(Path::new));
        }
    }

    /// The id a test's VM is asked for by, where `machine` is its former
    /// id: the id of before and something after it.
    const NEW_ID: &str = "machine-0a1b2c3d";

    /// The former id of a test's VM, whose VM is the one asked for where
    /// it mounts [`SHARE`] or nothing.
    fn formerly_machine() -> Option<FormerId<'static>> {
        Some(FormerId {
            id: "machine",
            mounts: Path::new(SHARE),
        })
    }

    /// A VM an earlier lusid made, under its machine's id alone: one made
    /// before a VM could mount a directory, one made to mount this
    /// project, and one made to mount it whose entry has gained a `remote`
    /// since, so that no share is asked. Each is down. It is found: moved
    /// to the id asked for, with its disk, and started there with the
    /// share asked.
    #[tokio::test]
    async fn a_stopped_vm_kept_under_its_former_id_is_moved_to_the_id_asked_for_with_its_files_and_started_there()
     {
        for (kept, given) in [
            (None, Some(SHARE)),
            (Some(SHARE), Some(SHARE)),
            (Some(SHARE), None),
        ] {
            let (scratch, mut ctx, places) = a_vm_made_with_the_share(kept).await;
            let former_dir = instance_dir(&ctx);
            std::fs::write(
                VmPaths::new(&former_dir).overlay_image_path(),
                b"an overlay",
            )
            .expect("the overlay");

            let error = boot_as(
                NEW_ID,
                formerly_machine(),
                &entry(),
                given,
                &mut ctx,
                &places,
            )
            .await
            .expect_err("QEMU is gone");

            assert!(matches!(&error, VmError::QemuEnded { .. }), "{error:?}");
            assert!(!former_dir.exists(), "{kept:?}: the VM is in two places");
            let vm = kept_as(&ctx, NEW_ID).await.expect("the VM is kept");
            let dir = Paths::new(ctx.paths().clone()).instance_dir(NEW_ID);
            assert_eq!((vm.id.as_str(), &vm.dir), (NEW_ID, &dir));
            assert_eq!(vm.share.as_deref(), given.map(Path::new), "{kept:?}");
            assert_eq!(
                std::fs::read(vm.paths().overlay_image_path()).expect("the overlay"),
                b"an overlay",
                "the VM lost its disk"
            );
            let state = std::fs::read_to_string(vm.paths().state()).expect("the state");
            assert!(
                state.contains(&format!("\"id\": \"{NEW_ID}\"")),
                "the state names the VM as it was: {state}"
            );
            let order = order(scratch.path());
            if given.is_none() {
                assert_eq!(order, ["qemu"], "{kept:?}");
                continue;
            }
            assert_eq!(order.len(), 2, "{order:?}");
            assert!(
                order[0].starts_with(&format!(
                    "virtiofsd --shared-dir {SHARE} --socket-path {} ",
                    vm.paths().share_socket_path().display()
                )),
                "{order:?}"
            );
        }
    }

    /// The VM runs under its former id. Its QEMU holds the directory's
    /// name, so it is not moved: nothing is started, no VM is made under
    /// the id asked for, and every file of it is left.
    #[tokio::test]
    async fn a_running_vm_kept_under_its_former_id_is_refused_by_an_error_that_names_it_and_how_it_is_stopped_and_its_files_are_left()
     {
        let (scratch, mut ctx, places) = a_vm_made_with_the_share(None).await;
        let vm = kept_as(&ctx, "machine").await.expect("the VM");
        std::fs::write(vm.paths().overlay_image_path(), b"an overlay").expect("the overlay");
        let (_socket, mut qemu) = a_running_qemu_of(&vm);

        let error = boot_as(
            NEW_ID,
            formerly_machine(),
            &entry(),
            Some(SHARE),
            &mut ctx,
            &places,
        )
        .await
        .expect_err("the VM runs under its former id");
        let pid = qemu.id();
        drop(qemu.stdin.take());
        qemu.wait().expect("the stand-in for QEMU ended");

        let dir = Paths::new(ctx.paths().clone()).instance_dir(NEW_ID);
        assert_eq!(
            error.to_string(),
            format!(
                "the VM `machine` runs, and is kept under the id an earlier lusid named it by: \
                 it is now named `{NEW_ID}`, and a VM that runs is not moved, so no session was \
                 opened. Stop the VM with `kill {pid}`, its QEMU process, and run this again: \
                 the VM is moved to {}, started there, and keeps its disk. No command of lusid \
                 stops a VM",
                dir.display()
            )
        );
        assert!(order(scratch.path()).is_empty(), "something was started");
        assert!(!dir.exists(), "a VM was made under the id asked for");
        assert_eq!(
            std::fs::read(vm.paths().overlay_image_path()).expect("the overlay"),
            b"an overlay"
        );
        assert!(kept_as(&ctx, "machine").await.is_some());
    }

    /// Two projects had one machine id, and the VM kept under it mounts
    /// the other's directory: it is the other project's, which finds it by
    /// its own run. And a VM that is there under the id asked for is the
    /// one asked for, whatever the former id holds.
    #[tokio::test]
    async fn a_vm_kept_under_the_former_id_that_mounts_another_directory_is_left_as_it_is_and_so_is_one_where_the_id_asked_for_holds_a_vm()
     {
        let (_scratch, ctx, _places) =
            a_vm_made_with_the_share(Some("/home/mikey/repos/other")).await;
        let paths = Paths::new(ctx.paths().clone());
        let former = formerly_machine().expect("a former id");

        Vm::move_from_former_id(&paths, former, NEW_ID)
            .await
            .expect("nothing to move");

        assert!(!paths.instance_dir(NEW_ID).exists());
        let left = kept_as(&ctx, "machine").await.expect("the other's VM");
        assert_eq!(
            left.share.as_deref(),
            Some(Path::new("/home/mikey/repos/other"))
        );

        let (_scratch, ctx, _places) = a_vm_made_with_the_share(None).await;
        let paths = Paths::new(ctx.paths().clone());
        let dir = paths.instance_dir(NEW_ID);
        std::fs::create_dir_all(&dir).expect("the instance directory");
        vm_in(&dir).save().await.expect("save the state");

        Vm::move_from_former_id(&paths, former, NEW_ID)
            .await
            .expect("nothing to move");

        assert!(kept_as(&ctx, "machine").await.is_some());
        assert!(kept_as(&ctx, NEW_ID).await.is_some());
    }

    /// A directory that was moved and whose state was not written after,
    /// as by a lusid that ended between the two, holds the directory and
    /// the id of before.
    #[tokio::test]
    async fn a_vm_is_read_with_the_directory_it_is_read_in_and_that_directory_s_name_as_its_id() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let before = scratch.path().join("machine");
        std::fs::create_dir(&before).expect("the instance directory");
        vm_in(&before).save().await.expect("save the state");
        let dir = scratch.path().join(NEW_ID);
        std::fs::rename(&before, &dir).expect("move the directory");

        let vm = Vm::load(&dir)
            .await
            .expect("read the state")
            .expect("the VM");

        assert_eq!((vm.id.as_str(), &vm.dir), (NEW_ID, &dir));
    }

    /// The state of a VM made before a VM could mount a directory.
    #[test]
    fn a_state_that_holds_no_share_reads_as_a_vm_that_mounts_none() {
        let state = serde_json::to_value(vm_in(Path::new("/data/vm/instances/machine")))
            .expect("the state");
        assert_eq!(state.get("share"), None, "{state}");

        let vm: Vm = serde_json::from_value(state).expect("a VM of a state with no share");

        assert_eq!(vm.share, None);
    }

    /// A process that stands in for a running QEMU of `vm`: a listener on
    /// its QMP socket, and its pid in the file. It ends when its stdin
    /// does, which is when the test lets go of it.
    fn a_running_qemu_of(vm: &Vm) -> (UnixListener, std::process::Child) {
        let socket = UnixListener::bind(vm.paths().qemu_qmp_socket_path()).expect("the socket");
        let qemu = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start a process");
        std::fs::write(vm.paths().qemu_pid_path(), format!("{}\n", qemu.id()))
            .expect("the pid file");
        (socket, qemu)
    }

    // Rests on `/proc`, where `share::running_daemon` finds the daemon,
    // which Linux alone has.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stop_ends_the_daemon_of_the_vm_s_share() {
        let (_scratch, ctx, places) = a_vm_made_with_the_share(Some(SHARE)).await;
        let vm = Vm::load_or_clear(&instance_dir(&ctx))
            .await
            .expect("read the state")
            .expect("the VM");
        let (_socket, mut qemu) = a_running_qemu_of(&vm);
        let paths = vm.paths();
        let started = share::start_daemon(&places.virtiofsd[0], &paths, Path::new(SHARE));
        tokio::time::timeout(BUDGET, started)
            .await
            .expect("the start ended")
            .expect("start the stand-in");
        let before = share::running_daemon(&vm.paths());

        let stopped = tokio::time::timeout(BUDGET, vm.stop())
            .await
            .expect("the stop ended");
        qemu.wait().expect("the stand-in for QEMU ended");

        assert!(before.is_some(), "the stand-in for the daemon did not run");
        stopped.expect("stop the VM");
        assert_eq!(share::running_daemon(&vm.paths()), None);
    }

    /// The VM's QEMU runs, and no daemon of the instance does: what a
    /// daemon that was killed leaves. A read of the share in such a guest
    /// never returns, so nothing is started and no session opened.
    #[tokio::test]
    async fn a_vm_that_runs_with_the_daemon_of_its_share_gone_is_refused_by_name_with_how_the_vm_is_stopped()
     {
        let (scratch, mut ctx, places) = a_vm_made_with_the_share(Some(SHARE)).await;
        let vm = Vm::load_or_clear(&instance_dir(&ctx))
            .await
            .expect("read the state")
            .expect("the VM");
        let (_socket, mut qemu) = a_running_qemu_of(&vm);

        let error = boot_with(&entry(), Some(SHARE), &mut ctx, &places)
            .await
            .expect_err("the daemon is gone");
        let pid = qemu.id();
        drop(qemu.stdin.take());
        qemu.wait().expect("the stand-in for QEMU ended");

        assert!(
            matches!(&error, VmError::ShareDaemonGone { id, qemu, .. } if id == "machine" && *qemu == pid as i32),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains(
                "the `virtiofsd` that serves it this machine's /home/mikey/repos/desk is gone"
            ) && message.contains(&format!("Stop the VM with `kill {pid}`, its QEMU process")),
            "{message}"
        );
        assert!(order(scratch.path()).is_empty(), "something was started");
    }

    /// An Arch guest is given a share as a Debian one is: the daemon first,
    /// with the share, then QEMU.
    #[tokio::test]
    async fn a_vm_of_an_arch_machine_that_is_given_a_share_is_started_with_its_daemon_and_the_share()
     {
        let arch: Machine = toml::from_str(
            r#"
hostname = "machine"
arch = "x86-64"
os = { type = "linux", linux = "arch" }
"#,
        )
        .expect("the test's entry is one");
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let mut ctx = context_in(scratch.path());
        let places = path_whose_qemu_is(scratch.path(), &qemu_that_says_it_started(scratch.path()));
        with_a_virtiofsd(scratch.path(), &places);
        let dir = instance_dir(&ctx);
        std::fs::create_dir_all(&dir).expect("the instance directory");
        let mut vm = vm_in(&dir);
        vm.linux = Linux::Arch;
        vm.user = "arch".to_owned();
        vm.share = Some(PathBuf::from(SHARE));
        vm.ssh_port = NO_PORT;
        vm.save().await.expect("save the state");

        let error = boot_with(&arch, Some(SHARE), &mut ctx, &places)
            .await
            .expect_err("QEMU is gone");

        assert!(matches!(&error, VmError::QemuEnded { .. }), "{error:?}");
        let order = order(scratch.path());
        assert_eq!(order.len(), 2, "{order:?}");
        assert!(
            order[0].starts_with(&format!("virtiofsd --shared-dir {SHARE} --socket-path ")),
            "{order:?}"
        );
        assert_eq!(order[1], "qemu");
    }

    /// Each kept VM is down, and the QEMU that stands in would leave a
    /// file where it was started.
    #[tokio::test]
    async fn a_kept_vm_whose_login_password_is_not_the_one_its_entry_gives_is_refused_by_name_before_its_qemu_is_started()
     {
        let with_password =
            |password: &str| entry_with(&format!(r#"vm = {{ login_password = "{password}" }}"#));
        for (kept, given, differs) in [
            (None, with_password("rehearsal"), PasswordDiffers::NowGiven),
            (Some("rehearsal"), entry(), PasswordDiffers::NoLongerGiven),
            (
                Some("rehearsal"),
                with_password("another"),
                PasswordDiffers::Another,
            ),
        ] {
            let (scratch, mut ctx, path) =
                a_vm_made_with_the_login_password(kept, "touch \"$(dirname \"$0\")/started\"")
                    .await;

            let error = boot_of(&given, &mut ctx, &path)
                .await
                .expect_err("the VM's login password is another");

            let VmError::OtherLoginPassword(refusal) = &error else {
                panic!("{differs:?}: not a refusal of the login's password: {error:?}");
            };
            assert_eq!(
                **refusal,
                OtherLoginPassword {
                    id: "machine".to_owned(),
                    dir: Paths::new(ctx.paths().clone()).instance_dir("machine"),
                    differs,
                    qemu: None,
                }
            );
            assert!(
                !scratch.path().join("bin/started").exists(),
                "{differs:?}: the refused VM's QEMU was started"
            );
        }
    }

    /// A VM whose login password is the entry's is started as any kept VM
    /// is: the stand-in is gone once it has detached, which ends the boot.
    #[tokio::test]
    async fn a_kept_vm_whose_login_password_is_the_one_its_entry_gives_is_started() {
        let (_scratch, mut ctx, path) =
            a_vm_made_with_the_login_password(Some("rehearsal"), "exit 0").await;
        let machine = entry_with(r#"vm = { login_password = "rehearsal" }"#);

        let error = boot_of(&machine, &mut ctx, &path)
            .await
            .expect_err("QEMU is gone");

        assert!(
            matches!(&error, VmError::QemuEnded { id } if id == "machine"),
            "not the end of the VM's QEMU: {error:?}"
        );
    }

    /// The stand-in writes what Debian's `qemu-system-x86` 10.0.13 was seen
    /// to write, told to use KVM with a `/dev/kvm` that is no KVM device,
    /// before it ended with the status 1.
    #[tokio::test]
    async fn a_boot_whose_qemu_exits_with_an_error_ends_as_failed_with_what_qemu_printed() {
        let (_scratch, mut ctx, path) = a_made_vm_whose_qemu_is(
            "echo 'qemu-system-x86_64: -accel kvm: failed to initialize kvm: Inappropriate ioctl for device' >&2; exit 1",
        )
        .await;

        let error = boot(&mut ctx, &path)
            .await
            .expect_err("QEMU ended with an error");

        let VmError::Start(VmStartError::Qemu(QemuError::Ended { status, stderr })) = &error else {
            panic!("not an end of QEMU as it started: {error:?}");
        };
        assert_eq!(status.code(), Some(1));
        assert_eq!(
            stderr,
            "qemu-system-x86_64: -accel kvm: failed to initialize kvm: Inappropriate ioctl for device"
        );
        assert!(
            error
                .to_string()
                .ends_with("failed to initialize kvm: Inappropriate ioctl for device"),
            "the failure ends with QEMU's words: {error}"
        );
    }

    /// A QEMU that detached and is gone at once: the process that was
    /// started ends with success, and nothing answers on the QMP socket.
    #[tokio::test]
    async fn a_boot_whose_qemu_is_gone_once_it_has_detached_ends_as_failed_and_does_not_wait_on_its_ssh_port()
     {
        let (_scratch, mut ctx, path) = a_made_vm_whose_qemu_is("exit 0").await;

        let error = boot(&mut ctx, &path).await.expect_err("QEMU is gone");

        assert!(
            matches!(&error, VmError::QemuEnded { id } if id == "machine"),
            "not the end of the VM's QEMU: {error:?}"
        );
    }

    #[tokio::test]
    async fn a_vm_whose_qmp_socket_path_is_too_long_for_a_unix_socket_is_refused_with_what_to_do() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(&scratch.path().join("d".repeat(120)));

        let error = vm
            .is_qemu_running()
            .await
            .expect_err("the path is too long");

        assert!(
            matches!(&error, VmError::QemuSocketPath { .. }),
            "not a refusal of the socket's path: {error:?}"
        );
        assert!(
            error.to_string().contains("`XDG_DATA_HOME`"),
            "the refusal says what to do: {error}"
        );
    }

    /// A listener on the QMP socket stands in for QEMU.
    #[tokio::test]
    async fn a_vm_whose_qmp_socket_answers_counts_as_running() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let vm = vm_in(scratch.path());
        let _qemu = UnixListener::bind(vm.paths().qemu_qmp_socket_path()).expect("the socket");

        assert!(vm.is_qemu_running().await.expect("ask whether QEMU runs"));
    }
}
