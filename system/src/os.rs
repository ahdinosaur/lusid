//! OS detection. On Linux we parse `/etc/os-release` via the `etc-os-release` crate
//! and map the `ID` to a known distro variant (Ubuntu / Debian / Arch for now).
//! On a Mac we run Apple's `sw_vers` and keep the major version it prints.
//! On Windows we ask the system for its version (`RtlGetVersion`) and read
//! the release from its build number.
//!
//! The serde shape uses nested internal tags: the outer `type: "linux"` discriminates
//! [`Os`], and the inner `linux: "ubuntu"` discriminates [`Linux`]. Version fields
//! are named after the system (`ubuntu: "22.04"`, `debian: 12`, `macos: 15`,
//! `windows: 11`) so the plan-facing YAML reads naturally.
//!
//! [`Os::get`] alone picks a system's reading, by the system the build is
//! for. The Mac's and Windows's are each parsed by a plain function built
//! on every system, so its test runs wherever the suite does.

use etc_os_release::{Error as OsReleaseError, OsRelease};
use serde::{Deserialize, Serialize, de};
use std::{
    fmt::{self, Display, Formatter},
    io,
    num::ParseIntError,
    process::{Command, ExitStatus},
    str::FromStr,
};
use thiserror::Error;
use tokio::task::block_in_place;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum Os {
    #[serde(rename = "linux")]
    Linux(Linux),

    /// A Mac, by its major version alone: `15` for macOS 15.5. An update
    /// within a major version leaves the entry as it is, as a Debian point
    /// release does.
    #[serde(rename = "macos")]
    Macos {
        #[serde(deserialize_with = "validate_macos_version_serde")]
        #[serde(rename = "macos")]
        version: u8,
    },

    /// A Windows machine, by its release alone: `11` for Windows 11. An
    /// update within a release leaves the entry as it is. A release of
    /// Windows Server has no number of this kind, and is not declared.
    #[serde(rename = "windows")]
    Windows {
        #[serde(deserialize_with = "validate_windows_version_serde")]
        #[serde(rename = "windows")]
        version: u8,
    },
}

/// A system a resource type says it is for: the `type` of an [`Os`],
/// with nothing of its distribution or its version.
///
/// There is no kind for every system: a type names each one it is for,
/// so a system lusid learns later is refused until the type names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OsKind {
    Linux,
    Macos,
    Windows,
}

impl OsKind {
    /// The system this build is for, by its target. A build runs only on
    /// the system it was built for. A target that is none of the three
    /// does not compile: no build takes another system's case.
    pub const BUILT_FOR: OsKind = if cfg!(target_os = "linux") {
        OsKind::Linux
    } else if cfg!(target_os = "macos") {
        OsKind::Macos
    } else if cfg!(target_os = "windows") {
        OsKind::Windows
    } else {
        panic!("lusid is built for Linux, macOS and Windows, and this target is none of them")
    };

    /// Every system, in the order they are declared. For a test that
    /// holds each system's case. A new system is added here, to
    /// `SYSTEMS` in `lusid/build/wanted.rs`, which a test of
    /// `lusid/src/embedded.rs` holds equal to this, and to the workers
    /// `EMBEDDED` lists there.
    pub const fn all() -> &'static [OsKind] {
        &[OsKind::Linux, OsKind::Macos, OsKind::Windows]
    }
}

impl Display for OsKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            OsKind::Linux => "linux",
            OsKind::Macos => "macos",
            OsKind::Windows => "windows",
        })
    }
}

/// A piece of lusid that no build for Windows holds yet: what a run there
/// is refused with, by the piece's name. The piece's own code is left out
/// of that build, and the build takes no other system's case of it.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
#[error("lusid has no Windows case of {piece} yet")]
pub struct NoWindowsCase {
    /// What is not built, as a reader would name it: "a file's mode".
    pub piece: &'static str,
}

/// For a function that fails with the system's own error: the refusal as
/// one, of the kind `Unsupported`, which says the piece's name.
impl From<NoWindowsCase> for std::io::Error {
    fn from(refused: NoWindowsCase) -> Self {
        std::io::Error::new(std::io::ErrorKind::Unsupported, refused)
    }
}

