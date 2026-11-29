//! Secondary Hermes profile windows.

use crate::AppError;
use std::time::Duration;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub(crate) const PROFILE_WINDOW_PREFIX: &str = "hermes-profile-";
/// Last resort when the renderer never reveals the window. Normal windows reveal their first frame.
const REVEAL_FALLBACK: Duration = Duration::from_millis(1500);

/// How an existing or newly built profile window can be revealed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProfileWindowState {
    /// Newly built and still hidden. `HermesProfileShell` shows it after its first render.
    Created,
    /// Existing but hidden without being minimized, so it is still constructing.
    AwaitingRender,
    /// Existing, visible or minimized, and safe for the caller to restore.
    ExistingReady,
}

pub(crate) struct OpenedProfileWindow {
    pub(crate) window: WebviewWindow,
    pub(crate) state: ProfileWindowState,
    profile: String,
    connection: String,
}

impl OpenedProfileWindow {
    /// Restore an existing window without bypassing the first-render gate of a constructing one.
    pub(crate) fn restore_existing(&self) -> bool {
        if self.state != ProfileWindowState::ExistingReady {
            return false;
        }
        let _ = self.window.unminimize();
        let _ = self.window.show();
        let _ = self.window.set_focus();
        true
    }

    /// A hidden window may still be loading, so its notification listener can miss an immediate
    /// event. Reload the same page with the conversation in its query instead; the page consumes
    /// that target when it starts, while remaining hidden until `HermesProfileShell` renders.
    pub(crate) fn navigate_to_conversation(&self, conversation_id: &str) -> Result<bool, AppError> {
        let conversation_id = conversation_id.trim();
        if self.state != ProfileWindowState::AwaitingRender || conversation_id.is_empty() {
            return Ok(false);
        }
        let url = self.window.url().map_err(window_error)?;
        let url = conversation_target_url(url, &self.profile, &self.connection, conversation_id);
        self.window.navigate(url).map_err(window_error)?;
        Ok(true)
    }
}

pub(crate) fn valid_profile_name(profile: &str) -> bool {
    !profile.is_empty()
        && profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Window labels allow only a small character set. The connection id is hex-encoded so two
/// connections with the same agent profile get distinct labels (`default` on a panel and on
/// this Mac used to collide and focus the wrong host). The profile is already validated to
/// `[a-z0-9_-]`, and hex contains no `-`, so the first separator is unambiguous.
pub(crate) fn profile_window_label(connection: &str, profile: &str) -> String {
    let mut encoded = String::with_capacity(connection.len() * 2);
    for byte in connection.as_bytes() {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    format!("{PROFILE_WINDOW_PREFIX}{encoded}-{profile}")
}

/// Parse a label this module created. Labels from older builds (prefix + profile, no
/// connection) still resolve to their profile so an old notification can reopen them.
pub(crate) fn profile_window_identity(label: &str) -> Option<(Option<String>, String)> {
    let rest = label.strip_prefix(PROFILE_WINDOW_PREFIX)?;
    match rest.split_once('-') {
        Some((hex, profile))
            if !hex.is_empty()
                && hex.len() % 2 == 0
                && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            if !valid_profile_name(profile) {
                return None;
            }
            let mut bytes = Vec::with_capacity(hex.len() / 2);
            for index in (0..hex.len()).step_by(2) {
                bytes.push(u8::from_str_radix(&hex[index..index + 2], 16).ok()?);
            }
            Some((Some(String::from_utf8(bytes).ok()?), profile.to_owned()))
        }
        _ if valid_profile_name(rest) => Some((None, rest.to_owned())),
        _ => None,
    }
}

/// Open (or focus) the window that owns one Hermes profile. The optional conversation is a
/// notification target: the page selects it once its own history has loaded.
pub(crate) fn open_profile_window(
    app: &AppHandle,
    connection_id: Option<&str>,
    profile: &str,
    conversation_id: Option<&str>,
) -> Result<OpenedProfileWindow, AppError> {
    let profile = profile.trim();
    if !valid_profile_name(profile) {
        return Err(AppError::new(
            "E_HERMES_PROFILE_NAME",
            "Invalid profile name for a new window.",
        ));
    }
    let connection = connection_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("local");
    let label = profile_window_label(connection, profile);
    if let Some(window) = app.get_webview_window(&label) {
        let state = existing_profile_window_state(
            window.is_visible().unwrap_or(false),
            window.is_minimized().unwrap_or(false),
        );
        return Ok(OpenedProfileWindow {
            window,
            state,
            profile: profile.to_owned(),
            connection: connection.to_owned(),
        });
    }
    let url = profile_window_url(profile, connection, conversation_id);
    WebviewWindowBuilder::new(app, label, WebviewUrl::App(url.into()))
        .title(format!("Hermes · {profile}"))
        .inner_size(1200.0, 820.0)
        .min_inner_size(900.0, 640.0)
        .visible(false)
        .focused(false)
        .on_page_load(|window, payload| {
            if !matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
                return;
            }
            // HermesProfileShell reveals the window after its initial view is painted. Keep a
            // fallback for a failed page script, without flashing the empty webview first.
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(REVEAL_FALLBACK).await;
                if window.is_visible().is_ok_and(|visible| !visible) {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            });
        })
        .build()
        .map(|window| OpenedProfileWindow {
            window,
            state: ProfileWindowState::Created,
            profile: profile.to_owned(),
            connection: connection.to_owned(),
        })
        .map_err(window_error)
}

