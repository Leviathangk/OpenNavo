use super::{archive, feed, gate, service::Candidate, swap::SwapRequest};
use crate::{AppError, brew::pty::Progress, uninstall::rules::Snapshot};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub struct Stage {
    pub path: PathBuf,
    snapshot: Snapshot,
    cache: Mutex<Option<super::transfer::Cache>>,
}
impl Stage {
    pub fn create(base: &Path) -> Result<Self, AppError> {
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(base) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        if fs::symlink_metadata(base)?.is_symlink() {
            return Err(error("staging_symlink"));
        }
        let base = base.canonicalize()?;
        crate::appstore::install::validate_staging(&base, unsafe { nix::libc::getuid() })?;
        let path = base.join(uuid::Uuid::now_v7().to_string());
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self {
            snapshot: Snapshot::capture(&path)?,
            path,
            cache: Mutex::new(None),
        })
    }
    /// Validate before either install path and invalidate downloads rejected by the bundle gate.
    pub fn validate(
        &self,
        request: &SwapRequest,
        inspector: &dyn gate::Inspector,
        platform: gate::Platform<'_>,
    ) -> Result<(), AppError> {
        request
            .validate(inspector, &request.prepared, platform)
            .inspect_err(|_| {
                // A Vendor download may have no publisher digest. Its local digest
                // cannot make an invalid signature safe to reuse on the next attempt.
                if let Err(cleanup) = self.discard_download() {
                    log::warn!("Rejected update cache cleanup failed: {}", cleanup.code);
                }
            })
    }
    /// Discard a rejected or installed download. Other installation failures retain verified bytes.
    pub fn discard_download(&self) -> Result<(), AppError> {
        if let Some(cache) = self
            .cache
            .lock()
            .map_err(|_| error("download_cache_lock"))?
            .as_mut()
        {
            cache.discard()?;
        }
        Ok(())
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if self.snapshot.still(&self.path) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
pub type ProgressSink = Arc<dyn Fn(&Progress) -> Result<(), AppError> + Send + Sync>;
fn error(message: &str) -> AppError {
    AppError::new("E_UPDATE_PREPARE", message)
}
pub async fn prepare(
    candidate: &Candidate,
    stage: &Stage,
    cancel: Arc<AtomicBool>,
    progress: ProgressSink,
) -> Result<SwapRequest, AppError> {
    prepare_confirmed(candidate, stage, cancel, progress, None).await
}
fn archive_spec(candidate: &Candidate) -> Result<(String, Option<u64>, String), AppError> {
    let (url, length, verification) = if let Some(artifact) = &candidate.artifact {
        (
            feed::https(&artifact.file.url)?,
            artifact.file.size,
            serde_json::to_string(artifact)?,
        )
    } else {
        let item = candidate
            .feed_item
            .as_ref()
            .ok_or_else(|| AppError::new("E_UPDATE_FEED", "missing_feed_item"))?;
        let url = feed::https(
            item.url
                .as_deref()
                .ok_or_else(|| AppError::new("E_UPDATE_FEED", "missing_download_url"))?,
        )?;
        let key = candidate
            .public_key
            .as_ref()
            .ok_or_else(|| AppError::new("E_UPDATE_FEED", "missing_eddsa_key"))?;
        let signature = item
            .ed_signature
            .as_ref()
            .ok_or_else(|| AppError::new("E_UPDATE_FEED", "missing_eddsa_signature"))?;
        (url, item.length, format!("{key}\n{signature}"))
    };
    let identity = format!("{url}\n{length:?}\n{verification}");
    Ok((url, length, identity))
}

/// Stable cache key matching `transfer::fetch_cached`, so queued prefetches and foreground installs
/// coordinate on the exact archive file they would lock.
pub(crate) fn archive_cache_key(candidate: &Candidate) -> Result<String, AppError> {
    let (_, _, identity) = archive_spec(candidate)?;
    Ok(super::transfer::cache_key(&identity))
}

/// Expected archive size from candidate metadata, if declared.
pub(crate) fn archive_expected_size(candidate: &Candidate) -> Option<u64> {
    candidate
        .artifact
        .as_ref()
        .and_then(|a| a.file.size)
        .or_else(|| candidate.feed_item.as_ref().and_then(|i| i.length))
}

fn default_client() -> Result<reqwest::Client, AppError> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(900))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || feed::https(attempt.url().as_str()).is_err() {
                attempt.error("unsafe update redirect")
            } else {
                attempt.follow()
            }
        }))
        .build()?)
}

