//! Small FFI boundary for non-interactive DPAPI under the current user.
//! Files and credential identifiers stay in apiclient-core.
#![cfg(windows)]

use std::{io, ptr};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::{Zeroize, Zeroizing};

/// The input and entropy are borrowed only for the duration of the call.
fn input_blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: bytes
            .len()
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidInput)?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

/// Only created for a successful DPAPI call. Its allocation belongs to LocalFree.
struct Output(CRYPT_INTEGER_BLOB);

impl Output {
    fn bytes(&mut self) -> &mut [u8] {
        if self.0.pbData.is_null() || self.0.cbData as usize > isize::MAX as usize {
            return &mut [];
        }
        // SAFETY: DPAPI allocated cbData initialized bytes. This non-cloneable
        // owner has sole access and the borrow ends before LocalFree.
        unsafe { std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize) }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            self.bytes().zeroize();
            // SAFETY: DPAPI returned this allocation and no other code frees it.
            unsafe { LocalFree(self.0.pbData.cast()) };
        }
    }
}

/// Protect nonempty bytes with a context that must also be supplied to unprotect.
pub fn protect(plain: &[u8], context: &[u8]) -> io::Result<Vec<u8>> {
    let data = input_blob(plain)?;
    let entropy = input_blob(context)?;
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: both input slices are live and read-only for this synchronous call.
    // There is no prompt or machine-wide protection flag.
    let ok = unsafe {
        CryptProtectData(
            &data,
            ptr::null(),
            &entropy,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut output = Output(out);
    if output.bytes().is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(output.bytes().to_vec())
}

/// Recover the protected bytes. A wrong user or invalid input is an error.
pub fn unprotect(ciphertext: &[u8], context: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let data = input_blob(ciphertext)?;
    let entropy = input_blob(context)?;
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: same input lifetimes as protect. A null description output
    // explicitly declines a second allocation.
    let ok = unsafe {
        CryptUnprotectData(
            &data,
            ptr::null_mut(),
            &entropy,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut output = Output(out);
    if output.bytes().is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Zeroizing::new(output.bytes().to_vec()))
}
