//! The Windows case of a user's probe and operations. A local account is
//! an entry of the machine's own account database, read and changed by the
//! network management calls of `netapi32.dll`, each with no server named,
//! which is this machine:
//!
//! - `NetUserGetInfo` at level 3 gives an account as data, and
//!   `NetUserGetLocalGroups` the local groups it is itself a member of.
//! - `NetUserAdd` at level 1 makes an account, `NetUserSetInfo` at level
//!   1011 writes its full name, `NetLocalGroupAddMembers` at level 0 adds
//!   it to a local group by its SID, which `NetUserGetInfo` at level 4
//!   gives, and `NetUserDel` removes it.
//!
//! Microsoft's page of `NetUserGetInfo` says of levels 3 and 4 that each
//! "is valid only on servers". Both answered on Windows 11, a client: the
//! probe reads at level 3, and an apply's join read at level 4.
//!
//! The pages read are Microsoft's, under
//! `https://learn.microsoft.com/en-us/windows/win32/api/lmaccess/`. No
//! tool is started and no printed table is read: `net user` prints alone.
//!
//! Read on two machines of Windows 11, in an administrator's session over
//! SSH and in a standard user's:
//!
//! - Both calls of the probe answer in either session. A name no account
//!   has gives the status 2221 from each, and a name of 300 characters 87.
//!   A name is read in any case: one written in capitals gives the
//!   account whose name is in small letters.
//! - `NetUserAdd` makes an account that is enabled, whose full name is its
//!   name, and that is a member of no local group. No directory is made
//!   under `C:\Users`: Windows makes a profile when the account first
//!   signs in. A second add of the name gives 2224.
//! - `LogonUserW` for the new account gives 1326, "the user name or
//!   password is incorrect", with no password and with a guess, as an
//!   interactive sign-in and as one from the network.
//! - `NetLocalGroupAddMembers` takes a group's name in any case, and
//!   gives 1378 for an account that is a member already and 2220 for a
//!   group that is not there. Each was read at level 3, which names the
//!   member, where it gives 1387 for an account that is not there. lusid
//!   hands the member's SID, at level 0: a bare name at level 3 is looked
//!   up as any name is, and Microsoft's page of `LookupAccountNameW` says
//!   a well-known name is found before an account's.
//! - `NetUserDel` gives 2221 for an account that is not there.
//!
//! The calls themselves are in a build for Windows alone. A plain function
//! that only they call is built there and for the tests of every system,
//! and every other one on every system.

use std::{
    fmt::{self, Display},
    io,
};

use thiserror::Error;

/// The status of a call that did what it was asked (`NERR_Success`).
#[cfg(windows)]
const DONE: u32 = 0;

/// The status of a call that names an account the machine does not hold
/// (`NERR_UserNotFound`).
pub const NO_SUCH_ACCOUNT: u32 = 2221;

/// The status of a call handed something it does not take
/// (`ERROR_INVALID_PARAMETER`), as a name of 300 characters.
pub const NOT_VALID: u32 = 87;

/// What a status of one of the calls says, for a line of an error. The
/// words are lusid's: the system's own table holds none for the statuses
/// from 2100 on, which `net helpmsg` reads from another file.
///
/// Each status here but 5 and 2245 was given by a Windows machine. Those
/// two are from the pages of `NetUserAdd`.
pub fn said(status: u32) -> String {
    let words = match status {
        5 => "access is denied",
        NOT_VALID => "a parameter is not valid",
        1378 => "the account is a member of the group already",
        1387 => "the group was given a member that is not there",
        2220 => "no such local group is there",
        NO_SUCH_ACCOUNT => "no such account is there",
        2224 => "the account is there already",
        2245 => "the machine's password policy refused the password",
        _ => return format!("Windows's error {status}, which `net helpmsg {status}` names"),
    };
    format!("{words} (Windows's error {status})")
}

