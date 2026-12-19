//! Agent Relay desktop app (build plan M4): a window with first run and three tabs, a tray
//! icon with four states, and relay-core's sharing and local proxy running in-process.
//!
//! - [`engine`]: the work (join, first-run preview, one relay-core session).
//! - [`logic`]: owner shares and the tray state, with no UI in them.
//! - [`zip`]: the archive "Send logs" saves.
//!
//! - [`update`]: updates from the gateway the app joined, checked against the built-in key.
//!
//! Plugins: single instance first (a second launch forwards its `relay://` link and shows
//! the window), deep link, autostart (`--hidden` at login; a LaunchAgent on macOS), and the
//! updater when the build has a public key (`app/build-linux.sh` and `app/build-macos.sh`
//! set it).
//!
//! On macOS the tray is a menu-bar item with template icons (`tray-mac-*.png`, black and
//! alpha only, which macOS tints for a light or dark menu bar), the Dock icon shows only
//! while the window is open, and clicking the app in Finder or the Dock opens the window.

#[cfg(debug_assertions)]
mod testhook;
pub mod update;
pub use relay_core::{engine, logic, zip};

use engine::Engine;
use relay_core::config::{self, Paths};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt as _};
use tauri_plugin_deep_link::DeepLinkExt as _;

pub(crate) const MAIN: &str = "main";

fn tray_icon(state: logic::Tray) -> Image<'static> {
    #[cfg(target_os = "macos")]
    let bytes: &[u8] = match state {
        logic::Tray::Sharing => include_bytes!("../icons/tray-mac-sharing.png"),
        logic::Tray::Paused => include_bytes!("../icons/tray-mac-paused.png"),
        logic::Tray::Attention => include_bytes!("../icons/tray-mac-attention.png"),
        logic::Tray::Offline => include_bytes!("../icons/tray-mac-offline.png"),
    };
    #[cfg(not(target_os = "macos"))]
    let bytes: &[u8] = match state {
        logic::Tray::Sharing => include_bytes!("../icons/tray-sharing.png"),
        logic::Tray::Paused => include_bytes!("../icons/tray-paused.png"),
        logic::Tray::Attention => include_bytes!("../icons/tray-attention.png"),
        logic::Tray::Offline => include_bytes!("../icons/tray-offline.png"),
    };
    Image::from_bytes(bytes).expect("tray icons are valid PNG files")
}

/// The tray and its menu items, to change their text as the state changes.
pub(crate) struct Tray {
    pub(crate) icon: TrayIcon,
    headline: MenuItem<tauri::Wry>,
    pause: MenuItem<tauri::Wry>,
    last: Mutex<Option<(logic::Tray, String, bool)>>,
}

