//! A directory on Windows that is one account's alone, by its owner and
//! its access list.
//!
//! Windows has no owner's mode to hold a directory by. What says who may
//! read and write one is its security descriptor: an owner, and a list
//! of entries that each allow or deny an account some rights. A new
//! directory takes its parent's entries, and one made under a user's
//! `%LOCALAPPDATA%` is that user's, the system's and the administrators'
//! (read on Windows 11 26H2: the tests' recorded reading).
//!
//! [`alone`] is the rule, a plain function of what was read, built and
//! tested on every system. [`security_of`] and [`this_account`] are the
//! reads, which only a build for Windows holds.
//!
//! `written_by` is a second rule over the same reading, for what
//! others may read and only its writers may change: a sets' directory
//! and a set in it.
//!
//! What is the machine's own is made with its owner and its list from
//! its first instant, and takes nothing from the directory above it:
//! [`THE_MACHINE_S_DIRECTORY`] and [`THE_MACHINE_S_FILE`] are the two,
//! and [`make_dir_as`] and [`make_file_as`] the calls. A run's road, a
//! named pipe, is made with a list of its own the same way
//! (`answers.rs`), and read back by [`security_of_a_pipe`].

use thiserror::Error;

/// The local system account, as every Windows machine names it: a
/// well-known SID.
#[cfg(any(windows, test))]
pub(crate) const SYSTEM: &str = "S-1-5-18";

/// The machine's administrators' group, as every Windows machine names
/// it: a well-known SID.
#[cfg(any(windows, test))]
pub(crate) const ADMINISTRATORS: &str = "S-1-5-32-544";

/// What was read of the security of a directory or a file: its owner,
/// and its access list as the system holds it. An account is its SID as text, as
/// `S-1-5-18`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Security {
    /// The account that owns the directory.
    pub(crate) owner: String,

    /// The entries of its list, in the list's order, and `None` for a
    /// directory with no list, which lets every account in. A list with
    /// no entry lets nobody in.
    pub(crate) list: Option<Vec<Entry>>,
}

/// One entry of an access list.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    /// `account` is allowed `rights`, the entry's mask.
    Allows { account: String, rights: u32 },

    /// `account` is denied `rights`.
    Denies { account: String, rights: u32 },

    /// An entry of another kind, by the number of its type: one for an
    /// object's part, or one that holds a condition. Its meaning is not
    /// read.
    Other { kind: u8 },
}

/// Why a directory, or a run's pipe, is not one account's alone.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum NotAlone {
    /// A link stands there, a junction or a symbolic link, which is not
    /// followed: whoever made it says where it leads.
    #[error("it is a link, a junction or a symbolic link, which lusid does not follow")]
    ALink,

    /// Something that is no directory stands there.
    #[error("it is no directory")]
    NotADirectory,

    /// Its owner is another account, which can give itself any right to
    /// it.
    #[error(
        "its owner is the account {owner}, which is not the account of this run ({account}), the system's or the administrators'"
    )]
    Owner {
        /// The account that owns it.
        owner: String,
        /// The account this run is as.
        account: String,
    },

    /// It has no access list, which lets every account read and write
    /// it.
    #[error("it has no access list, so every account can read and write it")]
    NoList,

    /// Its list allows another account a right to it, or to what is made
    /// in it.
    #[error(
        "its access list allows the account {allowed} the rights {rights:#x}, and only the account of this run ({account}), the system and the administrators may be allowed any"
    )]
    Allows {
        /// The account the entry allows.
        allowed: String,
        /// The entry's mask.
        rights: u32,
        /// The account this run is as.
        account: String,
    },

    /// Its list holds an entry lusid does not read the meaning of, so it
    /// cannot say that the entry lets no other account in.
    #[error(
        "its access list holds an entry of type {kind}, which lusid does not read, so it cannot say that the entry allows no other account"
    )]
    UnreadEntry {
        /// The number of the entry's type.
        kind: u8,
    },
}

/// Hold that a directory whose security is `found` is the account
/// `account`'s alone: a record written into any other could be read, or
/// replaced, by another account. A run's road, a named pipe, is held to
/// the same rule by whoever opens it to write: an answer written into
/// any other could be read by another account.
///
/// - Its owner is `account`, the system or the administrators. An owner
///   can always change the list.
/// - Every entry that allows a right names one of those three, whatever
///   the right and whether the entry is of the directory itself or only
///   handed on to what is made in it: a record takes its list from the
///   directory.
/// - An entry that denies only takes away, and passes.
/// - An entry of a kind that is not read is refused, and so is a
///   directory with no list.
///
/// The system and the administrators are let in because no list keeps
/// them out: each holds the privileges to back up, to restore and to
/// take ownership.
#[cfg(any(windows, test))]
pub(crate) fn alone(found: &Security, account: &str) -> Result<(), NotAlone> {
    let may = |named: &str| named == account || named == SYSTEM || named == ADMINISTRATORS;
    if !may(&found.owner) {
        return Err(NotAlone::Owner {
            owner: found.owner.clone(),
            account: account.to_owned(),
        });
    }
    let list = found.list.as_ref().ok_or(NotAlone::NoList)?;
    for entry in list {
        match entry {
            Entry::Allows {
                account: allowed,
                rights,
            } if !may(allowed) => {
                return Err(NotAlone::Allows {
                    allowed: allowed.clone(),
                    rights: *rights,
                    account: account.to_owned(),
                });
            }
            Entry::Allows { .. } | Entry::Denies { .. } => {}
            Entry::Other { kind } => return Err(NotAlone::UnreadEntry { kind: *kind }),
        }
    }
    Ok(())
}

