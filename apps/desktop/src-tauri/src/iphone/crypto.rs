// SPDX-License-Identifier: GPL-3.0-only
//! Local cryptography for iOS encrypted backups (Keybag PBKDF2, RFC 3394 AES Key Unwrap, AES-256-CBC)
//! and streaming SHA-256 verification. Uses `ring` + macOS system `CommonCrypto` with zero extra crates.

use crate::AppError;
use ring::pbkdf2;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Cursor, Read},
    num::NonZeroU32,
    ops::Deref,
    path::Path,
    sync::atomic::{Ordering, compiler_fence},
};

const MAX_PBKDF2_DPIC: u32 = 50_000_000;
const MAX_PBKDF2_ITER: u32 = 10_000_000;

fn zeroize_bytes(bytes: &mut [u8]) {
    for b in bytes {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// 32-byte symmetric key material that is securely zeroized in memory on drop.
pub struct ZeroizingKey([u8; 32]);

impl ZeroizingKey {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Deref for ZeroizingKey {
    type Target = [u8; 32];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for ZeroizingKey {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

/// One candidate `WPKY` record inside an Apple Backup Keybag class-key block.
#[derive(Debug, Clone)]
pub struct WrappedClassKeyCandidate {
    pub ktyp: Option<u32>,
    pub wrap: Option<u32>,
    pub wpky: Vec<u8>,
}

/// Parsed Apple iOS Backup Keybag (TLV records from `Manifest.plist` -> `BackupKeyBag`).
#[derive(Debug, Clone)]
pub struct BackupKeybag {
    pub version: u32,
    pub salt: Vec<u8>,
    pub iterations: u32,
    pub double_protection_salt: Option<Vec<u8>>,
    pub double_protection_iterations: Option<u32>,
    /// Protection class (1..=11) -> candidate wrapped keys (preserving symmetric `KTYP=0` entries
    /// even when an asymmetric `KTYP=1` entry for the same `CLAS` appears later in the Keybag).
    pub wrapped_class_keys: HashMap<u32, Vec<WrappedClassKeyCandidate>>,
    /// Unlocked 32-byte class keys after [`BackupKeybag::unlock`]. Zeroized on drop.
    pub class_keys: HashMap<u32, [u8; 32]>,
}

impl Drop for BackupKeybag {
    fn drop(&mut self) {
        for key in self.class_keys.values_mut() {
            zeroize_bytes(key);
        }
        self.class_keys.clear();
    }
}

impl BackupKeybag {
    /// Parse binary Apple Keybag TLV stream (`4-byte ASCII tag` + `4-byte big-endian length` + `value`).
    pub fn parse(bytes: &[u8]) -> Result<Self, AppError> {
        let mut cursor = 0usize;
        let mut version = 0u32;
        let mut salt = Vec::new();
        let mut iterations = 0u32;
        let mut dpsl = None;
        let mut dpic = None;
        let mut wrapped_class_keys: HashMap<u32, Vec<WrappedClassKeyCandidate>> = HashMap::new();
        let mut seen_header_uuid = false;
        let mut current_class: Option<u32> = None;
        let mut current_ktyp: Option<u32> = None;
        let mut current_wrap: Option<u32> = None;

        while cursor + 8 <= bytes.len() {
            let tag = &bytes[cursor..cursor + 4];
            let len = u32::from_be_bytes([
                bytes[cursor + 4],
                bytes[cursor + 5],
                bytes[cursor + 6],
                bytes[cursor + 7],
            ]) as usize;
            cursor += 8;
            if cursor.checked_add(len).is_none_or(|end| end > bytes.len()) {
                return Err(AppError::new("E_INVALID_ARG", "keybag_truncated"));
            }
            let val = &bytes[cursor..cursor + len];
            cursor += len;

            match tag {
                b"VERS" if len == 4 => {
                    version = u32::from_be_bytes([val[0], val[1], val[2], val[3]])
                }
                b"SALT" => salt = val.to_vec(),
                b"ITER" if len == 4 => {
                    iterations = u32::from_be_bytes([val[0], val[1], val[2], val[3]])
                }
                b"DPSL" => dpsl = Some(val.to_vec()),
                b"DPIC" if len == 4 => {
                    dpic = Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]))
                }
                b"UUID" => {
                    if seen_header_uuid {
                        // Each class-key block starts with a fresh UUID; reset block-local metadata.
                        current_class = None;
                        current_ktyp = None;
                        current_wrap = None;
                    } else {
                        seen_header_uuid = true;
                    }
                }
                b"CLAS" if len == 4 => {
                    current_class = Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]));
                }
                b"KTYP" if len == 4 => {
                    current_ktyp = Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]));
                }
                b"WRAP" if len == 4 => {
                    current_wrap = Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]));
                }
                b"WPKY" => {
                    if let Some(cls) = current_class {
                        wrapped_class_keys
                            .entry(cls)
                            .or_default()
                            .push(WrappedClassKeyCandidate {
                                ktyp: current_ktyp,
                                wrap: current_wrap,
                                wpky: val.to_vec(),
                            });
                    }
                }
                _ => {}
            }
        }

        if salt.is_empty() || iterations == 0 {
            return Err(AppError::new("E_INVALID_ARG", "keybag_missing_kdf"));
        }
        if iterations > MAX_PBKDF2_ITER {
            return Err(AppError::new("E_INVALID_ARG", "keybag_iterations_exceeded"));
        }
        if let Some(d) = dpic
            && (d == 0 || d > MAX_PBKDF2_DPIC)
        {
            return Err(AppError::new("E_INVALID_ARG", "keybag_dpic_exceeded"));
        }

        Ok(Self {
            version,
            salt,
            iterations,
            double_protection_salt: dpsl,
            double_protection_iterations: dpic,
            wrapped_class_keys,
            class_keys: HashMap::new(),
        })
    }

    /// Derive the passcode KEK using iOS 10.2+ double protection (PBKDF2-SHA256 -> PBKDF2-SHA1)
    /// and unwrap all class keys via RFC 3394 AES-256 Key Unwrap, zeroizing derived secrets.
    pub fn unlock(&mut self, passcode: &str) -> Result<(), AppError> {
        if self.iterations == 0 || self.iterations > MAX_PBKDF2_ITER {
            return Err(AppError::new("E_INVALID_ARG", "keybag_iterations_exceeded"));
        }
        if let Some(d) = self.double_protection_iterations
            && (d == 0 || d > MAX_PBKDF2_DPIC)
        {
            return Err(AppError::new("E_INVALID_ARG", "keybag_dpic_exceeded"));
        }

        let mut pass_key = passcode.as_bytes().to_vec();
        if let (Some(dpsl), Some(dpic)) = (
            &self.double_protection_salt,
            self.double_protection_iterations,
        ) && let Some(iters) = NonZeroU32::new(dpic)
        {
            let mut out = [0u8; 32];
            pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, iters, dpsl, &pass_key, &mut out);
            zeroize_bytes(&mut pass_key);
            pass_key = out.to_vec();
            zeroize_bytes(&mut out);
        }
        let iters = NonZeroU32::new(self.iterations)
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "keybag_zero_iterations"))?;
        let mut kek = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA1,
            iters,
            &self.salt,
            &pass_key,
            &mut kek,
        );
        zeroize_bytes(&mut pass_key);

        let mut unlocked = HashMap::new();
        for (&cls, candidates) in &self.wrapped_class_keys {
            // Prefer symmetric (`KTYP == 0` or unspecified) 40-byte wrapped keys, then fall back to
            // any other 40-byte candidate if present.
            let ordered = candidates
                .iter()
                .filter(|c| c.ktyp.unwrap_or(0) == 0 && c.wpky.len() == 40)
                .chain(
                    candidates
                        .iter()
                        .filter(|c| c.ktyp.unwrap_or(0) != 0 && c.wpky.len() == 40),
                );
            for cand in ordered {
                if let Ok(mut raw) = aes256_key_unwrap(&kek, &cand.wpky) {
                    if raw.len() == 32 {
                        let mut key = [0u8; 32];
                        key.copy_from_slice(&raw);
                        zeroize_bytes(&mut raw);
                        unlocked.insert(cls, key);
                        break;
                    }
                    zeroize_bytes(&mut raw);
                }
            }
        }
        zeroize_bytes(&mut kek);

        if unlocked.is_empty() {
            return Err(AppError::new(
                "E_IPHONE_BACKUP_PASSWORD",
                "backup_password_invalid",
            ));
        }
        for old in self.class_keys.values_mut() {
            zeroize_bytes(old);
        }
        self.class_keys = unlocked;
        Ok(())
    }

    /// Unwrap an individual file's 40-byte encryption key using its protection class key.
    /// Zeroizes intermediate heap buffers immediately and returns a [`ZeroizingKey`] cleared on drop.
    pub fn unwrap_file_key(
        &self,
        protection_class: u32,
        wrapped_key: &[u8],
    ) -> Result<ZeroizingKey, AppError> {
        let class_key = self
            .class_keys
            .get(&protection_class)
            .ok_or_else(|| AppError::new("E_IPHONE_BACKUP_PASSWORD", "class_key_locked"))?;
        let mut raw = aes256_key_unwrap(class_key, wrapped_key)?;
        if raw.len() != 32 {
            zeroize_bytes(&mut raw);
            return Err(AppError::new("E_INVALID_ARG", "unwrapped_file_key_length"));
        }
        let mut key = ZeroizingKey([0u8; 32]);
        key.0.copy_from_slice(&raw);
        zeroize_bytes(&mut raw);
        Ok(key)
    }
}