/// Whether the tray icons are macOS template images.
const TEMPLATE_ICONS: bool = cfg!(target_os = "macos");

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN) {
        #[cfg(target_os = "macos")]
        let _ = app.set_dock_visibility(true);
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn is_join_link(url: &str) -> bool {
    url.starts_with("relay://join/")
}

fn offer(app: &AppHandle, url: String) {
    if !is_join_link(&url) {
        return;
    }
    let engine = app.state::<Arc<Engine>>().inner().clone();
    tauri::async_runtime::spawn(async move { engine.offer_link(url).await });
    show(app);
}

/// Redraws the tray when the state, the first line or pause changed. Called only from the
/// tray loop, off the main thread: the tray calls wait for the main thread, so a command or
/// menu handler (which run on it) only wakes the loop through `Engine::changed`.
fn refresh_tray(app: &AppHandle) {
    let engine = app.state::<Arc<Engine>>();
    let tray = app.state::<Tray>();
    let status = engine.status();
    let state = logic::tray_state(&status);
    let headline = engine.headline();
    let paused = status.paused_by_owner;
    let now = (state, headline.clone(), paused);
    {
        let mut last = tray.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(&now) {
            return;
        }
        *last = Some(now);
    }
    let _ = tray.icon.set_icon(Some(tray_icon(state)));
    if TEMPLATE_ICONS {
        let _ = tray.icon.set_icon_as_template(true);
    }
    let _ = tray
        .icon
        .set_tooltip(Some(format!("Agent Relay · {headline}")));
    let _ = tray.headline.set_text(&headline);
    let _ = tray.pause.set_text(if paused {
        "Resume sharing"
    } else {
        "Pause sharing"
    });
    let _ = tray.pause.set_enabled(status.shares && status.running);
}

/// A tray menu item was clicked.
fn menu_event(app: &AppHandle, id: &str) {
    match id {
        "open" => show(app),
        "pause" => {
            let engine = app.state::<Arc<Engine>>().inner().clone();
            let next_paused = !engine.paused();
            if relay_core::circle::detect_mode(&engine.paths) == relay_core::circle::Mode::Circle {
                tauri::async_runtime::spawn(async move {
                    let _ = engine
                        .circle(serde_json::json!({"op": "pause", "paused": next_paused}))
                        .await;
                });
            } else {
                let _ = engine.set_paused(next_paused);
            }
        }
        "quit" => quit(app),
        _ => {}
    }
}

/// Stops sharing cleanly, then exits.
fn quit(app: &AppHandle) {
    let app = app.clone();
    let engine = app.state::<Arc<Engine>>().inner().clone();
    tauri::async_runtime::spawn(async move {
        relay_core::say("■ quit");
        engine.stop().await;
        app.exit(0);
    });
}

// --- Commands the window calls --------------------------------------------------------

// Commands are async so they run on the async runtime, never on the main thread the window
// and the tray need.

#[tauri::command]
async fn view(
    engine: State<'_, Arc<Engine>>,
    updates: State<'_, Arc<update::Updates>>,
    app: AppHandle,
    midnight: f64,
) -> Result<Value, String> {
    let mut v = engine.view(midnight);
    v["settings"]["autostart"] = Value::Bool(app.autolaunch().is_enabled().unwrap_or(false));
    v["update"] = updates.view();
    Ok(v)
}

#[tauri::command]
async fn check_update(
    engine: State<'_, Arc<Engine>>,
    updates: State<'_, Arc<update::Updates>>,
    app: AppHandle,
) -> Result<Value, String> {
    let target = engine
        .update_target()
        .ok_or("Updates are turned off (or join a gateway first).")?;
    Ok(updates.refresh(&app, &target).await)
}

/// Installs the newer signed release from the configured update server and restarts into it.
#[tauri::command]
async fn install_update(
    engine: State<'_, Arc<Engine>>,
    updates: State<'_, Arc<update::Updates>>,
    app: AppHandle,
) -> Result<(), String> {
    let target = engine
        .update_target()
        .ok_or("Updates are turned off (or join a gateway first).")?;
    if updates.install(&app, &target).await? {
        relay_core::say("■ updated, restarting");
        engine.stop().await;
        app.restart();
    }
    Ok(())
}

#[tauri::command]
async fn set_update_source(
    engine: State<'_, Arc<Engine>>,
    updates: State<'_, Arc<update::Updates>>,
    app: AppHandle,
    source: String,
    url: Option<String>,
) -> Result<(), String> {
    engine.set_update_source(&source, url)?;
    updates.reset();
    if let Some(target) = engine.update_target() {
        let updates = updates.inner().clone();
        tauri::async_runtime::spawn(async move {
            updates.refresh(&app, &target).await;
        });
    }
    Ok(())
}

#[tauri::command]
async fn circle(engine: State<'_, Arc<Engine>>, action: Value) -> Result<Value, String> {
    engine.inner().clone().circle(action).await
}

#[tauri::command]
async fn switch_connection(
    engine: State<'_, Arc<Engine>>,
    target: String,
    circle_id: Option<String>,
    gateway_id: Option<String>,
) -> Result<(), String> {
    engine
        .inner()
        .clone()
        .switch_connection(&target, gateway_id.or(circle_id))
        .await
}

#[tauri::command]
async fn join(engine: State<'_, Arc<Engine>>, link: String, name: String) -> Result<(), String> {
    engine.inner().clone().join(link, name).await
}

#[tauri::command]
async fn leave_relay(
    engine: State<'_, Arc<Engine>>,
    gateway_id: Option<String>,
) -> Result<(), String> {
    engine.leave_gateway(gateway_id.as_deref()).await
}

#[tauri::command]
async fn cancel_join(engine: State<'_, Arc<Engine>>) -> Result<(), String> {
    engine.cancel_join();
    Ok(())
}

#[tauri::command]
async fn clear_notice(engine: State<'_, Arc<Engine>>) -> Result<(), String> {
    engine.clear_notice();
    Ok(())
}

#[tauri::command]
async fn resolve_conflict(engine: State<'_, Arc<Engine>>, keep: String) -> Result<(), String> {
    engine.inner().clone().resolve_conflict(&keep).await
}

#[tauri::command]
async fn pending_revocation_link(
    engine: State<'_, Arc<Engine>>,
    id: String,
) -> Result<String, String> {
    engine.pending_revocation_link(&id)
}

#[tauri::command]
async fn dismiss_revocation(engine: State<'_, Arc<Engine>>, id: String) -> Result<(), String> {
    engine.dismiss_revocation(&id)
}

#[tauri::command]
async fn start(
    engine: State<'_, Arc<Engine>>,
    app: AppHandle,
    shares: Option<Value>,
    keep_fresh: bool,
    autostart: bool,
) -> Result<(), String> {
    let _ = if autostart {
        app.autolaunch().enable()
    } else {
        app.autolaunch().disable()
    };
    engine.inner().clone().start(shares, keep_fresh).await
}

#[tauri::command]
async fn set_paused(engine: State<'_, Arc<Engine>>, paused: bool) -> Result<(), String> {
    engine.set_paused(paused)
}

#[tauri::command]
async fn set_share(
    engine: State<'_, Arc<Engine>>,
    provider: String,
    window: String,
    value: f64,
) -> Result<(), String> {
    engine.set_share(&provider, &window, value)
}

#[tauri::command]
async fn set_hosted(
    engine: State<'_, Arc<Engine>>,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    engine.inner().clone().set_hosted(&id, enabled).await
}

#[tauri::command]
async fn owner_link(engine: State<'_, Arc<Engine>>, id: String) -> Result<String, String> {
    engine.owner_link(&id)
}

#[tauri::command]
async fn set_login(
    engine: State<'_, Arc<Engine>>,
    id: String,
    enabled: bool,
) -> Result<(), String> {
    engine.inner().clone().set_login(&id, enabled).await
}

#[tauri::command]
async fn add_login(
    engine: State<'_, Arc<Engine>>,
    provider: String,
    path: String,
) -> Result<String, String> {
    engine.add_login(&provider, &path).await
}

#[tauri::command]
async fn set_login_share(
    engine: State<'_, Arc<Engine>>,
    id: String,
    window: String,
    value: f64,
) -> Result<(), String> {
    engine.set_login_share(&id, &window, value).await
}

#[tauri::command]
async fn set_keep_fresh(engine: State<'_, Arc<Engine>>, on: bool) -> Result<(), String> {
    engine.inner().clone().set_keep_fresh(on).await
}

#[tauri::command]
async fn set_autostart(app: AppHandle, on: bool) -> Result<(), String> {
    let a = app.autolaunch();
    if on { a.enable() } else { a.disable() }.map_err(|e| e.to_string())
}

#[tauri::command]
async fn send_logs(engine: State<'_, Arc<Engine>>) -> Result<String, String> {
    let engine = engine.inner().clone();
    engine.send_logs().await
}

#[tauri::command]
async fn ask_donors(engine: State<'_, Arc<Engine>>) -> Result<Value, String> {
    let engine = engine.inner().clone();
    engine.ask_donors().await
}

#[tauri::command]
async fn account_check(
    engine: State<'_, Arc<Engine>>,
    client_name: Option<String>,
) -> Result<Value, String> {
    Ok(engine.account_check(client_name).await)
}

/// The whole skill as one text, for "Copy skill" (agents that cannot read files).
#[tauri::command]
fn skill_text() -> String {
    relay_core::skill::text()
}

#[tauri::command]
async fn retry_proxy(engine: State<'_, Arc<Engine>>) -> Result<(), String> {
    engine.inner().clone().retry_proxy().await
}

#[tauri::command]
async fn install_cli(engine: State<'_, Arc<Engine>>) -> Result<String, String> {
    engine
        .install_cli()
        .map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
fn hide_window(app: AppHandle) {
    hide(&app);
}

/// Hides the window; the app stays in the tray (on macOS in the menu bar, out of the Dock).
fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN) {
        let _ = w.hide();
    }
    #[cfg(target_os = "macos")]
    let _ = app.set_dock_visibility(false);
}