/// Whether `name` is one Windows takes for a local account: 20 characters
/// at most, with no period at its end, no control character and none of
/// the characters the page of `NetUserAdd` lists. A plan for a Windows
/// entry is refused any other as it is read.
pub fn is_account_name(name: &str) -> bool {
    const REFUSED: &str = "\"/\\[]:|<>+=;,?*";
    let length = name.encode_utf16().count();
    (1..=20).contains(&length)
        && !name.ends_with('.')
        && !name.trim().is_empty()
        && !name
            .chars()
            .any(|written| written.is_control() || REFUSED.contains(written))
}

/// What the two calls of the probe gave for one name: each the data, or
/// the status the call returned in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// Of `NetUserGetInfo`, at level 3.
    pub info: Result<Info, u32>,

    /// Of `NetUserGetLocalGroups`, with no flag: the names of the local
    /// groups the account is itself a member of.
    pub groups: Result<Vec<String>, u32>,
}

/// What `NetUserGetInfo` gives of an account that lusid reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// The last part of the account's SID, which names it on its machine
    /// (`usri3_user_id`).
    pub rid: u32,

    /// The account's full name (`usri3_full_name`).
    pub full_name: String,

    /// The account's home directory, as the account database holds it
    /// (`usri3_home_dir`). It is no profile's path, and empty for an
    /// account nobody gave one.
    pub home_dir: String,
}

/// An account that is there, with the local groups it is a member of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// What the account database holds of it.
    pub info: Info,

    /// The local groups it is itself a member of, as the machine spells
    /// each.
    pub groups: Vec<String>,
}

/// A read of an account that failed, so nothing says whether the account
/// is there. The cause is the machine's.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// `NetUserGetInfo` gave a status that is neither the account nor "no
    /// such account".
    #[error("could not read the account `{name}`: {}", said(*.status))]
    Info { name: String, status: u32 },

    /// `NetUserGetLocalGroups` failed for an account that is there, as it
    /// does for one removed between the two calls.
    #[error("could not read the local groups of the account `{name}`: {}", said(*.status))]
    Groups { name: String, status: u32 },
}

/// The account `name` as a reading has it: there with its groups, not
/// there, or a read that failed. "No such account" from the first call is
/// the one answer that reads as not there. Any other status gives no
/// state.
#[cfg(any(windows, test))]
pub fn found(name: &str, reading: Reading) -> Result<Option<Account>, ReadError> {
    let name = || name.to_string();
    let info = match reading.info {
        Ok(info) => info,
        Err(NO_SUCH_ACCOUNT) => return Ok(None),
        Err(status) => {
            return Err(ReadError::Info {
                name: name(),
                status,
            });
        }
    };
    let groups = reading.groups.map_err(|status| ReadError::Groups {
        name: name(),
        status,
    })?;
    Ok(Some(Account { info, groups }))
}

/// A local group's name as it is compared with another: Windows reads a
/// group's name in any case, and gives it back as the machine spells it.
// Note(cc): this lowers the name by Unicode's rule, which is not Windows's
// own table. Two names that differ only in a character the two fold apart
// read as two groups here: the item is then a change on every apply, and
// its add fails as a member that is there already. Trigger: a local group
// whose name holds such a character.
pub fn group_as_compared(group: &str) -> String {
    group.to_lowercase()
}

/// One call that changes an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// `NetUserAdd`: the account, enabled, with a password nobody holds
    /// (`password_for`).
    Add { name: String },

    /// `NetUserSetInfo`: the account's full name.
    FullName { name: String, full_name: String },

    /// `NetLocalGroupAddMembers`: the account, by its SID, into one local
    /// group.
    Join { name: String, group: String },

    /// `NetUserDel`: the account. lusid removes no profile. Whether
    /// Windows keeps the profile of an account that has signed in was not
    /// read on a machine.
    Delete { name: String },
}

