//! The app's own decisions, with no window, tray or socket in them, so they are tested
//! alone: how far a person may lower their share, and which of the four tray states shows.

use policy::{Owner, Provider, Window};
use std::collections::BTreeMap;
use std::time::Duration;

/// Shares per agent and window, in percent of the account.
pub type Shares = BTreeMap<Provider, BTreeMap<Window, f64>>;

/// The admin's shares from `welcome` (`{"claude": {"5h": 20, "week": 10}}`). Anything
/// unknown or outside 0..=100 is dropped.
pub fn admin_shares(v: &serde_json::Value) -> Shares {
    let mut out = Shares::new();
    let Some(obj) = v.as_object() else {
        return out;
    };
    for (p, ws) in obj {
        let (Some(p), Some(ws)) = (Provider::parse(p), ws.as_object()) else {
            continue;
        };
        let got: BTreeMap<Window, f64> = ws
            .iter()
            .filter_map(|(w, x)| {
                let w = Window::parse(w)?;
                let x = x.as_f64()?;
                (x.is_finite() && (0.0..=100.0).contains(&x)).then_some((w, x))
            })
            .collect();
        if !got.is_empty() {
            out.insert(p, got);
        }
    }
    out
}

/// The owner's settings with one share set to `requested`, never above the admin's. A
/// value at (or above) the admin's mark removes the owner's own limit, so the admin's
/// applies. None when the admin shares nothing for that agent and window: there is nothing
/// to lower, and the app must not invent a limit the gateway does not know.
pub fn lower_share(
    owner: &Owner,
    admin: &Shares,
    provider: Provider,
    window: Window,
    requested: f64,
) -> Option<Owner> {
    let cap = *admin.get(&provider)?.get(&window)?;
    if !requested.is_finite() {
        return None;
    }
    let mut next = owner.clone();
    let value = (requested.clamp(0.0, cap) * 10.0).round() / 10.0;
    let entry = next.shares.entry(provider).or_default();
    if value >= cap {
        entry.remove(&window);
    } else {
        entry.insert(window, value);
    }
    if entry.is_empty() {
        next.shares.remove(&provider);
    }
    Some(next)
}

/// Every owner share brought to at most the admin's, and shares for agents or windows the
/// admin does not share dropped: what first run saves before Start.
pub fn clamp_owner(owner: &Owner, admin: &Shares) -> Owner {
    let mut next = Owner {
        paused: owner.paused.clone(),
        shares: Shares::new(),
    };
    for (p, ws) in &owner.shares {
        for (w, v) in ws {
            if let Some(n) = lower_share(&next, admin, *p, *w, *v) {
                next = n;
            }
        }
    }
    next
}

/// The share in effect: the owner's own when lower, else the admin's.
pub fn effective(owner: &Owner, admin: &Shares, provider: Provider, window: Window) -> f64 {
    let cap = admin
        .get(&provider)
        .and_then(|w| w.get(&window))
        .copied()
        .unwrap_or(0.0);
    owner
        .shares
        .get(&provider)
        .and_then(|w| w.get(&window))
        .map_or(cap, |v| v.min(cap))
}

/// Pause or resume every agent this device shares.
pub fn set_paused(owner: &Owner, agents: &[Provider], paused: bool) -> Owner {
    let mut next = owner.clone();
    next.paused.retain(|p| !agents.contains(p));
    if paused {
        next.paused.extend_from_slice(agents);
    }
    next.paused.sort_by_key(|p| p.as_str());
    next.paused.dedup();
    next
}

/// The tray icon's four states (deck slide 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tray {
    /// Connected; sharing, or ready to use the pool.
    Sharing,
    /// The owner or the admin paused sharing.
    Paused,
    /// Something only the person can fix: a login that could not be renewed, an update that
    /// must be installed, a device the gateway refused or removed, or first run not done.
    Attention,
    /// No connection to the gateway for over a minute.
    Offline,
}

impl Tray {
    pub fn as_str(self) -> &'static str {
        match self {
            Tray::Sharing => "sharing",
            Tray::Paused => "paused",
            Tray::Attention => "attention",
            Tray::Offline => "offline",
        }
    }
}

/// How long without a connection before the tray says offline. Shorter gaps are routine
/// reconnects (a gateway restart, Cloudflare's edge).
pub const OFFLINE_AFTER: Duration = Duration::from_secs(60);

/// What the tray state is read from.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Joined and first run finished (Start pressed).
    pub running: bool,
    /// The link stopped for good: refused, removed, or too old.
    pub fatal: bool,
    pub offline_for: Duration,
    /// Agents whose login could not be renewed.
    pub renew_failed: bool,
    /// The device shares (the invite carried "shares").
    pub shares: bool,
    /// Every shared agent paused by the owner.
    pub paused_by_owner: bool,
    /// The admin paused this donor.
    pub paused_by_admin: bool,
}