/// Compute lowercase hexadecimal SHA-256 of an on-disk file without loading it all into RAM.
pub fn sha256_file(path: &Path) -> Result<String, AppError> {
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_lower(&hasher.finalize())
}

/// Compute raw 20-byte SHA-1 of an on-disk file without loading it all into RAM (for Apple `MBFile.Digest`).
pub fn sha1_file(path: &Path) -> Result<Vec<u8>, AppError> {
    let file = File::open(path)?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_vec())
}

pub fn sha1_bytes(data: &[u8]) -> Vec<u8> {
    let mut hasher = Sha1::new();
    hasher.update(data);
    hasher.finalize().to_vec()
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Check whether a 16-byte decrypted AES-CBC final block carries valid PKCS#7 padding (`1..=16`).
fn valid_pkcs7_pad_len(last_block: &[u8; 16]) -> Option<usize> {
    let pad = last_block[15] as usize;
    if !(1..=16).contains(&pad) {
        return None;
    }
    if last_block[16 - pad..].iter().all(|&b| b as usize == pad) {
        Some(pad)
    } else {
        None
    }
}

/// Decide how many plaintext bytes (`0..=16`) to emit from the final decrypted 16-byte block.
/// Strictly rejects truncated or extra-block tampered payloads instead of silently truncating.
fn resolve_final_block_keep_len(
    last_block: &[u8; 16],
    total_in: u64,
    expected_plain_len: Option<u64>,
) -> Result<usize, AppError> {
    if total_in < 16 || !total_in.is_multiple_of(16) {
        return Err(AppError::new(
            "E_INVALID_ARG",
            "aes256_cbc_not_block_aligned",
        ));
    }
    let pkcs7_pad = valid_pkcs7_pad_len(last_block);
    match expected_plain_len {
        None => {
            let pad = pkcs7_pad
                .ok_or_else(|| AppError::new("E_INVALID_ARG", "aes256_cbc_invalid_padding"))?;
            Ok(16 - pad)
        }
        Some(exp) => {
            if let Some(pad) = pkcs7_pad {
                let unpadded_total = total_in - pad as u64;
                if unpadded_total == exp || exp == total_in {
                    return Ok(16 - pad);
                }
            }
            // Legacy non-PKCS#7 (e.g. zero-padded) final block where `exp` falls strictly inside
            // the final 16-byte block (`total_in - 16 < exp < total_in`).
            if exp < total_in && (total_in - exp) < 16 {
                let trim = (total_in - exp) as usize;
                return Ok(16 - trim);
            }
            Err(AppError::new(
                "E_INVALID_ARG",
                "backup_payload_length_mismatch",
            ))
        }
    }
}

/// RFC 3394 AES-256 Key Wrap / Unwrap and AES-256-CBC (zero IV as used by Apple iOS Backup).
/// On macOS we bind directly to Apple's system `libSystem` CommonCrypto (zero third-party crate bloat).
#[cfg(target_os = "macos")]
mod cc {
    use super::{resolve_final_block_keep_len, zeroize_bytes};
    use crate::AppError;
    use std::ffi::c_void;

    const K_CC_ENCRYPT: u32 = 0;
    const K_CC_DECRYPT: u32 = 1;
    const K_CC_ALGORITHM_AES: u32 = 0;
    const K_CC_OPTION_PKCS7_PADDING: u32 = 1;
    const K_CC_WRAP_RFC3394: u32 = 1;
    const K_CC_SUCCESS: i32 = 0;
    static RFC3394_IV: [u8; 8] = [0xA6; 8];

    unsafe extern "C" {
        fn CCCrypt(
            op: u32,
            alg: u32,
            options: u32,
            key: *const c_void,
            key_length: usize,
            iv: *const c_void,
            data_in: *const c_void,
            data_in_length: usize,
            data_out: *mut c_void,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;

        fn CCSymmetricKeyWrap(
            algorithm: u32,
            iv: *const u8,
            iv_len: usize,
            kek: *const u8,
            kek_len: usize,
            raw_key: *const u8,
            raw_key_len: usize,
            wrapped_key: *mut u8,
            wrapped_key_len: *mut usize,
        ) -> i32;

        fn CCSymmetricKeyUnwrap(
            algorithm: u32,
            iv: *const u8,
            iv_len: usize,
            kek: *const u8,
            kek_len: usize,
            wrapped_key: *const u8,
            wrapped_key_len: usize,
            raw_key: *mut u8,
            raw_key_len: *mut usize,
        ) -> i32;

        fn CCCryptorCreate(
            op: u32,
            alg: u32,
            options: u32,
            key: *const c_void,
            key_length: usize,
            iv: *const c_void,
            cryptor_ref: *mut *mut c_void,
        ) -> i32;

        fn CCCryptorUpdate(
            cryptor_ref: *mut c_void,
            data_in: *const c_void,
            data_in_length: usize,
            data_out: *mut c_void,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;

        fn CCCryptorFinal(
            cryptor_ref: *mut c_void,
            data_out: *mut c_void,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;

        fn CCCryptorRelease(cryptor_ref: *mut c_void) -> i32;
    }

    struct CryptorGuard(*mut c_void);

    impl Drop for CryptorGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = CCCryptorRelease(self.0);
                }
            }
        }
    }

    pub fn aes256_key_wrap(kek: &[u8; 32], raw: &[u8]) -> Result<Vec<u8>, AppError> {
        let mut out_len = raw.len() + 8;
        let mut out = vec![0u8; out_len];
        let status = unsafe {
            CCSymmetricKeyWrap(
                K_CC_WRAP_RFC3394,
                RFC3394_IV.as_ptr(),
                RFC3394_IV.len(),
                kek.as_ptr(),
                kek.len(),
                raw.as_ptr(),
                raw.len(),
                out.as_mut_ptr(),
                &mut out_len,
            )
        };
        if status != K_CC_SUCCESS {
            return Err(AppError::new("E_UNKNOWN", "aes_key_wrap_failed"));
        }
        out.truncate(out_len);
        Ok(out)
    }

    pub fn aes256_key_unwrap(kek: &[u8; 32], wrapped: &[u8]) -> Result<Vec<u8>, AppError> {
        if wrapped.len() < 16 || !wrapped.len().is_multiple_of(8) {
            return Err(AppError::new("E_INVALID_ARG", "wrapped_key_length"));
        }
        let mut out_len = wrapped.len() - 8;
        let mut out = vec![0u8; out_len];
        let status = unsafe {
            CCSymmetricKeyUnwrap(
                K_CC_WRAP_RFC3394,
                RFC3394_IV.as_ptr(),
                RFC3394_IV.len(),
                kek.as_ptr(),
                kek.len(),
                wrapped.as_ptr(),
                wrapped.len(),
                out.as_mut_ptr(),
                &mut out_len,
            )
        };
        if status != K_CC_SUCCESS {
            return Err(AppError::new(
                "E_IPHONE_BACKUP_PASSWORD",
                "aes_key_unwrap_failed",
            ));
        }
        out.truncate(out_len);
        Ok(out)
    }

    pub fn aes256_cbc_crypt(
        encrypt: bool,
        key: &[u8; 32],
        iv: &[u8; 16],
        input: &[u8],
        pkcs7_padding: bool,
    ) -> Result<Vec<u8>, AppError> {
        let mut out = vec![0u8; input.len() + 16];
        let mut moved = 0usize;
        let opts = if pkcs7_padding {
            K_CC_OPTION_PKCS7_PADDING
        } else {
            0
        };
        let status = unsafe {
            CCCrypt(
                if encrypt { K_CC_ENCRYPT } else { K_CC_DECRYPT },
                K_CC_ALGORITHM_AES,
                opts,
                key.as_ptr().cast(),
                key.len(),
                iv.as_ptr().cast(),
                input.as_ptr().cast(),
                input.len(),
                out.as_mut_ptr().cast(),
                out.len(),
                &mut moved,
            )
        };
        if status != K_CC_SUCCESS {
            return Err(AppError::new("E_INVALID_ARG", "aes256_cbc_failed"));
        }
        out.truncate(moved);
        Ok(out)
    }

    /// Stream-decrypt an AES-256-CBC backup file using bounded 64 KiB buffers (constant memory even
    /// for multi-GB videos). Runs raw AES-256-CBC (`options = 0`) and holds only the final 16-byte
    /// block in memory to validate PKCS#7 (both plaintext-size and ciphertext-size `MBFile.Size`)
    /// or legacy non-PKCS#7 tail padding without ever silently truncating extra blocks.
    pub fn aes256_cbc_decrypt_stream<R: std::io::Read, W: std::io::Write>(
        key: &[u8; 32],
        iv: &[u8; 16],
        reader: &mut R,
        writer: &mut W,
        expected_plain_len: Option<u64>,
    ) -> Result<u64, AppError> {
        let mut raw_ref: *mut c_void = std::ptr::null_mut();
        let st = unsafe {
            CCCryptorCreate(
                K_CC_DECRYPT,
                K_CC_ALGORITHM_AES,
                0,
                key.as_ptr().cast(),
                key.len(),
                iv.as_ptr().cast(),
                &mut raw_ref,
            )
        };
        if st != K_CC_SUCCESS || raw_ref.is_null() {
            return Err(AppError::new("E_INVALID_ARG", "aes256_cbc_init_failed"));
        }
        let guard = CryptorGuard(raw_ref);

        let mut in_buf = vec![0u8; 64 * 1024];
        let mut out_buf = vec![0u8; 64 * 1024 + 32];
        let mut held_block: Option<[u8; 16]> = None;
        let mut total_in = 0u64;
        let mut total_written = 0u64;

        let res = (|| -> Result<u64, AppError> {
            loop {
                let n = reader.read(&mut in_buf)?;
                if n == 0 {
                    break;
                }
                total_in = total_in.saturating_add(n as u64);
                let mut moved = 0usize;
                let status = unsafe {
                    CCCryptorUpdate(
                        guard.0,
                        in_buf.as_ptr().cast(),
                        n,
                        out_buf.as_mut_ptr().cast(),
                        out_buf.len(),
                        &mut moved,
                    )
                };
                if status != K_CC_SUCCESS {
                    return Err(AppError::new("E_INVALID_ARG", "aes256_cbc_failed"));
                }
                if moved > 0 {
                    if !moved.is_multiple_of(16) {
                        return Err(AppError::new("E_INVALID_ARG", "aes256_cbc_block_align"));
                    }
                    if let Some(prev) = held_block.take() {
                        writer.write_all(&prev)?;
                        total_written = total_written.saturating_add(16);
                    }
                    if moved > 16 {
                        writer.write_all(&out_buf[..moved - 16])?;
                        total_written = total_written.saturating_add((moved - 16) as u64);
                    }
                    let mut tail = [0u8; 16];
                    tail.copy_from_slice(&out_buf[moved - 16..moved]);
                    held_block = Some(tail);
                }
            }

            if expected_plain_len == Some(0) && total_in == 0 {
                return Ok(0);
            }
            if total_in == 0 {
                return Err(AppError::new("E_INVALID_ARG", "backup_payload_truncated"));
            }
            if !total_in.is_multiple_of(16) {
                return Err(AppError::new(
                    "E_INVALID_ARG",
                    "aes256_cbc_not_block_aligned",
                ));
            }

            let mut final_moved = 0usize;
            let final_status = unsafe {
                CCCryptorFinal(
                    guard.0,
                    out_buf.as_mut_ptr().cast(),
                    out_buf.len(),
                    &mut final_moved,
                )
            };
            if final_status != K_CC_SUCCESS {
                return Err(AppError::new("E_INVALID_ARG", "aes256_cbc_failed"));
            }
            if final_moved > 0 {
                if !final_moved.is_multiple_of(16) {
                    return Err(AppError::new("E_INVALID_ARG", "aes256_cbc_block_align"));
                }
                if let Some(prev) = held_block.take() {
                    writer.write_all(&prev)?;
                    total_written = total_written.saturating_add(16);
                }
                if final_moved > 16 {
                    writer.write_all(&out_buf[..final_moved - 16])?;
                    total_written = total_written.saturating_add((final_moved - 16) as u64);
                }
                let mut tail = [0u8; 16];
                tail.copy_from_slice(&out_buf[final_moved - 16..final_moved]);
                held_block = Some(tail);
            }

            let last_block = held_block
                .as_ref()
                .ok_or_else(|| AppError::new("E_INVALID_ARG", "backup_payload_truncated"))?;
            let keep = resolve_final_block_keep_len(last_block, total_in, expected_plain_len)?;
            if keep > 0 {
                writer.write_all(&last_block[..keep])?;
                total_written = total_written.saturating_add(keep as u64);
            }
            Ok(total_written)
        })();

        zeroize_bytes(&mut out_buf);
        if let Some(mut tail) = held_block {
            zeroize_bytes(&mut tail);
        }
        res
    }
}