fn existing_profile_window_state(visible: bool, minimized: bool) -> ProfileWindowState {
    if visible || minimized {
        ProfileWindowState::ExistingReady
    } else {
        ProfileWindowState::AwaitingRender
    }
}

fn profile_window_url(profile: &str, connection: &str, conversation_id: Option<&str>) -> String {
    let mut url = format!(
        "index.html?profile={}&connection={}",
        urlencoding::encode(profile),
        urlencoding::encode(connection)
    );
    if let Some(conversation_id) = conversation_id.map(str::trim).filter(|id| !id.is_empty()) {
        url.push_str("&conversation=");
        url.push_str(&urlencoding::encode(conversation_id));
    }
    url.push_str("#/assistant");
    url
}

fn conversation_target_url(
    mut url: Url,
    profile: &str,
    connection: &str,
    conversation_id: &str,
) -> Url {
    url.query_pairs_mut()
        .clear()
        .append_pair("profile", profile)
        .append_pair("connection", connection)
        .append_pair("conversation", conversation_id);
    url.set_fragment(Some("/assistant"));
    url
}

fn window_error(error: impl std::fmt::Display) -> AppError {
    AppError::new("E_HERMES_WINDOW", "Could not open the profile window.")
        .with_detail(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_profile_on_two_connections_gets_distinct_labels() {
        let local = profile_window_label("local", "default");
        let panel = profile_window_label("panel-1", "default");
        assert_ne!(local, panel);
        assert!(local.starts_with(PROFILE_WINDOW_PREFIX));
        assert!(super::valid_profile_name("default"));
    }

    #[test]
    fn parses_new_labels_and_legacy_profile_only_labels() {
        let label = profile_window_label("panel:work/us", "research");
        assert_eq!(
            profile_window_identity(&label),
            Some((Some("panel:work/us".to_owned()), "research".to_owned()))
        );
        assert_eq!(
            profile_window_identity("hermes-profile-research"),
            Some((None, "research".to_owned()))
        );
        assert_eq!(profile_window_identity("main"), None);
        assert_eq!(profile_window_identity("hermes-profile-"), None);
    }

    #[test]
    fn only_visible_or_minimized_existing_windows_are_ready_to_restore() {
        assert_eq!(
            existing_profile_window_state(true, false),
            ProfileWindowState::ExistingReady
        );
        assert_eq!(
            existing_profile_window_state(false, true),
            ProfileWindowState::ExistingReady
        );
        assert_eq!(
            existing_profile_window_state(true, true),
            ProfileWindowState::ExistingReady
        );
        assert_eq!(
            existing_profile_window_state(false, false),
            ProfileWindowState::AwaitingRender
        );
    }

    #[test]
    fn notification_conversation_is_part_of_the_initial_profile_url() {
        let url = profile_window_url("research", "panel:work/us", Some("chat 42"));
        assert!(url.starts_with("index.html?profile=research&connection=panel%3Awork%2Fus"));
        assert!(url.contains("&conversation=chat%2042"));
        assert!(url.ends_with("#/assistant"));
    }

    #[test]
    fn constructing_window_gets_the_conversation_in_its_reloaded_url() {
        let base =
            Url::parse("tauri://localhost/index.html?profile=research&connection=local#/settings")
                .unwrap();
        let url = conversation_target_url(base, "research", "panel:work/us", "chat 42");
        assert_eq!(url.path(), "/index.html");
        assert_eq!(
            url.query_pairs().collect::<Vec<_>>(),
            vec![
                ("profile".into(), "research".into()),
                ("connection".into(), "panel:work/us".into()),
                ("conversation".into(), "chat 42".into()),
            ]
        );
        assert_eq!(url.fragment(), Some("/assistant"));
    }

    #[test]
    fn profile_windows_may_reveal_themselves_after_rendering() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/hermes-profile.json")).unwrap();
        assert_eq!(
            capability["windows"],
            serde_json::json!(["hermes-profile-*"])
        );
        let permissions = capability["permissions"].as_array().unwrap();
        for permission in ["core:window:allow-show", "core:window:allow-set-focus"] {
            assert!(
                permissions.contains(&serde_json::json!(permission)),
                "{permission}"
            );
        }
    }
}
