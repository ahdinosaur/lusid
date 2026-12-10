//! What a run writes of a secret file's content: that it is redacted, and
//! its length. Nothing there is worked out from the content, so nobody
//! who reads a stream, a record or a change set can check a guess at a
//! short secret against it.

use std::fs;

use serde_json::{Value, json};

use lusid_apply_stdio::Answer;

use crate::harness::{MACHINE, Run, ScratchProject, final_line};
use crate::plan_names::fields_named;
use crate::preview::{answer_for, change_set};

/// A secret short enough to guess: every text of its length is hashed in
/// no time.
const SECRET: &str = "pin4827";

/// The SHA-256 of [`SECRET`]'s bytes, as `printf pin4827 | sha256sum`
/// gives it.
const SECRET_SHA_256: &str = "3bac1ad3b0b7554c3d2b03081ad58102f03690ee604772eaf63665d073d74949";

/// Another text of [`SECRET`]'s length.
const OTHER: &str = "pin9310";

/// A project whose plan writes the sealed secret `secret` to the file
/// `pin` under its target, which is there and empty. Returns it with the
/// identity that reads the secret.
fn pin_project(secret: &str) -> (ScratchProject, String) {
    let project = ScratchProject::new();
    let identity = project.seal_secrets(&[("pin", secret)]);
    let target = project.target();
    fs::create_dir(&target).expect("make the scratch target");
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/secret"
    id: "pin"
    params:
      name: "pin"
      path: "{}/pin"
"#,
        target.display()
    ));
    (project, identity.display().to_string())
}

/// A preview of the project's plan under `--json`, which succeeded.
fn preview(project: &ScratchProject, identity: &str) -> Run {
    let run = project.lusid(&["--identity", identity, "preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    run
}

/// The answer for the atom that is the content of `project`'s file. The
/// file's mode is an atom of its own.
fn answer(project: &ScratchProject, run: &Run) -> Answer {
    let key = format!("file:{}/pin", project.target().display());
    answer_for(&change_set(run), &key).answer.clone()
}

/// What the stream of `run` holds of each redacted content, in the
/// stream's order.
fn redacted(run: &Run) -> Vec<Value> {
    run.stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a line of the stream is JSON"))
        .flat_map(|line| {
            fields_named(&line, "Redacted")
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
fn neither_the_stream_nor_the_change_set_of_a_preview_over_a_sealed_secret_of_seven_bytes_holds_the_sha_256_of_the_secret_or_its_first_sixteen_digits()
 {
    let (project, identity) = pin_project(SECRET);

    let run = preview(&project, &identity);

    // The preview read the secret and would write it.
    assert!(
        matches!(answer(&project, &run), Answer::Change { .. }),
        "{run}"
    );
    // The change set is a line of the stream, so the stream's text holds
    // every byte of it.
    for digits in [SECRET_SHA_256, &SECRET_SHA_256[..16]] {
        assert!(!run.stdout.contains(digits), "the stream: {run}");
        assert!(!run.stderr.contains(digits), "the worker's log: {run}");
    }
}

/// Two secrets of one length are written alike, so what is written is
/// worked out from the length alone.
#[test]
fn a_preview_writes_of_a_secret_s_content_its_length_and_nothing_else() {
    let (project, identity) = pin_project(SECRET);
    let (other, other_identity) = pin_project(OTHER);

    let run = preview(&project, &identity);
    let other_run = preview(&other, &other_identity);

    let length = json!({ "len": SECRET.len() });
    let held = redacted(&run);
    assert!(!held.is_empty(), "{run}");
    assert!(held.iter().all(|content| *content == length), "{held:?}");
    assert_eq!(redacted(&other_run), held, "{other_run}");
}

#[test]
fn a_secret_whose_content_changed_is_shown_as_a_change_and_one_whose_content_did_not_as_none() {
    let (project, identity) = pin_project(SECRET);
    let file = project.target().join("pin");
    let applied = project.lusid(&["--identity", &identity, "apply", MACHINE, "-y"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(fs::read_to_string(&file).expect("read the file"), SECRET);

    let unchanged = preview(&project, &identity);
    assert!(
        matches!(answer(&project, &unchanged), Answer::NoChange {}),
        "{unchanged}"
    );

    // Other content of the same length, so the length says nothing.
    fs::write(&file, OTHER).expect("change the file");
    let changed = preview(&project, &identity);
    assert!(
        matches!(answer(&project, &changed), Answer::Change { .. }),
        "{changed}"
    );
}

#[test]
fn an_apply_held_to_the_change_set_of_a_preview_over_a_sealed_secret_is_as_approved() {
    let (project, identity) = pin_project(SECRET);
    let previewed = preview(&project, &identity);
    let kept = project.keep("preview.jsonl", &previewed.stdout);
    let kept = kept.display().to_string();

    let run = project.lusid(&[
        "--identity",
        &identity,
        "apply",
        MACHINE,
        "--change-set",
        &kept,
    ]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(final_line(&run), "run succeeded: 1 change(s)", "{run}");
    let file = project.target().join("pin");
    assert_eq!(fs::read_to_string(file).expect("read the file"), SECRET);
}

/// A `@resource/secret` dropped from a plan has its file deleted, as any
/// file lusid made is, where the file is still the secret lusid wrote:
/// the worker made the digest of the decrypted secret as it recorded the
/// file, and kept it beside the set, for the set's owner alone. Nothing
/// `lusid` wrote out holds that digest, and one edited since is left.
#[test]
fn a_secret_dropped_from_a_plan_has_its_file_deleted_where_it_is_still_the_secret_lusid_wrote_and_is_left_where_it_was_edited()
 {
    use std::os::unix::fs::PermissionsExt as _;

    for edited in [false, true] {
        let (project, identity) = pin_project(SECRET);
        let target = project.target();
        let plan = |with_pin: bool| {
            let pin = format!(
                r#"  - module: "@resource/secret"
    id: "pin"
    params:
      name: "pin"
      path: "{}/pin"
"#,
                target.display()
            );
            format!(
                r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "stays"
    params:
      state: "present"
      path: "{}/stays"
{}"#,
                target.display(),
                if with_pin { pin.as_str() } else { "" }
            )
        };
        let apply = |with_pin: bool| {
            project.write_plan(&plan(with_pin));
            let run = project.lusid(&["--identity", &identity, "apply", MACHINE, "-y", "--json"]);
            assert_eq!(run.code, Some(0), "{run}");
            run
        };
        let made = apply(true);
        let file = target.join("pin");
        assert_eq!(fs::read_to_string(&file).expect("read the file"), SECRET);
        let beside = project.sets_dir().join("lusid-test.secrets");
        let held = fs::read_to_string(&beside).expect("read the file beside the set");
        assert!(held.contains(SECRET_SHA_256), "{held}");
        let mode = fs::metadata(&beside)
            .expect("the file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o600);
        if edited {
            fs::write(&file, OTHER).expect("edit the file");
        }

        let dropped = apply(false);

        assert_eq!(file.exists(), edited, "{dropped}");
        assert!(!beside.exists(), "{dropped}");
        let came = if edited { "\"Left\"" } else { "\"Removed\"" };
        assert!(dropped.stdout.contains(came), "{dropped}");
        for run in [&made, &dropped] {
            assert!(!run.stdout.contains(SECRET_SHA_256), "{run}");
            assert!(!run.stderr.contains(SECRET_SHA_256), "{run}");
        }
    }
}