#[cfg(target_os = "macos")]
pub use cc::{aes256_cbc_crypt, aes256_cbc_decrypt_stream, aes256_key_unwrap, aes256_key_wrap};

#[cfg(not(target_os = "macos"))]
pub fn aes256_cbc_decrypt_stream<R: std::io::Read, W: std::io::Write>(
    _key: &[u8; 32],
    _iv: &[u8; 16],
    _reader: &mut R,
    _writer: &mut W,
    _expected_plain_len: Option<u64>,
) -> Result<u64, AppError> {
    Err(AppError::new("E_UNSUPPORTED", "macos_only_commoncrypto"))
}

#[cfg(not(target_os = "macos"))]
pub fn aes256_key_wrap(_kek: &[u8; 32], _raw: &[u8]) -> Result<Vec<u8>, AppError> {
    Err(AppError::new("E_UNSUPPORTED", "macos_only_commoncrypto"))
}

#[cfg(not(target_os = "macos"))]
pub fn aes256_key_unwrap(_kek: &[u8; 32], _wrapped: &[u8]) -> Result<Vec<u8>, AppError> {
    Err(AppError::new("E_UNSUPPORTED", "macos_only_commoncrypto"))
}

#[cfg(not(target_os = "macos"))]
pub fn aes256_cbc_crypt(
    _encrypt: bool,
    _key: &[u8; 32],
    _iv: &[u8; 16],
    _input: &[u8],
    _pkcs7_padding: bool,
) -> Result<Vec<u8>, AppError> {
    Err(AppError::new("E_UNSUPPORTED", "macos_only_commoncrypto"))
}

