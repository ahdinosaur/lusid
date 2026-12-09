//! What a run in a dev VM or over SSH stages of the project beside the
//! directory of its plan file.
//!
//! Such a run reads a copy of the project that `lusid` staged on its
//! machine. The plan is read here first, as a check reads it
//! ([`lusid_apply::reads`]), which gives every plan file and every
//! `host-path` source it names. The directory of the machine's plan file
//! is staged whole, and each of the others that lies in the project is
//! staged at its own place there ([`beside`]). So the staged run finds the
//! files of the project that a check of the plan found.
//!
//! A source under the project's secrets directory is staged as any other
//! is. The worker's own secrets are staged beside the staged project, so
//! it is told where the project's secrets directory is in that project
//! ([`secrets_place`]), and marks a file sourced from under it as a
//! secret, as a run on this machine does.
//!
//! The copy holds no symlink, so the one thing a path asks the disk,
//! whether a `..` in it follows a symlink, is answered here: a plan this
//! read refuses for that is one no run is started for ([`read_beside`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lusid_apply::{HostSource, Reads};
use lusid_plan::PlanId;

use crate::AppError;
use crate::check::check_options;
use crate::config::MachineConfig;
use crate::reach::{Beside, Mode};

/// The place in the project at `root` of the secrets directory
/// `secrets_dir`, for a run in `mode` that stages the project: where the
/// staged project holds the directory, which the worker is told
/// (`Job::secrets_place`). The directory is spelled as a file's secret mark
/// spells it, by its text.
///
/// `None` for a secrets directory outside the project: a source under it
/// lies outside the project too, and is not staged. `None` for a read of
/// the records, which stages no project.
///
/// A secrets directory with a `..` that follows a symlink starts no run:
/// the staged copy holds no symlink, so its text would lead the worker to
/// another directory than the disk does here.
pub(crate) fn secrets_place(
    root: &Path,
    secrets_dir: &Path,
    mode: &Mode,
) -> Result<Option<PathBuf>, AppError> {
    if mode.reads_the_records() {
        return Ok(None);
    }
    let spelled = lusid_apply::secrets_dir_for_mark(secrets_dir).map_err(AppError::SecretsDir)?;
    Ok(spelled.strip_prefix(root).map(Path::to_path_buf).ok())
}

/// What `reads` holds of the project at `root` beside the directory of
/// the plan file `plan`: each file and directory to stage at its own
/// place, in the order of the places, and each source that is left
/// because it lies outside the project, so that the staged project has no
/// place for it.
///
/// What lies under the plan file's directory is staged with it, and what
/// lies under a directory listed here is staged with that, so neither is
/// listed.
///
/// The copy of a directory leaves out each symlink inside it. So what the
/// plan reads through a symlink below such a directory is not staged with
/// it, and is listed: put for itself, a file or a directory is read
/// through a symlink, and stands at the place the plan's text gives it.
/// This is the one read of the disk here.
pub(crate) fn beside(reads: &Reads, root: &Path, plan: &PlanId) -> (Vec<Beside>, Vec<PathBuf>) {
    let mut found = BTreeSet::new();
    let mut left = Vec::new();
    for location in &reads.plans {
        match location.strip_prefix(root) {
            Ok(place) => {
                found.insert(Beside::File(place.to_path_buf()));
            }
            Err(_) => debug_assert!(false, "a plan file outside the project was read"),
        }
    }
    for source in &reads.sources {
        let path = source.path();
        let Ok(place) = path.strip_prefix(root) else {
            left.push(path.to_path_buf());
            continue;
        };
        found.insert(match source {
            HostSource::File(_) => Beside::File(place.to_path_buf()),
            HostSource::Directory(_) => Beside::Directory(place.to_path_buf()),
        });
    }

    let plan_file = plan.location(Path::new(""));
    let plan_dir = plan_file.parent().unwrap_or(Path::new(""));
    let directories: Vec<&Path> = found
        .iter()
        .filter_map(|entry| match entry {
            Beside::Directory(place) => Some(place.as_path()),
            Beside::File(_) => None,
        })
        .collect();
    let mut beside = Vec::new();
    for entry in &found {
        let place = entry.place();
        let with_another = directories
            .iter()
            .any(|directory| *directory != place && copied_with(root, directory, place));
        if copied_with(root, plan_dir, place) || with_another {
            continue;
        }
        beside.push(entry.clone());
    }
    beside.sort_by(|a, b| a.place().cmp(b.place()));
    (beside, left)
}

