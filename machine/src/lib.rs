//! Declarative description of a lusid *target* machine - distinct from [`lusid_system::System`],
//! which describes the machine lusid is currently running on.
//!
//! A `Machine` names the intended hostname/arch/OS (and, if it should be materialized as
//! a VM, [`MachineVmOptions`] covering cpu/memory/graphics). Wired into the `vm` crate as
//! the input to `Instance::start`.
//
// Note(cc): this crate is deliberately small. As the product picks up remote deployment,
// credentials, or lifecycle policies, those fields land here.

use std::path::PathBuf;

use lusid_system::{
    Arch, CpuCount, DeclaredUser, DiskSize, Hostname, MemorySize, Os, User, UserError,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Declarative spec of a machine we want to provision.
///
/// Read from text, its `user` is held to the rules of its `os`
/// ([`DeclaredUser::on`]): the system the entry declares, and never the
/// one lusid runs on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "Declared")]
pub struct Machine {
    pub hostname: Hostname,
    pub arch: Arch,
    pub os: Os,
    /// The user a plan reads as `system.user`, in a check and in a run:
    /// all three of its fields, as the plan is to read them. With none, a
    /// plan is given no `system.user`. It is no login, and no run acts as
    /// it: [`Remote::user`] is the one SSH connects as.
    pub user: Option<User>,
    pub vm: Option<MachineVmOptions>,
    pub remote: Option<Remote>,
}

/// A machine as its text holds it, before its user is held to its `os`.
#[derive(Deserialize)]
struct Declared {
    hostname: Hostname,
    arch: Arch,
    os: Os,
    user: Option<DeclaredUser>,
    vm: Option<MachineVmOptions>,
    remote: Option<Remote>,
}

impl TryFrom<Declared> for Machine {
    type Error = UserError;

    fn try_from(declared: Declared) -> Result<Self, Self::Error> {
        let Declared {
            hostname,
            arch,
            os,
            user,
            vm,
            remote,
        } = declared;
        let user = user.map(|user| user.on(os.kind())).transpose()?;
        Ok(Self {
            hostname,
            arch,
            os,
            user,
            vm,
            remote,
        })
    }
}

/// VM-specific knobs when `Machine::vm` is `Some`. All fields are optional so
/// defaults can apply per-backend. A key it does not name is refused: one
/// misspelled would else be a VM made without what the key asks.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineVmOptions {
    pub memory_size: Option<MemorySize>,
    pub cpu_count: Option<CpuCount>,
    /// Virtual size (bytes) of the guest root disk overlay. Cloud images
    /// ship with a small partition (~2 GB); raise this when the plan
    /// installs a lot of software. Cloud-init expands the root partition +
    /// filesystem to fill the disk on first boot.
    pub disk_size: Option<DiskSize>,
    pub graphics: Option<bool>,
    /// The password of the VM's login, whose `sudo` then asks for it. With
    /// none the login's `sudo` asks nothing. Read when the VM is made.
    pub login_password: Option<LoginPassword>,
}

/// The password of a dev VM's login: text that is not empty and holds no
/// control character or line break, so that it is one line wherever it is
/// handed on.
///
/// It is no secret. It stands in the project's `lusid.toml`, for a VM that
/// is thrown away, so nothing here keeps it out of a log or an error.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LoginPassword(String);

/// Why a `login_password` is refused. Each names the key, since the error is
/// shown beside the entry and not beside the key.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginPasswordError {
    /// A login with an empty password is not one `sudo` asks. Leave the
    /// key out for a `sudo` that asks nothing.
    #[error(
        "a `login_password` must not be empty: leave the key out for a `sudo` that asks nothing"
    )]
    Empty,

    /// A line break would end the password where it is handed on a line:
    /// a control character, or one of Unicode's two separators, which YAML
    /// reads as line breaks.
    #[error("a `login_password` must hold no control character, as a line break")]
    ControlCharacter,
}

impl LoginPassword {
    /// The password, as the entry writes it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for LoginPassword {
    type Error = LoginPasswordError;

    fn try_from(password: String) -> Result<Self, Self::Error> {
        if password.is_empty() {
            return Err(LoginPasswordError::Empty);
        }
        let breaks_a_line = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
        if password.chars().any(breaks_a_line) {
            return Err(LoginPasswordError::ControlCharacter);
        }
        Ok(Self(password))
    }
}

