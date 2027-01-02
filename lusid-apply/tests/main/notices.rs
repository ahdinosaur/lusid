//! `--notices` alone has the worker print what it is built from and under
//! which licenses, with every license file those packages ship. It prints
//! the file `notices.sh` writes, which `just licenses` holds to the lock,
//! and it reads no project and starts no run.

use std::{fs, process::Command};

use crate::harness::{built_worker, scratch_variables, within_budget};

/// What the worker prints is held to the file whole, and to four things a
/// reader looks for in it: lusid's license, where lusid's source is, a
/// package the worker links on every system, and that package's own
/// copyright line, which its license asks to go with every copy.
#[test]
fn a_worker_started_with_notices_alone_prints_lusid_s_license_its_source_and_the_license_files_of_what_it_links()
 {
    let scratch = tempfile::tempdir().expect("make a scratch directory");
    let mut command = Command::new(built_worker());
    // The worker's own directories are in the scratch one, so that one
    // made would be made here.
    command
        .arg("--notices")
        .current_dir(scratch.path())
        .env_clear()
        .envs(scratch_variables(scratch.path()));

    let output = within_budget("the worker to print its notices", move || {
        command.output().expect("start the worker")
    });
    let printed = String::from_utf8_lossy(&output.stdout);
    let said = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(0), "{said}");
    assert_eq!(said, "", "the notices are all it writes");
    assert!(
        output.stdout == include_bytes!("../../notices.txt"),
        "the worker prints `lusid-apply/notices.txt`, byte for byte"
    );
    assert!(
        printed.contains("EUROPEAN UNION PUBLIC LICENCE v. 1.2"),
        "lusid's own license is among the files"
    );
    assert!(
        printed.contains("The source of lusid is at https://github.com/ahdinosaur/lusid\n"),
        "the notices say where lusid's source is"
    );
    assert!(
        printed
            .lines()
            .any(|line| line.starts_with("tokio ") && line.contains("(MIT)")),
        "tokio is listed with the license its manifest declares"
    );
    assert!(
        printed.contains("Copyright (c) Tokio Contributors"),
        "tokio's own license file is among the files"
    );
    let made: Vec<_> = fs::read_dir(scratch.path())
        .expect("read the scratch directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .collect();
    assert!(made.is_empty(), "the worker made {made:?}");
}

#[test]
fn a_worker_started_with_notices_beside_another_flag_is_refused_and_prints_none() {
    let scratch = tempfile::tempdir().expect("make a scratch directory");
    let mut command = Command::new(built_worker());
    // Were it not refused, it would list the runs of the scratch
    // directory, and never those of whoever runs the suite.
    command
        .args(["--notices", "--list-runs"])
        .current_dir(scratch.path())
        .env_clear()
        .envs(scratch_variables(scratch.path()));
    let output = within_budget("the worker to refuse its command line", move || {
        command.output().expect("start the worker")
    });
    let said = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(2), "{said}");
    assert!(output.stdout.is_empty(), "nothing is printed on stdout");
    assert!(said.contains("--notices"), "{said}");
}
