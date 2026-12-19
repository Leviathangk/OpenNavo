//! Installation checks are mandatory both before staging and at the final swap.
//! Tests substitute observations; production never accepts a validation override.
use super::version;
use crate::{AppError, uninstall::rules::Snapshot};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

fn fail(code: &str, message: &str) -> AppError {
    AppError::new(code, message)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub valid: bool,
    pub team_id: String,
    pub identifier: String,
    pub requirement: String,
    pub notarized: bool,
    /// The system assessment could not run (for example, a timeout). This is
    /// different from a successful assessment that explicitly rejected the app.
    #[serde(default)]
    pub notarization_unavailable: bool,
    pub architectures: BTreeSet<String>,
    pub minimum_os: String,
    #[serde(default)]
    pub minimum_os_by_arch: BTreeMap<String, String>,
    pub version: String,
    #[serde(default)]
    pub marketing_version: String,
}
pub trait Inspector: Send + Sync {
    fn inspect(&self, path: &Path) -> Result<Identity, AppError>;
    fn satisfies(&self, path: &Path, requirement: &str) -> Result<bool, AppError>;
}
pub struct NativeInspector;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signing {
    /// Apple Developer ID Application certificate anchored to Apple Root CA
    /// with a matching 10-character Apple TeamIdentifier.
    DeveloperId,
    /// Cryptographically signed with a non-Developer-ID certificate (for example,
    /// a self-signed release certificate or Apple Development certificate).
    /// Preserves a verifiable designated requirement across updates, but cannot
    /// be notarized by Apple.
    NonDeveloperId,
    /// Not signed at all, or ad-hoc signed without an authority or TeamIdentifier.
    Unsigned,
}
pub struct Observation {
    pub identity: Identity,
    pub signing: Signing,
    pub bundle_id: String,
}