impl Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Add { name } => write!(f, "make the account `{name}`"),
            Step::FullName { name, full_name } => {
                write!(f, "give the account `{name}` the full name `{full_name}`")
            }
            Step::Join { name, group } => {
                write!(f, "add the account `{name}` to the local group `{group}`")
            }
            Step::Delete { name } => write!(f, "remove the account `{name}`"),
        }
    }
}

/// The steps that give the account `name` a full name and add it to each
/// of `groups`: those of a change to an account that is there, and those
/// after the add of one that is not.
pub fn modify_steps(name: &str, groups: &[String], full_name: Option<&str>) -> Vec<Step> {
    let name = || name.to_string();
    let full_name = full_name.map(|full_name| Step::FullName {
        name: name(),
        full_name: full_name.to_string(),
    });
    let joins = groups.iter().map(|group| Step::Join {
        name: name(),
        group: group.clone(),
    });
    full_name.into_iter().chain(joins).collect()
}

/// The steps that make the account `name`: the add, then
/// [`modify_steps`]. A step that fails leaves the account with the steps
/// before it, and the next apply finds it there and takes the rest.
pub fn add_steps(name: &str, groups: &[String], full_name: Option<&str>) -> Vec<Step> {
    let add = Step::Add {
        name: name.to_string(),
    };
    std::iter::once(add)
        .chain(modify_steps(name, groups, full_name))
        .collect()
}

/// Whether `name` is the account `run_as`, the one the run is as. Windows
/// reads an account's name in any case, and two names are one here where
/// their capitals or their small letters are the same
/// ([`lusid_system::is_same_name`]): a miss would remove the account.
pub fn is_the_run_s_account(name: &str, run_as: &str) -> bool {
    lusid_system::is_same_name(lusid_system::OsKind::Windows, name, run_as)
}

/// How many bytes a password is drawn from.
#[cfg(any(windows, test))]
const DRAWN: usize = 32;

/// The password of the bytes `drawn`: their base64, 44 characters.
#[cfg(any(windows, test))]
fn password_of(drawn: &[u8; DRAWN]) -> String {
    use base64::Engine as _;

    base64::engine::general_purpose::STANDARD.encode(drawn)
}

/// Whether Windows's rule of a complex password, where a machine's policy
/// turns it on, takes `password` for the new account `name`. The rule is
/// on Microsoft's page "Password must meet complexity requirements":
///
/// - Three kinds of character, here an upper case letter, a lower case
///   letter and a digit.
/// - Nowhere the account's name, in any case, where the name is three
///   characters or more.
/// - Nowhere a part of the account's full name, in any case, where the
///   part is three characters or more. The parts are what lies between
///   commas, periods, hyphens, underscores, spaces, pound signs and tabs.
///   A new account's full name is its name.
#[cfg(any(windows, test))]
fn is_complex(password: &str, name: &str) -> bool {
    let has = |kind: fn(&char) -> bool| password.chars().any(|written| kind(&written));
    let password_in_one_case = password.to_lowercase();
    let name = name.to_lowercase();
    let holds_the_name = std::iter::once(name.as_str())
        .chain(name.split([',', '.', '-', '_', ' ', '#', '\t']))
        .any(|part| part.chars().count() >= 3 && password_in_one_case.contains(part));
    has(char::is_ascii_uppercase)
        && has(char::is_ascii_lowercase)
        && has(char::is_ascii_digit)
        && !holds_the_name
}

/// A password for the new account `name` that nobody holds: 32 bytes
/// from `draw`, the system's generator, as text. lusid writes it nowhere
/// and drops it once the account is made, so no password signs in to
/// the account until a person gives it one of their own.
///
/// A draw that the rule of a complex password would refuse is drawn
/// again. Nearly every draw passes, since each is 44 characters of 64
/// kinds.
#[cfg(any(windows, test))]
fn password_for<E>(
    name: &str,
    mut draw: impl FnMut() -> Result<[u8; DRAWN], E>,
) -> Result<String, E> {
    loop {
        let password = password_of(&draw()?);
        if is_complex(&password, name) {
            return Ok(password);
        }
    }
}

