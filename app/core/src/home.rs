//! What an app home holds, resolved once for one look at it: the window and the tray ask many
//! questions about the same few files, and all of them must get one answer.

use crate::circle::{self, Mode, Saved};
use crate::config::{self, Device, Paths};
use crate::engine::AppFile;
use crate::stamp::Cache;
use std::sync::Arc;

/// `app.json` as read.
#[derive(Default)]
struct App {
    file: Arc<AppFile>,
    /// The gateway it names, known even when the rest is not understood.
    gateway: String,
}

/// For showing only: see [`crate::stamp`].
pub(crate) struct Home {
    /// `app.json`; the defaults when there is none.
    pub app: Arc<AppFile>,
    /// Every saved gateway, usable or not.
    pub gateways: Vec<String>,
    pub active_gateway: Option<String>,
    /// The folder of the active gateway, or the app home.
    pub gateway: Paths,
    /// There is a `device.json` in it, usable or not.
    pub has_device: bool,
    /// The device it joined as, when its key is there too.
    pub device: Option<Arc<Device>>,
    /// Every saved circle, readable or not.
    pub circles: Vec<String>,
    pub active_circle: Option<String>,
    /// The active circle, when its file is readable.
    pub circle: Option<Arc<Saved>>,
    pub mode: Mode,
}

impl Home {
    pub fn read(base: &Paths) -> Home {
        static APPS: Cache<App> = Cache::new();
        let app = APPS
            .get(&base.home.join("app.json"), |raw| {
                Some(App {
                    file: Arc::new(serde_json::from_slice(raw).unwrap_or_default()),
                    gateway: serde_json::from_slice(raw)
                        .map(|v| config::saved_gateway_id(&v))
                        .unwrap_or_default(),
                })
            })
            .unwrap_or_default();

        let gateways = config::list_gateway_ids(base);
        let active_gateway = config::has_gateway(base, &app.gateway)
            .then(|| app.gateway.clone())
            .or_else(|| gateways.first().cloned());
        let gateway = active_gateway
            .as_deref()
            .and_then(|id| config::gateway_paths(base, id).ok())
            .unwrap_or_else(|| base.clone());
        let has_device = gateway.device().exists();
        let device = config::joined(&gateway);

        let circles = circle::circle_ids(base);
        let active_circle = circle::pick_circle(base, &app.file.active_circle, || circles.clone());
        let circle = active_circle
            .as_deref()
            .and_then(|id| circle::saved(base, id));

        let mode = circle::mode_of(
            has_device,
            device.is_some(),
            active_circle.is_some(),
            circle.is_some(),
            app.file.active_connection,
        );
        Home {
            app: app.file.clone(),
            gateways,
            active_gateway,
            gateway,
            has_device,
            device,
            circles,
            active_circle,
            circle,
            mode,
        }
    }

    /// The active gateway's ID, as `app.json` keys its settings.
    pub fn gateway_id(&self) -> &str {
        self.active_gateway.as_deref().unwrap_or("default")
    }
}