/// Every right an entry may allow an account that is no writer: to read
/// a file or list a directory, to pass through it and to read its
/// attributes and its security, `FILE_GENERIC_READ` with
/// `FILE_GENERIC_EXECUTE` (`0x1200a9`), and the two generic rights that
/// stand for them, `GENERIC_READ` and `GENERIC_EXECUTE` (`winnt.h`).
/// Any other bit is refused: the rule names what only reads, and never
/// lists what writes.
#[cfg(any(windows, test))]
const READS_ALONE: u32 = 0x0012_00a9 | 0x8000_0000 | 0x2000_0000;

/// Who may write a directory or a file that others may read.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writers<'account> {
    /// The system and the administrators, and no other account: what
    /// is the machine's own.
    TheMachine,

    /// Those two and this account, the one a run is as: what is a
    /// user's own.
    ThisAccount(&'account str),
}

#[cfg(any(windows, test))]
impl Writers<'_> {
    fn hold(self, named: &str) -> bool {
        named == SYSTEM
            || named == ADMINISTRATORS
            || matches!(self, Writers::ThisAccount(account) if account == named)
    }

    /// Who they are, for a refusal to say.
    fn words(self) -> String {
        match self {
            Writers::TheMachine => "the system and the administrators".to_owned(),
            Writers::ThisAccount(account) => {
                format!("the account of this run ({account}), the system and the administrators")
            }
        }
    }
}

/// Why a directory or a file is not its writers' alone to write.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum NotKept {
    /// Its owner is another account, which can give itself any right to
    /// it.
    #[error("its owner is the account {owner}, and only {writers} may own it")]
    Owner {
        /// The account that owns it.
        owner: String,
        /// Who may own it, in words.
        writers: String,
    },

    /// It has no access list, which lets every account read and write
    /// it.
    #[error("it has no access list, so every account can write it")]
    NoList,

    /// Its list allows another account more than to read it, of itself
    /// or of what is made in it.
    #[error(
        "its access list allows the account {allowed} the rights {rights:#x}, which are more than to read it, and only {writers} may write it"
    )]
    Writes {
        /// The account the entry allows.
        allowed: String,
        /// The entry's mask.
        rights: u32,
        /// Who may write it, in words.
        writers: String,
    },

    /// Its list holds an entry lusid does not read the meaning of, so it
    /// cannot say that the entry lets no other account write.
    #[error(
        "its access list holds an entry of type {kind}, which lusid does not read, so it cannot say that the entry lets no other account write"
    )]
    UnreadEntry {
        /// The number of the entry's type.
        kind: u8,
    },
}

/// Hold that what `found` was read of is written by `writers` alone,
/// whoever reads it: a set says what a removal may delete, so one that
/// another account could have written is never read.
///
/// - Its owner is one of `writers`. An owner can always change the
///   list.
/// - Every entry that allows another account a right allows it to read
///   alone ([`READS_ALONE`]), whether the entry is of the thing itself
///   or only handed on to what is made in it: a set takes its list from
///   its directory.
/// - An entry that denies only takes away, and passes.
/// - An entry of a kind that is not read is refused, and so is a list
///   that is not there.
#[cfg(any(windows, test))]
pub(crate) fn written_by(found: &Security, writers: Writers<'_>) -> Result<(), NotKept> {
    if !writers.hold(&found.owner) {
        return Err(NotKept::Owner {
            owner: found.owner.clone(),
            writers: writers.words(),
        });
    }
    let list = found.list.as_ref().ok_or(NotKept::NoList)?;
    for entry in list {
        match entry {
            Entry::Allows {
                account: allowed,
                rights,
            } if !writers.hold(allowed) && rights & !READS_ALONE != 0 => {
                return Err(NotKept::Writes {
                    allowed: allowed.clone(),
                    rights: *rights,
                    writers: writers.words(),
                });
            }
            Entry::Allows { .. } | Entry::Denies { .. } => {}
            Entry::Other { kind } => return Err(NotKept::UnreadEntry { kind: *kind }),
        }
    }
    Ok(())
}

