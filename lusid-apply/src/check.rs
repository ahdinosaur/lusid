//! A check: read a plan as far as a parse goes, on the machine the caller
//! runs on, for a machine that is not reached.
//!
//! It is no run. It starts no worker, writes no stream and keeps no
//! record, and what a plan reads as `system` is the caller's to give. A
//! mistake comes back as the error a run's final event would hold, so a
//! plan error says where it is the same way.

use std::path::PathBuf;

use lusid_apply_stdio::{RunEnding, RunError, RunErrorKind};
use lusid_plan::PlanId;
use lusid_secrets::Redactor;
use lusid_store::Store;
use lusid_system::System;

use crate::{
    ApplyError, HostSource, PlanRead, PlanSource, Project, error_ending, holds_in, read_plan,
    read_plan_source, secrets_dir_for_mark,
};

/// Inputs for [`check`]. `root_path` is the project's directory, absolute
/// and spelled one way, and `plan_id` the name of the plan file in it.
/// `params_json` is an optional JSON object, validated against the plan's
/// params schema.
///
/// `secrets_dir` is where the project's secrets are, `<root>/secrets` with
/// none given. No secret is read: a file sourced from under it is marked.
///
/// `system` is what the plan is given as `system`. Nothing of it is read
/// off this machine.
///
/// `project` is what becomes of the project on the machine the plan is
/// checked for, once a run there has ended, which the caller knows from
/// how that machine is reached. [`check`] holds the plan to it: a
/// `linked` item is a mistake where a run is staged a copy. [`reads`]
/// does not: it says what such a copy has to hold, and the run's worker
/// refuses the item itself, with a record.
pub struct CheckOptions {
    pub root_path: PathBuf,
    pub project: Project,
    pub plan_id: PlanId,
    pub params_json: Option<String>,
    pub secrets_dir: Option<PathBuf>,
    pub system: System,
}

/// What a sound plan reads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sound {
    /// The atoms of the plan, each key once.
    pub atoms: usize,

    /// The epochs those atoms are ordered into.
    pub epochs: usize,
}

/// What reading a plan reads on the machine it is read on, beyond the
/// plan's params: the files the plan is made of and the files its items
/// source. Each is where it is on this machine, spelled one way by its
/// text.
///
/// A way in that stages a copy of the project for its worker reads this
/// to know which files that copy has to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reads {
    /// Each plan file read, the plan's own first and then each nested
    /// plan as it was called. A file called twice is there twice. Every
    /// one lies in the project.
    pub plans: Vec<PathBuf>,

    /// Each `host-path` source an item reads, in the order of the items,
    /// once for each that names it. Every one lies in the project.
    pub sources: Vec<HostSource>,
}

/// Say whether a plan is sound: it loads, its params and its `host-path`
/// sources validate, its items expand to atoms, atoms of one key agree,
/// the epochs order, and it holds no `linked` item where its run is staged
/// a copy of the project. Nothing is probed.
///
/// A mistake is returned as a failed run's error is sent: its kind, which
/// for a plan error holds the plan file by its name and the place in it,
/// and its message.
pub async fn check(options: CheckOptions) -> Result<Sound, RunError> {
    let root_path = options.root_path.clone();
    let plan_id = options.plan_id.clone();
    let project = options.project;
    // A match, and no `and_then`: a closure that returns an `ApplyError`
    // is one clippy refuses for the error's size.
    let read = match read(options).await {
        Ok((mut read, _)) => holds_in(project, read.linked.take())
            .map(|()| read)
            .map_err(ApplyError::from),
        Err(error) => Err(error),
    }
    .map_err(|error| mistake(&error, &root_path, &plan_id))?;
    Ok(Sound {
        atoms: read.atom_epochs.iter().map(Vec::len).sum(),
        epochs: read.atom_epochs.len(),
    })
}

/// Why a plan gave no [`Reads`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    /// The mistake, as [`check`] gives it.
    pub mistake: RunError,

    /// Whether the mistake is a `..` that follows a symlink, in a
    /// `module` or in a host path. A copy of the project that holds no
    /// symlink reads such a path by its text, to another file than this
    /// machine's disk leads to. So a way in that stages such a copy
    /// starts no run of this plan.
    pub dot_dot_after_symlink: bool,
}

/// Say what a sound plan reads on this machine: [`Reads`]. The plan is
/// read as [`check`] reads it, and a plan with a mistake gives the mistake
/// a check gives, but for one: a `linked` item is none here, whatever
/// [`CheckOptions::project`] says. It is boxed, so that it does not size
/// the result.
pub async fn reads(options: CheckOptions) -> Result<Reads, Box<Unread>> {
    let root_path = options.root_path.clone();
    let plan_id = options.plan_id.clone();
    match read(options).await {
        Ok((_, reads)) => Ok(reads),
        Err(error) => Err(Box::new(Unread {
            mistake: mistake(&error, &root_path, &plan_id),
            dot_dot_after_symlink: matches!(
                &error,
                ApplyError::Plan(error) if error.dot_dot_after_symlink()
            ),
        })),
    }
}

