//! The handles `lusid` was started with, which nothing it starts takes a
//! copy of, on Windows.
//!
//! Windows hands a new process every handle of its starter's that is
//! marked to be inherited, and Rust starts a child so, with no way yet to
//! name the handles it takes (Rust 1.95.0,
//! `library/std/src/sys/process/windows.rs`). A handle `lusid` was
//! started with is so marked, or `lusid` would not hold it: its own three
//! streams, and whatever else its starter held. The worker of a run,
//! which outlives `lusid`, would hold them all. Whoever reads the far end
//! of one would then wait for the run's end: a program that started
//! `lusid` and reads what it wrote, and an SSH session, which stays open
//! until nothing holds its streams.
//!
//! Read on Windows 11 26H2 with OpenSSH for Windows 9.5 on 2026-12-23,
//! with a run held in flight and its `lusid` ended. With every handle
//! left as it was, the session stayed until the run was let go. With the
//! three streams alone kept, it stayed too: the session's shell had
//! handed `lusid` more than three. With every handle kept, the session
//! closed at once.
//!
//! A child that is to write on one of `lusid`'s own streams is handed a
//! copy made for it, so nothing `lusid` starts loses a stream by this.
//!
//! On Linux and on a Mac a child takes the three streams it is given,
//! and a descriptor is closed as the child starts unless whoever opened
//! it said otherwise.
//!
//! `main` calls this before the runtime starts a thread, so no handle is
//! opened or closed while the handles are walked, and before the log is
//! installed, so what the walk came to is said afterwards ([`Kept`]).

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation},
    System::Threading::{GetCurrentProcess, GetProcessHandleCount},
};

/// The highest handle the walk reads. Windows gives a process no list of
/// its handles, so each value a handle can have is asked for in turn
/// until as many are found as the process holds: far fewer than this in
/// a `lusid` that has started nothing. The walk ends here where the two
/// counts never meet.
#[cfg(windows)]
const WALKED_TO: usize = 1 << 18;

/// What keeping the handles came to, for the log to say once it is
/// installed.
#[cfg(windows)]
#[derive(Debug)]
pub struct Kept {
    /// The handles the process held, as the system counted them, or why
    /// they could not be counted.
    held: Result<u32, std::io::Error>,

    /// The handles the walk found.
    found: u32,

    /// Those of them marked to be inherited whose mark stayed.
    not_kept: u32,
}

/// Have nothing this process starts from here on take a copy of a
/// handle the process was started with. Called while the process has
/// one thread. What could not be kept refuses nothing: no run is held by
/// it, and only who waits on the far end of such a handle is.
#[cfg(windows)]
pub fn keep_to_this_process() -> Kept {
    let mut held = 0;
    // SAFETY: the process's own handle is always open, and `held` lives
    // through the call, which writes it.
    if unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut held) } == 0 {
        return Kept {
            held: Err(std::io::Error::last_os_error()),
            found: 0,
            not_kept: 0,
        };
    }
    let (mut found, mut not_kept) = (0, 0);
    // A handle is a multiple of four, and zero is none.
    for value in (4..=WALKED_TO).step_by(4) {
        if found == held {
            break;
        }
        let handle = value as HANDLE;
        let mut flags = 0;
        // SAFETY: the call reads the flags of a handle, and refuses a
        // value that is none. `flags` lives through it.
        if unsafe { GetHandleInformation(handle, &mut flags) } == 0 {
            continue;
        }
        found += 1;
        if flags & HANDLE_FLAG_INHERIT == 0 {
            continue;
        }
        // SAFETY: `handle` is open, as the call above read, and the call
        // changes one flag of it.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            not_kept += 1;
        }
    }
    Kept {
        held: Ok(held),
        found,
        not_kept,
    }
}

#[cfg(windows)]
impl Kept {
    /// Say in the log what could not be kept, where anything could not.
    pub fn said(self) {
        const WAITS: &str = "whoever reads the far end of one waits for that worker's end";
        match self.held {
            Err(error) => tracing::warn!(
                %error,
                "a worker lusid starts takes a copy of each handle lusid was started with, which could not be counted: {WAITS}"
            ),
            Ok(held) if !kept_each(held, self.found, self.not_kept) => tracing::warn!(
                held,
                found = self.found,
                not_kept = self.not_kept,
                "a worker lusid starts may take a copy of a handle lusid was started with: {WAITS}"
            ),
            Ok(_) => {}
        }
    }
}

/// Whether a walk kept every handle the process held: it found each of
/// the `held` the system counted, and none of those it `found` kept its
/// mark. A walk that found fewer left some unread, past where it ended.
fn kept_each(held: u32, found: u32, not_kept: u32) -> bool {
    found >= held && not_kept == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walk_kept_each_handle_only_where_it_found_as_many_as_were_held_and_none_kept_its_mark() {
        assert!(kept_each(120, 120, 0));
        assert!(kept_each(0, 0, 0));
        assert!(!kept_each(120, 119, 0), "one was not found");
        assert!(!kept_each(120, 120, 1), "one kept its mark");
    }
}
