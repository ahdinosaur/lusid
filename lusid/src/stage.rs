//! What a run in a dev VM or over SSH stages of the project beside the
//! directory of its plan file.
//!
//! Such a run reads a copy of the project that `lusid` staged on its
//! machine. The plan is read here first, as a check reads it
//! ([`lusid_apply::reads`]), which gives every plan file and every
//! `host-path` source it names. The directory of the machine's plan file
//! is staged whole, and each of the others that lies in the project is
//! staged at its own place there ([`beside`]). So the staged run finds the
//! files of the project that a check of the plan found, but for a source
//! under the secrets directory and a file reached through a symlink
//! inside a directory that is staged whole.
//!
//! TODO(cc): a source under the secrets directory is staged all the same
//! where a directory that is staged whole holds it: the plan file's
//! directory, or a directory source. A worker that is handed staged
//! secrets is told a secrets directory outside the staged project, so it
//! does not mark that copy as a secret.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use lusid_apply::{HostSource, Reads};
use lusid_plan::PlanId;

use crate::AppError;
use crate::check::check_options;
use crate::config::MachineConfig;
use crate::reach::{Beside, Mode};

/// Why a `host-path` source a plan reads is not staged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Left {
    /// It lies outside the project, so the staged project has no place
    /// for it.
    OutsideProject,

    /// It lies under the secrets directory. A worker that is handed
    /// staged secrets is told a secrets directory outside the staged
    /// project, so a copy in the staged project would carry no secret
    /// mark there, and its content would go on the stream.
    AmongSecrets,
}

impl Left {
    fn why(self) -> &'static str {
        match self {
            Left::OutsideProject => "it lies outside the project",
            Left::AmongSecrets => "it lies under the secrets directory",
        }
    }
}

/// What `reads` holds of the project at `root` beside the directory of
/// the plan file `plan`: each file and directory to stage at its own
/// place, in the order of the places, and each source that is left, with
/// why.
///
/// What lies under the plan file's directory is staged with it, and what
/// lies under a directory listed here is staged with that, so neither is
/// listed. That holds for a source under the secrets directory too: it
/// is left only where no directory that is staged whole holds it.
pub(crate) fn beside(
    reads: &Reads,
    root: &Path,
    plan: &PlanId,
) -> (Vec<Beside>, Vec<(PathBuf, Left)>) {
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
    let mut among_secrets = BTreeSet::new();
    for source in &reads.sources {
        let path = source.path();
        let Ok(place) = path.strip_prefix(root) else {
            left.push((path.to_path_buf(), Left::OutsideProject));
            continue;
        };
        if path.starts_with(&reads.secrets_dir) {
            among_secrets.insert(place);
        }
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
            Beside::Directory(place) if !among_secrets.contains(place.as_path()) => {
                Some(place.as_path())
            }
            Beside::Directory(_) | Beside::File(_) => None,
        })
        .collect();
    let mut beside = Vec::new();
    for entry in &found {
        let place = entry.place();
        let with_another = directories
            .iter()
            .any(|directory| *directory != place && place.starts_with(directory));
        if place.starts_with(plan_dir) || with_another {
            continue;
        }
        if among_secrets.contains(place) {
            left.push((root.join(place), Left::AmongSecrets));
        } else {
            beside.push(entry.clone());
        }
    }
    beside.sort_by(|a, b| a.place().cmp(b.place()));
    (beside, left)
}

/// What a run in `mode` of the plan of `entry` stages beside the plan
/// file's directory, in the project at `root`: [`beside`], of the plan as
/// it reads on this machine for the machine the entry declares, as a check
/// reads it. A read of the records stages no plan, and reads none here.
///
/// A source that is left is logged by its path, with why. A plan that
/// does not read here gives nothing to stage, and the mistake is logged:
/// the worker reads the plan on its own machine, and its run says what is
/// wrong with it there.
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
    let read = move || {
        runtime
            .block_on(lusid_apply::reads(options))
            .map_err(|mistake| mistake.message)
    };
    let reads = tokio::task::spawn_blocking(read)
        .await
        .map_err(AppError::ReadBeside)?;
    let reads = match reads {
        Ok(reads) => reads,
        Err(mistake) => {
            tracing::warn!(
                plan = %plan,
                mistake,
                "the plan does not read on this machine, so what it reads outside its plan \
                 file's directory is not known, and that directory alone is staged"
            );
            return Ok(Vec::new());
        }
    };
    let (beside, left) = beside(&reads, root, plan);
    for (path, left) in left {
        tracing::warn!(
            source = %path.display(),
            why = left.why(),
            "a host-path source the plan reads is not staged, so the run will not find it"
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
        Reads {
            plans,
            sources,
            secrets_dir: PathBuf::from("/project/secrets"),
        }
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
        assert_eq!(left, []);
    }

    /// The directory of a plan file at the top of the project is the
    /// project, which is staged whole, the secrets directory in it
    /// included: a source there is staged with it, and is not left.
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
            secrets_dir: PathBuf::from("/project/secrets"),
        };
        let plan = PlanId::Path(PathBuf::from("plan.lusid"));

        let (beside, left) = beside(&reads, Path::new("/project"), &plan);

        assert_eq!(beside, []);
        assert_eq!(left, []);
    }

    #[test]
    fn a_source_outside_the_project_or_under_the_secrets_directory_is_left_with_why() {
        let reads = reads(
            &[],
            vec![
                file("/elsewhere/motd"),
                // A name that only starts as the project's does.
                directory("/project-two/site"),
                file("/project/secrets/token"),
                // Not a directory to stage, so what lies under it is left
                // too.
                directory("/project/secrets/keys"),
                file("/project/secrets/keys/web"),
                file("/project/files/motd"),
            ],
        );

        let (beside, left) = beside(&reads, Path::new("/project"), &web());

        assert_eq!(beside, [Beside::File(PathBuf::from("files/motd"))]);
        assert_eq!(
            left,
            [
                (PathBuf::from("/elsewhere/motd"), Left::OutsideProject),
                (PathBuf::from("/project-two/site"), Left::OutsideProject),
                (
                    PathBuf::from("/project/secrets/keys/web"),
                    Left::AmongSecrets
                ),
                (PathBuf::from("/project/secrets/token"), Left::AmongSecrets),
                (PathBuf::from("/project/secrets/keys"), Left::AmongSecrets),
            ]
        );
    }
}