pub async fn prepare_confirmed(
    candidate: &Candidate,
    stage: &Stage,
    cancel: Arc<AtomicBool>,
    progress: ProgressSink,
    confirmation: Option<&str>,
) -> Result<SwapRequest, AppError> {
    candidate.validate_unsigned_confirmation(confirmation)?;
    let client = default_client()?;
    prepare_confirmed_with_options(
        candidate,
        stage,
        cancel,
        progress,
        &client,
        confirmation,
        None,
        None,
    )
    .await
}
/// The client argument permits a local TLS fixture with its own trust root. There
/// is no IPC/environment option to disable production transport verification.
pub async fn prepare_with_client(
    candidate: &Candidate,
    stage: &Stage,
    cancel: Arc<AtomicBool>,
    progress: ProgressSink,
    client: &reqwest::Client,
) -> Result<SwapRequest, AppError> {
    prepare_confirmed_with_options(candidate, stage, cancel, progress, client, None, None, None)
        .await
}
pub async fn prepare_confirmed_with_client(
    candidate: &Candidate,
    stage: &Stage,
    cancel: Arc<AtomicBool>,
    progress: ProgressSink,
    client: &reqwest::Client,
    confirmation: Option<&str>,
) -> Result<SwapRequest, AppError> {
    prepare_confirmed_with_options(
        candidate,
        stage,
        cancel,
        progress,
        client,
        confirmation,
        None,
        None,
    )
    .await
}
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_confirmed_with_limit(
    candidate: &Candidate,
    stage: &Stage,
    cancel: Arc<AtomicBool>,
    progress: ProgressSink,
    client: Option<&reqwest::Client>,
    confirmation: Option<&str>,
    extract_limit: Option<&Arc<tokio::sync::Semaphore>>,
    budget_prune: Option<&super::transfer::BudgetPrune>,
) -> Result<(SwapRequest, u64), AppError> {
    candidate.validate_unsigned_confirmation(confirmation)?;
    let request = if let Some(client) = client {
        prepare_confirmed_with_options(
            candidate,
            stage,
            cancel,
            progress,
            client,
            confirmation,
            extract_limit,
            budget_prune,
        )
        .await?
    } else {
        let client = default_client()?;
        prepare_confirmed_with_options(
            candidate,
            stage,
            cancel,
            progress,
            &client,
            confirmation,
            extract_limit,
            budget_prune,
        )
        .await?
    };
    let archive_bytes = stage
        .cache
        .lock()
        .map_err(|_| error("download_cache_lock"))?
        .as_ref()
        .map(|cache| cache.len())
        .transpose()?
        .unwrap_or(0);
    Ok((request, archive_bytes))
}
#[allow(clippy::too_many_arguments)]
async fn prepare_confirmed_with_options(
    candidate: &Candidate,
    stage: &Stage,
    cancel: Arc<AtomicBool>,
    progress: ProgressSink,
    client: &reqwest::Client,
    confirmation: Option<&str>,
    extract_limit: Option<&Arc<tokio::sync::Semaphore>>,
    budget_prune: Option<&super::transfer::BudgetPrune>,
) -> Result<SwapRequest, AppError> {
    candidate.validate_unsigned_confirmation(confirmation)?;
    let allow_unsigned = confirmation.is_some();
    if candidate.item.informational_url.is_some() || candidate.item.relaunch_pending {
        return Err(AppError::new(
            "E_NOT_INSTALLABLE",
            "informational_or_pending_update",
        ));
    }
    candidate.validate_identity()?;
    let (url, length, identity) = archive_spec(candidate)?;
    let path = stage.path.join("archive");
    let mut cache = super::transfer::fetch_cached(
        client,
        &url,
        &identity,
        length,
        stage.path.parent().ok_or_else(|| error("staging_parent"))?,
        cancel.clone(),
        progress,
        budget_prune,
    )
    .await?;
    let _extract_permit = if let Some(limit) = extract_limit {
        let acquiring = limit.clone().acquire_owned();
        tokio::pin!(acquiring);
        Some(loop {
            if cancel.load(Ordering::Acquire) {
                return Err(AppError::new("E_INTERRUPTED", "update_canceled"));
            }
            tokio::select! {
                permit = &mut acquiring => {
                    break permit.map_err(|_| error("extract_limit_closed"))?;
                }
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        })
    } else {
        None
    };
    // Only create the private stage copy once permitted to verify and extract, so queued prefetches
    // never duplicate gigabytes of staging archives while waiting for an extraction slot.
    cache.copy_to(&path).await?;
    let root = stage.path.clone();
    let source = candidate.clone();
    let (result, cache) = crate::blocking(move || {
        let result = (|| {
            let bytes = fs::read(&path)?;
            let digest = if let Some(artifact) = &source.artifact {
                artifact.verify(&bytes, source.item.source)?
            } else {
                gate::verify_archive(
                    &bytes,
                    source.public_key.as_deref().unwrap_or(""),
                    source
                        .feed_item
                        .as_ref()
                        .and_then(|f| f.ed_signature.as_deref())
                        .unwrap_or(""),
                    length,
                    None,
                )?
            };
            if cancel.load(Ordering::Acquire) {
                return Err(AppError::new("E_INTERRUPTED", "update_canceled"));
            }
            let destination = root.join("extracted");
            let package = source.feed_item.as_ref().is_some_and(|i| i.package)
                || source
                    .artifact
                    .as_ref()
                    .is_some_and(|a| a.file.name.to_ascii_lowercase().ends_with(".pkg"));
            let artifact = if bytes.starts_with(b"PK\x03\x04") {
                archive::extract_zip_artifact(&path, &destination, package)?
            } else if bytes.len() >= 512 && &bytes[bytes.len() - 512..bytes.len() - 508] == b"koly"
            {
                archive::extract_dmg_artifact(&path, &destination, package)?
            } else if bytes.starts_with(b"xar!") {
                path.clone()
            } else {
                return Err(AppError::new(
                    "E_UPDATE_ARCHIVE",
                    "unsupported_update_archive",
                ));
            };
            let (prepared, package) = if package || bytes.starts_with(b"xar!") {
                use sha2::{Digest, Sha256};
                let old = gate::observe(&source.app_path, false)?;
                let expected_team = source.expected_team.as_deref().or_else(|| {
                    (old.signing == gate::Signing::DeveloperId)
                        .then_some(old.identity.team_id.as_str())
                });
                let authenticated = source.public_key.is_some()
                    || source
                        .artifact
                        .as_ref()
                        .is_some_and(|a| a.file.sha256.is_some() || a.file.sha512.is_some());
                super::package::review_signature(&artifact, expected_team, authenticated)?;
                let prepared = super::package::payload(
                    &artifact,
                    &root.join("package"),
                    &source.app_path,
                    &old.bundle_id,
                )?;
                let package = super::package::Artifact {
                    snapshot: Snapshot::capture(&artifact)?,
                    sha256: format!("{:x}", Sha256::digest(fs::read(&artifact)?)),
                    path: artifact,
                };
                (prepared, Some(package))
            } else {
                (artifact, None)
            };
            let plist = plist::Value::from_file(prepared.join("Contents/Info.plist"))
                .map_err(|_| AppError::new("E_UPDATE_ARCHIVE", "download_bundle_info"))?;
            let (key, expected) = if let Some(artifact) = &source.artifact {
                (artifact.version_key.as_str(), artifact.version.as_str())
            } else {
                (
                    "CFBundleVersion",
                    source
                        .feed_item
                        .as_ref()
                        .map(|i| i.version.as_str())
                        .unwrap_or(""),
                )
            };
            let actual = plist
                .as_dictionary()
                .and_then(|d| d.get(key))
                .and_then(|v| v.as_string());
            if actual.is_none_or(|v| {
                !super::version::compare_source(source.item.source, v, expected)
                    .is_ok_and(|o| o.is_eq())
            }) {
                return Err(AppError::new(
                    "E_UPDATE_VERSION",
                    "feed_bundle_version_mismatch",
                ));
            }
            let unsigned = if allow_unsigned {
                Some(super::unsigned::Approval::prepare(&source, &prepared)?)
            } else {
                None
            };
            let request = SwapRequest {
                unsigned,
                source: source.item.source,
                installed: source.app_path,
                installed_snapshot: source.snapshot,
                prepared_snapshot: Snapshot::capture(&prepared)?,
                prepared,
                expected_team: source.expected_team,
                package,
            };
            // Vendor metadata may provide no expected digest. Confirm reuse only
            // after the archive, bundle metadata and version have passed validation.
            // Stage::validate also discards it if the later bundle signature gate fails.
            fs::write(root.join("verified.sha256"), &digest)?;
            cache.verified(digest)?;
            Ok(request)
        })();
        if result.is_err()
            && let Err(cleanup) = cache.discard()
        {
            // Also clear invalid entries marked verified by an older app version.
            log::warn!("Invalid update cache cleanup failed: {}", cleanup.code);
        }
        Ok((result, cache))
    })
    .await?;
    *stage
        .cache
        .lock()
        .map_err(|_| error("download_cache_lock"))? = Some(cache);
    result
}