/// Stream-decrypt an Apple iOS backup file (zero IV, AES-256-CBC, bounded 64 KiB memory).
pub fn decrypt_backup_stream<R: std::io::Read, W: std::io::Write>(
    key: &[u8; 32],
    reader: &mut R,
    writer: &mut W,
    expected_plain_len: Option<u64>,
) -> Result<u64, AppError> {
    let iv = [0u8; 16];
    aes256_cbc_decrypt_stream(key, &iv, reader, writer, expected_plain_len)
}

/// Decrypt an Apple iOS backup file payload (zero IV, AES-256-CBC).
/// Delegates directly to [`decrypt_backup_stream`] so in-memory and streaming decryption enforce
/// identical PKCS#7, legacy tail-padding, and length-mismatch checks (never silently truncating).
pub fn decrypt_backup_payload(
    key: &[u8; 32],
    ciphertext: &[u8],
    expected_plain_len: Option<usize>,
) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::with_capacity(ciphertext.len());
    decrypt_backup_stream(
        key,
        &mut Cursor::new(ciphertext),
        &mut out,
        expected_plain_len.map(|n| n as u64),
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn keybag_double_protection_unlock_and_file_decrypt_roundtrip() {
        let passcode = "opennavo-backup-pass";
        let dpsl = b"0123456789abcdef0123";
        let dpic = 1000u32;
        let salt = b"fedcba98765432109876";
        let iter = 1000u32;

        // Replicate Apple iOS 10.2+ double KDF to build a real test Keybag.
        let mut step1 = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            NonZeroU32::new(dpic).unwrap(),
            dpsl,
            passcode.as_bytes(),
            &mut step1,
        );
        let mut kek = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA1,
            NonZeroU32::new(iter).unwrap(),
            salt,
            &step1,
            &mut kek,
        );

        let class3_key = [0x42u8; 32];
        let wrapped_class3 = aes256_key_wrap(&kek, &class3_key).unwrap();

        let mut tlv = Vec::new();
        let push_tlv = |buf: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]| {
            buf.extend_from_slice(tag);
            buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
            buf.extend_from_slice(data);
        };
        push_tlv(&mut tlv, b"VERS", &3u32.to_be_bytes());
        push_tlv(&mut tlv, b"SALT", salt);
        push_tlv(&mut tlv, b"ITER", &iter.to_be_bytes());
        push_tlv(&mut tlv, b"DPSL", dpsl);
        push_tlv(&mut tlv, b"DPIC", &dpic.to_be_bytes());
        push_tlv(&mut tlv, b"UUID", &[1u8; 16]);
        push_tlv(&mut tlv, b"CLAS", &3u32.to_be_bytes());
        push_tlv(&mut tlv, b"KTYP", &0u32.to_be_bytes());
        push_tlv(&mut tlv, b"WPKY", &wrapped_class3);
        // Simulate real iOS Keybag: a second `KTYP=1` (asymmetric) entry for the SAME `CLAS=3`
        // appears afterwards and MUST NOT overwrite the symmetric `KTYP=0` wrapped class key!
        push_tlv(&mut tlv, b"UUID", &[2u8; 16]);
        push_tlv(&mut tlv, b"CLAS", &3u32.to_be_bytes());
        push_tlv(&mut tlv, b"KTYP", &1u32.to_be_bytes());
        push_tlv(&mut tlv, b"WPKY", &[0xAAu8; 40]);

        let mut kb = BackupKeybag::parse(&tlv).unwrap();
        assert!(kb.unlock("wrong-passcode").is_err());
        kb.unlock(passcode).unwrap();

        let file_key = [0x77u8; 32];
        let wrapped_file_key = aes256_key_wrap(&class3_key, &file_key).unwrap();
        let unwrapped = kb.unwrap_file_key(3, &wrapped_file_key).unwrap();
        assert_eq!(unwrapped.as_bytes(), &file_key);

        let message = b"SQLite format 3\0opennavo-manifest-test"; // 38 bytes -> 48-byte ciphertext
        let ciphertext = aes256_cbc_crypt(true, &file_key, &[0u8; 16], message, true).unwrap();
        assert_eq!(ciphertext.len(), 48);
        assert_eq!(
            decrypt_backup_payload(&unwrapped, &ciphertext, None).unwrap(),
            message
        );
        // `MBFile.Size` = plaintext length (38) -> strips PKCS#7 padding cleanly.
        assert_eq!(
            decrypt_backup_payload(&unwrapped, &ciphertext, Some(message.len())).unwrap(),
            message
        );
        // `MBFile.Size` = ciphertext length (48) -> MUST STILL strip PKCS#7 padding cleanly!
        assert_eq!(
            decrypt_backup_payload(&unwrapped, &ciphertext, Some(ciphertext.len())).unwrap(),
            message
        );
        // Same for streaming decryption (`decrypt_backup_stream`)!
        let mut streamed_plain = Vec::new();
        let n_plain = decrypt_backup_stream(
            &unwrapped,
            &mut std::io::Cursor::new(&ciphertext),
            &mut streamed_plain,
            Some(message.len() as u64),
        )
        .unwrap();
        assert_eq!(n_plain, message.len() as u64);
        assert_eq!(streamed_plain, message);

        let mut streamed_cipher_sz = Vec::new();
        let n_cipher = decrypt_backup_stream(
            &unwrapped,
            &mut std::io::Cursor::new(&ciphertext),
            &mut streamed_cipher_sz,
            Some(ciphertext.len() as u64),
        )
        .unwrap();
        assert_eq!(n_cipher, message.len() as u64);
        assert_eq!(streamed_cipher_sz, message);

        // Empty 0-byte payload succeeds; truncated non-zero payload must fail loudly.
        assert_eq!(
            decrypt_backup_payload(&unwrapped, &[], Some(0)).unwrap(),
            Vec::<u8>::new()
        );
        assert!(decrypt_backup_payload(&unwrapped, &[], Some(10)).is_err());
        assert!(decrypt_backup_payload(&unwrapped, &ciphertext, Some(message.len() + 64)).is_err());

        // Appended / longer ciphertext MUST fail explicitly instead of silently truncating to `exp`!
        let longer_message = b"SQLite format 3\0opennavo-manifest-test-with-extra-tampered-block";
        let longer_cipher =
            aes256_cbc_crypt(true, &file_key, &[0u8; 16], longer_message, true).unwrap();
        assert!(decrypt_backup_payload(&unwrapped, &longer_cipher, Some(message.len())).is_err());
        let mut sink = Vec::new();
        assert!(
            decrypt_backup_stream(
                &unwrapped,
                &mut Cursor::new(&longer_cipher),
                &mut sink,
                Some(message.len() as u64),
            )
            .is_err()
        );

        // Legacy zero-padded non-PKCS#7 final block must work identically in BOTH payload & stream!
        let mut zero_padded = message.to_vec();
        zero_padded.resize(48, 0u8);
        let legacy_cipher =
            aes256_cbc_crypt(true, &file_key, &[0u8; 16], &zero_padded, false).unwrap();
        assert_eq!(
            decrypt_backup_payload(&unwrapped, &legacy_cipher, Some(message.len())).unwrap(),
            message
        );
        // Verify chunked (7-byte) streaming reads produce identical output on legacy tail padding.
        struct ChunkedReader<'a> {
            data: &'a [u8],
            pos: usize,
            step: usize,
        }
        impl Read for ChunkedReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let take = self.step.min(buf.len()).min(self.data.len() - self.pos);
                buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            }
        }
        let mut legacy_streamed = Vec::new();
        let n_legacy = decrypt_backup_stream(
            &unwrapped,
            &mut ChunkedReader {
                data: &legacy_cipher,
                pos: 0,
                step: 7,
            },
            &mut legacy_streamed,
            Some(message.len() as u64),
        )
        .unwrap();
        assert_eq!(n_legacy, message.len() as u64);
        assert_eq!(legacy_streamed, message);
        // Legacy zero-padded payload with an extra 16-byte block must STILL be rejected!
        let mut extra_zero_padded = message.to_vec();
        extra_zero_padded.resize(64, 0u8);
        let extra_legacy_cipher =
            aes256_cbc_crypt(true, &file_key, &[0u8; 16], &extra_zero_padded, false).unwrap();
        assert!(
            decrypt_backup_payload(&unwrapped, &extra_legacy_cipher, Some(message.len())).is_err()
        );
        // Non-block-aligned ciphertext must be rejected cleanly.
        assert!(decrypt_backup_payload(&unwrapped, &ciphertext[..47], None).is_err());

        // Excessive PBKDF2 iterations / DPIC must be rejected to prevent CPU DoS.
        let mut dos_tlv = Vec::new();
        push_tlv(&mut dos_tlv, b"SALT", salt);
        push_tlv(&mut dos_tlv, b"ITER", &(MAX_PBKDF2_ITER + 1).to_be_bytes());
        assert_eq!(
            BackupKeybag::parse(&dos_tlv).unwrap_err().message,
            "keybag_iterations_exceeded"
        );
        let mut dpic_dos = Vec::new();
        push_tlv(&mut dpic_dos, b"SALT", salt);
        push_tlv(&mut dpic_dos, b"ITER", &1000u32.to_be_bytes());
        push_tlv(&mut dpic_dos, b"DPIC", &(MAX_PBKDF2_DPIC + 1).to_be_bytes());
        assert_eq!(
            BackupKeybag::parse(&dpic_dos).unwrap_err().message,
            "keybag_dpic_exceeded"
        );
    }
}