#[derive(Error, Debug)]
pub enum GetOsError {
    #[error("failed to get OS on Linux: {0}")]
    Linux(#[from] GetLinuxError),

    /// The Mac's version could not be read. The cause says which step
    /// failed.
    #[error("failed to get OS on macOS: {0}")]
    Macos(#[from] GetMacosError),

    /// The Windows machine's release could not be read. The cause says
    /// what the system gave.
    #[error("failed to get OS on Windows: {0}")]
    Windows(#[from] GetWindowsError),
}

impl Os {
    /// The kind of this OS. Read from the value alone, so it answers for
    /// a declared system as for a machine's.
    pub fn kind(&self) -> OsKind {
        match self {
            Os::Linux(_) => OsKind::Linux,
            Os::Macos { .. } => OsKind::Macos,
            Os::Windows { .. } => OsKind::Windows,
        }
    }

    /// The OS of the machine this build runs on. A build runs only on the
    /// system it was built for, so that system says which reading to make.
    pub async fn get() -> Result<Self, GetOsError> {
        match OsKind::BUILT_FOR {
            OsKind::Linux => Ok(Os::Linux(Linux::get().await?)),
            OsKind::Macos => Ok(Os::Macos {
                version: get_macos_version()?,
            }),
            OsKind::Windows => Ok(Os::Windows {
                version: windows_release_of(read_windows_version()?)?,
            }),
        }
    }
}

/// Apple's own tool for a Mac's version, by its full path: the worker's
/// `PATH` is not trusted to find it.
const SW_VERS: &str = "/usr/bin/sw_vers";

/// The oldest macOS lusid reads. Every release before it is version 10,
/// which one number does not tell apart.
const OLDEST_MACOS: u8 = 11;

/// The oldest Windows an entry declares. A build for
/// `x86_64-pc-windows-msvc` runs on none older: rustc's platform support
/// page gives that target as "64-bit MSVC (Windows 10+, Windows Server
/// 2016+)" (`rustc/platform-support.html` of Rust 1.100.0, read in
/// place of the pinned release's). The page lists a target for Windows 7
/// beside it, which lusid is not built for.
const OLDEST_WINDOWS: u8 = 10;

/// The first build of Windows 11. Microsoft parts Windows 11 from
/// Windows 10 by the build alone, both calling themselves 10.0: "build
/// number 10.0.22000 or later"
/// (`learn.microsoft.com/en-us/intune/configmgr/core/plan-design/configs/support-for-windows-11`).
const FIRST_BUILD_OF_WINDOWS_11: u32 = 22000;

/// The product type of a Windows that is no server, `VER_NT_WORKSTATION`
/// (`OSVERSIONINFOEXW`'s page, `wProductType`). A server may share a
/// client's build, as Windows Server 2025 and Windows 11 24H2 do, so the
/// build alone does not tell them apart.
const WINDOWS_CLIENT: u8 = 1;

/// What a Windows machine says of its version, as `RtlGetVersion` fills
/// an `OSVERSIONINFOEXW`: the reading [`windows_release_of`] parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsVersion {
    /// `dwMajorVersion`: 10 for Windows 10 and for Windows 11.
    pub major: u32,
    /// `dwMinorVersion`.
    pub minor: u32,
    /// `dwBuildNumber`.
    pub build: u32,
    /// `wProductType`: 1 for a client, and another number for a server
    /// or a domain controller.
    pub product_type: u8,
}

/// Why a Windows machine's release could not be read.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum GetWindowsError {
    /// The system's call for its version failed. It holds the call's
    /// status.
    #[error("`RtlGetVersion` failed with the status {status:#x}")]
    NotRead { status: i32 },

    /// The machine is a Windows Server, or a domain controller. An entry
    /// declares a release of Windows by one number, `windows = 11`, and
    /// a server's release has none of that kind.
    #[error(
        "this machine is a Windows Server (version {}.{}, build {}, product type {}), and lusid \
         declares and reads a release of Windows 10 or later that is no server",
        .0.major, .0.minor, .0.build, .0.product_type
    )]
    Server(WindowsVersion),

    /// The machine says a version that is not 10.0, which Windows 10 and
    /// Windows 11 both say: an older Windows, or a later one lusid does
    /// not know the release of.
    #[error(
        "this machine says it is Windows version {}.{}, build {}, and lusid reads the release \
         of version 10.0 alone, which Windows 10 and Windows 11 both say",
        .0.major, .0.minor, .0.build
    )]
    NotVersion10(WindowsVersion),

    /// This build is for no Windows, so it has no call to read one with.
    #[error("this lusid is built for no Windows machine, and reads no Windows version")]
    NotBuiltForWindows,
}