fn valid_team_id(team: &str) -> bool {
    team.len() == 10
        && team
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Classify `SecStaticCodeCheckValidity` OSStatus for our Developer ID requirement.
/// Explicit Apple revocations (`errSecCSRevokedNotarization = -66992`,
/// `errSecCertificateRevoked = -67820`) are NEVER downgraded to `NonDeveloperId`:
/// - when `assess` is true (evaluating an update candidate), fail closed with
///   `E_UPDATE_SIGNATURE / system_security_rejection`;
/// - when `assess` is false (observing an already-installed bundle), keep it
///   classified as `DeveloperId` so any replacement still requires a valid,
///   unrevoked, notarized Developer ID build from the same team.
fn classify_developer_id_status(status: i32, assess: bool) -> Result<bool, AppError> {
    match status {
        0 => Ok(true),
        -66992 | -67820 => {
            if assess {
                Err(fail("E_UPDATE_SIGNATURE", "system_security_rejection"))
            } else {
                Ok(true)
            }
        }
        // Requirement failed or deterministic non-Developer-ID signature invalidity
        // means this bundle does not hold a valid Apple Developer ID chain.
        -67062
        | -67061
        | -67058..=-67053
        | -67050
        | -67049
        | -67045
        | -67034
        | -67030..=-67028
        | -67023..=-67021
        | -67016..=-67007
        | -67005..=-67001
        | -66999..=-66993
        | -67819
        | -67818
        | -67843 => Ok(false),
        _ => Err(fail(
            "E_UPDATE_VERIFY_UNAVAILABLE",
            "signature_check_unavailable",
        )),
    }
}

/// Content/bundle seal failures that `SecStaticCodeCheckValidity` can return
/// BEFORE evaluating the certificate requirement (e.g., edited `Info.plist`
/// returns `errSecCSInfoPlistFailed = -67030`, damaged CMS/code signature
/// returns `errSecCSSignatureFailed = -67061`). When `assess == false`
/// (observing an already-installed bundle to see if a `RepairInstalled`
/// Developer ID upgrade should be offered), we fall back to cryptographically
/// validating the embedded certificate chain against Apple Root CA.
fn is_damaged_seal_status(status: i32) -> bool {
    matches!(
        status,
        -67061 | -67058..=-67053 | -67030 | -67016..=-67007
    )
}

#[cfg(target_os = "macos")]
const APPLE_ROOT_CA_SHA256: [[u8; 32]; 3] = [
    // Apple Root CA
    [
        0xb0, 0xb1, 0x73, 0x0e, 0xcb, 0xc7, 0xff, 0x45, 0x05, 0x14, 0x2c, 0x49, 0xf1, 0x29, 0x5e,
        0x6e, 0xda, 0x6b, 0xca, 0xed, 0x7e, 0x2c, 0x68, 0xc5, 0xbe, 0x91, 0xb5, 0xa1, 0x10, 0x01,
        0xf0, 0x24,
    ],
    // Apple Root CA - G2
    [
        0xc2, 0xb9, 0xb0, 0x42, 0xdd, 0x57, 0x83, 0x0e, 0x7d, 0x11, 0x7d, 0xac, 0x55, 0xac, 0x8a,
        0xe1, 0x94, 0x07, 0xd3, 0x8e, 0x41, 0xd8, 0x8f, 0x32, 0x15, 0xbc, 0x3a, 0x89, 0x04, 0x44,
        0xa0, 0x50,
    ],
    // Apple Root CA - G3
    [
        0x63, 0x34, 0x3a, 0xbf, 0xb8, 0x9a, 0x6a, 0x03, 0xeb, 0xb5, 0x7e, 0x9b, 0x3f, 0x5f, 0xa7,
        0xbe, 0x7c, 0x4f, 0x5c, 0x75, 0x6f, 0x30, 0x17, 0xb3, 0xa8, 0xc4, 0x88, 0xc3, 0x65, 0x3e,
        0x91, 0x79,
    ],
];

/// Cryptographically check whether `path` is signed with an Apple Developer ID
/// Application certificate for `team_id` without re-hashing bundle resources.
fn is_developer_id(path: &Path, team_id: &str, assess: bool) -> Result<bool, AppError> {
    if !valid_team_id(team_id) {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::NSString;
        use std::{
            ffi::{c_char, c_void},
            os::unix::ffi::OsStrExt,
        };
        type Ref = *const c_void;
        type CFIndex = isize;
        type CFTypeID = usize;
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            static kCFTypeArrayCallBacks: c_void;
            fn CFRelease(value: Ref);
            fn CFGetTypeID(value: Ref) -> CFTypeID;
            fn CFDictionaryGetTypeID() -> CFTypeID;
            fn CFArrayGetTypeID() -> CFTypeID;
            fn CFStringGetTypeID() -> CFTypeID;
            fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
            fn CFArrayCreate(
                allocator: Ref,
                values: *const Ref,
                num_values: CFIndex,
                callbacks: Ref,
            ) -> Ref;
            fn CFArrayGetCount(array: Ref) -> CFIndex;
            fn CFArrayGetValueAtIndex(array: Ref, idx: CFIndex) -> Ref;
            fn CFDataGetBytePtr(data: Ref) -> *const u8;
            fn CFDataGetLength(data: Ref) -> CFIndex;
            fn CFStringGetCString(
                value: Ref,
                buffer: *mut c_char,
                size: isize,
                encoding: u32,
            ) -> bool;
            fn CFURLCreateFromFileSystemRepresentation(
                allocator: Ref,
                buffer: *const u8,
                buf_len: isize,
                is_directory: u8,
            ) -> Ref;
        }
        #[link(name = "Security", kind = "framework")]
        unsafe extern "C" {
            static kSecCodeInfoCertificates: Ref;
            static kSecCodeInfoTimestamp: Ref;
            static kSecOIDX509V1SubjectName: Ref;
            static kSecOIDOrganizationalUnitName: Ref;
            static kSecPropertyKeyLabel: Ref;
            static kSecPropertyKeyValue: Ref;
            fn SecStaticCodeCreateWithPath(path: Ref, flags: u32, out: *mut Ref) -> i32;
            fn SecStaticCodeCheckValidity(code: Ref, flags: u32, requirement: Ref) -> i32;
            fn SecCodeCopySigningInformation(code: Ref, flags: u32, info: *mut Ref) -> i32;
            fn SecRequirementCreateWithString(text: Ref, flags: u32, out: *mut Ref) -> i32;
            fn SecPolicyCreateBasicX509() -> Ref;
            fn SecTrustCreateWithCertificates(certs: Ref, policies: Ref, out: *mut Ref) -> i32;
            fn SecTrustSetNetworkFetchAllowed(trust: Ref, allow: u8) -> i32;
            fn SecTrustSetVerifyDate(trust: Ref, date: Ref) -> i32;
            fn SecTrustEvaluateWithError(trust: Ref, error: *mut Ref) -> u8;
            fn SecTrustCopyCertificateChain(trust: Ref) -> Ref;
            fn SecCertificateCopyValues(cert: Ref, keys: Ref, error: *mut Ref) -> Ref;
            fn SecCertificateCopyData(cert: Ref) -> Ref;
        }
        struct Owned(Ref);
        impl Drop for Owned {
            fn drop(&mut self) {
                unsafe { CFRelease(self.0) }
            }
        }
        fn owned(value: Ref) -> Result<Owned, AppError> {
            if value.is_null() {
                Err(fail(
                    "E_UPDATE_VERIFY_UNAVAILABLE",
                    "signature_check_unavailable",
                ))
            } else {
                Ok(Owned(value))
            }
        }
        fn cf_string_equals(value: Ref, expected: &str) -> bool {
            if value.is_null() || unsafe { CFGetTypeID(value) != CFStringGetTypeID() } {
                return false;
            }
            const UTF8_ENCODING: u32 = 0x0800_0100;
            let mut buf = [0 as c_char; 256];
            if !unsafe {
                CFStringGetCString(value, buf.as_mut_ptr(), buf.len() as isize, UTF8_ENCODING)
            } {
                return false;
            }
            let bytes = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_bytes();
            bytes == expected.as_bytes()
        }
        fn cert_has_oid(cert: Ref, oid: &str) -> bool {
            let oid_str = NSString::from_str(oid);
            let key: Ref = (&*oid_str as *const NSString).cast();
            let keys = unsafe {
                CFArrayCreate(
                    std::ptr::null(),
                    &key,
                    1,
                    (&raw const kCFTypeArrayCallBacks).cast(),
                )
            };
            if keys.is_null() {
                return false;
            }
            let _keys = Owned(keys);
            let values = unsafe { SecCertificateCopyValues(cert, keys, std::ptr::null_mut()) };
            if values.is_null() {
                return false;
            }
            let _values = Owned(values);
            if unsafe { CFGetTypeID(values) != CFDictionaryGetTypeID() } {
                return false;
            }
            !unsafe { CFDictionaryGetValue(values, key) }.is_null()
        }
        fn cert_has_subject_ou(cert: Ref, expected_ou: &str) -> bool {
            let subj_key = unsafe { kSecOIDX509V1SubjectName };
            let keys = unsafe {
                CFArrayCreate(
                    std::ptr::null(),
                    &subj_key,
                    1,
                    (&raw const kCFTypeArrayCallBacks).cast(),
                )
            };
            if keys.is_null() {
                return false;
            }
            let _keys = Owned(keys);
            let values = unsafe { SecCertificateCopyValues(cert, keys, std::ptr::null_mut()) };
            if values.is_null() {
                return false;
            }
            let _values = Owned(values);
            if unsafe { CFGetTypeID(values) != CFDictionaryGetTypeID() } {
                return false;
            }
            let subj_entry = unsafe { CFDictionaryGetValue(values, subj_key) };
            if subj_entry.is_null() || unsafe { CFGetTypeID(subj_entry) != CFDictionaryGetTypeID() }
            {
                return false;
            }
            let items = unsafe { CFDictionaryGetValue(subj_entry, kSecPropertyKeyValue) };
            if items.is_null() || unsafe { CFGetTypeID(items) != CFArrayGetTypeID() } {
                return false;
            }
            let count = unsafe { CFArrayGetCount(items) };
            for i in 0..count {
                let item = unsafe { CFArrayGetValueAtIndex(items, i) };
                if item.is_null() || unsafe { CFGetTypeID(item) != CFDictionaryGetTypeID() } {
                    continue;
                }
                let label = unsafe { CFDictionaryGetValue(item, kSecPropertyKeyLabel) };
                let val = unsafe { CFDictionaryGetValue(item, kSecPropertyKeyValue) };
                // `kSecOIDOrganizationalUnitName` is `"2.5.4.11"`.
                let ou_label = unsafe { kSecOIDOrganizationalUnitName };
                if (label == ou_label || cf_string_equals(label, "2.5.4.11"))
                    && cf_string_equals(val, expected_ou)
                {
                    return true;
                }
            }
            false
        }
        fn cert_is_apple_root_ca(cert: Ref) -> bool {
            let data = unsafe { SecCertificateCopyData(cert) };
            if data.is_null() {
                return false;
            }
            let _data = Owned(data);
            let len = unsafe { CFDataGetLength(data) };
            let ptr = unsafe { CFDataGetBytePtr(data) };
            if ptr.is_null() || len <= 0 {
                return false;
            }
            let der = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            let digest: [u8; 32] = Sha256::digest(der).into();
            APPLE_ROOT_CA_SHA256.contains(&digest)
        }
        fn installed_cert_chain_is_developer_id(code: Ref, team_id: &str) -> bool {
            const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
            let mut info_ptr = std::ptr::null();
            if unsafe {
                SecCodeCopySigningInformation(code, K_SEC_CS_SIGNING_INFORMATION, &mut info_ptr)
            } != 0
                || info_ptr.is_null()
            {
                if !info_ptr.is_null() {
                    let _ = Owned(info_ptr);
                }
                return false;
            }
            let info = Owned(info_ptr);
            let certs = unsafe { CFDictionaryGetValue(info.0, kSecCodeInfoCertificates) };
            if certs.is_null() || unsafe { CFGetTypeID(certs) != CFArrayGetTypeID() } {
                return false;
            }
            if unsafe { CFArrayGetCount(certs) } < 2 {
                return false;
            }
            let policy = unsafe { SecPolicyCreateBasicX509() };
            if policy.is_null() {
                return false;
            }
            let policy = Owned(policy);
            let mut trust_ptr = std::ptr::null();
            if unsafe { SecTrustCreateWithCertificates(certs, policy.0, &mut trust_ptr) } != 0
                || trust_ptr.is_null()
            {
                if !trust_ptr.is_null() {
                    let _ = Owned(trust_ptr);
                }
                return false;
            }
            let trust = Owned(trust_ptr);
            let _ = unsafe { SecTrustSetNetworkFetchAllowed(trust.0, 0) };
            let timestamp = unsafe { CFDictionaryGetValue(info.0, kSecCodeInfoTimestamp) };
            if !timestamp.is_null() {
                let _ = unsafe { SecTrustSetVerifyDate(trust.0, timestamp) };
            }
            if unsafe { SecTrustEvaluateWithError(trust.0, std::ptr::null_mut()) } == 0 {
                return false;
            }
            let chain_ptr = unsafe { SecTrustCopyCertificateChain(trust.0) };
            if chain_ptr.is_null() {
                return false;
            }
            let chain = Owned(chain_ptr);
            let count = unsafe { CFArrayGetCount(chain.0) };
            if count < 3 {
                return false;
            }
            let leaf = unsafe { CFArrayGetValueAtIndex(chain.0, 0) };
            let intermediate = unsafe { CFArrayGetValueAtIndex(chain.0, 1) };
            let root = unsafe { CFArrayGetValueAtIndex(chain.0, count - 1) };
            cert_is_apple_root_ca(root)
                && cert_has_oid(intermediate, "1.2.840.113635.100.6.2.6")
                && cert_has_oid(leaf, "1.2.840.113635.100.6.1.13")
                && cert_has_subject_ou(leaf, team_id)
        }
        objc2::rc::autoreleasepool(|_| {
            let bytes = path.as_os_str().as_bytes();
            let len = isize::try_from(bytes.len())
                .map_err(|_| fail("E_UPDATE_IDENTITY", "bundle_path"))?;
            let url = owned(unsafe {
                CFURLCreateFromFileSystemRepresentation(
                    std::ptr::null(),
                    bytes.as_ptr(),
                    len,
                    u8::from(path.is_dir()),
                )
            })?;
            let mut code_ptr = std::ptr::null();
            let created = unsafe { SecStaticCodeCreateWithPath(url.0, 0, &mut code_ptr) };
            if created != 0 {
                if let Ok(code) = owned(code_ptr) {
                    drop(code);
                }
                if created == -67062 {
                    return Ok(false);
                }
                return Err(fail(
                    "E_UPDATE_VERIFY_UNAVAILABLE",
                    "signature_check_unavailable",
                ));
            }
            let code = owned(code_ptr)?;
            // `team_id` is validated as 10 ASCII uppercase alphanumeric chars; quoting
            // handles Team IDs that begin with a digit in Apple's requirement grammar.
            let requirement = NSString::from_str(&format!(
                "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"{team_id}\""
            ));
            let mut req_ptr = std::ptr::null();
            if unsafe {
                SecRequirementCreateWithString(
                    (&*requirement as *const NSString).cast(),
                    0,
                    &mut req_ptr,
                )
            } != 0
            {
                if let Ok(req) = owned(req_ptr) {
                    drop(req);
                }
                return Err(fail(
                    "E_UPDATE_VERIFY_UNAVAILABLE",
                    "signature_check_unavailable",
                ));
            }
            let req = owned(req_ptr)?;
            // kSecCSDoNotValidateExecutable | kSecCSDoNotValidateResources | kSecCSNoNetworkAccess
            const FLAGS: u32 = (1 << 1) | (1 << 2) | (1 << 29);
            let status = unsafe { SecStaticCodeCheckValidity(code.0, FLAGS, req.0) };
            if !assess
                && is_damaged_seal_status(status)
                && installed_cert_chain_is_developer_id(code.0, team_id)
            {
                return Ok(true);
            }
            classify_developer_id_status(status, assess)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, assess);
        Ok(false)
    }
}

/// Read the installed identity even when its resource seal is damaged. A caller
/// must still authenticate the replacement and explicitly confirm a repair.
pub fn observe(path: &Path, assess: bool) -> Result<Observation, AppError> {
    let path_text = path
        .to_str()
        .ok_or_else(|| fail("E_UPDATE_IDENTITY", "bundle_path"))?;
    let verification = crate::native_command::output_truncated(
        "/usr/bin/codesign",
        &[
            "--verify",
            "--deep",
            "--strict",
            "--all-architectures",
            path_text,
        ],
        Duration::from_secs(60),
    )
    .map_err(|e| e.context("E_UPDATE_VERIFY_UNAVAILABLE", "signature_check_unavailable"))?;
    if !matches!(verification.code, Some(0 | 1)) {
        return Err(fail(
            "E_UPDATE_VERIFY_UNAVAILABLE",
            "signature_check_unavailable",
        ));
    }
    let valid = verification.code == Some(0);
    let info = crate::native_command::output(
        "/usr/bin/codesign",
        &["-d", "-r-", "--verbose=4", path_text],
        Duration::from_secs(15),
    )
    .map_err(|e| e.context("E_UPDATE_VERIFY_UNAVAILABLE", "signature_information"))?;
    let unsigned =
        info.code == Some(1) && info.stderr.contains(": code object is not signed at all");
    if info.code != Some(0) && !unsigned {
        return Err(fail("E_UPDATE_SIGNATURE", "signature_information_invalid"));
    }
    let info = info.text();
    let field = |prefix: &str| {
        info.lines()
            .find_map(|l| l.strip_prefix(prefix))
            .unwrap_or("")
            .to_owned()
    };
    let team_id = field("TeamIdentifier=");
    let unsigned = unsigned
        || (info.lines().any(|l| l == "Signature=adhoc")
            && !info.lines().any(|l| l.starts_with("Authority="))
            && matches!(team_id.as_str(), "" | "not set"));
    let signing = if unsigned {
        Signing::Unsigned
    } else if is_developer_id(path, &team_id, assess)? {
        Signing::DeveloperId
    } else {
        Signing::NonDeveloperId
    };
    let dictionary = plist::Value::from_file(path.join("Contents/Info.plist"))
        .map_err(|_| fail("E_UPDATE_ARCHIVE", "bundle_info"))?;
    let dict = dictionary
        .as_dictionary()
        .ok_or_else(|| fail("E_UPDATE_ARCHIVE", "bundle_info"))?;
    let value = |key: &str| {
        dict.get(key)
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_owned()
    };
    let executable = value("CFBundleExecutable");
    if executable.is_empty() || executable.contains('/') || executable == "." || executable == ".."
    {
        return Err(fail("E_UPDATE_IDENTITY", "bundle_executable"));
    }
    let binary = path.join("Contents/MacOS").join(&executable);
    if !binary.canonicalize()?.starts_with(path.canonicalize()?) {
        return Err(fail("E_UPDATE_IDENTITY", "bundle_executable_escape"));
    }
    let slices = super::macho::inspect(&binary)?;
    let architectures = slices.keys().cloned().collect();
    let (notarized, notarization_unavailable) =
        if assess && valid && signing == Signing::DeveloperId {
            match assess_notarization(path, "execute") {
                Ok(value) => (value, false),
                Err(e) if e.code == "E_UPDATE_VERIFY_UNAVAILABLE" => (false, true),
                Err(e) => return Err(e),
            }
        } else {
            (false, false)
        };
    let minimum_os = value("LSMinimumSystemVersion");
    let minimum_os_by_arch = architecture_minimums(&slices, dict);
    Ok(Observation {
        signing,
        bundle_id: value("CFBundleIdentifier"),
        identity: Identity {
            valid,
            team_id,
            identifier: field("Identifier="),
            requirement: field("designated => "),
            notarized,
            notarization_unavailable,
            architectures,
            minimum_os,
            minimum_os_by_arch,
            version: value("CFBundleVersion"),
            marketing_version: value("CFBundleShortVersionString"),
        },
    })
}

pub fn assess_notarization(path: &Path, kind: &str) -> Result<bool, AppError> {
    let output = crate::native_command::output_truncated(
        "/usr/sbin/spctl",
        &[
            "--assess",
            "--type",
            kind,
            "--verbose=4",
            &path.to_string_lossy(),
        ],
        Duration::from_secs(60),
    );
    notarization_result(output)
}
fn notarization_result(
    output: Result<crate::native_command::Output, AppError>,
) -> Result<bool, AppError> {
    let output = output.map_err(|e| {
        e.context(
            "E_UPDATE_VERIFY_UNAVAILABLE",
            "notarization_check_unavailable",
        )
    })?;
    let text = output.text();
    if output.code == Some(0)
        && text
            .lines()
            .any(|l| l.trim() == "source=Notarized Developer ID")
    {
        return Ok(true);
    }
    if text.to_ascii_lowercase().contains("revoked")
        || text.to_ascii_lowercase().contains("malware")
    {
        return Err(fail("E_UPDATE_SIGNATURE", "system_security_rejection"));
    }
    if (output.code == Some(3)
        && text
            .lines()
            .any(|l| l.trim() == "source=Unnotarized Developer ID"))
        || (output.code == Some(0) && text.lines().any(|l| l.trim() == "source=Developer ID"))
    {
        return Ok(false);
    }
    Err(fail(
        "E_UPDATE_VERIFY_UNAVAILABLE",
        "notarization_check_unavailable",
    ))
}

impl Inspector for NativeInspector {
    fn inspect(&self, path: &Path) -> Result<Identity, AppError> {
        let output = crate::native_command::output_truncated(
            "/usr/bin/codesign",
            &[
                "--verify",
                "--deep",
                "--strict",
                "--all-architectures",
                &path.to_string_lossy(),
            ],
            Duration::from_secs(60),
        )
        .map_err(|e| e.context("E_UPDATE_VERIFY_UNAVAILABLE", "signature_check_unavailable"))?;
        match output.code {
            Some(0) => {}
            Some(1) => {
                return Err(fail("E_UPDATE_SIGNATURE", "invalid_bundle_signature")
                    .with_detail(output.text()));
            }
            _ => {
                return Err(fail(
                    "E_UPDATE_VERIFY_UNAVAILABLE",
                    "signature_check_unavailable",
                ));
            }
        }
        let observed = observe(path, true)?;
        if !observed.identity.valid {
            return Err(fail("E_UPDATE_SIGNATURE", "invalid_bundle_signature"));
        }
        Ok(observed.identity)
    }
    fn satisfies(&self, path: &Path, requirement: &str) -> Result<bool, AppError> {
        if requirement.is_empty() {
            log::warn!("Update identity gate: check=installed_requirement_missing path={path:?}");
            return Ok(false);
        }
        // codesign treats a plain -R argument as a file name. The leading '='
        // selects literal requirement source, preserving its quotes/comments.
        let literal = format!("={requirement}");
        let result = crate::native_command::output_truncated(
            "/usr/bin/codesign",
            &[
                "--verify",
                "--deep",
                "--strict",
                "--all-architectures",
                "-R",
                &literal,
                path.to_str()
                    .ok_or_else(|| fail("E_UPDATE_IDENTITY", "bundle_path"))?,
            ],
            Duration::from_secs(60),
        );
        let output = result.map_err(|e| {
            e.context(
                "E_UPDATE_VERIFY_UNAVAILABLE",
                "requirement_check_unavailable",
            )
        })?;
        match output.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            Some(3)
                if output
                    .text()
                    .contains("code failed to satisfy specified code requirement(s)") =>
            {
                Ok(false)
            }
            _ => Err(fail(
                "E_UPDATE_VERIFY_UNAVAILABLE",
                "requirement_check_unavailable",
            )),
        }
    }
}