pub fn run() {
    // Before any thread: the PATH of the person's terminal, so login renewal finds the
    // agents' commands when the app was opened from the Finder or at login.
    relay_core::launch::adopt_login_path();
    let paths = Paths::from_env();
    // Panics and reported errors are scrubbed and queued, and reach the admin's error
    // tracker through the gateway once connected (relay_core::obs).
    let _errors = relay_core::obs::init(&paths.home, "app");
    let engine = Engine::new(paths);
    if let Err(e) = relay_core::log_to(&engine.log_path()) {
        eprintln!("no log file: {e}");
    }
    relay_core::say(&format!(
        "Agent Relay {} starting on {}",
        config::version(),
        config::os()
    ));
    let hidden = std::env::args().any(|a| a == "--hidden");

    let context = tauri::generate_context!();
    let updater = context
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(Value::as_str)
        .is_some_and(|k| !k.is_empty());

    let mut builder = tauri::Builder::default()
        // First, so a second launch hands over its link and exits before anything else.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show(app)
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ));
    if updater {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    let updates = Arc::new(update::Updates::new(updater));
    builder
        .manage(engine.clone())
        .manage(updates.clone())
        .invoke_handler(tauri::generate_handler![
            view,
            join,
            leave_relay,
            cancel_join,
            clear_notice,
            resolve_conflict,
            switch_connection,
            pending_revocation_link,
            dismiss_revocation,
            circle,
            start,
            set_paused,
            set_share,
            set_login,
            set_hosted,
            owner_link,
            add_login,
            set_login_share,
            set_keep_fresh,
            set_autostart,
            set_update_source,
            check_update,
            install_update,
            send_logs,
            ask_donors,
            account_check,
            skill_text,
            retry_proxy,
            install_cli,
            hide_window,
            #[cfg(debug_assertions)]
            testhook::test_hook_put
        ])
        .on_window_event(|window, event| {
            // Closing the window keeps the app (and sharing) running in the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                hide(window.app_handle());
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            let headline = MenuItem::with_id(app, "headline", "Agent Relay", false, None::<&str>)?;
            let open = MenuItem::with_id(app, "open", "Open Agent Relay", true, None::<&str>)?;
            let pause = MenuItem::with_id(app, "pause", "Pause sharing", false, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &headline,
                    &PredefinedMenuItem::separator(app)?,
                    &open,
                    &pause,
                    &PredefinedMenuItem::separator(app)?,
                    &quit,
                ],
            )?;
            let icon = TrayIconBuilder::with_id("main")
                .icon(tray_icon(logic::Tray::Attention))
                .icon_as_template(TEMPLATE_ICONS)
                .tooltip("Agent Relay")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| menu_event(app, event.id().as_ref()))
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show(tray.app_handle());
                    }
                })
                .build(app)?;
            app.manage(Tray {
                icon,
                headline,
                pause,
                last: Mutex::new(None),
            });

            // Links: the one this process started with, and later ones (a click in the
            // browser, or a second launch forwarded by the single-instance plugin).
            let cold: Vec<String> = app
                .deep_link()
                .get_current()
                .ok()
                .flatten()
                .unwrap_or_default()
                .iter()
                .map(|u| u.to_string())
                .collect();
            let h = handle.clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    offer(&h, url.to_string());
                }
            });

            // Updates: a look at launch, every 6 hours, whenever the configured update server
            // changes, and at once when the gateway says this version is too old. Works for both
            // Gateway and Private Circles users.
            let (e, h) = (engine.clone(), handle.clone());
            tauri::async_runtime::spawn(async move {
                let mut last: Option<std::time::Instant> = None;
                let mut last_target: Option<String> = None;
                let mut upgrade = false;
                loop {
                    let now_upgrade = e.needs_upgrade();
                    let target = e.update_target();
                    let changed = target != last_target;
                    let due = last
                        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(6 * 3600));
                    if let (Some(url), true) =
                        (&target, changed || due || (now_upgrade && !upgrade))
                    {
                        updates.refresh(&h, url).await;
                        last = Some(std::time::Instant::now());
                        last_target = target;
                    } else if target.is_none() && changed {
                        updates.reset();
                        last = None;
                        last_target = None;
                    }
                    upgrade = now_upgrade;
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            });

            let engine = engine.clone();
            let h = handle.clone();
            tauri::async_runtime::spawn(async move {
                engine.boot().await;
                for url in cold {
                    offer(&h, url);
                }
                loop {
                    refresh_tray(&h);
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(1),
                        engine.changed.notified(),
                    )
                    .await;
                }
            });
            #[cfg(debug_assertions)]
            testhook::start(&handle);
            if !hidden {
                show(&handle);
            } else {
                #[cfg(target_os = "macos")]
                let _ = handle.set_dock_visibility(false);
            }
            Ok(())
        })
        .build(context)
        .expect("Agent Relay could not start")
        .run(|app, event| match event {
            // Quit from the app menu (⌘Q) or the Dock: stop sharing cleanly first, as the
            // tray's Quit does. `app.exit` below comes back here with a code and goes through.
            tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } => {
                api.prevent_exit();
                quit(app);
            }
            // macOS: the app opened again from Finder, Launchpad or the Dock.
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => show(app),
            _ => {}
        });
}
