use super::{POPOVER_LABEL, POPOVER_ROUTE, sampler::Sampler, types::*};
use crate::AppError;
use std::sync::{Arc, Mutex};
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
impl Rect {
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub item: Rect,
    pub visible: Rect,
}
impl Anchor {
    #[cfg(target_os = "macos")]
    pub fn new(item: objc2_foundation::NSRect, visible: objc2_foundation::NSRect) -> Self {
        let rect = |r: objc2_foundation::NSRect| Rect {
            x: r.origin.x,
            y: r.origin.y,
            width: r.size.width,
            height: r.size.height,
        };
        Self {
            item: rect(item),
            visible: rect(visible),
        }
    }
}
pub fn position(anchor: Anchor, width: f64, height: f64) -> (f64, f64) {
    let screen = anchor.visible;
    let x = (anchor.item.x + anchor.item.width / 2.0 - width / 2.0)
        .clamp(screen.x, (screen.x + screen.width - width).max(screen.x));
    let y = (anchor.item.y - height - 4.0)
        .clamp(screen.y, (screen.y + screen.height - height).max(screen.y));
    (x, y)
}
#[derive(Default)]
struct State {
    view: Option<MonitorPopoverView>,
    anchor: Option<Anchor>,
    ready: bool,
    wanted: bool,
    generation: u64,
    shown: bool,
}
impl State {
    /// Toggle requested visibility, including before the first webview mount.
    fn click(&mut self, view: MonitorPopoverView, anchor: Anchor) -> bool {
        // The combined item's visible metric changes while the panel is open; clicking the same item
        // must still close it rather than being treated as a different source.
        let same_view = self.view.as_ref().is_some_and(|current| {
            current.combined == view.combined && current.modules == view.modules
        });
        if self.wanted && same_view {
            self.hide();
            return false;
        }
        self.view = Some(view);
        self.anchor = Some(anchor);
        self.wanted = true;
        self.generation = self.generation.wrapping_add(1);
        true
    }