/// Read the plan `options` names, for [`check`] and [`reads`].
async fn read(options: CheckOptions) -> Result<(PlanRead, Reads), ApplyError> {
    let CheckOptions {
        root_path,
        project: _,
        plan_id,
        params_json,
        secrets_dir,
        system,
    } = options;

    let read = async {
        // Note(cc): a check needs nothing of this machine's environment,
        // so it names no cache directory of lusid's, which a home or
        // `XDG_CACHE_HOME` would give. The store's one backend reads local
        // files and ignores the directory it is handed, so it is handed
        // the project's. Once a backend caches, a check's caller says
        // where.
        let mut store = Store::new(&root_path);
        let secrets_dir = secrets_dir.unwrap_or_else(|| root_path.join("secrets"));
        let secrets_dir = secrets_dir_for_mark(&secrets_dir).map_err(ApplyError::SecretsDir)?;
        let source = PlanSource {
            root_path: &root_path,
            plan_id: plan_id.clone(),
            params_json,
            secrets_dir: &secrets_dir,
            system: &system,
            lock: None,
        };
        let read = read_plan(source, &mut store, async |_event| Ok(())).await?;
        let reads = Reads {
            plans: store.local_files_read().to_vec(),
            sources: read.sources.clone(),
        };
        Ok((read, reads))
    };
    read.await
}

