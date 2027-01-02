//! How a binary of lusid's prints its notices: what it is built from and
//! under which licenses, with the license files of those packages. Each
//! binary carries its own, the file `notices.sh` at the root writes, and
//! hands it here: `lusid-apply --notices` and `lusid notices`.

use std::io::{self, Write};

/// Write `notices` on stdout, whole, and give the code to exit with: `0`,
/// or `failed` where stdout took no more, with why on stderr. A reader
/// that left before the end, as `head` does, is no failure. A stderr that
/// has gone changes no exit: `eprintln!` would panic.
pub fn say(notices: &[u8], failed: i32) -> i32 {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(notices).and_then(|()| stdout.flush()) {
        Ok(()) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            let _ = writeln!(
                io::stderr(),
                "the notices could not be written on stdout: {error}"
            );
            failed
        }
    }
}