pub fn identities(
    old: &Identity,
    new: &Identity,
    requirement_satisfied: bool,
    os: &str,
    arch: &str,
    expected_team: Option<&str>,
) -> Result<(), AppError> {
    identities_for_source(
        old,
        new,
        requirement_satisfied,
        os,
        arch,
        expected_team,
        crate::model::UpdateSource::Sparkle,
    )
}

pub fn identities_for_source(
    old: &Identity,
    new: &Identity,
    requirement_satisfied: bool,
    os: &str,
    arch: &str,
    expected_team: Option<&str>,
    source: crate::model::UpdateSource,
) -> Result<(), AppError> {
    compatible_identities(old, new, requirement_satisfied, os, arch, expected_team)?;
    versions_for_source(old, new, source)
}

pub(crate) fn versions_for_source(
    old: &Identity,
    new: &Identity,
    source: crate::model::UpdateSource,
) -> Result<(), AppError> {
    if source == crate::model::UpdateSource::Electron {
        return electron_versions(old, new);
    }
    let marketing = if old.marketing_version.is_empty() || new.marketing_version.is_empty() {
        Ordering::Equal
    } else {
        version::compare(&new.marketing_version, &old.marketing_version)
    };
    if marketing == Ordering::Less
        || (marketing == Ordering::Equal
            && (new.version.is_empty()
                || version::compare(&new.version, &old.version) != Ordering::Greater))
    {
        return Err(fail("E_UPDATE_NOT_NEWER", "bundle_version_not_newer"));
    }
    Ok(())
}