/// The owner and the access list a directory of the machine's own is
/// made with, as the text Windows reads a security descriptor from: the
/// administrators own it, the system and the administrators hold every
/// right to it and to what is made in it, and every signed-in user
/// reads it. `P` keeps out what the directory above would hand on:
/// `%ProgramData%` hands every user the right to add to what is made in
/// it.
///
/// It is the owner and the three entries OpenSSH for Windows makes
/// `%ProgramData%\ssh` with (`wmain_sshd.c` of
/// `PowerShell/openssh-portable`, v10.4.0.0), whose text marks its list
/// `PAI` where this one says `P`.
///
/// Read on Windows 11 on 2026-12-23, by the test of `set.rs` that makes
/// the machine's sets over a scratch directory. In an administrator's
/// session, over SSH, a directory made with this text read back as the
/// administrators', with these three entries and none from the
/// directory above. In a standard user's session the making was
/// refused with the system's error 1307, "This security ID may not be
/// assigned as the owner of this object".
#[cfg(windows)]
pub(crate) const THE_MACHINE_S_DIRECTORY: &str =
    "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;AU)";

/// [`THE_MACHINE_S_DIRECTORY`] for a file: the same owner and the same
/// three entries, each of the file alone, which hands nothing on.
#[cfg(windows)]
pub(crate) const THE_MACHINE_S_FILE: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;AU)";

#[cfg(windows)]
pub(crate) use makes::{attributes_of, descriptor_of, make_dir_as, make_file_as};
#[cfg(windows)]
pub(crate) use reads::{lies_at, security_of, security_of_a_pipe, this_account};

/// A directory on Windows that is this process's account's alone
/// ([`alone`]), held open so that it stays where it was checked.
///
/// The handle shares no delete, so while this lives the system refuses
/// to rename or remove the directory and each directory above it. What
/// is in it is opened under [`lies_at`](Self::lies_at), the path the
/// system gives for the handle, and never under the path it was opened
/// by: a link above the directory that comes to lead elsewhere then
/// changes nothing of what is read and written.
#[cfg(windows)]
#[derive(Debug)]
pub struct HeldAlone {
    dir: std::fs::File,
    lies_at: std::path::PathBuf,
}

/// What a file opened in a held directory shares with every other
/// handle on it ([`HeldAlone::open_file`]). None shares a delete: while
/// the handle is open the file is not removed or renamed.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shares {
    /// Reads alone: nothing writes the file while the handle is open.
    Reads,

    /// Reads and writes: for a file each process opens to take a lock
    /// on.
    ReadsAndWrites,
}

/// Why a directory, or a file in one, was not held ([`HeldAlone::open`],
/// [`HeldAlone::open_file`]). It holds no words
/// of its own: whoever holds one says what it is for.
#[cfg(windows)]
#[derive(Debug)]
pub enum NotHeld {
    /// It could not be opened or read, as one that is not there.
    Unread(std::io::Error),

    /// The account of this process could not be read from its token.
    Account(std::io::Error),

    /// What was opened is not this account's alone.
    NotAlone(NotAlone),
}

#[cfg(windows)]
impl HeldAlone {
    /// Open `dir`, and hold that what was opened is a directory of this
    /// account's alone, by its owner and its access list.
    ///
    /// A link at `dir`, a junction or a symbolic link, is opened itself
    /// and refused: any account can make a junction, and whoever made
    /// it says where it leads. So is a file.
    ///
    /// It is opened to write as well as to read, which a sync of it
    /// needs: read on Windows 11 26H2, a directory opened to read alone
    /// refused the sync with the system's error 5.
    pub fn open(dir: &std::path::Path) -> Result<Self, NotHeld> {
        use std::os::windows::fs::OpenOptionsExt;

        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(crate::record::SHARES_NO_DELETE)
            .custom_flags(crate::record::OPENS_THE_DIRECTORY_ITSELF)
            .open(dir)
            .map_err(NotHeld::Unread)?;
        if !Self::opened_alone(&held)?.is_dir() {
            return Err(NotHeld::NotAlone(NotAlone::NotADirectory));
        }
        let lies_at = lies_at(&held).map_err(NotHeld::Unread)?;
        Ok(Self { dir: held, lies_at })
    }

    /// Where the directory lies, as the system names it from the open
    /// handle, with every link on the way to it followed.
    pub fn lies_at(&self) -> &std::path::Path {
        &self.lies_at
    }

