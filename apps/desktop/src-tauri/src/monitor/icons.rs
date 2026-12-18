//! Cached `.app` bundle icon resolution for System Monitor processes, history, and connections.
use crate::db::Database;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

const MAX_CACHE_ENTRIES: usize = 4096;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
enum CachedIcon {
    Found {
        mtime: i64,
        png_path: String,
    },
    Missing {
        mtime: Option<i64>,
        checked_at: Instant,
    },
}

/// Returns the outermost `.app` bundle path containing `path`, or `path` itself if it names a `.app` bundle directory.
/// Plain CLI binaries outside any `.app` bundle return `None` so callers keep their fallback badge instead of a
/// generic macOS Unix-executable document icon.
pub fn outermost_app_bundle(path: &str) -> Option<&str> {
    if let Some(index) = path.find(".app/") {
        let bundle = &path[..index + 4];
        return (bundle.len() > 4).then_some(bundle);
    }
    if path.ends_with(".app") && path.len() > 4 && Path::new(path).is_dir() {
        return Some(path);
    }
    None
}

/// Pure string extraction of the outermost `.app` bundle when `path` is known to be inside or be a bundle.
pub(crate) fn outermost_app_bundle_str(path: &str) -> Option<&str> {
    if let Some(index) = path.find(".app/") {
        let bundle = &path[..index + 4];
        return (bundle.len() > 4).then_some(bundle);
    }
    if path.ends_with(".app") && path.len() > 4 {
        return Some(path);
    }
    None
}

/// Shared, thread-safe icon resolver backed by the app's SQLite `icon_cache` and `$APPDATA/logs/local-app-icons`.
pub struct IconResolver {
    database: Database,
    cache_dir: PathBuf,
    memory: Mutex<HashMap<String, CachedIcon>>,
}

impl IconResolver {
    pub fn new(database: Database, cache_dir: PathBuf) -> Self {
        Self {
            database,
            cache_dir,
            memory: Mutex::new(HashMap::new()),
        }
    }

    /// Resolve a normalized PNG icon path for the outermost `.app` bundle owning `bundle_url_path` or
    /// `executable_path`. Returns `None` for non-bundle binaries or when extraction fails.
    pub fn resolve(
        &self,
        bundle_url_path: Option<&str>,
        executable_path: Option<&str>,
    ) -> Option<String> {
        let bundle = bundle_url_path
            .filter(|s| !s.is_empty())
            .and_then(outermost_app_bundle)
            .or_else(|| {
                executable_path
                    .filter(|s| !s.is_empty())
                    .and_then(outermost_app_bundle)
            })?;
        self.resolve_bundle(bundle)
    }

    pub fn resolve_bundle(&self, bundle_path: &str) -> Option<String> {
        let bundle = Path::new(bundle_path);
        let current_mtime = crate::library::files::icon_mtime(bundle).ok();
        if let Ok(guard) = self.memory.lock()
            && let Some(hit) = guard.get(bundle_path)
        {
            match hit {
                CachedIcon::Found { mtime, png_path }
                    if current_mtime == Some(*mtime) && Path::new(png_path).is_file() =>
                {
                    return Some(png_path.clone());
                }
                CachedIcon::Missing { mtime, checked_at }
                    if current_mtime == *mtime && checked_at.elapsed() < NEGATIVE_CACHE_TTL =>
                {
                    return None;
                }
                _ => {}
            }
        }
        let resolved = crate::library::files::icon(&self.database, bundle, &self.cache_dir).ok();
        let entry = match (&resolved, current_mtime) {
            (Some(png_path), Some(mtime)) => CachedIcon::Found {
                mtime,
                png_path: png_path.clone(),
            },
            _ => CachedIcon::Missing {
                mtime: current_mtime,
                checked_at: Instant::now(),
            },
        };
        if let Ok(mut guard) = self.memory.lock() {
            if guard.len() >= MAX_CACHE_ENTRIES {
                guard.clear();
            }
            guard.insert(bundle_path.to_owned(), entry);
        }
        resolved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outermost_app_bundle_extracts_outer_bundle_and_skips_plain_binaries() {
        assert_eq!(
            outermost_app_bundle(
                "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/1/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper"
            ),
            Some("/Applications/Google Chrome.app")
        );
        assert_eq!(
            outermost_app_bundle("/Applications/WeChat.app/Contents/MacOS/WeChat"),
            Some("/Applications/WeChat.app")
        );
        assert_eq!(outermost_app_bundle("/opt/homebrew/bin/redis-server"), None);
        assert_eq!(outermost_app_bundle("/usr/local/bin/mysqld"), None);
        assert_eq!(outermost_app_bundle(".app"), None);
        assert_eq!(outermost_app_bundle(".app/Contents/MacOS/x"), None);
    }

    #[test]
    fn outermost_app_bundle_accepts_existing_app_dir_and_rejects_regular_file() {
        let temp = tempfile::tempdir().unwrap();
        let app_dir = temp.path().join("Joplin.app");
        std::fs::create_dir_all(app_dir.join("Contents")).unwrap();
        let regular_file = temp.path().join("fake.app");
        std::fs::write(&regular_file, b"not a bundle").unwrap();

        assert_eq!(
            outermost_app_bundle(app_dir.to_str().unwrap()),
            Some(app_dir.to_str().unwrap())
        );
        assert_eq!(outermost_app_bundle(regular_file.to_str().unwrap()), None);
    }

    #[test]
    fn resolver_extracts_caches_and_reuses_bundle_icon() {
        let temp = tempfile::tempdir().unwrap();
        let app_dir = temp.path().join("Fixture.app");
        let resources = app_dir.join("Contents/Resources");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(
            app_dir.join("Contents/Info.plist"),
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIconFile</key><string>AppIcon</string>
</dict></plist>"#,
        )
        .unwrap();

        let mut family = icns::IconFamily::new();
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[30, 140, 240, 255]);
        }
        let img = icns::Image::from_data(icns::PixelFormat::RGBA, 32, 32, rgba).unwrap();
        family
            .add_icon_with_type(&img, icns::IconType::RGBA32_32x32)
            .unwrap();
        family
            .write(std::fs::File::create(resources.join("AppIcon.icns")).unwrap())
            .unwrap();