impl From<LoginPassword> for String {
    fn from(password: LoginPassword) -> Self {
        password.0
    }
}

/// SSH connection details. A machine with them is reached over SSH by
/// `lusid apply`, `lusid preview` and `lusid ssh`, where `--dev` is not
/// given.
///
/// `host` is the SSH-reachable address (DNS or IP) - distinct from
/// [`Machine::hostname`], which is the target's *self-name* (a machine with
/// no `Remote` is refused where it is not this machine's hostname, and it
/// is seeded into VM cloud-init). The two fields play different roles even
/// though they often hold the same string.
///
/// Privilege model is inferred from `user`: when it equals `"root"`, the
/// remote `lusid-apply` runs directly; otherwise it's wrapped in `sudo -n`.
/// The non-root case requires the target to have passwordless sudo for the
/// SSH user, since the guest needs root to read
/// `/etc/ssh/ssh_host_ed25519_key` (the per-target age identity).
///
/// A box whose sshd allows the key one command, its own worker's, is a
/// strict box, and its entry says so with `strict`. Neither sentence
/// above holds of it: `user` is the login alone, and who the worker runs
/// as is the box's to say.
///
/// TODO(cc): the target age identity is hardcoded to
/// `/etc/ssh/ssh_host_ed25519_key` both at the CLI invocation (in
/// `run_remote`) and implicitly in the operator's `[machines]`
/// recipient setup. Targets with only `ssh-rsa` host keys silently won't
/// decrypt. If we ever care about that, add a `host_key: Option<PathBuf>`
/// field here - making it optional from day one avoids a breaking config
/// change later.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
    /// Path to the operator's SSH **private** key, used to authenticate the
    /// SSH session. Tilde-expanded at use site (CLI), not at parse. Defaults
    /// to `~/.ssh/id_ed25519`. Deliberately distinct from the `--identity`
    /// (age) flag elsewhere - these are unrelated identities.
    pub ssh_key: Option<PathBuf>,

    /// Whether the box is strict: its sshd starts the box's own worker
    /// for this key whatever is asked of it, a forced command, so lusid
    /// reaches it by sessions of that command alone, and stages nothing
    /// there. `false` where the entry does not say.
    #[serde(default)]
    pub strict: bool,
}

