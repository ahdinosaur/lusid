# Kept license files

The license files of the packages whose own files say too little. `notices.sh` adds a directory's files to what its package ships, and prints the lot in the notices each binary carries (`docs/contributing.md`, "Licenses and notices").

- A directory is named `<package>-<version>`, and holds files alone.
- A file is what its source holds, byte for byte, under the name it has there. Those that are not say so below.
- `notices.sh` refuses a package that ships no license file and has no directory here. It refuses a directory whose package, at that version, no binary takes: so a package that moves is read again.

## What `notices.sh` does not find

It finds a file by its name: `LICENSE`, `COPYING`, `NOTICE`, `AUTHORS` and the like. It finds a line of copyright in any file, by the word and the year or the mark after it. It reads no other text. So two things are found by a person, and kept here:

- **A package that ships no such file.** The script refuses it by name.
- **A notice in a source file,** for code the package took from elsewhere. Nothing refuses one that is missing here. This names the files that hold the usual words of one, in cargo's copy of a package:

  ```sh
  grep -rlI -e 'Redistributions in binary form' -e 'Permission is hereby granted' -e 'Permission to use, copy' <package's directory>
  ```

  A file it names needs a directory here where the notice is of code the build takes, and none of the package's own license files gives it. The search finds no notice in other words.

## Adding one

1. Find the commit the package was published from: `.cargo_vcs_info.json` in cargo's copy of it, under `~/.cargo/registry/src/`.
2. Take the license files from the package's repository at that commit: those in the package's own directory there, or else those at the root.
3. Put them in `notices/<package>-<version>/`, add a line below, and run `just notices`.

For a package whose version moved: read its license again at the new version, then move the directory and its line.

## Where each is from

| Package | Files | From | Commit |
|---|---|---|---|
| `age` 0.11.3 | `LICENSE-APACHE`, `LICENSE-MIT` | the root of `github.com/str4d/rage` | `681faceaf70973a691cee594f3ab0944cf0065e5` |
| `age-core` 0.11.0 | `LICENSE-APACHE`, `LICENSE-MIT` | the root of `github.com/str4d/rage` | `17446612f865c705e44fe392d9d41dd102fed137` |
| `alloc-stdlib` 0.2.2 | `LICENSE` | the root of `github.com/dropbox/rust-alloc-no-stdlib` | `6032b6a9b20e03737135c55a0270ccffcc1438ef` |
| `async-promise` 0.1.1 | `LICENSE` | the root of `github.com/hydro-project/async-ssh2-russh` | `80b2a60e61cdc367137407655d428e44b5406594` |
| `aws-lc-sys` 0.41.0 | `LICENSE-jitterentropy` | `third_party/jitterentropy/jitterentropy-library/LICENSE` of `github.com/aws/aws-lc`, which the package's repository holds as a submodule | `44766fa7daa88e5afc7fc6de3311c48eeeb02f39` |
| `bech32` 0.9.1 | `LICENSE` | lines 1 to 19 of `src/lib.rs` in the package itself | |
| `cookie-factory` 0.3.3 | `MIT.txt` | `LICENSES/MIT.txt` of `github.com/rust-bakery/cookie-factory` | `d36b805dbd7dd65f2df947235c5bcc573afe2c76` |
| `delegate` 0.13.5 | `LICENSE-APACHE`, `LICENSE-MIT` | the root of `github.com/kobzol/rust-delegate` | `b129d4cbf4cc499eff7743365dcb0fe5d8d2e820` |
| `fluent-langneg` 0.13.1 | `LICENSE-APACHE`, `LICENSE-MIT` | the root of `github.com/projectfluent/fluent-langneg-rs` | `7fdc590466ea63ca2367ac10fb1b881fe561f1a8` |
| `futures-channel` 0.3.32 | `LICENSE-queue` | lines 1 to 26 of `src/mpsc/queue.rs` in the package itself | |
| `intl_pluralrules` 7.0.2 | `LICENSE-APACHE`, `LICENSE-MIT` | `intl_pluralrules/` of `github.com/zbraniecki/pluralrules` | `d0715d5b7cca72e228d6e6c4de154bd30dfdd06a` |
| `io_tee` 0.1.1 | `NOTICE` | written here | |
| `libm` 0.2.16 | `NOTICE-source-files` | the heads of its source files, at the lines the file names | |
| `minimal-lexical` 0.2.1 | `NOTICE-source-files` | `src/libm.rs` in the package itself, at the lines the file names | |
| `ratatui` 0.30.0, `ratatui-core` 0.1.0, `ratatui-crossterm` 0.1.0, `ratatui-widgets` 0.3.0 | `LICENSE` | the root of `github.com/ratatui/ratatui` | `0a2a7c0363a4806b0cf05c1915bf7cdd438f756c` |
| `russh` 0.60.2 | `LICENSE.txt` | the root of `github.com/warp-tech/russh` | `c4ba20d69d45da401b88073cd8c6cc9ac9b947aa` |
| `russh-cryptovec` 0.59.0 | `LICENSE.txt` | the root of `github.com/warp-tech/russh` | `1a55f50fdc7dc3b603bbd6919064b9b5103710ed` |
| `russh-util` 0.52.0 | `LICENSE-2.0.txt` | the root of `github.com/warp-tech/russh` | `3d09c20c52a542ffa327723d3a44cb1edd9b0ca4` |
| `schemars` 1.2.3 | `LICENSE-regex-syntax` | lines 3 to 30 of `src/_private/regex_syntax.rs` in the package itself | |
| `tracing-subscriber` 0.3.23 | `LICENSE-musl` | lines 1 to 24 of `src/fmt/time/datetime.rs` in the package itself | |

Those that are no copy of a file:

- `bech32` ships no license file, and its repository held none at that release. Its license is the comment at the head of `src/lib.rs`, kept here without the comment marks.
- `io_tee` has no license file anywhere. Its `NOTICE` says what its README does.
- `futures-channel`, `schemars`, `tracing-subscriber`, `libm` and `minimal-lexical` each ship their own license files, and hold code from elsewhere under notices in their source files. Each notice is kept here without the comment marks. `libm`'s and `minimal-lexical`'s file gives each notice once, under a line of ours that says where it stands: a script read every source file of the package for them.

`aws-lc-sys` ships license files of its own. The one here is for the jitterentropy library it builds in, whose license its package points at and leaves out. It points at one more file it leaves out, of s2n-bignum, whose copyright line and license it gives in its own `LICENSE`.

Read and left out: `uuid` 1.23.1 holds such a notice in `src/rng.rs`, over code that only its `js` feature builds, which lusid does not turn on.