        let db = Database::open(&temp.path().join("test.db")).unwrap();
        let cache_dir = temp.path().join("local-app-icons");
        let resolver = IconResolver::new(db, cache_dir.clone());

        let helper_exec = app_dir
            .join("Contents/Frameworks/Helper.app/Contents/MacOS/Helper")
            .to_string_lossy()
            .into_owned();
        let first = resolver
            .resolve(None, Some(&helper_exec))
            .expect("should resolve outermost app icon");
        assert!(Path::new(&first).is_file());
        assert_eq!(Path::new(&first).parent(), Some(cache_dir.as_path()));

        // Second call hits in-memory cache and returns the same PNG path.
        let second = resolver
            .resolve(Some(app_dir.to_str().unwrap()), None)
            .expect("should hit memory cache");
        assert_eq!(first, second);

        // Plain CLI binary returns None.
        assert_eq!(
            resolver.resolve(None, Some("/opt/homebrew/bin/redis-server")),
            None
        );
    }

    #[test]
    fn resolver_invalidates_on_deleted_png_bundle_update_and_initial_failure() {
        let write_icns = |path: &Path, rgba_color: [u8; 4]| {
            let mut family = icns::IconFamily::new();
            let mut rgba = vec![0u8; 32 * 32 * 4];
            for px in rgba.chunks_exact_mut(4) {
                px.copy_from_slice(&rgba_color);
            }
            let img = icns::Image::from_data(icns::PixelFormat::RGBA, 32, 32, rgba).unwrap();
            family
                .add_icon_with_type(&img, icns::IconType::RGBA32_32x32)
                .unwrap();
            family.write(std::fs::File::create(path).unwrap()).unwrap();
        };

        let temp = tempfile::tempdir().unwrap();
        let app_dir = temp.path().join("Updating.app");
        let resources = app_dir.join("Contents/Resources");
        let db = Database::open(&temp.path().join("test.db")).unwrap();
        let cache_dir = temp.path().join("local-app-icons");
        let resolver = IconResolver::new(db, cache_dir);

        // 1) Initial failure (bundle not yet present on disk) must not permanently lock the cache
        // to None once the bundle appears and its mtime changes.
        assert_eq!(resolver.resolve_bundle(app_dir.to_str().unwrap()), None);

        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(
            app_dir.join("Contents/Info.plist"),
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIconFile</key><string>AppIcon</string>
</dict></plist>"#,
        )
        .unwrap();
        write_icns(&resources.join("AppIcon.icns"), [20, 100, 220, 255]);
        let png_v1 = resolver
            .resolve_bundle(app_dir.to_str().unwrap())
            .expect("should recover after initial extraction failure");
        let bytes_v1 = std::fs::read(&png_v1).unwrap();

        // 2) Deleting the cached PNG on disk invalidates the memory hit and re-extracts the icon.
        std::fs::remove_file(&png_v1).unwrap();
        let png_rebuilt = resolver
            .resolve_bundle(app_dir.to_str().unwrap())
            .expect("should re-extract deleted PNG");
        assert!(Path::new(&png_rebuilt).is_file());

        // 3) Updating the app in-place (new icon + newer Info.plist mtime) invalidates and refreshes PNG bytes.
        std::thread::sleep(Duration::from_millis(20));
        write_icns(&resources.join("AppIcon.icns"), [240, 60, 40, 255]);
        std::fs::write(
            app_dir.join("Contents/Info.plist"),
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundleVersion</key><string>2</string>
</dict></plist>"#,
        )
        .unwrap();
        let png_v2 = resolver
            .resolve_bundle(app_dir.to_str().unwrap())
            .expect("should re-extract after in-place update");
        let bytes_v2 = std::fs::read(&png_v2).unwrap();
        assert_ne!(bytes_v1, bytes_v2);
    }
}
