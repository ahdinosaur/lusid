//! Decrypted secret plaintexts and the bundle that owns them.

use std::collections::HashMap;
use std::sync::Arc;

use secrecy::SecretBox;

use crate::redactor::{Redactor, pattern};

/// Decrypted secret plaintext. Wrapped in [`Arc`] so cloning (e.g. into a
/// redactor) is cheap, and in [`SecretBox<String>`] so `Debug` is redacted
/// and the plaintext is zeroised when the last clone drops.
///
/// `SecretBox<String>` (rather than [`secrecy::SecretString`], a.k.a.
/// `SecretBox<str>`) is used because only the sized form implements
/// `serde::Deserialize`.
pub type Secret = Arc<SecretBox<String>>;

/// A bundle of decrypted secrets, keyed by filename stem (e.g. the file
/// `secrets/api_key.age` becomes `api_key`).
///
/// `Secrets` owns its plaintexts via [`Secret`] (an `Arc<SecretBox<String>>`)
/// so `Debug` is redacted and the plaintext is zeroised when the last clone
/// is dropped. Build a [`Redactor`] from a bundle via [`Secrets::redactor`]
/// before handing the bundle off (e.g. to `Context::set_secrets`); the
/// redactor holds independent `Arc` clones and stays valid after the
/// original bundle is moved.
#[derive(Debug, Default, Clone)]
pub struct Secrets {
    values: HashMap<String, Secret>,
}

impl Secrets {
    pub fn empty() -> Self {
        Self::default()
    }

    /// A bundle of plaintexts a caller holds already, each under its
    /// name.
    pub fn from_values(values: HashMap<String, Secret>) -> Self {
        Self { values }
    }

    pub fn get(&self, name: &str) -> Option<&Secret> {
        self.values.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Secret)> {
        self.values.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Build a [`Redactor`] over every secret, however short. What of a
    /// secret is looked for is its [`pattern`], and a secret whose pattern
    /// is empty is left out: there is nothing of it to find.
    pub fn redactor(&self) -> Redactor {
        let secrets: Vec<Secret> = self
            .values
            .values()
            .filter(|secret| !pattern(secret).is_empty())
            .cloned()
            .collect();
        Redactor::new(secrets)
    }
}