/// Reopening an Electron app after its own updater ran may leave the same version.
/// Still verify its identity even when the bundle directory inode did not change.
pub(crate) fn compatible_identities(
    old: &Identity,
    new: &Identity,
    requirement_satisfied: bool,
    os: &str,
    arch: &str,
    expected_team: Option<&str>,
) -> Result<(), AppError> {
    if !old.valid || !new.valid {
        return Err(fail("E_UPDATE_SIGNATURE", "invalid_bundle_signature"));
    }
    let failed: Vec<_> = [
        (
            "installed_team_missing",
            old.team_id.is_empty() || old.team_id == "not set",
        ),
        ("team_id_changed", old.team_id != new.team_id),
        ("installed_identifier_missing", old.identifier.is_empty()),
        ("identifier_changed", old.identifier != new.identifier),
        ("installed_requirement_missing", old.requirement.is_empty()),
        ("requirement_not_satisfied", !requirement_satisfied),
        (
            "expected_team_mismatch",
            expected_team.is_some_and(|team| team != old.team_id),
        ),
    ]
    .into_iter()
    .filter_map(|(check, failed)| failed.then_some(check))
    .collect();
    if !failed.is_empty() {
        log::warn!(
            "Update identity gate rejected: checks={failed:?} installed_team={:?} candidate_team={:?} installed_identifier={:?} candidate_identifier={:?} expected_team={expected_team:?} requirement_satisfied={requirement_satisfied}",
            old.team_id,
            new.team_id,
            old.identifier,
            new.identifier,
        );
        return Err(fail("E_UPDATE_TEAM_MISMATCH", "signing_identity_changed"));
    }
    if !new.notarized {
        if new.notarization_unavailable {
            return Err(fail(
                "E_UPDATE_VERIFY_UNAVAILABLE",
                "notarization_check_unavailable",
            ));
        }
        return Err(fail("E_UPDATE_NOT_NOTARIZED", "notarization_required"));
    }
    if !new.architectures.contains(arch)
        || (old.architectures.contains("arm64") && !new.architectures.contains("arm64"))
    {
        return Err(fail("E_UPDATE_ARCH", "incompatible_architecture"));
    }
    if [
        &new.minimum_os,
        new.minimum_os_by_arch.get(arch).unwrap_or(&new.minimum_os),
    ]
    .into_iter()
    .any(|minimum| !minimum.is_empty() && version::compare(os, minimum).is_lt())
    {
        return Err(fail("E_UPDATE_MIN_OS", "minimum_system_version"));
    }
    Ok(())
}
/// Backwards-compatible Sparkle bundle gate for callers without an update source.
pub fn bundles(
    inspector: &dyn Inspector,
    old: &Path,
    new: &Path,
    snapshot: &Snapshot,
    os: &str,
    arch: &str,
    expected_team: Option<&str>,
) -> Result<(), AppError> {
    bundles_for_source(
        inspector,
        old,
        new,
        snapshot,
        Platform { os, arch },
        expected_team,
        crate::model::UpdateSource::Sparkle,
    )
}
pub struct Platform<'a> {
    pub os: &'a str,
    pub arch: &'a str,
}

