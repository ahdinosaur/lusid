//! [`Hostname`] newtype wrapping a `String`.
//
// Note(cc): this module lives in `id.rs` because the broader plan is to grow other
// machine identifiers (machine-id, serial numbers) alongside hostname.

use std::{
    convert::Infallible,
    ffi::OsString,
    fmt::{self, Display},
    io,
    str::FromStr,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Hostname(String);

impl Display for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Hostname {
    /// This machine's hostname, as the system gives it.
    ///
    /// On Windows it is the machine's DNS host name, in the case it was
    /// set in, which its own `hostname` program prints. It is not the
    /// name `%COMPUTERNAME%` holds. Read on Windows 11 26H2 on
    /// 2026-12-23: `hostname` printed the machine's name in small
    /// letters, as it was set, and `%COMPUTERNAME%` held it in capitals.
    pub fn get() -> io::Result<Self> {
        hostname::get().map(Into::into)
    }
}

impl From<String> for Hostname {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<OsString> for Hostname {
    fn from(value: OsString) -> Self {
        Self(value.to_string_lossy().into_owned())
    }
}

impl FromStr for Hostname {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_string()))
    }
}

impl AsRef<str> for Hostname {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

// Rests on a Windows machine's own `hostname` program, whose answer the
// reading is held to.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn this_machine_s_hostname_is_the_one_its_own_hostname_program_prints() {
        // On a thread, so that a `hostname` that hangs fails the test.
        let (done, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let printed = std::process::Command::new("hostname")
                .stdin(std::process::Stdio::null())
                .output();
            let _ = done.send(printed);
        });
        let printed = waited
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("`hostname` printed within a minute")
            .expect("start hostname");
        assert!(printed.status.success(), "{printed:?}");
        let printed = String::from_utf8(printed.stdout).expect("a hostname is text");

        let read = Hostname::get().expect("read this machine's hostname");

        assert_eq!(read.as_ref(), printed.trim_end());
        assert!(!read.as_ref().is_empty());
    }
}
