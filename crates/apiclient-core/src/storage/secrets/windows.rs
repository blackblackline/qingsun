//! One atomic DPAPI blob per credential. Only ciphertext reaches the filesystem.

use super::{SecretError, SecretStore};
use crate::storage::write_atomically;
use aws_lc_rs::digest::{Context, SHA256};
use std::{fmt::Write, fs, io, path::PathBuf};
use zeroize::Zeroizing;

const MARKER: &[u8] = b"Qingsun secret v1\0";

impl From<io::Error> for SecretError {
    fn from(error: io::Error) -> Self {
        Self::ProtectedFile(error.to_string())
    }
}

impl SecretStore {
    /// Arbitrary variable names never become paths. Supplying the same digest
    /// as DPAPI entropy also binds each file to its service and logical key.
    fn slot(&self, key: &str) -> (PathBuf, [u8; 32]) {
        let mut hash = Context::new(&SHA256);
        hash.update(MARKER);
        hash.update(&(self.service.len() as u64).to_le_bytes());
        hash.update(self.service.as_bytes());
        hash.update(key.as_bytes());
        let mut context = [0; 32];
        context.copy_from_slice(hash.finish().as_ref());
        let mut name = String::with_capacity(70);
        for byte in context {
            write!(&mut name, "{byte:02x}").expect("writing to String");
        }
        name.push_str(".dpapi");
        (self.directory.join(name), context)
    }

    /// Encrypt before creating any temporary file. The old entry remains
    /// available if protection or atomic replacement fails.
    pub fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        let (path, context) = self.slot(key);
        let mut plain = Zeroizing::new(Vec::with_capacity(MARKER.len() + value.len()));
        plain.extend_from_slice(MARKER);
        plain.extend_from_slice(value.as_bytes());
        let ciphertext = apiclient_dpapi::protect(&plain, &context)?;
        write_atomically(&path, &ciphertext)?;
        Ok(())
    }

    /// An unreadable file is distinct from a missing entry. The caller may
    /// explicitly replace it after the user supplies the value again.
    pub fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        let (path, context) = self.slot(key);
        let ciphertext = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let invalid = || SecretError::ProtectedFile("当前账户无法读取此凭据，请重新填写。".into());
        let plain = apiclient_dpapi::unprotect(&ciphertext, &context).map_err(|_| invalid())?;
        let bytes = plain.strip_prefix(MARKER).ok_or_else(invalid)?;
        let value = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        Ok(Some(value.to_owned()))
    }

    /// Delete the one local credential, even if its previous owner differs.
    pub fn delete(&self, key: &str) -> Result<(), SecretError> {
        match fs::remove_file(self.slot(key).0) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