pub fn tray_state(s: &Status) -> Tray {
    if !s.running || s.fatal {
        return Tray::Attention;
    }
    if s.offline_for >= OFFLINE_AFTER {
        return Tray::Offline;
    }
    if s.shares && s.renew_failed {
        return Tray::Attention;
    }
    if s.shares && (s.paused_by_owner || s.paused_by_admin) {
        return Tray::Paused;
    }
    Tray::Sharing
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn admin() -> Shares {
        admin_shares(
            &json!({"claude": {"5h": 20, "week": 10}, "codex": {"5h": 50}, "x": {"5h": 5}}),
        )
    }

    #[test]
    fn admin_shares_parse_and_drop_the_unknown() {
        let a = admin_shares(
            &json!({"claude": {"5h": 20, "week": 101, "day": 3}, "nope": {"5h": 1}, "codex": 7}),
        );
        assert_eq!(a.len(), 1);
        assert_eq!(a[&Provider::Claude].get(&Window::FiveHour), Some(&20.0));
        assert_eq!(a[&Provider::Claude].get(&Window::Week), None);
        assert!(admin_shares(&serde_json::Value::Null).is_empty());
    }

    #[test]
    fn lowering_never_raises_above_the_admin() {
        let a = admin();
        let o = Owner::default();
        let low = lower_share(&o, &a, Provider::Claude, Window::FiveHour, 15.0).unwrap();
        assert_eq!(
            effective(&low, &a, Provider::Claude, Window::FiveHour),
            15.0
        );
        // Asking for more than the admin allows lands on the admin's mark, as no own limit.
        let high = lower_share(&low, &a, Provider::Claude, Window::FiveHour, 80.0).unwrap();
        assert!(!high.shares.contains_key(&Provider::Claude));
        assert_eq!(
            effective(&high, &a, Provider::Claude, Window::FiveHour),
            20.0
        );
        // Below zero is zero; values round to a tenth.
        let zero = lower_share(&o, &a, Provider::Claude, Window::Week, -4.0).unwrap();
        assert_eq!(zero.shares[&Provider::Claude][&Window::Week], 0.0);
        let r = lower_share(&o, &a, Provider::Claude, Window::Week, 3.06).unwrap();
        assert_eq!(r.shares[&Provider::Claude][&Window::Week], 3.1);
        // Nothing to lower where the admin shares nothing, and no NaN.
        assert!(lower_share(&o, &a, Provider::Codex, Window::Week, 1.0).is_none());
        assert!(lower_share(&o, &a, Provider::Claude, Window::Week, f64::NAN).is_none());
        // Every value in range, for any request.
        for req in [
            -1e9,
            -1.0,
            0.0,
            0.05,
            9.99,
            10.0,
            10.01,
            55.0,
            1e9,
            f64::INFINITY,
        ] {
            if let Some(n) = lower_share(&o, &a, Provider::Claude, Window::Week, req) {
                let e = effective(&n, &a, Provider::Claude, Window::Week);
                assert!((0.0..=10.0).contains(&e), "{req} gave {e}");
            }
        }
    }

    #[test]
    fn clamping_keeps_pauses_and_drops_what_the_admin_does_not_share() {
        let a = admin();
        let mut o = Owner {
            paused: vec![Provider::Codex],
            ..Default::default()
        };
        o.shares
            .entry(Provider::Claude)
            .or_default()
            .insert(Window::FiveHour, 90.0);
        o.shares
            .entry(Provider::Claude)
            .or_default()
            .insert(Window::Week, 4.0);
        o.shares
            .entry(Provider::Codex)
            .or_default()
            .insert(Window::Week, 4.0);
        let c = clamp_owner(&o, &a);
        assert_eq!(c.paused, vec![Provider::Codex]);
        assert_eq!(c.shares.len(), 1);
        assert_eq!(c.shares[&Provider::Claude].len(), 1);
        assert_eq!(c.shares[&Provider::Claude][&Window::Week], 4.0);
        assert_eq!(effective(&c, &a, Provider::Claude, Window::FiveHour), 20.0);
    }

    #[test]
    fn pause_and_resume_touch_only_the_shared_agents() {
        let o = Owner::default();
        let p = set_paused(&o, &[Provider::Claude, Provider::Codex], true);
        assert_eq!(p.paused, vec![Provider::Claude, Provider::Codex]);
        assert_eq!(set_paused(&p, &[Provider::Claude], true).paused.len(), 2);
        let r = set_paused(&p, &[Provider::Codex], false);
        assert_eq!(r.paused, vec![Provider::Claude]);
    }

    #[test]
    fn tray_state_from_status() {
        let ok = Status {
            running: true,
            shares: true,
            ..Status::default()
        };
        assert_eq!(tray_state(&ok), Tray::Sharing);
        assert_eq!(
            tray_state(&Status {
                running: false,
                ..ok.clone()
            }),
            Tray::Attention
        );
        assert_eq!(
            tray_state(&Status {
                fatal: true,
                offline_for: Duration::from_secs(600),
                ..ok.clone()
            }),
            Tray::Attention
        );
        // A short gap is a reconnect, not offline.
        assert_eq!(
            tray_state(&Status {
                offline_for: Duration::from_secs(20),
                ..ok.clone()
            }),
            Tray::Sharing
        );
        assert_eq!(
            tray_state(&Status {
                offline_for: OFFLINE_AFTER,
                paused_by_owner: true,
                ..ok.clone()
            }),
            Tray::Offline
        );
        assert_eq!(
            tray_state(&Status {
                renew_failed: true,
                paused_by_owner: true,
                ..ok.clone()
            }),
            Tray::Attention
        );
        for paused in [
            Status {
                paused_by_owner: true,
                ..ok.clone()
            },
            Status {
                paused_by_admin: true,
                ..ok.clone()
            },
        ] {
            assert_eq!(tray_state(&paused), Tray::Paused);
        }
        // A device that only uses the pool is never "paused" or short of a login.
        let user = Status {
            running: true,
            shares: false,
            paused_by_owner: true,
            renew_failed: true,
            ..Status::default()
        };
        assert_eq!(tray_state(&user), Tray::Sharing);
    }
}