pub fn bundles_for_source(
    inspector: &dyn Inspector,
    old: &Path,
    new: &Path,
    snapshot: &Snapshot,
    platform: Platform<'_>,
    expected_team: Option<&str>,
    source: crate::model::UpdateSource,
) -> Result<(), AppError> {
    let Platform { os, arch } = platform;
    if !snapshot.same_object(&Snapshot::capture(old)?) {
        return Err(fail("E_UPDATE_CHANGED", "installed_app_changed"));
    }
    super::archive::validate_bundle_links(new)?;
    let before = inspector.inspect(old)?;
    let after = inspector.inspect(new)?;
    identities_for_source(
        &before,
        &after,
        inspector.satisfies(new, &before.requirement)?,
        os,
        arch,
        expected_team,
        source,
    )
}
pub fn verify_archive(
    bytes: &[u8],
    public_key: &str,
    signature: &str,
    length: Option<u64>,
    sha256: Option<&str>,
) -> Result<String, AppError> {
    if length.is_some_and(|v| v != bytes.len() as u64) {
        return Err(fail("E_UPDATE_DIGEST", "download_length"));
    }
    let digest = format!("{:x}", Sha256::digest(bytes));
    if sha256.is_some_and(|expected| {
        expected.len() != 64
            || !expected.bytes().all(|b| b.is_ascii_hexdigit())
            || !expected.eq_ignore_ascii_case(&digest)
    }) {
        return Err(fail("E_UPDATE_DIGEST", "download_sha256"));
    }
    let key = STANDARD
        .decode(public_key)
        .map_err(|_| fail("E_UPDATE_FEED_SIGNATURE", "eddsa_key"))?;
    let signature = STANDARD
        .decode(signature)
        .map_err(|_| fail("E_UPDATE_FEED_SIGNATURE", "eddsa_signature"))?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
        .verify(bytes, &signature)
        .map_err(|_| fail("E_UPDATE_FEED_SIGNATURE", "eddsa_verification"))?;
    Ok(digest)
}