    fn hide(&mut self) {
        self.wanted = false;
        self.shown = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn can_present(&self, generation: u64) -> bool {
        self.ready && self.wanted && self.generation == generation
    }
}
#[derive(Default)]
pub struct Popover(Mutex<State>);
fn error() -> AppError {
    AppError::new("E_UNKNOWN", "monitor_popover")
}
fn cancel<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(sampler) = app.try_state::<Arc<Sampler>>() {
        sampler.remove_window(POPOVER_LABEL);
        sampler.set_window_visible(POPOVER_LABEL, false);
    }
}
pub(crate) fn wants_visible(app: &tauri::AppHandle) -> bool {
    app.try_state::<Popover>()
        .is_some_and(|popover| popover.0.lock().is_ok_and(|state| state.wanted))
}
pub fn hide<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(state) = app.try_state::<Popover>()
        && let Ok(mut state) = state.0.lock()
    {
        state.hide();
    }
    cancel(app);
    if let Some(window) = app.get_webview_window(POPOVER_LABEL) {
        let _ = window.hide();
    }
}
pub fn click(
    app: &tauri::AppHandle,
    view: MonitorPopoverView,
    anchor: Anchor,
) -> Result<(), AppError> {
    crate::tray::hide(app);
    let popover = app.state::<Popover>();
    {
        let mut state = popover.0.lock().map_err(|_| error())?;
        if !state.click(view, anchor) {
            drop(state);
            hide(app);
            return Ok(());
        }
    }
    // Every module shares one webview; switching never navigates or reloads it.
    if app.get_webview_window(POPOVER_LABEL).is_none() {
        let handle = app.clone();
        let window =
            WebviewWindowBuilder::new(app, POPOVER_LABEL, WebviewUrl::App(POPOVER_ROUTE.into()))
                .inner_size(360.0, 400.0)
                .decorations(false)
                .transparent(true)
                .shadow(false)
                .always_on_top(true)
                .visible(false)
                .focused(false)
                .accept_first_mouse(true)
                .resizable(false)
                .skip_taskbar(true)
                .on_page_load(move |webview, payload| {
                    if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
                        let app = handle.clone();
                        let source = webview.clone();
                        tauri::async_runtime::spawn(async move {
                            // Same deferred mount boundary as the existing main Router; do not emit into an unmounted Vue app.
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            let ui = app.clone();
                            let _ = app.run_on_main_thread(move || {
                                let sampler = ui.state::<Arc<Sampler>>();
                                if !super::window_instance(&source).is_ok_and(|token| {
                                    sampler.window_instance_active(POPOVER_LABEL, token)
                                }) {
                                    return;
                                }
                                if let Some(state) = ui.try_state::<Popover>()
                                    && let Ok(mut state) = state.0.lock()
                                {
                                    state.ready = true;
                                }
                                let _ = present(&ui);
                            });
                        });
                    }
                })
                .build()
                .map_err(|_| error())?;
        #[cfg(target_os = "macos")]
        crate::tray::panel::configure(&window);
        let sampler = app.state::<Arc<Sampler>>().inner().clone();
        let instance = super::register_window(&window, &sampler)?;
        sampler.set_window_visible(POPOVER_LABEL, false);
        let handle = app.clone();
        window.on_window_event(move |event| match event {
            #[cfg(not(target_os = "macos"))]
            tauri::WindowEvent::Focused(false) => {
                if handle
                    .get_webview_window(POPOVER_LABEL)
                    .is_some_and(|w| w.is_visible().unwrap_or(false))
                {
                    hide(&handle);
                }
            }
            tauri::WindowEvent::Destroyed => {
                // A delayed event from an old instance must not reset a replacement popover.
                if !sampler.window_instance_matches(POPOVER_LABEL, instance) {
                    return;
                }
                if let Some(state) = handle.try_state::<Popover>()
                    && let Ok(mut state) = state.0.lock()
                {
                    *state = State::default();
                }
            }
            tauri::WindowEvent::Resized(_) | tauri::WindowEvent::ScaleFactorChanged { .. } => {
                let ui = handle.clone();
                let _ = handle.run_on_main_thread(move || {
                    let _ = reposition(&ui);
                });
            }
            _ => {}
        });
    }
    present(app)
}
fn present(app: &tauri::AppHandle) -> Result<(), AppError> {
    use tauri_specta::Event;
    let (view, generation) = {
        let state = app.state::<Popover>();
        let state = state.0.lock().map_err(|_| error())?;
        if !state.ready || !state.wanted {
            return Ok(());
        }
        (state.view.clone().ok_or_else(error)?, state.generation)
    };
    let window = app.get_webview_window(POPOVER_LABEL).ok_or_else(error)?;
    // The minimal popover capability cannot call localeGet. Replay the existing locale event
    // after mount so its shared locale listener receives the current value before the panel shows.
    if let Some(core) = app.try_state::<Arc<crate::core::DesktopCore>>()
        && let Ok(settings) = core.current_settings()
    {
        let _ = crate::events::LocaleEvent(crate::model::LocaleChanged {
            locale: settings.locale,
        })
        .emit_to(app, POPOVER_LABEL);
    }
    // The content event is strictly emitted before show; a delayed show lets queued JS apply it.
    crate::events::MonitorPopover(view)
        .emit_to(app, POPOVER_LABEL)
        .map_err(|_| error())?;
    reposition(app)?;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(32)).await;
        let ui = app.clone();
        let _ = app.run_on_main_thread(move || {
            let state = ui.state::<Popover>();
            let Ok(mut state) = state.0.lock() else {
                return;
            };
            if state.can_present(generation) {
                state.shown = true;
                drop(state);
                #[cfg(target_os = "macos")]
                if let Err(error) = crate::tray::panel::show(&window) {
                    log::warn!("Monitor panel failed: {}", error.code);
                    hide(&ui);
                    return;
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
                // Nonactivating panels do not rely on Focused(true) to resume sampling.
                ui.state::<Arc<Sampler>>()
                    .set_window_visible(POPOVER_LABEL, true);
            }
        });
    });
    Ok(())
}
pub fn reposition(app: &tauri::AppHandle) -> Result<(), AppError> {
    let anchor = app.state::<Popover>().0.lock().map_err(|_| error())?.anchor;
    let Some(anchor) = anchor else {
        return Ok(());
    };
    let Some(window) = app.get_webview_window(POPOVER_LABEL) else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    {
        // AppKit coordinates are logical points across all screens; avoid global physical-pixel conversion on mixed DPI.
        let pointer = window.ns_window().map_err(|_| error())?;
        let native = unsafe { &*pointer.cast::<objc2_app_kit::NSWindow>() };
        let size = native.frame().size;
        let (x, y) = position(anchor, size.width, size.height);
        native.setFrameOrigin(objc2_foundation::NSPoint::new(x, y));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (anchor, window);
    }
    Ok(())
}
pub fn main_route(target: MonitorMainTarget, module: Option<MonitorModule>) -> String {
    match target {
        MonitorMainTarget::Settings => "/settings/monitor".into(),
        MonitorMainTarget::Detail => module
            .map(|m| format!("/monitor?detail={}", m.key()))
            .unwrap_or_else(|| "/monitor".into()),
    }
}
pub fn open_main<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    target: MonitorMainTarget,
    module: Option<MonitorModule>,
) -> Result<(), AppError> {
    let route = main_route(target, module);
    // Fail before changing any panel: a missing router or main window must leave the popover visible so its
    // error line can explain the failed jump.
    let router = app
        .try_state::<Arc<crate::deeplink::Router>>()
        .ok_or_else(|| AppError::new("E_UNKNOWN", "deeplink_router"))?;
    if app.get_webview_window("main").is_none() {
        return Err(AppError::new("E_UNKNOWN", "main_window_missing"));
    }
    // Present the main window before hiding this panel. The popover is the only surface left to report an
    // error, so it must still be on screen if showing the window fails; on success it closes after.
    crate::resident::set_activation(app, false);
    crate::tray::hide(app);
    crate::deeplink::show_main_window(app)?;
    router.deliver(&route)?;
    hide(app);
    Ok(())
}

