//! A system Flatpak remote, applied whole against a stub `flatpak` and a
//! stub `sudo` that grants. The stub keeps its installation in a scratch
//! directory, and sets it up as flatpak does at the first command that
//! writes to it, applying the remote a package ships as it does so. So
//! these hold what an apply makes of that, and nothing of flatpak itself.

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::{
    harness::{Run, Scratch, run_worker_with_programs},
    sudo::GRANTS,
};

/// The URL the remote the package ships names, which is not the item's.
const SHIPPED_URL: &str = "https://dl.flathub.org/repo/";

/// What `flatpak remotes` does where the installation is not set up, as
/// flatpak 1.18.6 on Arch does: it lists nothing, and exits 0.
const LISTS_NOTHING: &str = "exit 0";

/// The other answer the probe takes for an installation that is not set
/// up: `flatpak remotes` fails as libostree does for a repository that is
/// not there. No flatpak seen here answers so.
const FAILS_TO_OPEN: &str = "echo 'error: While opening repository /var/lib/flatpak/repo: opening repo: opendir(/var/lib/flatpak/repo): No such file or directory' >&2
      exit 1";

/// A `flatpak` of the system installation kept in `state`, which ships the
/// remote `flathub` as a package's file. Until a command writes to the
/// installation it is not set up, and `remotes` runs `not_set_up`, one of
/// [`LISTS_NOTHING`] and [`FAILS_TO_OPEN`]. The first `remote-add` sets it
/// up, and applies the shipped remote before it adds its own.
fn flatpak_shipping_flathub(state: &Path, not_set_up: &str) -> String {
    format!(
        "#!/bin/sh
state='{state}'
[ \"$1\" = --system ] || {{ echo \"the stub flatpak was not called with --system: $*\" >&2; exit 97; }}
shift
command=$1
shift
case \"$command\" in
  remotes)
    [ -d \"$state\" ] || {{
      {not_set_up}
    }}
    for remote in \"$state\"/*; do
      [ -e \"$remote\" ] && printf '%s\\t%s\\n' \"${{remote##*/}}\" \"$(cat \"$remote\")\"
    done
    exit 0
    ;;
  remote-add)
    if_not_exists=
    while [ $# -gt 0 ] && [ \"$1\" != -- ]; do
      case \"$1\" in
        --if-not-exists) if_not_exists=1 ;;
        *) echo \"the stub flatpak knows no option $1\" >&2; exit 97 ;;
      esac
      shift
    done
    [ \"$1\" = -- ] || {{ echo 'the stub flatpak was given no --' >&2; exit 97; }}
    shift
    if [ ! -d \"$state\" ]; then
      mkdir -p \"$state\"
      printf '%s' '{SHIPPED_URL}' > \"$state/flathub\"
    fi
    if [ -e \"$state/$1\" ]; then
      [ -n \"$if_not_exists\" ] && exit 0
      echo \"error: Remote $1 already exists\" >&2
      exit 1
    fi
    printf '%s' \"$2\" > \"$state/$1\"
    ;;
  *)
    echo \"the stub flatpak knows no command $command\" >&2
    exit 97
    ;;
esac
",
        state = state.display()
    )
}

/// A plan of the one system remote `name`, at `url`.
fn system_remote(name: &str, url: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/flatpak-remote"
    id: "remote"
    params:
      state: "present"
      name: "{name}"
      url: "{url}"
"#
    )
}

/// Apply `plan` against [`flatpak_shipping_flathub`] with `not_set_up`:
/// the run, and each remote the installation holds after it, by name with
/// its URL. None where the installation is still not set up.
fn apply(plan: &str, not_set_up: &str) -> (Run, Option<Vec<(String, String)>>) {
    let scratch = Scratch::where_a_program_runs();
    let dir = scratch.dir.path();
    let state = dir.join("flatpak-system");
    let flatpak = flatpak_shipping_flathub(&state, not_set_up);
    let programs = [("sudo", GRANTS), ("flatpak", flatpak.as_str())];
    let run = run_worker_with_programs(dir, plan, &["--yes"], &programs);
    let remotes = fs::read_dir(&state).ok().map(|entries| {
        let mut remotes: Vec<(String, String)> = entries
            .map(|entry| {
                let entry = entry.expect("read an entry of the stub's installation");
                let url = fs::read_to_string(entry.path()).expect("read a remote's URL");
                (entry.file_name().to_string_lossy().into_owned(), url)
            })
            .collect();
        remotes.sort();
        remotes
    });
    (run, remotes)
}

/// The run ended as succeeded with changes. `case` says which run it was.
fn assert_succeeded_with_changes(run: &Run, case: &str) {
    assert_eq!(run.code, Some(0), "{case}: {run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{case}: {run}");
}

/// The probe, as the user, cannot see the remote the package ships, and
/// the add, under `sudo`, sets the installation up and meets it. The
/// remote keeps the package's URL: the item names a `.flatpakrepo`, whose
/// URL is never compared with the one flatpak keeps.
#[test]
fn an_apply_of_a_system_remote_the_package_ships_succeeds_where_the_installation_is_not_set_up() {
    let plan = system_remote("flathub", "https://flathub.org/repo/flathub.flatpakrepo");

    for not_set_up in [LISTS_NOTHING, FAILS_TO_OPEN] {
        let (run, remotes) = apply(&plan, not_set_up);

        let case = format!("where `remotes` runs {not_set_up:?}");
        assert_succeeded_with_changes(&run, &case);
        let flathub = ("flathub".to_string(), SHIPPED_URL.to_string());
        assert_eq!(remotes, Some(vec![flathub]), "{case}: {run}");
    }
}

/// A remote no package ships is added at the item's URL, beside the one
/// the package ships.
#[test]
fn an_apply_of_a_system_remote_no_package_ships_adds_it_at_the_item_s_url() {
    let url = "https://example.org/repo/";
    let plan = system_remote("example", url);

    let (run, remotes) = apply(&plan, LISTS_NOTHING);

    assert_succeeded_with_changes(&run, "a remote no package ships");
    let expected = vec![
        ("example".to_string(), url.to_string()),
        ("flathub".to_string(), SHIPPED_URL.to_string()),
    ];
    assert_eq!(remotes, Some(expected), "{run}");
}