    /// Open the file `name` in this directory with `options`, sharing
    /// what `shares` says, and hold that what was opened is this
    /// account's alone, as the directory is: by its own owner and its
    /// own access list. A file in the directory may have been made
    /// while another account could write there, and keeps the list it
    /// was made with.
    ///
    /// A link at the name is opened itself and refused, never what it
    /// leads to. A name nothing stands at is refused as one that cannot
    /// be read, with the system's own kind of error, unless `options`
    /// make the file.
    pub fn open_file(
        &self,
        name: &str,
        options: &mut std::fs::OpenOptions,
        shares: Shares,
    ) -> Result<std::fs::File, NotHeld> {
        use std::os::windows::fs::OpenOptionsExt;

        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        let shared = match shares {
            Shares::Reads => FILE_SHARE_READ,
            Shares::ReadsAndWrites => FILE_SHARE_READ | FILE_SHARE_WRITE,
        };
        let file = options
            .share_mode(shared)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.lies_at.join(name))
            .map_err(NotHeld::Unread)?;
        Self::opened_alone(&file)?;
        Ok(file)
    }

    /// Hold that `opened`, a directory or a file that was opened itself,
    /// is no link and is this account's alone, and return what was
    /// read of it. Each is read of the open handle, not of a path.
    fn opened_alone(opened: &std::fs::File) -> Result<std::fs::Metadata, NotHeld> {
        let found = opened.metadata().map_err(NotHeld::Unread)?;
        if found.file_type().is_symlink() {
            return Err(NotHeld::NotAlone(NotAlone::ALink));
        }
        let security = security_of(opened).map_err(NotHeld::Unread)?;
        let account = this_account().map_err(NotHeld::Account)?;
        alone(&security, &account).map_err(NotHeld::NotAlone)?;
        Ok(found)
    }

    /// The open handle, and where the directory lies.
    pub(crate) fn into_parts(self) -> (std::fs::File, std::path::PathBuf) {
        (self.dir, self.lies_at)
    }
}