/// `error` as a failed run's final event would hold it. A check decrypts
/// no secret, so its redactor holds none.
fn mistake(error: &ApplyError, root_path: &std::path::Path, plan_id: &PlanId) -> RunError {
    let redactor = Redactor::empty();
    match error_ending(error, root_path, plan_id, read_plan_source, &redactor) {
        RunEnding::Failed { error } => error,
        // Reading a plan asks for no approval, so no error of it is an
        // abort or a wait for one.
        ending => {
            debug_assert!(false, "reading a plan ended as {ending:?}");
            RunError {
                kind: RunErrorKind::Environment,
                message: error.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{SourcePosition, SourceSpan};
    use lusid_system::{Arch, Hostname, Linux, Os};

    use super::*;

    /// The options of a check of `plan.lusid` in `dir`, for a system with
    /// no user.
    fn options(dir: &std::path::Path) -> CheckOptions {
        CheckOptions {
            root_path: dir.to_path_buf(),
            project: Project::Stays,
            plan_id: PlanId::Path(PathBuf::from("plan.lusid")),
            params_json: None,
            secrets_dir: None,
            system: System {
                hostname: Hostname::from("scratch".to_string()),
                arch: Arch::X86_64,
                os: Os::Linux(Linux::Debian { version: 13 }),
                user: None,
            },
        }
    }

    /// A file that sets a mode is two atoms in two epochs, the mode after
    /// the file, and the directory it requires is an epoch before both.
    #[tokio::test]
    async fn a_sound_plan_reads_to_its_atoms_and_its_epochs() {
        let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "/scratch"
  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: "/scratch/conf"
      mode: 0o644
    requires: ["dir"]
"#;
        std::fs::write(dir.path().join("plan.lusid"), plan).expect("write the plan file");

        let sound = check(options(dir.path())).await;

        assert_eq!(
            sound,
            Ok(Sound {
                atoms: 3,
                epochs: 3
            })
        );
    }

    /// A mistake past the plan's own text is one too: two items that want
    /// different things for one key.
    #[tokio::test]
    async fn two_items_that_differ_on_one_key_are_a_mistake_of_that_kind() {
        let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "there"
    params:
      state: "present"
      path: "/scratch"
  - module: "@resource/directory"
    id: "gone"
    params:
      state: "absent"
      path: "/scratch"
"#;
        std::fs::write(dir.path().join("plan.lusid"), plan).expect("write the plan file");

        let error = check(options(dir.path()))
            .await
            .expect_err("the two items conflict");

        let RunErrorKind::KeyConflict { key, places } = error.kind else {
            panic!("a key conflict, got {error:?}");
        };
        assert_eq!(key.to_string(), "directory:/scratch");
        let paths: Vec<String> = places.iter().map(|place| place.path.to_string()).collect();
        assert_eq!(paths, ["there", "gone"]);
    }

    /// A plan file in `plans/` that calls a plan beside its directory and
    /// sources a file and a directory there.
    const WEB_PLAN: &str = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "../shared/tools.lusid"
    id: "tools"
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "../files/motd"
      path: "/etc/motd"
  - module: "@resource/directory"
    id: "site"
    params:
      state: "sourced"
      source: "./site"
      path: "/srv/site"
"#;

    /// A nested plan with no item: it is read all the same.
    const TOOLS_PLAN: &str = r#"name: "tools"
version: "0.1.0"

setup: (params, system) => []
"#;

    #[tokio::test]
    async fn the_reads_of_a_plan_are_each_plan_file_and_each_host_path_source_it_names() {
        let dir = tempfile::TempDir::new().expect("create the scratch project");
        let root = dir.path();
        for directory in ["plans/site", "shared", "files"] {
            std::fs::create_dir_all(root.join(directory)).expect("make the directory");
        }
        std::fs::write(root.join("plans/web.lusid"), WEB_PLAN).expect("write the plan file");
        std::fs::write(root.join("shared/tools.lusid"), TOOLS_PLAN).expect("write the nested plan");
        std::fs::write(root.join("files/motd"), "hello\n").expect("write the source");

        let read = reads(CheckOptions {
            plan_id: PlanId::Path(PathBuf::from("plans/web.lusid")),
            ..options(root)
        })
        .await
        .expect("the plan is sound");

        assert_eq!(
            read,
            Reads {
                plans: vec![
                    root.join("plans/web.lusid"),
                    root.join("shared/tools.lusid")
                ],
                sources: vec![
                    HostSource::File(root.join("files/motd")),
                    HostSource::Directory(root.join("plans/site")),
                ],
            }
        );
    }

    /// The stretch of one line from `start` up to `end`, as columns.
    fn at(line: usize, start: usize, end: usize) -> SourceSpan {
        SourceSpan {
            start: SourcePosition {
                line,
                column: start,
            },
            end: SourcePosition { line, column: end },
        }
    }

    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_item_s_source_that_is_not_there_is_a_host_path_error_at_its_place_in_its_plan_file()
    {
        let dir = tempfile::TempDir::new().expect("create the scratch project");
        let root = dir.path();
        std::fs::create_dir(root.join("plans")).expect("make the plans' directory");
        let plan = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "../files/motd"
      path: "/etc/motd"
"#;
        std::fs::write(root.join("plans/web.lusid"), plan).expect("write the plan file");

        let error = check(CheckOptions {
            plan_id: PlanId::Path(PathBuf::from("plans/web.lusid")),
            ..options(root)
        })
        .await
        .expect_err("the item's source is not there");

        // The plan file by its name in the project, and the `source`
        // value, `"../files/motd"` on line 9.
        assert_eq!(
            error.kind,
            RunErrorKind::HostPath {
                file: Some("plans/web.lusid".into()),
                span: Some(at(9, 15, 30)),
            },
            "{error:?}"
        );
        assert_eq!(
            error.message,
            "host-path validation failed: source host-path files/motd for @resource/file \
             resource was not found"
        );
    }

    /// A source the params give is placed where the plan reads it, since
    /// a value read by an expression is placed at that expression.
    #[tokio::test]
    async fn a_host_path_given_in_the_params_and_read_by_an_expression_is_placed_at_the_expression()
    {
        let dir = tempfile::TempDir::new().expect("create the scratch project");
        let root = dir.path();
        let plan = r#"name: "scratch"
version: "0.1.0"

params:
  motd:
    type: "host-path"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: params.motd
      path: "/etc/motd"
"#;
        std::fs::write(root.join("plan.lusid"), plan).expect("write the plan file");

        let error = check(CheckOptions {
            params_json: Some(r#"{"motd":"./motd"}"#.into()),
            ..options(root)
        })
        .await
        .expect_err("the source the params give is not there");

        // `params.motd` on line 13.
        assert_eq!(
            error.kind,
            RunErrorKind::HostPath {
                file: Some("plan.lusid".into()),
                span: Some(at(13, 15, 26)),
            },
            "{error:?}"
        );
    }

    /// The reads of a plan with another mistake than a `..` after a
    /// symlink do not set `dot_dot_after_symlink`. Two such mistakes: a
    /// plan file that does not parse, and an item whose host path leads
    /// out of the project, which is refused where the item's params are
    /// read, as a `..` after a symlink is. A way in that stages a copy of
    /// the project refuses a plan only for a `..` after a symlink, and
    /// stages a plan with any other mistake for the worker to say it.
    #[tokio::test]
    async fn the_reads_of_a_plan_with_a_mistake_are_the_mistake_a_check_gives() {
        let outside = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "../motd"
      path: "/etc/motd"
"#;
        let mistakes = [
            ("setup: =>", "Rimu parse failed"),
            (outside, "leads outside the project"),
        ];
        for (plan, said) in mistakes {
            let dir = tempfile::TempDir::new().expect("create the scratch plan directory");
            std::fs::write(dir.path().join("plan.lusid"), plan).expect("write the plan file");

            let read = reads(options(dir.path())).await;
            let checked = check(options(dir.path())).await;

            let unread = read.expect_err("the plan has a mistake");
            assert!(unread.mistake.message.contains(said), "{unread:?}");
            assert_eq!(Some(unread.mistake), checked.err(), "{plan}");
            assert!(!unread.dot_dot_after_symlink, "no path was refused: {plan}");
        }
    }
}