/// The release of the Windows machine that gave `read`: 11 from the
/// first build of Windows 11 on, and 10 before it.
///
/// Note(cc): a release after Windows 11 that still says 10.0 would read
/// as 11. Trigger: Microsoft's word of such a release's first build.
fn windows_release_of(read: WindowsVersion) -> Result<u8, GetWindowsError> {
    if read.product_type != WINDOWS_CLIENT {
        return Err(GetWindowsError::Server(read));
    }
    if (read.major, read.minor) != (10, 0) {
        return Err(GetWindowsError::NotVersion10(read));
    }
    Ok(if read.build >= FIRST_BUILD_OF_WINDOWS_11 {
        11
    } else {
        10
    })
}

/// This machine's version, as the system gives it. `RtlGetVersion` gives
/// the system's own version whatever the program's manifest says, where
/// `GetVersionExW` gives Windows 8's to a program that names no later
/// Windows in one.
#[cfg(windows)]
fn read_windows_version() -> Result<WindowsVersion, GetWindowsError> {
    use windows_sys::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::System::SystemInformation::OSVERSIONINFOEXW,
    };

    // SAFETY: the type is plain numbers and an array of them, for which
    // all zeroes is a value.
    let mut info: OSVERSIONINFOEXW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = size_of::<OSVERSIONINFOEXW>() as u32;
    // SAFETY: `info` is a whole `OSVERSIONINFOEXW` that says its own
    // size, which is how the call is told it may fill the longer of its
    // two forms, and it lives through the call.
    let status = unsafe { RtlGetVersion((&raw mut info).cast()) };
    if status != 0 {
        return Err(GetWindowsError::NotRead { status });
    }
    Ok(WindowsVersion {
        major: info.dwMajorVersion,
        minor: info.dwMinorVersion,
        build: info.dwBuildNumber,
        product_type: info.wProductType,
    })
}

/// Every other system's case: refused, by name. [`Os::get`] asks for
/// this reading in a build for Windows alone.
#[cfg(not(windows))]
fn read_windows_version() -> Result<WindowsVersion, GetWindowsError> {
    Err(GetWindowsError::NotBuiltForWindows)
}

/// Why a Mac's version could not be read from `sw_vers`.
#[derive(Error, Debug)]
pub enum GetMacosError {
    /// `sw_vers` could not be started, as on a machine that is no Mac.
    #[error("failed to run `{SW_VERS} -productVersion`: {0}")]
    Run(#[source] io::Error),

    /// `sw_vers` ran and failed. Its stderr says why.
    #[error("`{SW_VERS} -productVersion` ended with {status}: {stderr}")]
    Failed { status: ExitStatus, stderr: String },

    /// `sw_vers` printed something that is no version, or a version
    /// before macOS 11. The reading is quoted whole.
    #[error(
        "`{SW_VERS} -productVersion` printed {reading:?}, which lusid cannot read as a macOS \
         version: {error}"
    )]
    NotAVersion { reading: String, error: String },

    /// `sw_vers` printed a major version past what lusid holds one in.
    #[error(
        "`{SW_VERS} -productVersion` printed {reading:?}, whose major version lusid cannot \
         hold: {error}"
    )]
    MajorTooLarge {
        reading: String,
        #[source]
        error: ParseIntError,
    },
}