/// The reads of a Windows machine. Each call is thin: what is decided
/// from a reading is [`alone`] or [`written_by`].
#[cfg(windows)]
mod reads {
    use std::{
        ffi::c_void,
        fs::File,
        io,
        os::windows::{
            ffi::OsStringExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::PathBuf,
        ptr::null_mut,
    };

    use windows_sys::Win32::{
        Foundation::{HANDLE, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
            Authorization::{
                ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
                SE_OBJECT_TYPE,
            },
            DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW, VOLUME_NAME_DOS},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use super::{Entry, Security};

    /// The type of an entry that allows, `ACCESS_ALLOWED_ACE_TYPE` in
    /// `winnt.h`.
    const ALLOWS: u8 = 0;

    /// The type of an entry that denies, `ACCESS_DENIED_ACE_TYPE` there.
    const DENIES: u8 = 1;

    /// Memory the system allocated for a call's answer, given back with
    /// `LocalFree` as this is dropped.
    pub(crate) struct Local(pub(super) *mut c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            // SAFETY: the pointer came from a call that says its answer
            // is freed with `LocalFree`, and is freed here once.
            unsafe { LocalFree(self.0) };
        }
    }

    /// The account `sid` names, as text.
    ///
    /// # Safety
    ///
    /// `sid` points to a valid SID that lives through the call.
    unsafe fn account_of(sid: PSID) -> io::Result<String> {
        let mut text = null_mut();
        // SAFETY: `sid` is a valid SID by this function's contract, and
        // `text` is where the call writes its answer's address.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _freed = Local(text.cast());
        // SAFETY: the call succeeded, so `text` is a string of 16-bit
        // units that ends in a zero, which is as far as this reads.
        let units = unsafe {
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(text, len)
        };
        Ok(String::from_utf16_lossy(units))
    }

    /// The owner and the access list of what `dir` is open on, a
    /// directory or a file: of what was opened, and not of what stands
    /// at a path.
    pub(crate) fn security_of(dir: &File) -> io::Result<Security> {
        security_as(dir, SE_FILE_OBJECT)
    }

    /// The owner and the access list of the named pipe `pipe` is an end
    /// of, either end: of the pipe that was opened, whatever its name
    /// says.
    ///
    /// A pipe is asked for as a kernel object: `GetSecurityInfo` reads
    /// every kind of one so (`SE_OBJECT_TYPE`'s page, `SE_KERNEL_OBJECT`),
    /// and Microsoft's page "Kernel Objects" lists a pipe. Read on
    /// Windows 11 26H2 on 2026-12-23: asked for as a file, a pipe made
    /// with the system's default security failed with the system's
    /// error 87, and one whose list is marked to take nothing from
    /// above was read. Asked for as a kernel object, both were read.
    pub(crate) fn security_of_a_pipe(pipe: &File) -> io::Result<Security> {
        security_as(pipe, SE_KERNEL_OBJECT)
    }

    /// The owner and the access list of what `opened` is open on, which
    /// is of the kind `kind`.
    fn security_as(opened: &File, kind: SE_OBJECT_TYPE) -> io::Result<Security> {
        let mut owner: PSID = null_mut();
        let mut list: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: the handle is open for as long as `opened` is
        // borrowed, and each pointer is to a local the call writes an
        // address into. The two that are not asked for are null, as the
        // call allows.
        let failed = unsafe {
            GetSecurityInfo(
                opened.as_raw_handle() as HANDLE,
                kind,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut list,
                null_mut(),
                &mut descriptor,
            )
        };
        if failed != 0 {
            return Err(io::Error::from_raw_os_error(failed as i32));
        }
        // The owner and the list point into the descriptor, which lives
        // to the end of this function.
        let _freed = Local(descriptor);

        // SAFETY: the call succeeded and was asked for the owner, so
        // `owner` is a SID inside the descriptor.
        let owner = unsafe { account_of(owner) }?;
        if list.is_null() {
            return Ok(Security { owner, list: None });
        }
        // SAFETY: `list` is not null, so it is the descriptor's list,
        // whose header says how many entries it holds.
        let count = unsafe { (*list).AceCount };
        let mut entries = Vec::with_capacity(usize::from(count));
        for index in 0..count {
            let mut entry: *mut c_void = null_mut();
            // SAFETY: `list` is a valid list and `index` is below its
            // count. `entry` is where the call writes the entry's
            // address, inside the list.
            if unsafe { GetAce(list, u32::from(index), &mut entry) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every entry begins with a header.
            let kind = unsafe { (*entry.cast::<ACE_HEADER>()).AceType };
            entries.push(match kind {
                ALLOWS | DENIES => {
                    // An entry that denies is laid out as one that
                    // allows: the header, the mask, then the SID.
                    let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
                    // SAFETY: the entry's type says it has this layout,
                    // and its SID begins where `SidStart` stands.
                    let (rights, account) = unsafe {
                        let sid = (&raw mut (*entry).SidStart).cast();
                        ((*entry).Mask, account_of(sid)?)
                    };
                    match kind {
                        ALLOWS => Entry::Allows { account, rights },
                        _ => Entry::Denies { account, rights },
                    }
                }
                kind => Entry::Other { kind },
            });
        }
        Ok(Security {
            owner,
            list: Some(entries),
        })
    }

    /// Where the directory `dir` is open on lies, as the system names it
    /// from the handle: a path from a drive, with every link on the way
    /// to the directory followed, so it holds none.
    pub(crate) fn lies_at(dir: &File) -> io::Result<PathBuf> {
        let named = FILE_NAME_NORMALIZED | VOLUME_NAME_DOS;
        let handle = dir.as_raw_handle() as HANDLE;
        // SAFETY: the handle is open for as long as `dir` is borrowed.
        // With no buffer the call writes nothing, and returns the
        // length the path needs with its closing zero.
        let needed = unsafe { GetFinalPathNameByHandleW(handle, null_mut(), 0, named) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut units = vec![0u16; needed as usize];
        // SAFETY: `units` holds `needed` 16-bit units, which is the
        // length the call is told it may write.
        let written =
            unsafe { GetFinalPathNameByHandleW(handle, units.as_mut_ptr(), needed, named) };
        // A path that fits is returned as its length without the zero.
        if written == 0 || written >= needed {
            return Err(io::Error::last_os_error());
        }
        units.truncate(written as usize);
        Ok(std::ffi::OsString::from_wide(&units).into())
    }

    /// The account this process runs as: the user of its token.
    pub(crate) fn this_account() -> io::Result<String> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the process's own handle needs no closing, and
        // `token` is where the call writes the token's handle.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `token` is an open handle that
        // nothing else owns. It is closed as this is dropped.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };

        let mut len = 0;
        // SAFETY: a call with no buffer writes only the length it
        // needs, into `len`. It fails, and that length is what is read.
        unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut len) };
        // Of `u64`s, so that the buffer is aligned for the pointer a
        // `TOKEN_USER` begins with.
        let mut buffer = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `buffer` holds at least `len` bytes, which the call
        // may write.
        let read = unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                len,
                &mut len,
            )
        };
        if read == 0 || buffer.is_empty() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so the buffer begins with a
        // `TOKEN_USER` whose SID lies in the buffer too, which lives to
        // the end of this function.
        unsafe { account_of((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
    }
}

/// The makings of a Windows machine: a directory and a file that hold
/// their owner and their access list from their first instant. Each
/// call is thin, and what it is told is one of this module's texts.
#[cfg(windows)]
mod makes {
    use std::{
        fs::File,
        io,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        path::Path,
        ptr::null_mut,
    };

    use windows_sys::Win32::{
        Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        },
    };

    use super::reads::Local;

    /// The security descriptor `text` says, in the system's own form:
    /// what a making is handed.
    pub(crate) fn descriptor_of(text: &str) -> io::Result<Local> {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `text` ends in a zero and lives through the call, and
        // `descriptor` is where the call writes the address of what it
        // allocated. Its size is not asked for.
        let read = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Local(descriptor))
    }

    /// `path` as the system's calls take one: 16-bit units that end in
    /// a zero.
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// What a making is handed `descriptor` in. No handle it makes is
    /// handed on to a process this one starts.
    pub(crate) fn attributes_of(descriptor: &Local) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        }
    }

    /// Make the directory `dir` with the owner and the access list
    /// `security` says, from its first instant. Refused where anything
    /// stands at `dir`, with the system's own kind of error, and where
    /// this process may not give that owner.
    pub(crate) fn make_dir_as(dir: &Path, security: &str) -> io::Result<()> {
        let descriptor = descriptor_of(security)?;
        let attributes = attributes_of(&descriptor);
        let dir = wide(dir);
        // SAFETY: `dir` ends in a zero, and `attributes` points to a
        // descriptor that lives to the end of this function.
        if unsafe { CreateDirectoryW(dir.as_ptr(), &attributes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Make the new file `file` with the owner and the access list
    /// `security` says, from its first instant, and open it to write.
    /// Refused where anything stands at `file`. It shares what a file
    /// Rust makes shares.
    pub(crate) fn make_file_as(file: &Path, security: &str) -> io::Result<File> {
        let descriptor = descriptor_of(security)?;
        let attributes = attributes_of(&descriptor);
        let file = wide(file);
        // SAFETY: `file` ends in a zero, and `attributes` points to a
        // descriptor that lives to the end of this function. No
        // template is given.
        let made = unsafe {
            CreateFileW(
                file.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if made == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `made` is an open handle that
        // nothing else owns.
        Ok(unsafe { File::from_raw_handle(made) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The account of the session the reading below was taken in, with
    /// its machine's numbers changed.
    const DESK_ACCOUNT: &str = "S-1-5-21-1004336348-1177238915-682003330-1003";

    /// Every right to a file, `FILE_ALL_ACCESS`, as the desk's entries
    /// hold it.
    const ALL: u32 = 0x1f01ff;

    fn allows(account: &str, rights: u32) -> Entry {
        Entry::Allows {
            account: account.to_owned(),
            rights,
        }
    }

    /// A reading recorded on a Windows machine, of Windows 11 on release
    /// 26H2, in a standard user's session over SSH: what [`security_of`]
    /// read of a directory made under the user's `%TEMP%`, which lies
    /// under its `%LOCALAPPDATA%`. It is the user's own, with the three
    /// entries a profile's directories hand on. The account is written
    /// with other numbers than that machine's.
    fn from_a_desk() -> Security {
        Security {
            owner: DESK_ACCOUNT.to_owned(),
            list: Some(vec![
                allows(SYSTEM, ALL),
                allows(ADMINISTRATORS, ALL),
                allows(DESK_ACCOUNT, ALL),
            ]),
        }
    }

    #[test]
    fn a_directory_a_windows_user_s_profile_hands_its_list_to_is_that_user_s_alone() {
        assert_eq!(alone(&from_a_desk(), DESK_ACCOUNT), Ok(()));
    }

    #[test]
    fn a_directory_whose_list_allows_another_account_any_right_is_refused_and_the_account_is_named()
    {
        // Everyone, the signed-in users and another user of the machine,
        // each allowed to read alone, and one handed on to what is made
        // in the directory: the rule reads the entry, whatever its
        // right.
        let read = 0x120089;
        for other in [
            "S-1-1-0",
            "S-1-5-11",
            "S-1-5-32-545",
            "S-1-5-21-1004336348-1177238915-682003330-1001",
        ] {
            let mut found = from_a_desk();
            found.list.as_mut().unwrap().push(allows(other, read));

            let refused = alone(&found, DESK_ACCOUNT).unwrap_err();

            assert_eq!(
                refused,
                NotAlone::Allows {
                    allowed: other.to_owned(),
                    rights: read,
                    account: DESK_ACCOUNT.to_owned(),
                }
            );
            let said = refused.to_string();
            assert!(said.contains(other) && said.contains("0x120089"), "{said}");
        }
    }

    #[test]
    fn a_directory_another_account_owns_is_refused_and_one_the_system_or_the_administrators_own_is_not()
     {
        for owner in [SYSTEM, ADMINISTRATORS] {
            let found = Security {
                owner: owner.to_owned(),
                ..from_a_desk()
            };
            assert_eq!(alone(&found, DESK_ACCOUNT), Ok(()), "{owner}");
        }

        let other = "S-1-5-21-1004336348-1177238915-682003330-1001";
        let found = Security {
            owner: other.to_owned(),
            ..from_a_desk()
        };
        let refused = alone(&found, DESK_ACCOUNT).unwrap_err();
        assert_eq!(
            refused,
            NotAlone::Owner {
                owner: other.to_owned(),
                account: DESK_ACCOUNT.to_owned(),
            }
        );
        assert!(refused.to_string().contains(other), "{refused}");
    }

    #[test]
    fn a_directory_with_no_list_or_with_an_entry_that_is_not_read_is_refused_and_one_that_only_denies_is_not()
     {
        let no_list = Security {
            list: None,
            ..from_a_desk()
        };
        assert_eq!(alone(&no_list, DESK_ACCOUNT), Err(NotAlone::NoList));

        // A list that lets nobody in holds no entry.
        let nobody = Security {
            list: Some(Vec::new()),
            ..from_a_desk()
        };
        assert_eq!(alone(&nobody, DESK_ACCOUNT), Ok(()));

        let mut denies = from_a_desk();
        denies.list.as_mut().unwrap().push(Entry::Denies {
            account: "S-1-1-0".to_owned(),
            rights: ALL,
        });
        assert_eq!(alone(&denies, DESK_ACCOUNT), Ok(()));

        // 9 is an entry that allows under a condition
        // (`ACCESS_ALLOWED_CALLBACK_ACE_TYPE`).
        let mut unread = from_a_desk();
        unread.list.as_mut().unwrap().push(Entry::Other { kind: 9 });
        assert_eq!(
            alone(&unread, DESK_ACCOUNT),
            Err(NotAlone::UnreadEntry { kind: 9 })
        );
    }

    /// Another user of the machine the readings were taken on, its
    /// numbers changed as [`DESK_ACCOUNT`]'s are.
    const ANOTHER_USER: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

    /// The machine's users' group, the signed-in users and whoever made
    /// a thing, as every Windows machine names them.
    const USERS: &str = "S-1-5-32-545";
    const SIGNED_IN: &str = "S-1-5-11";
    const WHOEVER_MADE_IT: &str = "S-1-3-0";

    /// To read and to pass through, `FILE_GENERIC_READ` with
    /// `FILE_GENERIC_EXECUTE`, as the desk's entries for its users hold
    /// it.
    const READS: u32 = 0x1200a9;

    /// The same Windows machine's reading of a directory its
    /// administrators keep and every signed-in user reads,
    /// `%ProgramData%\ssh`, which its OpenSSH server made: the text
    /// `O:BAG:SYD:PAI(A;OICI;0x1200a9;;;AU)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`,
    /// as `Get-Acl` printed it there on 2026-12-23.
    ///
    /// A second machine of Windows 11 printed the same owner and the
    /// same three entries, in an administrator's session on the same
    /// day, of a directory made with that list marked `PAI`:
    /// `O:BAG:<user>D:P(A;OICI;0x1200a9;;;AU)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`.
    /// What the worker makes with `THE_MACHINE_S_DIRECTORY` is read
    /// back by a test of `set.rs`, on a Windows machine.
    fn kept_by_the_administrators() -> Security {
        Security {
            owner: ADMINISTRATORS.to_owned(),
            list: Some(vec![
                allows(SIGNED_IN, READS),
                allows(SYSTEM, ALL),
                allows(ADMINISTRATORS, ALL),
            ]),
        }
    }

    /// The same machine's reading of a directory a standard user made
    /// in `%ProgramData%`, on 2026-12-23: it is that user's, and takes
    /// from `%ProgramData%` an entry that lets every user add a file
    /// and a directory to it. As `Get-Acl` printed it, the account's
    /// numbers changed:
    /// `O:<user>D:AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;BA)(A;ID;FA;;;<user>)(A;OICIIOID;GA;;;CO)(A;OICIID;0x1200a9;;;BU)(A;CIID;DCLCRPCR;;;BU)`.
    fn made_in_program_data_by_a_standard_user() -> Security {
        Security {
            owner: DESK_ACCOUNT.to_owned(),
            list: Some(vec![
                allows(SYSTEM, ALL),
                allows(ADMINISTRATORS, ALL),
                allows(DESK_ACCOUNT, ALL),
                allows(WHOEVER_MADE_IT, 0x1000_0000),
                allows(USERS, READS),
                allows(USERS, 0x116),
            ]),
        }
    }

    #[test]
    fn a_directory_its_writers_keep_passes_whoever_reads_it_and_one_another_account_owns_is_refused()
     {
        // The machine's own: the administrators keep it, and every
        // signed-in user reads it.
        let machines = kept_by_the_administrators();
        assert_eq!(written_by(&machines, Writers::TheMachine), Ok(()));
        assert_eq!(
            written_by(&machines, Writers::ThisAccount(DESK_ACCOUNT)),
            Ok(())
        );

        // A user's own, under its profile.
        let users = from_a_desk();
        assert_eq!(
            written_by(&users, Writers::ThisAccount(DESK_ACCOUNT)),
            Ok(())
        );
        // It is no directory of the machine's: a user owns it.
        let refused = written_by(&users, Writers::TheMachine).unwrap_err();
        assert_eq!(
            refused,
            NotKept::Owner {
                owner: DESK_ACCOUNT.to_owned(),
                writers: "the system and the administrators".to_owned(),
            }
        );
        // Nor is it another user's.
        let refused = written_by(&users, Writers::ThisAccount(ANOTHER_USER)).unwrap_err();
        assert!(
            matches!(&refused, NotKept::Owner { owner, .. } if owner == DESK_ACCOUNT),
            "{refused:?}"
        );
        let said = refused.to_string();
        assert!(
            said.contains(DESK_ACCOUNT) && said.contains(ANOTHER_USER),
            "{said}"
        );
    }

    /// `%ProgramData%` lets every user add a directory to it, so one of
    /// the name lusid reads may have been made first by any of them.
    #[test]
    fn a_directory_a_standard_user_made_in_program_data_is_refused_as_the_machine_s_and_as_that_user_s()
     {
        let planted = made_in_program_data_by_a_standard_user();

        let refused = written_by(&planted, Writers::TheMachine).unwrap_err();
        assert!(
            matches!(&refused, NotKept::Owner { owner, .. } if owner == DESK_ACCOUNT),
            "{refused:?}"
        );

        // The user owns it, and it still lets whoever makes a thing in
        // it, and every user, write there.
        let refused = written_by(&planted, Writers::ThisAccount(DESK_ACCOUNT)).unwrap_err();
        assert_eq!(
            refused,
            NotKept::Writes {
                allowed: WHOEVER_MADE_IT.to_owned(),
                rights: 0x1000_0000,
                writers: format!(
                    "the account of this run ({DESK_ACCOUNT}), the system and the administrators"
                ),
            }
        );
        let said = refused.to_string();
        assert!(
            said.contains(WHOEVER_MADE_IT) && said.contains("0x10000000"),
            "{said}"
        );
    }

    #[test]
    fn an_entry_that_allows_another_account_more_than_to_read_is_refused_and_one_that_reads_alone_is_not()
     {
        // The users' group allowed to modify, as `icacls /grant
        // *S-1-5-32-545:(OI)(CI)M` left a directory on the desk
        // (`0x1301bf`), then single rights that write: to add a file,
        // to delete, to change the list, to take ownership, and the
        // generic rights to write and to do all.
        for rights in [
            0x1301bf,
            0x2,
            0x4,
            0x40,
            0x1_0000,
            0x4_0000,
            0x8_0000,
            0x4000_0000,
            0x1000_0000,
            READS | 0x100,
        ] {
            for writers in [Writers::TheMachine, Writers::ThisAccount(DESK_ACCOUNT)] {
                let mut found = kept_by_the_administrators();
                found.list.as_mut().unwrap().push(allows(USERS, rights));

                let refused = written_by(&found, writers).unwrap_err();

                assert!(
                    matches!(
                        &refused,
                        NotKept::Writes { allowed, rights: held, .. }
                            if allowed == USERS && *held == rights
                    ),
                    "{rights:#x}: {refused:?}"
                );
            }
        }

        // To read alone, by the file's rights or by the generic ones.
        for rights in [READS, 0x120089, 0x8000_0000, 0x2000_0000, 0xa000_0000] {
            let mut found = kept_by_the_administrators();
            found.list.as_mut().unwrap().push(allows(USERS, rights));
            assert_eq!(
                written_by(&found, Writers::TheMachine),
                Ok(()),
                "{rights:#x}"
            );
        }

        // The run's own account may write what is its own, and not
        // what is the machine's.
        let mut found = kept_by_the_administrators();
        found.list.as_mut().unwrap().push(allows(DESK_ACCOUNT, ALL));
        assert_eq!(
            written_by(&found, Writers::ThisAccount(DESK_ACCOUNT)),
            Ok(())
        );
        assert!(matches!(
            written_by(&found, Writers::TheMachine),
            Err(NotKept::Writes { .. })
        ));
    }

    #[test]
    fn what_has_no_list_or_an_entry_that_is_not_read_is_no_writers_alone_and_an_entry_that_denies_passes()
     {
        let no_list = Security {
            list: None,
            ..kept_by_the_administrators()
        };
        assert_eq!(
            written_by(&no_list, Writers::TheMachine),
            Err(NotKept::NoList)
        );

        let mut denies = kept_by_the_administrators();
        denies.list.as_mut().unwrap().push(Entry::Denies {
            account: USERS.to_owned(),
            rights: ALL,
        });
        assert_eq!(written_by(&denies, Writers::TheMachine), Ok(()));

        let mut unread = kept_by_the_administrators();
        unread.list.as_mut().unwrap().push(Entry::Other { kind: 9 });
        assert_eq!(
            written_by(&unread, Writers::TheMachine),
            Err(NotKept::UnreadEntry { kind: 9 })
        );
    }
}