impl Remote {
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(22)
    }

    pub fn user(&self) -> &str {
        self.user.as_deref().unwrap_or("root")
    }

    pub fn is_root(&self) -> bool {
        self.user() == "root"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_full_form() {
        let r: Remote = toml::from_str(
            r#"
host = "web-a.lan"
port = 2222
user = "mikey"
ssh_key = "/home/mikey/.ssh/custom_key"
"#,
        )
        .unwrap();
        assert_eq!(r.host, "web-a.lan");
        assert_eq!(r.port(), 2222);
        assert_eq!(r.user(), "mikey");
        assert!(!r.is_root());
        assert_eq!(
            r.ssh_key,
            Some(PathBuf::from("/home/mikey/.ssh/custom_key"))
        );
    }

    #[test]
    fn remote_defaults_when_only_host_given() {
        let r: Remote = toml::from_str(r#"host = "web-a.lan""#).unwrap();
        assert_eq!(r.port(), 22);
        assert_eq!(r.user(), "root");
        assert!(r.is_root());
        assert!(r.ssh_key.is_none());
        assert!(!r.strict);
    }

    #[test]
    fn remote_says_its_box_is_strict() {
        let r: Remote = toml::from_str("host = \"web-a.lan\"\nstrict = true\n").unwrap();
        assert!(r.strict);
    }

    #[test]
    fn remote_rejects_unknown_field() {
        let err = toml::from_str::<Remote>(
            r#"host = "web-a.lan"
hsot = "typo"
"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown field"));
    }

    #[test]
    fn machine_with_remote_round_trips() {
        let m: Machine = toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
remote = { host = "web-a.lan", user = "mikey" }
"#,
        )
        .unwrap();
        let remote = m.remote.expect("remote field deserialized");
        assert_eq!(remote.host, "web-a.lan");
        assert_eq!(remote.user(), "mikey");
    }

    #[test]
    fn machine_declares_the_user_a_plan_reads_beside_the_login() {
        let m: Machine = toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
user = { name = "deploy", home = "/srv/deploy", primary_group = "www-data" }
remote = { host = "web-a.lan", user = "mikey" }
"#,
        )
        .unwrap();
        let user = m.user.expect("user field deserialized");
        assert_eq!(user.name, "deploy");
        assert_eq!(user.home, PathBuf::from("/srv/deploy"));
        assert_eq!(user.primary_group.as_deref(), Some("www-data"));
        assert_eq!(m.remote.expect("remote field deserialized").user(), "mikey");
    }

    #[test]
    fn a_declared_user_holds_all_three_fields_and_no_other() {
        let entry = |user: &str| {
            toml::from_str::<Machine>(&format!(
                r#"
hostname = "web-a"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
user = {user}
"#
            ))
        };

        let missing = entry(r#"{ name = "deploy", home = "/srv/deploy" }"#).unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("missing field `primary_group`"),
            "{missing}"
        );
        let unknown = entry(
            r#"{ name = "deploy", home = "/srv/deploy", primary_group = "deploy", shell = "zsh" }"#,
        )
        .unwrap_err();
        assert!(unknown.to_string().contains("unknown field"), "{unknown}");
    }

    /// An entry whose `user` is the inline table `user`, read from text.
    fn entry_with_user(user: &str) -> Result<Machine, toml::de::Error> {
        toml::from_str(&format!(
            r#"
hostname = "web-a"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
user = {user}
"#
        ))
    }

    fn entry_with_home(home: &str) -> Result<Machine, toml::de::Error> {
        entry_with_user(&format!(
            r#"{{ name = "deploy", home = "{home}", primary_group = "deploy" }}"#
        ))
    }

    #[test]
    fn a_declared_user_whose_home_is_relative_is_refused_by_the_key_home() {
        let refused = entry_with_home("srv/deploy").unwrap_err();
        let message = refused.to_string();
        assert!(message.contains("`home`"), "{message}");
        assert!(message.contains("must be absolute"), "{message}");
        assert!(message.contains("srv/deploy"), "{message}");
        // Raised for the machine as a whole, since the rule that holds a
        // user reads the `os` beside it. `lusid.toml` places it at the
        // machine's entry, which `lusid`'s config holds a test of.

        let empty = entry_with_home("").unwrap_err().to_string();
        assert!(empty.contains("`home`"), "{empty}");
    }

    #[test]
    fn a_declared_home_is_spelled_the_one_way_a_target_path_is() {
        for home in [
            "/srv/../deploy",
            "/srv/./deploy",
            "/srv//deploy",
            "//srv",
            "/srv/deploy/",
            "/..",
        ] {
            let refused = entry_with_home(home)
                .expect_err(&format!("{home:?} is taken"))
                .to_string();
            assert!(refused.contains("`home`"), "{home:?}: {refused}");
            assert!(refused.contains(home), "{home:?}: {refused}");
        }
        for home in ["/srv/deploy", "/root", "/"] {
            let machine = entry_with_home(home).unwrap_or_else(|e| panic!("{home:?}: {e}"));
            assert_eq!(machine.user.unwrap().home, PathBuf::from(home));
        }
    }

    #[test]
    fn a_declared_user_with_an_empty_name_or_primary_group_is_refused_by_the_key() {
        let name =
            entry_with_user(r#"{ name = "", home = "/srv/deploy", primary_group = "deploy" }"#)
                .unwrap_err()
                .to_string();
        assert!(name.contains("`name`"), "{name}");
        assert!(!name.contains("`primary_group`"), "{name}");

        let group =
            entry_with_user(r#"{ name = "deploy", home = "/srv/deploy", primary_group = "" }"#)
                .unwrap_err()
                .to_string();
        assert!(group.contains("`primary_group`"), "{group}");
        assert!(!group.contains("`name`"), "{group}");
    }

    /// A Windows entry whose `user` is the inline table `user`, read
    /// from text.
    fn windows_entry_with_user(user: &str) -> Result<Machine, toml::de::Error> {
        toml::from_str(&format!(
            r#"
hostname = "desk"
arch = "x86-64"
os = {{ type = "windows", windows = 11 }}
user = {user}
"#
        ))
    }

    /// The home is held to the case of the system the entry declares, on
    /// whatever system the entry is read.
    #[test]
    fn a_windows_entry_declares_a_user_with_a_home_written_the_windows_way_and_no_primary_group() {
        // As TOML spells a path in a literal string.
        let machine = windows_entry_with_user(r#"{ name = "ada", home = 'C:\Users\ada' }"#)
            .expect("a Windows entry");
        let user = machine.user.expect("its user");
        assert_eq!(user.name, "ada");
        assert_eq!(user.home, PathBuf::from(r"C:\Users\ada"));
        assert_eq!(user.primary_group, None);

        let group = windows_entry_with_user(
            r#"{ name = "ada", home = 'C:\Users\ada', primary_group = "Users" }"#,
        )
        .unwrap_err()
        .to_string();
        assert!(group.contains("takes no `primary_group`"), "{group}");

        // One of each refusal, read from TOML: the rule's own tests are
        // `lusid-system`'s.
        for (home, why) in [
            ("/home/ada", "must start at a drive's root"),
            (r"C:\Users\ada\", "must be spelled one way"),
        ] {
            let refused =
                windows_entry_with_user(&format!("{{ name = \"ada\", home = '{home}' }}"))
                    .expect_err(&format!("{home:?} is taken"))
                    .to_string();
            assert!(refused.contains("`home`"), "{home:?}: {refused}");
            assert!(refused.contains(why), "{home:?}: {refused}");
        }

        // A Linux entry takes no home written the Windows way.
        let refused =
            entry_with_user(r#"{ name = "ada", home = 'C:\Users\ada', primary_group = "ada" }"#)
                .unwrap_err()
                .to_string();
        assert!(refused.contains("must be absolute"), "{refused}");
    }

    /// An entry whose `vm` is the inline table `vm`, read from text.
    fn entry_with_vm(vm: &str) -> Result<Machine, toml::de::Error> {
        toml::from_str(&format!(
            r#"
hostname = "web-a"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
vm = {vm}
"#
        ))
    }

    #[test]
    fn a_vm_s_login_password_is_read_as_written_and_is_none_where_the_key_is_left_out() {
        let password = |vm: &str| {
            let machine = entry_with_vm(vm).unwrap_or_else(|e| panic!("{vm}: {e}"));
            machine.vm.unwrap().login_password
        };

        assert_eq!(password("{ graphics = false }"), None);
        for written in ["rehearsal", "two words: and a colon", "12345", "päss"] {
            let read = password(&format!(r#"{{ login_password = "{written}" }}"#));
            assert_eq!(read.as_ref().map(LoginPassword::as_str), Some(written));
        }
    }

    #[test]
    fn a_login_password_that_is_empty_or_holds_a_control_character_is_refused_by_the_key() {
        let empty = entry_with_vm(r#"{ login_password = "" }"#)
            .unwrap_err()
            .to_string();
        assert!(empty.contains("`login_password`"), "{empty}");
        assert!(empty.contains("must not be empty"), "{empty}");

        // As TOML spells each in a basic string.
        for password in [
            r"one\ntwo",
            r"tab\tbed",
            r"nul\u0000",
            r"line\u2028",
            r"par\u2029",
        ] {
            let refused = entry_with_vm(&format!(r#"{{ login_password = "{password}" }}"#))
                .expect_err(&format!("{password:?} is taken"))
                .to_string();
            assert!(refused.contains("`login_password`"), "{refused}");
            assert!(refused.contains("control character"), "{refused}");
        }
    }

    /// A key of `vm` that is misspelled would else be a VM made as if it
    /// were not written, as one with no password.
    #[test]
    fn a_key_the_vm_table_does_not_name_is_refused() {
        let refused = entry_with_vm(r#"{ login_pasword = "rehearsal" }"#)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("unknown field `login_pasword`"),
            "{refused}"
        );
    }

    #[test]
    fn machine_without_remote_round_trips() {
        let m: Machine = toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
"#,
        )
        .unwrap();
        assert!(m.remote.is_none());
        assert!(m.user.is_none());
    }
}