/// Whether the copy of the directory at `directory` holds what is at
/// `place`, both places in the project at `root`: `place` lies under the
/// directory, and no part of it below the directory is a symlink, the
/// last part among them.
///
/// A part that is not there is no symlink: nothing is read through it. A
/// part that cannot be read for another cause is taken as not copied, so
/// that the place is put for itself, and a put that cannot read it fails
/// by its name.
fn copied_with(root: &Path, directory: &Path, place: &Path) -> bool {
    let Ok(below) = place.strip_prefix(directory) else {
        return false;
    };
    let mut part = root.join(directory);
    below.components().all(|component| {
        part.push(component);
        match part.symlink_metadata() {
            Ok(metadata) => !metadata.is_symlink(),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    })
}

/// What a staged run in `mode` of the plan of `entry`, in the project at
/// `root`, refuses before it reaches its machine: a secrets directory
/// ([`secrets_place`]) and a plan ([`read_beside`]) whose `..` follows a
/// symlink. A way that must first bring its machine up, as a dev VM's
/// boot, calls this before it, so that no boot is spent on a run that
/// cannot start. The run reads both again once its machine is up.
pub(crate) async fn refused_before_the_reach(
    root: &Path,
    entry: &MachineConfig,
    secrets_dir: &Path,
    mode: &Mode,
) -> Result<(), AppError> {
    secrets_place(root, secrets_dir, mode)?;
    read_beside(root, entry, secrets_dir, mode).await?;
    Ok(())
}

/// What a run in `mode` of the plan of `entry` stages beside the plan
/// file's directory, in the project at `root`: [`beside`], of the plan as
/// it reads on this machine for the machine the entry declares, as a check
/// reads it. A read of the records stages no plan, and reads none here.
///
/// A source that is left is logged by its path.
///
/// A plan that this read refuses for a `..` that follows a symlink starts
/// no run: the error is that refusal, as a check gives it
/// ([`AppError::PlanRefused`]). The staged copy holds no symlink, so the
/// worker would take the `..` out by the text and read another file.
///
/// A plan that does not read here for another cause gives nothing to
/// stage, and the mistake is logged: the plan may read on its machine
/// where it does not here, so the worker reads it there, and its run says
/// what is wrong with it. Nothing has read the paths after that mistake,
/// so the worker reads them by their text, in a copy of the plan file's
/// directory with each symlink left out.
pub(crate) async fn read_beside(
    root: &Path,
    entry: &MachineConfig,
    secrets_dir: &Path,
    mode: &Mode,
) -> Result<Vec<Beside>, AppError> {
    if mode.reads_the_records() {
        return Ok(Vec::new());
    }
    let plan = &entry.plan;
    let options = check_options(root, entry, secrets_dir)?;
    // Reading a plan holds rimu's values across its awaits, and those are
    // not `Send`. A run an MCP tool starts is a future that moves between
    // threads, so the read is driven to its end on one thread of its own.
    let runtime = tokio::runtime::Handle::current();
    let read = move || runtime.block_on(lusid_apply::reads(options));
    let reads = tokio::task::spawn_blocking(read)
        .await
        .map_err(AppError::ReadBeside)?;
    let reads = match reads {
        Ok(reads) => reads,
        Err(unread) if unread.dot_dot_after_symlink => {
            return Err(AppError::PlanRefused {
                error: Box::new(unread.mistake),
            });
        }
        Err(unread) => {
            tracing::warn!(
                plan = %plan,
                mistake = unread.mistake.message,
                "the plan does not read on this machine, so what it reads outside its plan \
                 file's directory is not known, and that directory alone is staged"
            );
            return Ok(Vec::new());
        }
    };
    let (beside, left) = beside(&reads, root, plan);
    for path in left {
        tracing::warn!(
            source = %path.display(),
            "a host-path source the plan reads lies outside the project and is not staged, \
             so the run will not find it"
        );
    }
    Ok(beside)
}

#[cfg(test)]
mod tests {
    use lusid_apply::Read;

    use super::*;

    /// The entry of a machine that is not this one, whose plan file is
    /// `plans/web.lusid`.
    fn web_entry() -> MachineConfig {
        let machine = toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
"#,
        )
        .expect("the test's entry is one");
        MachineConfig {
            machine,
            plan: web(),
            set: "web".parse().expect("the test's set is a name"),
            params: None,
        }
    }

    /// A project whose `plans/web.lusid` is `web`, and whose
    /// `shared/tools.lusid` is a plan with no item.
    fn project(web: &str) -> tempfile::TempDir {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        for directory in ["plans", "shared"] {
            std::fs::create_dir(project.path().join(directory)).expect("make the directory");
        }
        std::fs::write(project.path().join("plans/web.lusid"), web).expect("write the plan file");
        let tools = "name: \"tools\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n";
        std::fs::write(project.path().join("shared/tools.lusid"), tools)
            .expect("write the nested plan");
        project
    }

    /// A plan file that calls the plan beside its directory.
    const WEB_CALLS_TOOLS: &str = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "../shared/tools.lusid"
    id: "tools"
"#;

    /// A run whose plan has a mistake still starts: its worker reads the
    /// plan on the machine, and says what is wrong with it there.
    #[tokio::test]
    async fn a_plan_that_does_not_read_here_gives_nothing_to_stage_and_fails_no_run() {
        let project = project("setup: =>");
        let secrets_dir = project.path().join("secrets");

        let beside = read_beside(project.path(), &web_entry(), &secrets_dir, &Mode::Parse).await;

        assert_eq!(beside.expect("the run goes on"), []);
    }

    #[tokio::test]
    async fn a_read_of_the_records_reads_no_plan_and_stages_nothing_a_run_of_the_plan_would() {
        let project = project(WEB_CALLS_TOOLS);
        let secrets_dir = project.path().join("secrets");
        let entry = web_entry();

        let of_a_run = read_beside(project.path(), &entry, &secrets_dir, &Mode::Parse).await;
        let of_a_read = read_beside(
            project.path(),
            &entry,
            &secrets_dir,
            &Mode::Runs(Read::List),
        )
        .await;

        assert_eq!(
            of_a_run.expect("the plan reads"),
            [Beside::File(PathBuf::from("shared/tools.lusid"))]
        );
        assert_eq!(of_a_read.expect("no plan is read"), []);
    }

    /// What a plan at `plans/web.lusid` of the project at `/project` reads
    /// as `sources`, with the nested plans at `nested`.
    fn reads(nested: &[&str], sources: Vec<HostSource>) -> Reads {
        let mut plans = vec![PathBuf::from("/project/plans/web.lusid")];
        plans.extend(nested.iter().map(PathBuf::from));
        Reads { plans, sources }
    }

    fn web() -> PlanId {
        PlanId::Path(PathBuf::from("plans/web.lusid"))
    }

    fn file(path: &str) -> HostSource {
        HostSource::File(PathBuf::from(path))
    }

    fn directory(path: &str) -> HostSource {
        HostSource::Directory(PathBuf::from(path))
    }

    #[test]
    fn what_a_plan_reads_beside_its_plan_file_s_directory_is_staged_once_at_its_place() {
        let reads = reads(
            &[
                "/project/plans/nested/inner.lusid",
                "/project/shared/tools.lusid",
            ],
            vec![
                file("/project/plans/files/motd"),
                file("/project/files/motd"),
                // Two items source one file.
                file("/project/files/motd"),
                directory("/project/assets"),
                directory("/project/site"),
                // Staged with the directory above.
                file("/project/site/index.html"),
                directory("/project/site/assets"),
            ],
        );

        let (beside, left) = beside(&reads, Path::new("/project"), &web());

        assert_eq!(
            beside,
            [
                Beside::Directory(PathBuf::from("assets")),
                Beside::File(PathBuf::from("files/motd")),
                Beside::File(PathBuf::from("shared/tools.lusid")),
                Beside::Directory(PathBuf::from("site")),
            ]
        );
        assert_eq!(left, [] as [PathBuf; 0]);
    }

    /// The copy of a directory leaves out each symlink in it. So what a
    /// plan reads through a symlink below a directory that is staged whole
    /// is staged for itself, and a symlink that nothing is read through
    /// is left out.
    #[test]
    fn what_a_plan_reads_through_a_symlink_inside_a_directory_that_is_staged_whole_is_staged_for_itself()
     {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        let root = project.path();
        for directory in ["plans/plain", "shared", "site", "unread"] {
            std::fs::create_dir_all(root.join(directory)).expect("make the directory");
        }
        let link = |link: &str, to: &str| {
            std::os::unix::fs::symlink(to, root.join(link)).expect("create the symlink");
        };
        link("plans/ext", "../shared");
        link("plans/web.lusid", "../shared/web.lusid");
        link("plans/unread", "../unread");
        link("site/assets", "../shared");
        let at = |place: &str| root.join(place);
        let reads = Reads {
            plans: vec![
                at("plans/web.lusid"),
                at("plans/ext/tools.lusid"),
                at("plans/plain/inner.lusid"),
            ],
            sources: vec![
                HostSource::File(at("plans/ext/motd")),
                HostSource::Directory(at("plans/ext/pages")),
                HostSource::File(at("plans/plain/motd")),
                HostSource::Directory(at("site")),
                HostSource::File(at("site/index.html")),
                HostSource::File(at("site/assets/logo")),
            ],
        };

        let (beside, left) = beside(&reads, root, &web());

        assert_eq!(
            beside,
            [
                Beside::File(PathBuf::from("plans/ext/motd")),
                Beside::Directory(PathBuf::from("plans/ext/pages")),
                Beside::File(PathBuf::from("plans/ext/tools.lusid")),
                Beside::File(PathBuf::from("plans/web.lusid")),
                Beside::Directory(PathBuf::from("site")),
                Beside::File(PathBuf::from("site/assets/logo")),
            ]
        );
        assert_eq!(left, [] as [PathBuf; 0]);
    }

    /// The directory of a plan file at the top of the project is the
    /// project, which is staged whole, the secrets directory in it
    /// included.
    #[test]
    fn a_plan_file_at_the_top_of_the_project_has_nothing_beside_its_directory() {
        let reads = Reads {
            plans: vec![
                PathBuf::from("/project/plan.lusid"),
                PathBuf::from("/project/shared/tools.lusid"),
            ],
            sources: vec![
                file("/project/files/motd"),
                directory("/project/site"),
                file("/project/secrets/token"),
            ],
        };
        let plan = PlanId::Path(PathBuf::from("plan.lusid"));

        let (beside, left) = beside(&reads, Path::new("/project"), &plan);

        assert_eq!(beside, []);
        assert_eq!(left, [] as [PathBuf; 0]);
    }

    #[test]
    fn a_source_outside_the_project_is_left_and_one_under_the_secrets_directory_is_staged_as_any_other()
     {
        let reads = reads(
            &[],
            vec![
                file("/elsewhere/motd"),
                // A name that only starts as the project's does.
                directory("/project-two/site"),
                file("/project/secrets/token"),
                directory("/project/secrets/keys"),
                // Staged with the directory above.
                file("/project/secrets/keys/web"),
                file("/project/files/motd"),
            ],
        );

        let (beside, left) = beside(&reads, Path::new("/project"), &web());

        assert_eq!(
            beside,
            [
                Beside::File(PathBuf::from("files/motd")),
                Beside::Directory(PathBuf::from("secrets/keys")),
                Beside::File(PathBuf::from("secrets/token")),
            ]
        );
        assert_eq!(
            left,
            [
                PathBuf::from("/elsewhere/motd"),
                PathBuf::from("/project-two/site"),
            ]
        );
    }

    #[test]
    fn the_secrets_directory_s_place_is_where_the_project_holds_it_by_its_text_and_none_outside_the_project()
     {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        let root = project.path();
        let place = |secrets_dir: PathBuf, mode: &Mode| {
            secrets_place(root, &secrets_dir, mode).expect("the directory is spelled")
        };

        assert_eq!(
            place(root.join("secrets"), &Mode::Parse),
            Some(PathBuf::from("secrets"))
        );
        assert_eq!(
            place(root.join("plans/../keys/./sealed"), &Mode::Parse),
            Some(PathBuf::from("keys/sealed"))
        );
        let outside = tempfile::TempDir::new().expect("create a directory outside the project");
        assert_eq!(place(outside.path().join("secrets"), &Mode::Parse), None);
        // A read of the records stages no project.
        assert_eq!(place(root.join("secrets"), &Mode::Runs(Read::List)), None);
    }

    /// The staged copy holds no symlink, so the worker would take the `..`
    /// out by the text, and mark the files of another directory.
    #[test]
    fn a_secrets_directory_with_a_dot_dot_after_a_symlink_starts_no_staged_run() {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        let root = project.path();
        std::fs::create_dir_all(root.join("shared/real")).expect("make the directory");
        std::os::unix::fs::symlink("shared/real", root.join("linked")).expect("create the symlink");

        let refused = secrets_place(root, &root.join("linked/../secrets"), &Mode::Parse);

        assert!(
            matches!(refused, Err(AppError::SecretsDir(_))),
            "{refused:?}"
        );
    }
}