/// This Mac's major version, as `sw_vers -productVersion` prints it.
fn get_macos_version() -> Result<u8, GetMacosError> {
    let output = block_in_place(|| Command::new(SW_VERS).arg("-productVersion").output())
        .map_err(GetMacosError::Run)?;
    if !output.status.success() {
        return Err(GetMacosError::Failed {
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    macos_version_of_sw_vers(&String::from_utf8_lossy(&output.stdout))
}

/// The major version in what `sw_vers -productVersion` printed: one line
/// of numbers with dots between, as `15.5` or `14.6.1`.
fn macos_version_of_sw_vers(reading: &str) -> Result<u8, GetMacosError> {
    let not_a_version = |error: String| GetMacosError::NotAVersion {
        reading: reading.to_owned(),
        error,
    };
    let mut parts = reading.trim().split('.');
    let major = parts.next().unwrap_or_default();
    let is_a_number = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    if !is_a_number(major) || !parts.all(is_a_number) {
        return Err(not_a_version(
            "expected numbers with dots between, as 15.5".into(),
        ));
    }
    let major = u8::from_str(major).map_err(|error| GetMacosError::MajorTooLarge {
        reading: reading.to_owned(),
        error,
    })?;
    validate_macos_version(major).map_err(not_a_version)?;
    Ok(major)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "linux")]
#[non_exhaustive]
pub enum Linux {
    #[serde(rename = "ubuntu")]
    Ubuntu {
        #[serde(deserialize_with = "validate_ubuntu_version_serde")]
        #[serde(rename = "ubuntu")]
        version: String,
    },
    #[serde(rename = "debian")]
    Debian {
        #[serde(rename = "debian")]
        version: u8,
    },
    #[serde(rename = "arch")]
    Arch, // no version
}

#[derive(Error, Debug)]
pub enum GetLinuxError {
    #[error(transparent)]
    OsRelease(#[from] OsReleaseError),

    #[error("missing version")]
    MissingVersionField,

    #[error("invalid ubuntu version {version_id}: {error}")]
    InvalidUbuntuVersion { version_id: String, error: String },

    #[error("invalid debian version {version_id}: {error}")]
    InvalidDebianVersion {
        version_id: String,
        #[source]
        error: ParseIntError,
    },

    #[error("unknown linux distribution")]
    UnknownLinux { id: String },
}

impl Linux {
    pub async fn get() -> Result<Self, GetLinuxError> {
        let os_release = block_in_place(OsRelease::open)?;

        let id = os_release.id();
        let version_id = os_release.version_id();

        let linux = match id {
            "ubuntu" => {
                let Some(version_id) = version_id else {
                    return Err(GetLinuxError::MissingVersionField);
                };
                validate_ubuntu_version(version_id).map_err(|error| {
                    GetLinuxError::InvalidUbuntuVersion {
                        version_id: version_id.to_owned(),
                        error,
                    }
                })?;
                Linux::Ubuntu {
                    version: version_id.to_owned(),
                }
            }
            "debian" => {
                let Some(version_id) = version_id else {
                    return Err(GetLinuxError::MissingVersionField);
                };
                let version = u8::from_str(version_id).map_err(|error| {
                    GetLinuxError::InvalidDebianVersion {
                        version_id: version_id.to_owned(),
                        error,
                    }
                })?;
                Linux::Debian { version }
            }
            "arch" => Linux::Arch,
            id => {
                return Err(GetLinuxError::UnknownLinux { id: id.to_owned() });
            }
        };
        Ok(linux)
    }
}

impl Display for Linux {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Linux::Ubuntu { version } => write!(f, "ubuntu-{}", version),
            Linux::Debian { version } => write!(f, "debian-{}", version),
            Linux::Arch => write!(f, "arch"),
        }
    }
}

impl Display for Os {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Os::Linux(l) => write!(f, "linux-{}", l),
            Os::Macos { version } => write!(f, "macos-{}", version),
            Os::Windows { version } => write!(f, "windows-{}", version),
        }
    }
}

fn validate_macos_version_serde<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: de::Deserializer<'de>,
{
    let version = u8::deserialize(deserializer)?;
    validate_macos_version(version).map_err(de::Error::custom)?;
    Ok(version)
}

/// Validation for a macOS major version, which the declared one and the
/// machine's are both held to.
fn validate_macos_version(version: u8) -> Result<(), String> {
    if version >= OLDEST_MACOS {
        Ok(())
    } else {
        Err(format!(
            "invalid macOS version {version} (expected the major version, {OLDEST_MACOS} or later)"
        ))
    }
}

fn validate_windows_version_serde<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: de::Deserializer<'de>,
{
    let version = u8::deserialize(deserializer)?;
    validate_windows_version(version).map_err(de::Error::custom)?;
    Ok(version)
}

/// Validation for a declared Windows release.
fn validate_windows_version(version: u8) -> Result<(), String> {
    if version >= OLDEST_WINDOWS {
        Ok(())
    } else {
        Err(format!(
            "invalid Windows version {version} (expected the release, {OLDEST_WINDOWS} or later)"
        ))
    }
}

fn validate_ubuntu_version_serde<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: de::Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    if let Err(error) = validate_ubuntu_version(&s) {
        Err(de::Error::custom(error))
    } else {
        Ok(s)
    }
}

