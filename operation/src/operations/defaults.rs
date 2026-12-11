use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use serde::{Deserialize, Serialize};
use std::{fmt::Display, pin::Pin};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

/// Where the machine's own settings lie: `defaults` takes "a path to an
/// arbitrary plist file, with or without the '.plist' extension" as a
/// domain (defaults(1), "Specifying domains"), and Apple's own pages write
/// a setting of the machine as `sudo defaults write
/// /Library/Preferences/com.apple.loginwindow DisableFDEAutoLogin -bool
/// YES` (`https://support.apple.com/102001`).
pub const MACHINE_PREFERENCES: &str = "/Library/Preferences";

/// One setting of macOS: one key of one domain. It is the user's own, in
/// the defaults of the user the worker runs as, or the machine's where
/// `sudo` is set, read and written under `sudo` in
/// [`MACHINE_PREFERENCES`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub domain: String,
    pub key: String,
    pub sudo: bool,
}

impl Setting {
    /// The domain as `defaults` is told it: its name for the user's
    /// setting, and the path of its file, less `.plist`, for the
    /// machine's. Under `sudo` a bare name would be root's own defaults.
    pub fn domain_word(&self) -> String {
        match self.sudo {
            true => format!("{MACHINE_PREFERENCES}/{}", self.domain),
            false => self.domain.clone(),
        }
    }
}

impl Display for Setting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Setting { domain, key, sudo } = self;
        write!(f, "domain = {domain}, key = {key}")?;
        if *sudo {
            write!(f, ", sudo")?;
        }
        Ok(())
    }
}

/// A floating point number that is one: never NaN, so two are equal or
/// not, as an atom's fields must be.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Real(f64);

impl Eq for Real {}

impl Real {
    /// `number` as a value, unless it is no number or has no end.
    pub fn new(number: f64) -> Option<Self> {
        number.is_finite().then_some(Real(number))
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for Real {
    type Error = &'static str;

    fn try_from(number: f64) -> Result<Self, Self::Error> {
        Real::new(number).ok_or("a float is a number with an end")
    }
}

impl From<Real> for f64 {
    fn from(real: Real) -> Self {
        real.0
    }
}

/// A value of a setting, of one of the plist types this type holds. The
/// type is the one the plan wrote, and `defaults write` is told it with
/// the type's flag (defaults(1), "Specifying value types for preference
/// keys").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultsValue {
    Bool(bool),
    Int(i64),
    Float(Real),
    String(String),
}

impl DefaultsValue {
    /// The type as a plan writes it, in an item's `type`.
    pub fn type_word(&self) -> &'static str {
        match self {
            DefaultsValue::Bool(_) => "bool",
            DefaultsValue::Int(_) => "int",
            DefaultsValue::Float(_) => "float",
            DefaultsValue::String(_) => "string",
        }
    }

    /// The type's flag and the value, as `defaults write` takes them. A
    /// boolean is one of the words the manual names: "Value must be TRUE,
    /// FALSE, YES, or NO."
    fn write_words(&self) -> [String; 2] {
        match self {
            DefaultsValue::Bool(true) => ["-bool".into(), "TRUE".into()],
            DefaultsValue::Bool(false) => ["-bool".into(), "FALSE".into()],
            DefaultsValue::Int(number) => ["-int".into(), number.to_string()],
            DefaultsValue::Float(number) => ["-float".into(), number.get().to_string()],
            DefaultsValue::String(text) => ["-string".into(), text.clone()],
        }
    }
}

impl Display for DefaultsValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let word = self.type_word();
        match self {
            DefaultsValue::Bool(value) => write!(f, "{word} {value}"),
            DefaultsValue::Int(value) => write!(f, "{word} {value}"),
            DefaultsValue::Float(value) => write!(f, "{word} {}", value.get()),
            DefaultsValue::String(value) => write!(f, "{word} {value:?}"),
        }
    }
}

/// A `defaults` with `verb` over `setting`, as the probe and each
/// operation start it: the verb, the domain, the key. It is not yet under
/// `sudo`: a caller wraps it where the setting is the machine's.
pub fn defaults(verb: &str, setting: &Setting) -> Command {
    let mut cmd = Command::new("defaults");
    cmd.arg(verb).arg(setting.domain_word()).arg(&setting.key);
    cmd
}

/// Operations against macOS's `defaults`, each over one key of one
/// domain. Neither restarts a program: one that is running may not see a
/// new value until it starts again (defaults(1), "Note").
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DefaultsOperation {
    /// Write `value` as the key's value, of the value's own type.
    Write {
        setting: Setting,
        value: DefaultsValue,
    },

    /// Delete the key, and nothing else of its domain.
    Delete { setting: Setting },
}

impl DefaultsOperation {
    fn setting(&self) -> &Setting {
        let (DefaultsOperation::Write { setting, .. } | DefaultsOperation::Delete { setting }) =
            self;
        setting
    }