fn architecture_minimums(
    slices: &BTreeMap<String, String>,
    dict: &plist::Dictionary,
) -> BTreeMap<String, String> {
    let declared = dict
        .get("LSMinimumSystemVersionByArchitecture")
        .and_then(|v| v.as_dictionary());
    slices
        .iter()
        .map(|(arch, binary)| {
            let plist = declared
                .and_then(|d| d.get(arch))
                .and_then(|v| v.as_string())
                .unwrap_or("");
            (
                arch.clone(),
                if version::compare(plist, binary).is_gt() {
                    plist.to_owned()
                } else {
                    binary.clone()
                },
            )
        })
        .collect()
}

pub(crate) fn electron_versions(old: &Identity, new: &Identity) -> Result<(), AppError> {
    let source = crate::model::UpdateSource::Electron;
    // Electron's semantic version lives in CFBundleShortVersionString; CFBundleVersion may be a build counter.
    let order = version::compare_source(source, &new.marketing_version, &old.marketing_version)?;
    if order.is_lt()
        || (order.is_eq()
            && (new.version.is_empty() || !version::compare(&new.version, &old.version).is_gt()))
    {
        return Err(fail("E_UPDATE_NOT_NEWER", "bundle_version_not_newer"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn identity(build: &str) -> Identity {
        Identity {
            valid: true,
            team_id: "TESTTEAM01".into(),
            identifier: "test.app".into(),
            requirement: "test requirement".into(),
            notarization_unavailable: false,
            notarized: true,
            architectures: ["arm64".into(), "x86_64".into()].into(),
            minimum_os: "12.0".into(),
            minimum_os_by_arch: BTreeMap::new(),
            version: build.into(),
            marketing_version: String::new(),
        }
    }
    #[test]
    fn universal_minimum_os_is_scoped_to_target_slice_and_plist() {
        let slices = [
            ("x86_64".into(), "13.0".into()),
            ("arm64".into(), "14.0".into()),
        ]
        .into();
        let mut dict = plist::Dictionary::new();
        let mut declared = plist::Dictionary::new();
        declared.insert("arm64".into(), "14.2".into());
        declared.insert("x86_64".into(), "12.0".into());
        dict.insert(
            "LSMinimumSystemVersionByArchitecture".into(),
            declared.into(),
        );
        let old = identity("1");
        let mut new = identity("2");
        new.minimum_os_by_arch = architecture_minimums(&slices, &dict);
        let check = |n: &Identity, os, arch| identities(&old, n, true, os, arch, None);
        assert!(check(&new, "13.0", "x86_64").is_ok());
        assert_eq!(
            check(&new, "13.0", "arm64").unwrap_err().code,
            "E_UPDATE_MIN_OS"
        );
        assert_eq!(
            check(&new, "14.1", "arm64").unwrap_err().code,
            "E_UPDATE_MIN_OS"
        );
        assert!(check(&new, "14.2", "arm64").is_ok());
        new.minimum_os = "15.0".into();
        assert_eq!(
            check(&new, "14.2", "arm64").unwrap_err().code,
            "E_UPDATE_MIN_OS"
        );
        new.architectures.remove("arm64");
        assert_eq!(
            check(&new, "16.0", "x86_64").unwrap_err().code,
            "E_UPDATE_ARCH"
        );
    }
    #[test]
    fn electron_relaunch_allows_prerelease_progress_and_rejects_downgrades() {
        let mut old = identity("100");
        old.marketing_version = "2.0.0-beta.1".into();
        let mut new = identity("1");
        for v in ["2.0.0-beta.2", "2.0.0"] {
            new.marketing_version = v.into();
            assert!(electron_versions(&old, &new).is_ok());
            assert!(electron_versions(&new, &old).is_err());
        }
    }
}

#[cfg(test)]
mod assessment_tests {
    use super::*;
    use crate::native_command::Output;
    #[test]
    fn explicit_denial_is_distinct_from_tool_failure_and_revocation() {
        let output = |code, stderr: &str| {
            Ok(Output {
                code,
                stdout: String::new(),
                stderr: stderr.into(),
            })
        };
        assert!(
            notarization_result(output(
                Some(0),
                "App: accepted\nsource=Notarized Developer ID"
            ))
            .unwrap()
        );
        assert!(
            !notarization_result(output(
                Some(3),
                "App: rejected\nsource=Unnotarized Developer ID"
            ))
            .unwrap()
        );
        assert!(
            !notarization_result(output(Some(0), "App: accepted\nsource=Developer ID")).unwrap()
        );
        assert!(valid_team_id("TESTTEAM01"));
        assert!(valid_team_id("9CLTNBW4Z3"));
        assert!(!valid_team_id(""));
        assert!(!valid_team_id("not set"));
        assert!(!valid_team_id("testteam01"));
        assert!(!valid_team_id("SHORT"));
        for result in [
            Err(AppError::new("E_TIMEOUT", "command_timeout")),
            output(None, ""),
            output(Some(1), "service unavailable"),
            output(Some(3), "internal assessment error"),
        ] {
            assert_eq!(
                notarization_result(result).unwrap_err().code,
                "E_UPDATE_VERIFY_UNAVAILABLE"
            );
        }
        assert_eq!(
            notarization_result(output(Some(3), "certificate revoked"))
                .unwrap_err()
                .code,
            "E_UPDATE_SIGNATURE"
        );
    }

    #[test]
    fn revoked_notarization_or_certificate_never_downgrades_to_non_developer_id() {
        assert!(classify_developer_id_status(0, true).unwrap());
        assert!(classify_developer_id_status(0, false).unwrap());
        assert!(!classify_developer_id_status(-67050, true).unwrap());
        assert!(!classify_developer_id_status(-67843, true).unwrap());

        for revoked in [-66992, -67820] {
            let err = classify_developer_id_status(revoked, true).unwrap_err();
            assert_eq!(err.code, "E_UPDATE_SIGNATURE");
            assert_eq!(err.message, "system_security_rejection");
            // Already-installed revoked Developer ID bundles remain DeveloperId
            // so upgrades still require a valid, unrevoked, notarized Developer ID build.
            assert!(classify_developer_id_status(revoked, false).unwrap());
        }

        let err = classify_developer_id_status(-67048, true).unwrap_err();
        assert_eq!(err.code, "E_UPDATE_VERIFY_UNAVAILABLE");

        assert!(is_damaged_seal_status(-67030));
        assert!(is_damaged_seal_status(-67061));
        assert!(!is_damaged_seal_status(-67050));
        assert!(!is_damaged_seal_status(-66992));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn damaged_info_plist_on_installed_developer_id_app_stays_developer_id() {
        let Some(source) = ["/Applications/OpenNavo.app", "/Applications/Applite.app"]
            .into_iter()
            .map(Path::new)
            .find(|p| {
                p.is_dir()
                    && observe(p, false)
                        .is_ok_and(|o| o.signing == Signing::DeveloperId && o.identity.valid)
            })
        else {
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let copy = tmp.path().join("Damaged.app");
        let status = std::process::Command::new("/bin/cp")
            .args(["-R"])
            .arg(source)
            .arg(&copy)
            .status()
            .unwrap();
        assert!(status.success());

        // Edit Contents/Info.plist so SecStaticCodeCheckValidity fails with errSecCSInfoPlistFailed (-67030).
        let plist_path = copy.join("Contents/Info.plist");
        let mut plist_val = plist::Value::from_file(&plist_path).unwrap();
        plist_val.as_dictionary_mut().unwrap().insert(
            "OpenNavoTestTamper".into(),
            plist::Value::String("edited".into()),
        );
        plist_val.to_file_xml(&plist_path).unwrap();

        let installed = observe(&copy, false).unwrap();
        assert!(!installed.identity.valid);
        assert_eq!(installed.signing, Signing::DeveloperId);

        let candidate = observe(&copy, true).unwrap();
        assert!(!candidate.identity.valid);
        assert_eq!(candidate.signing, Signing::NonDeveloperId);
    }
}