/// Validation for Ubuntu version "YY.MM"
fn validate_ubuntu_version(s: &str) -> Result<(), String> {
    // Must be exactly two digits, a dot, then two digits
    let mut parts = s.split('.');
    let (Some(yy), Some(mm), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err("Ubuntu: expected YY.MM".into());
    };

    let year_ok = yy.len() == 2 && yy.chars().all(|c| c.is_ascii_digit());
    let month_ok = mm.len() == 2
        && mm.chars().all(|c| c.is_ascii_digit())
        && matches!(mm.parse::<u8>(), Ok(1..=12));

    if year_ok && month_ok {
        Ok(())
    } else {
        Err("invalid Ubuntu version (expected YY.MM, with 01-12 for MM)".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::from_str;

    #[test]
    fn every_linux_is_of_the_one_kind_and_a_mac_and_a_windows_machine_each_of_its_own() {
        let ubuntu = Linux::Ubuntu {
            version: "24.04".into(),
        };
        for linux in [Linux::Debian { version: 13 }, ubuntu, Linux::Arch] {
            assert_eq!(Os::Linux(linux).kind(), OsKind::Linux);
        }
        assert_eq!(Os::Macos { version: 15 }.kind(), OsKind::Macos);
        assert_eq!(Os::Windows { version: 11 }.kind(), OsKind::Windows);
    }

    #[test]
    fn an_os_kind_is_written_as_its_lowercase_name() {
        assert_eq!(OsKind::Macos.to_string(), "macos");
        assert_eq!(OsKind::Windows.to_string(), "windows");
        assert_eq!(
            serde_json::to_value(OsKind::all()).expect("encode"),
            serde_json::json!(["linux", "macos", "windows"])
        );
    }

    #[test]
    fn this_build_is_for_the_system_its_target_names() {
        assert_eq!(OsKind::BUILT_FOR.to_string(), std::env::consts::OS);
    }

    #[test]
    fn ubuntu_valid() {
        let j = r#"{
            "type": "linux",
            "linux": "ubuntu",
            "ubuntu": "22.04"
        }"#;
        let os: Os = from_str(j).unwrap();
        assert_eq!(os.to_string(), "linux-ubuntu-22.04");
    }

    #[test]
    fn ubuntu_invalid_month() {
        let j = r#"{
            "type": "linux",
            "linux": "ubuntu",
            "ubuntu": "22.15"
        }"#;
        let err = serde_json::from_str::<Os>(j).unwrap_err();
        assert!(err.to_string().contains("invalid Ubuntu version"));
    }

    #[test]
    fn debian_u8() {
        let j = r#"{
            "type": "linux",
            "linux": "debian",
            "debian": 12
        }"#;
        let os: Os = from_str(j).unwrap();
        assert_eq!(os.to_string(), "linux-debian-12");
    }

    #[test]
    fn arch_unit_variant() {
        let j = r#"{
            "type": "linux",
            "linux": "arch"
        }"#;
        let os: Os = from_str(j).unwrap();
        assert_eq!(os.to_string(), "linux-arch");
    }

    #[test]
    fn macos_is_declared_by_its_major_version_and_written_back_as_declared() {
        let j = r#"{"type":"macos","macos":15}"#;
        let os: Os = from_str(j).unwrap();
        assert_eq!(os, Os::Macos { version: 15 });
        assert_eq!(os.to_string(), "macos-15");
        assert_eq!(serde_json::to_string(&os).unwrap(), j);
    }

    #[test]
    fn macos_declared_with_no_version_or_one_before_11_is_refused_by_name() {
        let err = from_str::<Os>(r#"{"type":"macos"}"#).unwrap_err();
        assert!(err.to_string().contains("missing field `macos`"), "{err}");

        let err = from_str::<Os>(r#"{"type":"macos","macos":10}"#).unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid macOS version 10 (expected the major version, 11 or later)"),
            "{err}"
        );
    }

    #[test]
    fn windows_is_declared_by_its_release_and_written_back_as_declared() {
        let j = r#"{"type":"windows","windows":11}"#;
        let os: Os = from_str(j).unwrap();
        assert_eq!(os, Os::Windows { version: 11 });
        assert_eq!(os.to_string(), "windows-11");
        assert_eq!(serde_json::to_string(&os).unwrap(), j);
        assert_eq!(
            from_str::<Os>(r#"{"type":"windows","windows":10}"#).unwrap(),
            Os::Windows { version: 10 }
        );
    }

    #[test]
    fn windows_declared_with_no_release_or_one_before_10_is_refused_by_name() {
        let err = from_str::<Os>(r#"{"type":"windows"}"#).unwrap_err();
        assert!(err.to_string().contains("missing field `windows`"), "{err}");

        let err = from_str::<Os>(r#"{"type":"windows","windows":8}"#).unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid Windows version 8 (expected the release, 10 or later)"),
            "{err}"
        );
    }

    /// A reading recorded on a Windows machine, of Windows 11 on release
    /// 26H2: what `RtlGetVersion` gave there.
    const FROM_A_WINDOWS_11_DESK: WindowsVersion = WindowsVersion {
        major: 10,
        minor: 0,
        build: 26300,
        product_type: 1,
    };

    #[test]
    fn a_windows_machine_s_reading_gives_its_release_by_the_build_it_says() {
        assert_eq!(windows_release_of(FROM_A_WINDOWS_11_DESK), Ok(11));

        // The rule's edge, and no machine's reading: Windows 11 begins
        // at build 22000, and both releases say version 10.0.
        let at_build = |build| WindowsVersion {
            build,
            ..FROM_A_WINDOWS_11_DESK
        };
        assert_eq!(windows_release_of(at_build(22000)), Ok(11));
        assert_eq!(windows_release_of(at_build(21999)), Ok(10));
    }

    #[test]
    fn a_windows_server_and_a_version_that_is_not_10_0_are_each_refused_by_name() {
        // A server shares a client's build: Windows Server 2025 says
        // 26100, as Windows 11 24H2 does.
        for product_type in [2, 3] {
            let server = WindowsVersion {
                build: 26100,
                product_type,
                ..FROM_A_WINDOWS_11_DESK
            };
            let error = windows_release_of(server).unwrap_err();
            assert_eq!(error, GetWindowsError::Server(server));
            let said = error.to_string();
            assert!(
                said.contains("Windows Server") && said.contains("build 26100"),
                "{said}"
            );
        }

        for (major, minor) in [(6, 3), (10, 1), (11, 0)] {
            let other = WindowsVersion {
                major,
                minor,
                ..FROM_A_WINDOWS_11_DESK
            };
            let error = windows_release_of(other).unwrap_err();
            assert_eq!(error, GetWindowsError::NotVersion10(other));
            assert!(
                error.to_string().contains(&format!("{major}.{minor}")),
                "{error}"
            );
        }
    }

    // Rests on a Windows machine's own answer to `RtlGetVersion`.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn this_windows_machine_is_read_as_a_release_an_entry_can_declare() {
        let os = Os::get().await.expect("read this machine's OS");

        assert!(
            matches!(os, Os::Windows { version } if validate_windows_version(version).is_ok()),
            "{os:?}"
        );
    }

    // Rests on a build for another system than Windows, which has no
    // call to read a Windows version with.
    #[cfg(not(windows))]
    #[test]
    fn a_build_for_another_system_reads_no_windows_version_and_says_so() {
        assert_eq!(
            read_windows_version(),
            Err(GetWindowsError::NotBuiltForWindows)
        );
    }

    /// `26.6.2` is a reading recorded on a Mac, of macOS 26.6.2: what
    /// `/usr/bin/sw_vers -productVersion` printed there, byte for byte.
    /// `13.0` is the example Apple's `sw_vers(1)` gives for
    /// `-productVersion`. The others are in its form, one line with its
    /// newline: a major and a minor, and a patch where the release has
    /// one.
    #[test]
    fn a_mac_s_reading_gives_its_major_version() {
        for (reading, major) in [
            ("26.6.2\n", 26),
            ("15.5\n", 15),
            ("14.6.1\n", 14),
            ("13.0\n", 13),
        ] {
            assert_eq!(
                macos_version_of_sw_vers(reading).unwrap(),
                major,
                "{reading:?}"
            );
        }
    }

    #[test]
    fn a_mac_s_reading_that_is_no_version_lusid_reads_is_an_error_that_names_it() {
        for (reading, why) in [
            ("", "expected numbers with dots between"),
            ("macOS\n", "expected numbers with dots between"),
            ("15.\n", "expected numbers with dots between"),
            ("15.5 (a)\n", "expected numbers with dots between"),
            ("300.1\n", "number too large to fit in target type"),
            ("10.15.7\n", "invalid macOS version 10"),
        ] {
            let err = macos_version_of_sw_vers(reading).unwrap_err().to_string();
            assert!(err.contains(&format!("printed {reading:?}")), "{err}");
            assert!(err.contains(why), "{reading:?}: {err}");
        }
    }
}