/// Native occlusion notification covers direct frontend hide calls that have no Tauri visibility event.
pub fn cancel_if_hidden(app: &tauri::AppHandle) {
    let shown = app
        .try_state::<Popover>()
        .is_some_and(|p| p.0.lock().is_ok_and(|s| s.shown));
    if shown
        && app
            .get_webview_window(POPOVER_LABEL)
            .is_some_and(|w| !w.is_visible().unwrap_or(false))
    {
        hide(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn view(module: MonitorModule) -> MonitorPopoverView {
        MonitorPopoverView {
            modules: vec![module],
            selected: module,
            combined: false,
        }
    }

    fn anchor(x: f64) -> Anchor {
        Anchor {
            item: Rect {
                x,
                y: 900.0,
                width: 30.0,
                height: 24.0,
            },
            visible: Rect {
                x: -1440.0,
                y: 0.0,
                width: 1440.0,
                height: 900.0,
            },
        }
    }

    #[test]
    fn open_main_reports_a_missing_router_before_touching_the_panel() {
        let app = tauri::test::mock_app();
        let error = open_main(
            app.handle(),
            MonitorMainTarget::Detail,
            Some(MonitorModule::Sensors),
        )
        .unwrap_err();
        assert_eq!(error.code, "E_UNKNOWN");
        assert_eq!(error.message, "deeplink_router");
    }

    #[test]
    fn open_main_reports_a_missing_main_window_instead_of_succeeding() {
        let app = tauri::test::mock_app();
        app.manage(crate::deeplink::Router::new(
            Arc::new(|_| {}),
            Arc::new(|| {}),
        ));
        let error = open_main(app.handle(), MonitorMainTarget::Settings, None).unwrap_err();
        assert_eq!(error.message, "main_window_missing");
    }

    #[test]
    fn repeated_click_cancels_even_before_mount_or_delayed_show() {
        let mut state = State::default();
        assert!(state.click(view(MonitorModule::Cpu), anchor(-80.0)));
        let first = state.generation;
        assert!(!state.can_present(first));
        assert!(!state.click(view(MonitorModule::Cpu), anchor(-80.0)));
        state.ready = true;
        assert!(!state.can_present(first));
        assert!(!state.wanted);
        assert!(!state.shown);
        assert!(state.click(view(MonitorModule::Cpu), anchor(-80.0)));
        assert!(state.can_present(state.generation));
        state.shown = true;
        assert!(!state.click(view(MonitorModule::Cpu), anchor(-80.0)));
        assert!(!state.shown);
    }

    #[test]
    fn switching_modules_keeps_the_window_and_invalidates_old_presentation() {
        let mut state = State {
            ready: true,
            ..State::default()
        };
        state.click(view(MonitorModule::Cpu), anchor(-80.0));
        state.shown = true;
        let cpu = state.generation;
        assert!(state.click(view(MonitorModule::Memory), anchor(-150.0)));
        assert!(state.shown);
        assert_eq!(state.view, Some(view(MonitorModule::Memory)));
        assert_eq!(state.anchor, Some(anchor(-150.0)));
        assert!(!state.can_present(cpu));
        assert!(state.can_present(state.generation));
    }

    #[test]
    fn combined_item_toggles_after_its_rotating_metric_changes() {
        let mut state = State {
            ready: true,
            ..State::default()
        };
        let combined = |selected| MonitorPopoverView {
            modules: vec![MonitorModule::Cpu, MonitorModule::Memory],
            selected,
            combined: true,
        };
        assert!(state.click(combined(MonitorModule::Cpu), anchor(-80.0)));
        state.shown = true;
        assert!(!state.click(combined(MonitorModule::Memory), anchor(-80.0)));
        assert!(!state.wanted);
        assert!(!state.shown);
    }

    #[test]
    fn outside_escape_or_updates_switch_cannot_resurrect_a_pending_monitor_show() {
        let mut state = State {
            ready: true,
            ..State::default()
        };
        state.click(view(MonitorModule::Cpu), anchor(-80.0));
        let pending = state.generation;
        state.hide();
        assert!(!state.can_present(pending));
        assert!(!state.wanted);
        state.click(view(MonitorModule::Cpu), anchor(-80.0));
        assert!(!state.can_present(pending));
        assert!(state.can_present(state.generation));
    }

    #[test]
    fn status_hit_testing_uses_logical_coordinates_on_offset_screens() {
        let item = anchor(-80.0).item;
        assert!(item.contains(-80.0, 900.0));
        assert!(item.contains(-65.0, 912.0));
        assert!(!item.contains(-50.0, 912.0));
        assert!(!item.contains(-65.0, 899.0));
        let below = Rect {
            x: 0.0,
            y: -1100.0,
            width: 40.0,
            height: 24.0,
        };
        assert!(below.contains(20.0, -1088.0));
        assert!(!below.contains(40.0, -1088.0));
    }
}
