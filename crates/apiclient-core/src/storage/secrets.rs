//! Credential storage. Windows uses per-workspace DPAPI files. Other platforms
//! retain their native keyring. Errors never contain secret values.

use std::{fmt, path::Path};

#[cfg(windows)]
mod windows;

/// A handle to one service's namespace inside the credential store.
///
/// The service name is stable across launches because it is part of the lookup
/// key; changing it silently orphans every secret written under the old name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretStore {
    service: String,
    #[cfg(windows)]
    directory: std::path::PathBuf,
}

/// Why a credential-store operation failed.
///
/// A missing secret is *not* an error: [`SecretStore::get`] reports it as
/// `Ok(None)`, because "no key configured yet" is the normal first-run state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// The credential store refused or could not perform the operation.
    ///
    /// The message comes from `keyring::Error`'s `Display` impl and describes
    /// the failure kind only — never the stored value.
    Keyring(String),
    #[cfg(windows)]
    ProtectedFile(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keyring(message) => write!(f, "credential store error: {message}"),
            #[cfg(windows)]
            Self::ProtectedFile(message) => write!(f, "凭据文件错误：{message}"),
        }
    }
}

impl std::error::Error for SecretError {}

#[cfg(not(windows))]
impl From<keyring::Error> for SecretError {
    fn from(error: keyring::Error) -> Self {
        Self::Keyring(error.to_string())
    }
}

impl SecretStore {
    /// Windows accepts an explicit workspace only. No search of old credential
    /// entries or fallback to a process-wide default directory is performed.
    pub fn for_workspace(root: &Path, service: impl Into<String>) -> Self {
        #[cfg(not(windows))]
        let _ = root;
        Self {
            service: service.into(),
            #[cfg(windows)]
            directory: root.join("secrets"),
        }
    }

    /// The service name this store writes under.
    pub fn service(&self) -> &str {
        &self.service
    }
}

#[cfg(not(windows))]
impl SecretStore {
    /// Build a store for `service`, the application-wide namespace name.
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    /// Resolve `key` to a credential-store entry.
    fn entry(&self, key: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(&self.service, key).map_err(SecretError::from)
    }

    /// Create or overwrite the secret stored under `key`.
    pub fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.entry(key)?.set_password(value)?;
        Ok(())
    }

    /// Read the secret stored under `key`.
    ///
    /// Returns `Ok(None)` when no credential exists for the pair; every other
    /// failure (locked store, access denied, bad encoding) is an `Err`.
    pub fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        match self.entry(key)?.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(other) => Err(SecretError::from(other)),
        }
    }

    /// Remove the secret stored under `key`.
    ///
    /// Deleting a key that was never set succeeds: the post-condition, "no
    /// credential under this key", already holds. That keeps logout and
    /// reset paths idempotent.
    pub fn delete(&self, key: &str) -> Result<(), SecretError> {
        match self.entry(key)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(other) => Err(SecretError::from(other)),
        }
    }
}
