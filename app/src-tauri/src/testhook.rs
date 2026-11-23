//! The smoke test's hook into the window, in debug builds only (`cfg(debug_assertions)`):
//! release builds have none of this. macOS has no WebDriver for the app's web view, so
//! `tests/app_smoke_mac.py` drives the window through this instead.
//!
//! With `RELAY_TEST_HOOK=<port>` the app listens on 127.0.0.1:<port> for:
//!
//! - `POST /eval`: the body is the body of an async JavaScript function, run in the window;
//!   the answer is its return value as JSON (or `{"error": …}`), within 15 seconds;
//! - `GET /window`: the window's frame on screen in points, and whether it is visible;
//! - `GET /tray`: the tray state, its first line and whether sharing is paused;
//! - `POST /menu/<id>`: as if that tray menu item was clicked (`open`, `pause`, `quit`);
//! - `POST /close`: as if the window's close button was clicked;
//! - `POST /place`: moves the window to the screen's top left (clear of notifications).

use crate::engine::Engine;
use crate::{logic, MAIN};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Manager};

type Waiting = Mutex<HashMap<u64, mpsc::Sender<String>>>;

static WAITING: std::sync::OnceLock<Waiting> = std::sync::OnceLock::new();

fn waiting() -> &'static Waiting {
    WAITING.get_or_init(Default::default)
}

/// The window's answer to one `/eval`.
#[tauri::command]
pub fn test_hook_put(id: u64, value: String) {
    if let Some(tx) = waiting().lock().unwrap().remove(&id) {
        let _ = tx.send(value);
    }
}

pub fn start(app: &AppHandle) {
    let Some(port) = std::env::var("RELAY_TEST_HOOK")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
    else {
        return;
    };
    let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) else {
        eprintln!("test hook: port {port} is taken");
        return;
    };
    relay_core::say(&format!("test hook on 127.0.0.1:{port} (debug build)"));
    let app = app.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let app = app.clone();
            std::thread::spawn(move || {
                let _ = serve(&app, stream);
            });
        }
    });
}

fn serve(app: &AppHandle, mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut length = 0;
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let answer = match (method, path) {
        ("POST", "/eval") => eval(app, &String::from_utf8_lossy(&body)),
        ("GET", "/window") => window(app),
        ("GET", "/tray") => tray(app),
        ("POST", "/close") => match app.get_webview_window(MAIN) {
            Some(w) => json!({"ok": w.close().is_ok()}),
            None => json!({"error": "no window"}),
        },
        ("POST", "/place") => match app.get_webview_window(MAIN) {
            Some(w) => {
                json!({"ok": w.set_position(tauri::LogicalPosition::new(24.0, 32.0)).is_ok()})
            }
            None => json!({"error": "no window"}),
        },
        ("POST", p) if p.starts_with("/menu/") => {
            crate::menu_event(app, &p["/menu/".len()..]);
            json!({"ok": true})
        }
        _ => json!({"error": "unknown"}),
    };
    let text = answer.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )
}

fn eval(app: &AppHandle, js: &str) -> Value {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(w) = app.get_webview_window(MAIN) else {
        return json!({"error": "no window"});
    };
    let (tx, rx) = mpsc::channel();
    waiting().lock().unwrap().insert(id, tx);
    let script = format!(
        "(async () => {{ let out; try {{ out = JSON.stringify(await (async () => {{ {js}\n }})()); }} \
         catch (e) {{ out = JSON.stringify({{error: String(e)}}); }} \
         window.__TAURI__.core.invoke('test_hook_put', {{id: {id}, value: out === undefined ? 'null' : out}}); }})()"
    );
    if let Err(e) = w.eval(&script) {
        waiting().lock().unwrap().remove(&id);
        return json!({"error": e.to_string()});
    }
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(v) => serde_json::from_str(&v).unwrap_or(Value::Null),
        Err(_) => {
            waiting().lock().unwrap().remove(&id);
            json!({"error": "no answer from the window"})
        }
    }
}

fn window(app: &AppHandle) -> Value {
    let Some(w) = app.get_webview_window(MAIN) else {
        return json!({"error": "no window"});
    };
    let scale = w.scale_factor().unwrap_or(1.0);
    let pos = w.outer_position().map(|p| p.to_logical::<f64>(scale));
    let size = w.outer_size().map(|s| s.to_logical::<f64>(scale));
    match (pos, size) {
        (Ok(p), Ok(s)) => json!({
            "x": p.x, "y": p.y, "w": s.width, "h": s.height, "scale": scale,
            "visible": w.is_visible().unwrap_or(false),
        }),
        _ => json!({"error": "no frame"}),
    }
}

fn tray(app: &AppHandle) -> Value {
    let engine = app.state::<Arc<Engine>>();
    let status = engine.status();
    let state = logic::tray_state(&status);
    // Where the icon is, in points (macOS: in the menu bar), for a screenshot.
    let rect = app
        .state::<crate::Tray>()
        .icon
        .rect()
        .ok()
        .flatten()
        .map(|r| {
            let scale = app
                .get_webview_window(MAIN)
                .and_then(|w| w.scale_factor().ok())
                .unwrap_or(1.0);
            let p = r.position.to_logical::<f64>(scale);
            let s = r.size.to_logical::<f64>(scale);
            json!({"x": p.x, "y": p.y, "w": s.width, "h": s.height})
        });
    json!({
        "state": format!("{state:?}"),
        "headline": engine.headline(),
        "paused": status.paused_by_owner,
        "rect": rect,
    })
}
