//! `lusid notices` prints what this `lusid` is built from and under which
//! licenses, with every license file those packages ship. It prints the
//! file `notices.sh` writes, which `just licenses` holds to the lock, and
//! it reads no project.

use std::{fs, process::Command};

use crate::harness::{directories_in, within_budget};

/// What `lusid` prints is held to the file whole, and to four things a
/// reader looks for in it: lusid's license, where lusid's source is, a
/// package `lusid` links on every system, and that package's own
/// copyright line, which its license asks to go with every copy. It is
/// started where no `lusid.toml` is.
#[test]
fn lusid_notices_where_no_project_is_prints_lusid_s_license_its_source_and_the_license_files_of_what_it_links()
 {
    let scratch = tempfile::tempdir().expect("make a scratch directory");
    let lusid = std::env::var_os("CARGO_BIN_EXE_lusid")
        .expect("CARGO_BIN_EXE_lusid is set: cargo and nextest name the binary to a test");
    let mut command = Command::new(lusid);
    // lusid's own directories are in the scratch one, so that one made
    // would be made here.
    command
        .arg("notices")
        .current_dir(scratch.path())
        .env_clear()
        .envs(directories_in(scratch.path()));

    let output = within_budget("lusid to print its notices", move || {
        command.output().expect("start lusid")
    });
    let printed = String::from_utf8_lossy(&output.stdout);
    let said = String::from_utf8_lossy(&output.stderr);

    assert_eq!(output.status.code(), Some(0), "{said}");
    assert_eq!(said, "", "the notices are all it writes");
    assert!(
        output.stdout == include_bytes!("../../notices.txt"),
        "lusid prints `lusid/notices.txt`, byte for byte"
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
            .any(|line| line.starts_with("ratatui ") && line.contains("(MIT)")),
        "ratatui is listed with the license its manifest declares"
    );
    assert!(
        printed.contains("Copyright (c) 2023-2025 The Ratatui Developers"),
        "ratatui's license, which its package leaves out, is among the files"
    );
    let made: Vec<_> = fs::read_dir(scratch.path())
        .expect("read the scratch directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .collect();
    assert!(made.is_empty(), "lusid made {made:?}");
}

/// A `lusid` holds workers, so what a worker links is in its notices too.
#[test]
fn lusid_s_notices_list_each_package_its_worker_s_do() {
    let packages = |notices: &'static str| -> Vec<&'static str> {
        notices
            .lines()
            .skip_while(|line| *line != "== Packages ==")
            .take_while(|line| *line != "== License files ==")
            .filter(|line| line.contains(" ("))
            .collect()
    };
    let lusid = packages(include_str!("../../notices.txt"));
    let worker = packages(include_str!("../../../lusid-apply/notices.txt"));

    assert!(worker.len() > 100, "the worker's packages were read");
    for package in worker {
        assert!(lusid.contains(&package), "{package}");
    }
}