/// A step of an account's change that was not taken.
#[derive(Error, Debug)]
pub enum StepError {
    /// Windows refused the step's call. A status of 5 is a run with no
    /// administrator's rights.
    #[error("could not {step}: {}", said(*.status))]
    Refused { step: String, status: u32 },

    /// A text of the step holds a zero character, where Windows ends a
    /// text, so the call was not made. A plan for a Windows entry is
    /// refused such a name, comment or group as it is read.
    #[error("could not {step}: a text of it holds a zero character, where Windows ends a text")]
    HoldsAZero { step: String },

    /// The system's generator gave no bytes for a new account's password,
    /// so no account was made.
    #[error("could not draw a password to {step}: {source}")]
    NoPassword {
        step: String,
        #[source]
        source: io::Error,
    },

    /// The build is for another system, where no plan reaches an
    /// account's Windows case.
    #[error("an account's Windows case is not in a build for another system")]
    NotBuiltForWindows,
}

/// Take each of `steps`, in order, and stop at the first that is not
/// taken.
#[cfg(windows)]
pub fn take_each(steps: &[Step]) -> Result<(), StepError> {
    steps.iter().try_for_each(calls::take)
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
pub fn take_each(_steps: &[Step]) -> Result<(), StepError> {
    Err(StepError::NotBuiltForWindows)
}

/// The name of the account this process runs as.
#[cfg(windows)]
pub fn this_account() -> io::Result<String> {
    calls::this_account()
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
pub fn this_account() -> io::Result<String> {
    Err(io::Error::other(StepError::NotBuiltForWindows))
}

/// What the machine holds of the account `name`: the two calls of the
/// probe, which change nothing.
#[cfg(windows)]
pub fn read(name: &str) -> Reading {
    calls::read(name)
}

/// The calls themselves, each kept thin: what is decided from what one
/// gave is a plain function above.
#[cfg(windows)]
mod calls {
    use std::{io, ptr};

    use windows_sys::Win32::{
        NetworkManagement::NetManagement::{
            LOCALGROUP_MEMBERS_INFO_0, LOCALGROUP_USERS_INFO_0, MAX_PREFERRED_LENGTH,
            NetApiBufferFree, NetLocalGroupAddMembers, NetUserAdd, NetUserDel, NetUserGetInfo,
            NetUserGetLocalGroups, NetUserSetInfo, UF_SCRIPT, USER_INFO_1, USER_INFO_3,
            USER_INFO_4, USER_INFO_1011, USER_PRIV_USER,
        },
        System::WindowsProgramming::GetUserNameW,
    };

    use super::{DONE, DRAWN, Info, NOT_VALID, Reading, Step, StepError, password_for};

    /// `text` as the calls take one: UTF-16 with a zero at its end. `None`
    /// for a text that holds a zero, which a call would read as a shorter
    /// text.
    fn wide(text: &str) -> Option<Vec<u16>> {
        (!text.contains('\0')).then(|| text.encode_utf16().chain([0]).collect())
    }

    /// The text at `at`, up to its zero, and no text for a null.
    ///
    /// # Safety
    ///
    /// `at` is null or leads to UTF-16 that ends in a zero and lives
    /// through the call.
    unsafe fn text_at(at: *const u16) -> String {
        if at.is_null() {
            return String::new();
        }
        let mut length = 0;
        // SAFETY: the caller's word is that a zero ends the text, so each
        // unit read is within it.
        while unsafe { *at.add(length) } != 0 {
            length += 1;
        }
        // SAFETY: `length` units from `at` were just read.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(at, length) })
    }

    /// Free what a call allocated and wrote the address of into
    /// `buffer`, where it wrote one.
    fn free(buffer: *mut u8) {
        if !buffer.is_null() {
            // SAFETY: the address is one a call of this module wrote for
            // its caller to free, and nothing reads the buffer after.
            unsafe { NetApiBufferFree(buffer.cast()) };
        }
    }

    /// The status of a `NetUserGetInfo` that wrote `buffer`: its own, but
    /// that a success with no buffer, which its page rules out, is read
    /// as a failure, so that nothing reads through a null.
    fn of_an_account(status: u32, buffer: *const u8) -> u32 {
        debug_assert!(status != DONE || !buffer.is_null());
        if status == DONE && buffer.is_null() {
            NOT_VALID
        } else {
            status
        }
    }

    /// [`super::read`]: each call is made whatever the other gave.
    pub fn read(name: &str) -> Reading {
        // A name that holds a zero is one Windows does not take, and is
        // answered as Windows answered one: no call is made of the text
        // before the zero, which may be another account's name.
        let Some(name) = wide(name) else {
            return Reading {
                info: Err(NOT_VALID),
                groups: Err(NOT_VALID),
            };
        };

        let mut buffer: *mut u8 = ptr::null_mut();
        // SAFETY: the server is null, which is this machine, `name` ends
        // in a zero and lives through the call, and `buffer` is where the
        // call writes the address of what it allocates.
        let status = unsafe { NetUserGetInfo(ptr::null(), name.as_ptr(), 3, &raw mut buffer) };
        let status = of_an_account(status, buffer);
        let info = if status == DONE {
            // SAFETY: on success the buffer holds one `USER_INFO_3`, whose
            // texts live until the buffer is freed, below.
            let read = unsafe {
                let info = &*buffer.cast::<USER_INFO_3>();
                Info {
                    rid: info.usri3_user_id,
                    full_name: text_at(info.usri3_full_name),
                    home_dir: text_at(info.usri3_home_dir),
                }
            };
            Ok(read)
        } else {
            Err(status)
        };
        free(buffer);

        let mut buffer: *mut u8 = ptr::null_mut();
        let (mut read, mut total) = (0u32, 0u32);
        // SAFETY: as above, with the two counts the call fills. With no
        // preferred length the call gives every entry in one buffer.
        let status = unsafe {
            NetUserGetLocalGroups(
                ptr::null(),
                name.as_ptr(),
                0,
                0,
                &raw mut buffer,
                MAX_PREFERRED_LENGTH,
                &raw mut read,
                &raw mut total,
            )
        };
        let groups = if status == DONE {
            // SAFETY: on success the buffer holds `read` entries, each a
            // text that lives until the buffer is freed, below.
            let names = unsafe {
                let entries = if buffer.is_null() {
                    &[]
                } else {
                    std::slice::from_raw_parts(
                        buffer.cast::<LOCALGROUP_USERS_INFO_0>(),
                        read as usize,
                    )
                };
                entries
                    .iter()
                    .map(|entry| text_at(entry.lgrui0_name))
                    .collect()
            };
            Ok(names)
        } else {
            Err(status)
        };
        free(buffer);

        Reading { info, groups }
    }

    /// Make the one call of `step`. An add that could not draw its
    /// password makes no call.
    pub fn take(step: &Step) -> Result<(), StepError> {
        let wide = |text: &str| {
            wide(text).ok_or_else(|| StepError::HoldsAZero {
                step: step.to_string(),
            })
        };
        let status = match step {
            Step::Add { name } => {
                let password = password_for(name, || {
                    let mut drawn = [0u8; DRAWN];
                    getrandom::fill(&mut drawn).map(|()| drawn)
                })
                .map_err(|source| StepError::NoPassword {
                    step: step.to_string(),
                    source: io::Error::other(source),
                })?;
                let (mut name, mut password) = (wide(name)?, wide(&password)?);
                let account = USER_INFO_1 {
                    usri1_name: name.as_mut_ptr(),
                    usri1_password: password.as_mut_ptr(),
                    usri1_priv: USER_PRIV_USER,
                    // The one flag the call asks of every account.
                    usri1_flags: UF_SCRIPT,
                    ..Default::default()
                };
                // SAFETY: `account` is a whole `USER_INFO_1` for level 1,
                // whose two texts end in a zero and live through the call.
                // No index of a bad field is asked for.
                unsafe { NetUserAdd(ptr::null(), 1, (&raw const account).cast(), ptr::null_mut()) }
            }
            Step::FullName { name, full_name } => {
                let (name, mut full_name) = (wide(name)?, wide(full_name)?);
                let written = USER_INFO_1011 {
                    usri1011_full_name: full_name.as_mut_ptr(),
                };
                // SAFETY: `written` is a whole `USER_INFO_1011` for level
                // 1011, and each text ends in a zero and lives through
                // the call.
                unsafe {
                    NetUserSetInfo(
                        ptr::null(),
                        name.as_ptr(),
                        1011,
                        (&raw const written).cast(),
                        ptr::null_mut(),
                    )
                }
            }
            Step::Join { name, group } => {
                let (name, group) = (wide(name)?, wide(group)?);
                let mut account: *mut u8 = ptr::null_mut();
                // SAFETY: as the probe's read, at level 4, which holds
                // the account's SID.
                let read =
                    unsafe { NetUserGetInfo(ptr::null(), name.as_ptr(), 4, &raw mut account) };
                let read = of_an_account(read, account);
                let status = if read == DONE {
                    // SAFETY: on success the buffer holds one
                    // `USER_INFO_4`, whose SID lives until the buffer is
                    // freed, below.
                    let member = LOCALGROUP_MEMBERS_INFO_0 {
                        lgrmi0_sid: unsafe { (*account.cast::<USER_INFO_4>()).usri4_user_sid },
                    };
                    // SAFETY: `member` is the one
                    // `LOCALGROUP_MEMBERS_INFO_0` the count names, for
                    // level 0, its SID lives through the call, and the
                    // group's name ends in a zero.
                    unsafe {
                        NetLocalGroupAddMembers(
                            ptr::null(),
                            group.as_ptr(),
                            0,
                            (&raw const member).cast(),
                            1,
                        )
                    }
                } else {
                    read
                };
                free(account);
                status
            }
            Step::Delete { name } => {
                let name = wide(name)?;
                // SAFETY: `name` ends in a zero and lives through the call.
                unsafe { NetUserDel(ptr::null(), name.as_ptr()) }
            }
        };
        if status != DONE {
            return Err(StepError::Refused {
                step: step.to_string(),
                status,
            });
        }
        Ok(())
    }

    /// The name of the account this process runs as (`GetUserNameW`).
    pub fn this_account() -> io::Result<String> {
        // `UNLEN`, the most characters of a user's name, and its zero.
        let mut name = [0u16; 257];
        let mut length = name.len() as u32;
        // SAFETY: `name` is `length` units long, which is what the call
        // is told it may write.
        if unsafe { GetUserNameW(name.as_mut_ptr(), &raw mut length) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success the call wrote a text that ends in a zero.
        Ok(unsafe { text_at(name.as_ptr()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What [`read`] gave on two machines of Windows 11, each
    /// printed by the machine: one in an administrator's session over
    /// SSH, and one in a standard user's. Each account's name, full
    /// name and id are written as others than its machine's.
    mod read_on {
        use super::*;

        /// The first machine, of its administrator.
        pub fn an_administrator() -> Reading {
            Reading {
                info: Ok(Info {
                    rid: 1001,
                    full_name: "Ada Lovelace".into(),
                    home_dir: "".into(),
                }),
                groups: Ok(vec!["Administrators".into(), "Users".into()]),
            }
        }

        /// The second machine, of its standard user.
        pub fn a_standard_user() -> Reading {
            Reading {
                info: Ok(Info {
                    rid: 1001,
                    full_name: "".into(),
                    home_dir: "".into(),
                }),
                groups: Ok(vec!["Users".into()]),
            }
        }

        /// Either machine, of a name no account has.
        pub fn no_account() -> Reading {
            Reading {
                info: Err(2221),
                groups: Err(2221),
            }
        }

        /// Either machine, of a name of 300 characters.
        pub fn a_name_too_long() -> Reading {
            Reading {
                info: Err(87),
                groups: Err(87),
            }
        }
    }

    #[test]
    fn the_recorded_reading_of_an_account_on_windows_parses_to_the_account_with_its_groups_to_no_account_or_to_a_failed_read()
     {
        let administrator = found("ada", read_on::an_administrator())
            .expect("the read answers")
            .expect("the account is there");
        assert_eq!(administrator.info.rid, 1001);
        assert_eq!(administrator.info.full_name, "Ada Lovelace");
        assert_eq!(administrator.groups, ["Administrators", "Users"]);

        let standard = found("ada", read_on::a_standard_user())
            .expect("the read answers")
            .expect("the account is there");
        assert_eq!(standard.groups, ["Users"]);
        assert_eq!(standard.info.full_name, "");

        assert_eq!(found("lusid-test", read_on::no_account()), Ok(None));

        // A read that failed is no answer: it never reads as an account
        // that is not there.
        let failed = found("x", read_on::a_name_too_long()).expect_err("no state");
        assert_eq!(
            failed,
            ReadError::Info {
                name: "x".into(),
                status: 87
            }
        );
        assert_eq!(
            failed.to_string(),
            "could not read the account `x`: a parameter is not valid (Windows's error 87)"
        );

        // An account removed between the two calls is a failed read too.
        let went = Reading {
            groups: Err(2221),
            ..read_on::a_standard_user()
        };
        assert_eq!(
            found("ada", went),
            Err(ReadError::Groups {
                name: "ada".into(),
                status: 2221
            })
        );
    }

    #[test]
    fn a_status_of_a_call_is_said_in_words_with_its_number() {
        assert_eq!(
            said(2224),
            "the account is there already (Windows's error 2224)"
        );
        assert_eq!(
            said(1326),
            "Windows's error 1326, which `net helpmsg 1326` names"
        );
    }

    #[test]
    fn a_windows_account_s_name_is_twenty_characters_at_most_with_none_windows_refuses() {
        for name in ["ada", "lusid-test", "Ada Lovelace", "a.b", "ada_1", "é"] {
            assert!(is_account_name(name), "{name}");
        }
        assert!(is_account_name(&"x".repeat(20)));
        for name in [
            "", " ", "ada.", "a/b", "a\\b", "a:b", "a,b", "a*", "a?", "a\"b", "[ada]", "a|b",
            "a<b", "a>b", "a+b", "a=b", "a;b", "a\tb", "a\0b",
        ] {
            assert!(!is_account_name(name), "{name:?}");
        }
        assert!(!is_account_name(&"x".repeat(21)));
    }

    #[test]
    fn a_group_s_name_and_the_run_s_account_are_read_in_any_case_on_windows() {
        assert_eq!(
            group_as_compared("administrators"),
            group_as_compared("Administrators")
        );
        assert_ne!(group_as_compared("Users"), group_as_compared("Power Users"));
        assert!(is_the_run_s_account("ADA", "ada"));
        assert!(!is_the_run_s_account("ada-admin", "ada"));
    }

    #[test]
    fn the_steps_of_an_account_on_windows_are_the_add_then_the_full_name_and_each_group() {
        let groups = ["Users".to_string(), "Administrators".to_string()];
        let said =
            |steps: Vec<Step>| -> Vec<String> { steps.iter().map(Step::to_string).collect() };
        assert_eq!(
            said(add_steps("ada", &groups, Some("Ada Lovelace"))),
            [
                "make the account `ada`",
                "give the account `ada` the full name `Ada Lovelace`",
                "add the account `ada` to the local group `Users`",
                "add the account `ada` to the local group `Administrators`",
            ]
        );
        assert_eq!(
            said(add_steps("ada", &[], None)),
            ["make the account `ada`"]
        );
        assert_eq!(
            said(modify_steps("ada", &groups[..1], None)),
            ["add the account `ada` to the local group `Users`"]
        );
        assert!(modify_steps("ada", &[], None).is_empty());
    }

    #[test]
    fn a_new_account_s_password_is_drawn_again_until_the_rule_of_a_complex_one_takes_it() {
        // Bytes whose base64 holds no digit and no lower case letter,
        // then one that holds the account's name, then one that passes.
        let all_a = [0u8; DRAWN];
        assert_eq!(password_of(&all_a), "A".repeat(43) + "=");
        let mut holds_the_name = [0xffu8; DRAWN];
        // "Ada0" is the base64 of these three bytes.
        holds_the_name[..3].copy_from_slice(&[0x01, 0xd6, 0xb4]);
        assert!(password_of(&holds_the_name).starts_with("Ada0"));
        let mut passes = [0xffu8; DRAWN];
        passes[..3].copy_from_slice(&[0x68, 0x1d, 0x5c]);
        assert!(password_of(&passes).starts_with("aB1c"));
        assert!(!is_complex(&password_of(&passes), "B1C"));

        let mut draws = vec![passes, holds_the_name, all_a];
        let mut drawn = 0;
        let password = password_for("ada", || {
            drawn += 1;
            Ok::<_, ()>(draws.pop().expect("no more than three draws"))
        })
        .expect("a password");
        assert_eq!(drawn, 3);
        assert_eq!(password, password_of(&passes));
        assert_eq!(password.len(), 44);

        // A name of fewer than three characters is not looked for.
        assert!(is_complex(&password_of(&holds_the_name), "Ad"));
        // A new account's full name is its name, and no part of a full
        // name of three characters or more is in a password either.
        assert!(!is_complex(&password_of(&holds_the_name), "lusid-ADA"));
        assert!(!is_complex(&password_of(&holds_the_name), "x.ada_y"));
        assert!(is_complex(&password_of(&holds_the_name), "lusid-ad"));

        // A draw that fails is the error, and no password.
        let failed = password_for("ada", || Err::<[u8; DRAWN], _>("no generator"));
        assert_eq!(failed, Err("no generator"));
    }

    /// The reads the probe makes, made for real on the machine the suite
    /// runs on: a name no account has reads as not there, and the account
    /// the suite runs as is there. Nothing is changed.
    // Rests on Windows's own account database.
    #[cfg(windows)]
    #[test]
    fn this_machine_holds_the_account_the_suite_runs_as_and_none_of_a_name_lusid_never_makes() {
        let absent = read("lusid-no-such-user");
        assert_eq!(
            found("lusid-no-such-user", absent.clone()),
            Ok(None),
            "{absent:?}"
        );

        let run_as = this_account().expect("the process has an account");
        let reading = read(&run_as);
        let account = found(&run_as, reading.clone())
            .expect("the read answers")
            .unwrap_or_else(|| panic!("no account `{run_as}`: {reading:?}"));
        assert!(account.info.rid >= 500, "{reading:?}");

        // The same account, by its name in upper case.
        let shouted = read(&run_as.to_uppercase());
        assert_eq!(shouted, reading);

        // A name that holds a zero is read as no account's, and never as
        // the account of the text before the zero.
        let cut = read(&format!("{run_as}\0x"));
        assert!(found("x", cut.clone()).is_err(), "{cut:?}");

        let too_long = read(&"x".repeat(300));
        assert!(found("x", too_long.clone()).is_err(), "{too_long:?}");
    }
}
