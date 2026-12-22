//! What a plan reads of a machine, as the machine's entry in `lusid.toml`
//! declares it, and how each fact is read off the machine lusid is running on.
//!
//! [`System`] is the Rust side of what plans receive as the `system` argument to
//! their `setup(params, system)` function. It's serialized into a Rimu value via
//! `rimu-interop` and exposed so plans can branch on hostname, OS distro, user,
//! and so on.
//!
//! No plan is handed a fact read off a machine. `lusid` reads this machine's
//! hostname to tell whether an entry is this machine, and a run's worker reads
//! its machine's OS to hold the declared one against it.

mod arch;
mod hardware;
mod id;
mod os;
mod path;
mod user;

use serde::Deserialize;
use serde::Serialize;

pub use crate::arch::*;
pub use crate::hardware::*;
pub use crate::id::*;
pub use crate::os::*;
pub use crate::path::*;
pub use crate::user::*;

/// Information about a machine, surfaced to plan scripts.
///
/// It is what the machine's entry in `lusid.toml` declares, for a check
/// and for a run alike: a run's worker is handed it, and reads none of it
/// off the machine it runs on. An entry may declare no user. A system
/// with none is given to a plan with no `user` key, so a plan that reads
/// `system.user` fails where it reads it.
///
/// Read from text, its user is held to the rules of its `os`
/// ([`DeclaredUser::on`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "Declared")]
pub struct System {
    pub hostname: Hostname,
    pub arch: Arch,
    pub os: Os,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
}

/// A system as its text holds it, before its user is held to its `os`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    hostname: Hostname,
    arch: Arch,
    os: Os,
    user: Option<DeclaredUser>,
}

impl TryFrom<Declared> for System {
    type Error = UserError;

    fn try_from(declared: Declared) -> Result<Self, Self::Error> {
        let Declared {
            hostname,
            arch,
            os,
            user,
        } = declared;
        let user = user.map(|user| user.on(os.kind())).transpose()?;
        Ok(Self {
            hostname,
            arch,
            os,
            user,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(os: &str, user: &str) -> Result<System, serde_json::Error> {
        serde_json::from_str(&format!(
            r#"{{"hostname":"desk","arch":"x86-64","os":{os},"user":{user}}}"#
        ))
    }

    const WINDOWS: &str = r#"{"type":"windows","windows":11}"#;
    const DEBIAN: &str = r#"{"type":"linux","linux":"debian","debian":13}"#;

    #[test]
    fn a_system_read_from_text_holds_its_user_to_the_os_it_declares_beside_it() {
        // As JSON spells a `\` in a string.
        let windows_user = r#"{"name":"ada","home":"C:\\Users\\ada"}"#;
        let linux_user = r#"{"name":"ada","home":"/home/ada","primary_group":"ada"}"#;

        let system = read(WINDOWS, windows_user).expect("a Windows system");
        assert_eq!(system.os, Os::Windows { version: 11 });
        let user = system.user.as_ref().expect("its user");
        assert_eq!(user.home, std::path::PathBuf::from(r"C:\Users\ada"));
        assert_eq!(user.primary_group, None);
        // Written back as it was declared.
        let written = serde_json::to_string(&system).expect("encode");
        assert_eq!(
            serde_json::from_str::<System>(&written).expect("read back"),
            system
        );

        read(DEBIAN, linux_user).expect("a Linux system");

        let refused = read(WINDOWS, linux_user).unwrap_err().to_string();
        assert!(
            refused.contains("must start at a drive's root"),
            "{refused}"
        );
        let refused = read(DEBIAN, windows_user).unwrap_err().to_string();
        assert!(refused.contains("must be absolute"), "{refused}");
    }

    #[test]
    fn a_system_takes_no_key_it_does_not_name_and_may_declare_no_user() {
        let system: System = serde_json::from_str(&format!(
            r#"{{"hostname":"desk","arch":"x86-64","os":{DEBIAN}}}"#
        ))
        .expect("a system with no user");
        assert_eq!(system.user, None);

        let refused = serde_json::from_str::<System>(&format!(
            r#"{{"hostname":"desk","arch":"x86-64","os":{DEBIAN},"shell":"zsh"}}"#
        ))
        .unwrap_err()
        .to_string();
        assert!(refused.contains("unknown field `shell`"), "{refused}");
    }
}
