//! The rights a worker's process was started with, on Windows, and the
//! side of a description they give its run.
//!
//! On Linux and on a Mac a run is told its side, by `--side`: as `sudo`
//! is built, a machine does not say without a password whether its
//! `sudo` grants a user anything. Windows has no `sudo` lusid starts,
//! and a process there either holds an administrator's rights from its
//! start or never does. So a worker built for Windows reads which it is,
//! and that says its side: a standard user's process applies the user's
//! side, and an administrator's the machine's. No run there applies both.
//!
//! The reading is one call, [`read`], which only a build for Windows
//! holds. What is decided from it are two plain functions, built and
//! tested on every system: [`held_on`], which says whether a system's
//! worker reads its rights at all, and [`side_by`], which gives the side.

use std::{fmt, io, str::FromStr};

use thiserror::Error;

use lusid_system::{NoWindowsCase, OsKind};

use crate::side::Side;

/// The rights a process on Windows holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    /// A standard user's: the administrators' group is not on its token,
    /// or is there only to be denied by, as for an administrator who is
    /// not elevated.
    Standard,

    /// An administrator's: the administrators' group is on its token and
    /// in force.
    Administrator,
}

impl Rights {
    /// The word the worker's `--rights` takes.
    pub fn as_str(self) -> &'static str {
        match self {
            Rights::Standard => "standard",
            Rights::Administrator => "administrator",
        }
    }
}

impl fmt::Display for Rights {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A word that names no rights.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error(
    "the rights {word:?} are none lusid knows: a process holds \"standard\" or \"administrator\""
)]
pub struct RightsWordError {
    /// The word as it was written.
    pub word: String,
}

impl FromStr for Rights {
    type Err = RightsWordError;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        match word {
            "standard" => Ok(Rights::Standard),
            "administrator" => Ok(Rights::Administrator),
            _ => Err(RightsWordError {
                word: word.to_owned(),
            }),
        }
    }
}

/// Why a run goes no further on the rights its worker holds.
#[derive(Error, Debug)]
pub enum RightsError {
    /// A worker for Linux or for a Mac was handed rights. It reads none:
    /// its run is told a side. `--rights` is a test's door of a worker
    /// built for Windows, which no way in passes but `lusid`'s local way
    /// in a test of its own.
    #[error(
        "this worker was handed the rights it holds (`--rights {handed}`), and a worker for {os} reads none: its run is told a side, by `--side`"
    )]
    HandedOffWindows {
        /// The rights it was handed.
        handed: Rights,
        /// The system the worker was built for.
        os: OsKind,
    },

    /// The rights of this process could not be read from its token.
    #[error("the rights this worker was started with cannot be read: {0}")]
    Read(#[source] io::Error),

    /// The entry says the machine's side, and the worker holds a
    /// standard user's rights, which apply the user's side alone. Start
    /// lusid as an administrator, or take `side` out of the entry.
    #[error(
        "this run was told the machine's side (`side = \"machine\"`), and its worker holds a standard user's rights, which apply the user's side: on Windows the rights a run is started with say its side, so start lusid as an administrator, or take `side` out of the machine's entry"
    )]
    MachinesSideAsAStandardUser,

    /// The entry says the user's side, and the worker holds an
    /// administrator's rights, which apply the machine's side alone.
    /// Start lusid as a standard user, or take `side` out of the entry.
    #[error(
        "this run was told the user's side (`side = \"user\"`), and its worker holds an administrator's rights, which apply the machine's side: on Windows the rights a run is started with say its side, so start lusid with no administrator's rights, or take `side` out of the machine's entry"
    )]
    UsersSideAsAnAdministrator,

    /// The worker holds an administrator's rights, and no worker built
    /// for Windows applies the machine's side yet.
    #[error("this worker holds an administrator's rights, which apply the machine's side: {0}")]
    AnAdministratorsRun(#[source] NoWindowsCase),
}

/// What a worker that holds an administrator's rights is refused with,
/// until the machine's side is built for Windows.
const AN_ADMINISTRATORS_RUN: NoWindowsCase = NoWindowsCase {
    piece: "an administrator's run",
};