    /// Whether the operation starts `sudo`: where its setting is the
    /// machine's.
    pub fn under_sudo(&self) -> bool {
        self.setting().sudo
    }

    /// The command the operation runs, under `sudo` where the setting is
    /// the machine's.
    pub fn command(&self) -> Command {
        let cmd = match self {
            DefaultsOperation::Write { setting, value } => {
                let mut cmd = defaults("write", setting);
                cmd.args(value.write_words());
                cmd
            }
            DefaultsOperation::Delete { setting } => defaults("delete", setting),
        };
        match self.under_sudo() {
            true => cmd.sudo(),
            false => cmd,
        }
    }
}

impl Display for DefaultsOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefaultsOperation::Write { setting, value } => {
                write!(f, "Defaults::Write({setting}, value = {value})")
            }
            DefaultsOperation::Delete { setting } => write!(f, "Defaults::Delete({setting})"),
        }
    }
}

#[derive(Error, Debug)]
pub enum DefaultsApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),
}

#[derive(Debug, Clone)]
pub struct Defaults;

#[async_trait]
impl OperationType for Defaults {
    type Operation = DefaultsOperation;

    /// `defaults` asks the preferences daemon of a booted Mac.
    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// Each operation is one key's, so there is nothing to merge.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = DefaultsApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[defaults] {operation}");
        spawn_checked(operation.command()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(domain: &str, key: &str, sudo: bool) -> Setting {
        Setting {
            domain: domain.to_owned(),
            key: key.to_owned(),
            sudo,
        }
    }

    fn real(number: f64) -> DefaultsValue {
        DefaultsValue::Float(Real::new(number).expect("a number"))
    }

    /// A write names the value's type by its flag, and a delete names the
    /// key alone. The user's setting is named by its domain.
    #[test]
    fn each_defaults_operation_s_command_names_the_domain_the_key_and_the_value_s_type() {
        let dock = |key: &str| setting("com.apple.dock", key, false);
        let write = |key: &str, value| {
            let setting = dock(key);
            DefaultsOperation::Write { setting, value }
                .command()
                .to_string()
        };
        assert_eq!(
            write("autohide", DefaultsValue::Bool(true)),
            "defaults write com.apple.dock autohide -bool TRUE"
        );
        assert_eq!(
            write("autohide", DefaultsValue::Bool(false)),
            "defaults write com.apple.dock autohide -bool FALSE"
        );
        assert_eq!(
            write("tilesize", DefaultsValue::Int(-36)),
            "defaults write com.apple.dock tilesize -int -36"
        );
        assert_eq!(
            write("autohide-time-modifier", real(0.5)),
            "defaults write com.apple.dock autohide-time-modifier -float 0.5"
        );
        assert_eq!(
            write("autohide-delay", real(2.0)),
            "defaults write com.apple.dock autohide-delay -float 2"
        );
        assert_eq!(
            write("orientation", DefaultsValue::String("left".into())),
            "defaults write com.apple.dock orientation -string left"
        );
        let delete = DefaultsOperation::Delete {
            setting: dock("orientation"),
        };
        assert_eq!(
            delete.command().to_string(),
            "defaults delete com.apple.dock orientation"
        );
    }

    /// A user's setting starts no `sudo`. The machine's is written under
    /// it, at the path of its domain's file under `/Library/Preferences`.
    #[test]
    fn a_user_s_setting_is_written_with_no_sudo_and_the_machine_s_under_sudo_at_its_file_s_path() {
        let user = setting("com.apple.loginwindow", "DisableFDEAutoLogin", false);
        let machine = setting("com.apple.loginwindow", "DisableFDEAutoLogin", true);
        assert_eq!(user.domain_word(), "com.apple.loginwindow");
        assert_eq!(
            machine.domain_word(),
            "/Library/Preferences/com.apple.loginwindow"
        );
        for (setting, sudo) in [(user, false), (machine, true)] {
            let write = DefaultsOperation::Write {
                setting: setting.clone(),
                value: DefaultsValue::Bool(true),
            };
            let delete = DefaultsOperation::Delete { setting };
            for operation in [write, delete] {
                assert_eq!(operation.under_sudo(), sudo, "{operation}");
                let command = operation.command().to_string();
                assert_eq!(command.starts_with("sudo "), sudo, "{command}");
                let named = command.contains(" /Library/Preferences/com.apple.loginwindow ");
                assert_eq!(named, sudo, "{command}");
            }
        }
    }

    #[test]
    fn a_float_is_a_number_with_an_end() {
        assert!(Real::new(0.5).is_some());
        assert!(Real::new(f64::NAN).is_none());
        assert!(Real::new(f64::INFINITY).is_none());
        let read: Result<Real, _> = serde_json::from_str("0.5");
        assert_eq!(read.expect("a float").get(), 0.5);
    }
}