/// The rights a worker built for `os` holds, as far as its run reads
/// them: `None` on Linux and on a Mac, where a run is told its side and
/// nothing is read, and on Windows what `handed` says, or else what
/// `read` gives.
///
/// `handed` is what a test handed the worker by `--rights`, in place of
/// the reading. A worker that reads none is refused it, by name.
pub(crate) fn held_on(
    os: OsKind,
    handed: Option<Rights>,
    read: impl FnOnce() -> io::Result<Rights>,
) -> Result<Option<Rights>, RightsError> {
    match (os, handed) {
        (OsKind::Linux | OsKind::Macos, None) => Ok(None),
        (OsKind::Linux | OsKind::Macos, Some(handed)) => {
            Err(RightsError::HandedOffWindows { handed, os })
        }
        (OsKind::Windows, Some(handed)) => Ok(Some(handed)),
        (OsKind::Windows, None) => read().map(Some).map_err(RightsError::Read),
    }
}

/// The side of a run whose entry told it `told`, by a worker that holds
/// `rights`: what [`held_on`] gave.
///
/// A worker that reads no rights takes the side it was told, and
/// applies both where it was told none. One that reads them takes the
/// side they give: the user's for a standard user's, and never both. An
/// entry's `side` is held to them there, and refused by name where the
/// two differ. An administrator's rights are refused by name: the
/// machine's side has no Windows case yet.
pub(crate) fn side_by(
    told: Option<Side>,
    rights: Option<Rights>,
) -> Result<Option<Side>, RightsError> {
    match (rights, told) {
        (None, told) => Ok(told),
        (Some(Rights::Standard), None | Some(Side::User)) => Ok(Some(Side::User)),
        (Some(Rights::Standard), Some(Side::Machine)) => {
            Err(RightsError::MachinesSideAsAStandardUser)
        }
        (Some(Rights::Administrator), Some(Side::User)) => {
            Err(RightsError::UsersSideAsAnAdministrator)
        }
        (Some(Rights::Administrator), None | Some(Side::Machine)) => {
            Err(RightsError::AnAdministratorsRun(AN_ADMINISTRATORS_RUN))
        }
    }
}

/// The rights this process holds, read from its token: whether the
/// administrators' group is on it and in force
/// (`CheckTokenMembership`, which answers yes only where the group "is
/// present and has the SE_GROUP_ENABLED attribute").
///
/// Read on Windows 11 on 2026-12-23, over SSH by a key: a standard
/// user's session answered no, and a session that holds an
/// administrator's rights answered yes. `TokenElevationType` answered
/// "default" in both, so it tells neither from the other.
#[cfg(windows)]
pub(crate) fn read() -> io::Result<Rights> {
    use std::ptr::null_mut;

    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, SECURITY_MAX_SID_SIZE,
        WinBuiltinAdministratorsSid,
    };

    let mut administrators = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut len = SECURITY_MAX_SID_SIZE;
    // SAFETY: the buffer is as long as the longest SID, which is the
    // length the call is told it may write, and `len` is a local it
    // writes the SID's length into. The group's SID names no domain.
    let made = unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            administrators.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut is_member = 0;
    // SAFETY: with no token the call reads the one this thread runs as.
    // The SID is the valid one the call above wrote, and `is_member` is
    // a local the answer is written into.
    let asked = unsafe {
        CheckTokenMembership(
            null_mut(),
            administrators.as_mut_ptr().cast(),
            &mut is_member,
        )
    };
    if asked == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(match is_member != 0 {
        true => Rights::Administrator,
        false => Rights::Standard,
    })
}

/// Linux's and a Mac's case: never called, since a worker for either
/// reads no rights ([`held_on`]), and refused by name were it.
#[cfg(unix)]
pub(crate) fn read() -> io::Result<Rights> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a process's rights are read on Windows alone",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read that fails the test where it is made.
    fn never() -> io::Result<Rights> {
        panic!("the rights are read, and this worker reads none or was handed them")
    }

    #[test]
    fn the_rights_read_from_their_word_and_are_written_as_it_and_any_other_word_is_refused_by_name()
    {
        for (word, rights) in [
            ("standard", Rights::Standard),
            ("administrator", Rights::Administrator),
        ] {
            assert_eq!(word.parse(), Ok(rights));
            assert_eq!(rights.to_string(), word);
        }
        for word in ["", "Standard", "admin", "root", "user"] {
            let error = word.parse::<Rights>().expect_err("no rights");
            assert!(error.to_string().contains(&format!("{word:?}")), "{error}");
        }
    }

    #[test]
    fn a_worker_for_linux_or_for_a_mac_reads_no_rights_and_is_refused_the_ones_a_test_hands_it() {
        for os in [OsKind::Linux, OsKind::Macos] {
            assert!(matches!(held_on(os, None, never), Ok(None)), "{os}");

            for handed in [Rights::Standard, Rights::Administrator] {
                let refused = held_on(os, Some(handed), never).unwrap_err();
                assert!(
                    matches!(
                        &refused,
                        RightsError::HandedOffWindows { handed: held, os: built }
                            if *held == handed && *built == os
                    ),
                    "{refused:?}"
                );
                let said = refused.to_string();
                for named in [format!("`--rights {handed}`"), os.to_string()] {
                    assert!(said.contains(&named), "{named:?} is not in: {said}");
                }
            }
        }
    }

    #[test]
    fn a_worker_for_windows_holds_the_rights_it_was_handed_and_else_the_ones_it_reads() {
        for handed in [Rights::Standard, Rights::Administrator] {
            let held = held_on(OsKind::Windows, Some(handed), never).unwrap();
            assert_eq!(held, Some(handed));
        }
        for read in [Rights::Standard, Rights::Administrator] {
            let held = held_on(OsKind::Windows, None, || Ok(read)).unwrap();
            assert_eq!(held, Some(read));
        }

        let refused = held_on(OsKind::Windows, None, || {
            Err(io::Error::from_raw_os_error(5))
        })
        .unwrap_err();
        assert!(matches!(refused, RightsError::Read(_)), "{refused:?}");
        assert!(refused.to_string().contains("cannot be read"), "{refused}");
    }

    #[test]
    fn a_run_whose_worker_reads_no_rights_takes_the_side_it_was_told_and_both_where_it_was_told_none()
     {
        for told in [None, Some(Side::Machine), Some(Side::User)] {
            assert!(
                matches!(side_by(told, None), Ok(side) if side == told),
                "{told:?}"
            );
        }
    }

    #[test]
    fn a_standard_user_s_rights_give_the_user_s_side_and_an_entry_that_says_the_machine_s_is_refused_by_name()
     {
        for told in [None, Some(Side::User)] {
            assert!(
                matches!(side_by(told, Some(Rights::Standard)), Ok(Some(Side::User))),
                "{told:?}"
            );
        }

        let refused = side_by(Some(Side::Machine), Some(Rights::Standard)).unwrap_err();
        assert!(
            matches!(refused, RightsError::MachinesSideAsAStandardUser),
            "{refused:?}"
        );
        let said = refused.to_string();
        for named in [
            "`side = \"machine\"`",
            "a standard user's rights",
            "start lusid as an administrator",
        ] {
            assert!(said.contains(named), "{named:?} is not in: {said}");
        }
    }

    #[test]
    fn an_administrator_s_rights_are_refused_by_name_and_an_entry_that_says_the_user_s_side_beside_them_by_its_own()
     {
        for told in [None, Some(Side::Machine)] {
            let refused = side_by(told, Some(Rights::Administrator)).unwrap_err();
            assert!(
                matches!(refused, RightsError::AnAdministratorsRun(_)),
                "{told:?}: {refused:?}"
            );
            assert_eq!(
                refused.to_string(),
                "this worker holds an administrator's rights, which apply the machine's side: lusid has no Windows case of an administrator's run yet"
            );
        }

        let refused = side_by(Some(Side::User), Some(Rights::Administrator)).unwrap_err();
        assert!(
            matches!(refused, RightsError::UsersSideAsAnAdministrator),
            "{refused:?}"
        );
        let said = refused.to_string();
        for named in ["`side = \"user\"`", "an administrator's rights"] {
            assert!(said.contains(named), "{named:?} is not in: {said}");
        }
    }
}
