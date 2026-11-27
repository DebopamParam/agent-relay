//! `Consumer` from server.py: budgets, usage, flags, and the device it is bound to.

use crate::consts::*;
use crate::json::py_prefix;
use provider::{py_round, Secret};

/// A budget window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BudgetWindow {
    Hour,
    Day,
}

impl BudgetWindow {
    /// In the order server.py checks them.
    pub const ALL: [BudgetWindow; 2] = [BudgetWindow::Hour, BudgetWindow::Day];

    pub fn as_str(self) -> &'static str {
        match self {
            BudgetWindow::Hour => "hour",
            BudgetWindow::Day => "day",
        }
    }

    pub fn seconds(self) -> f64 {
        match self {
            BudgetWindow::Hour => HOUR_SECONDS,
            BudgetWindow::Day => DAY_SECONDS,
        }
    }
}

/// Weighted tokens per hour and per day, and requests at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Budget {
    pub hour: i64,
    pub day: i64,
    pub parallel: i64,
}

impl Default for Budget {
    fn default() -> Budget {
        Budget {
            hour: DEFAULT_BUDGET_HOUR,
            day: DEFAULT_BUDGET_DAY,
            parallel: DEFAULT_BUDGET_PARALLEL,
        }
    }
}

impl Budget {
    pub fn get(&self, window: BudgetWindow) -> i64 {
        match window {
            BudgetWindow::Hour => self.hour,
            BudgetWindow::Day => self.day,
        }
    }
}

/// What stops a consumer's request before it is routed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Window(BudgetWindow),
    Parallel,
}

impl Limit {
    pub fn as_str(self) -> &'static str {
        match self {
            Limit::Window(w) => w.as_str(),
            Limit::Parallel => "parallel",
        }
    }
}

/// `Handler.parse_budget`: a budget from `{"hour", "day", "parallel"}`, falling back to `base`
/// for keys left out. None if invalid: not an object, a value that is not a number from 1 to
/// 10**12 (bools refused), an hour above the day, or more than 1000 at once.
pub fn parse_budget(raw: Option<&serde_json::Value>, base: Budget) -> Option<Budget> {
    let Some(raw) = raw else { return Some(base) };
    let raw = raw.as_object()?;
    let mut budget = base;
    for (key, slot) in [
        ("hour", &mut budget.hour),
        ("day", &mut budget.day),
        ("parallel", &mut budget.parallel),
    ] {
        let Some(value) = raw.get(key) else { continue };
        if !value.is_number() {
            return None; // bool, string, null, ...
        }
        let v = value.as_f64()?;
        if !(1.0..=1e12).contains(&v) {
            return None;
        }
        *slot = match value.as_i64() {
            Some(i) => i,
            None => v.trunc() as i64, // int(value) on a float
        };
    }
    if budget.hour > budget.day || budget.parallel > 1000 {
        return None;
    }
    Some(budget)
}

/// The one device allowed to use a consumer.
#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    /// The v1 HMAC secret. Debug prints it redacted.
    pub secret: Secret,
    pub bound_at: f64,
    pub ip: String,
}

/// A v2 app device that uses this consumer. It proves itself with its Ed25519 key on the
/// socket, so there is no secret here (unlike [`Device`]).
#[derive(Clone, Debug, PartialEq)]
pub struct AppLink {
    pub id: String,
    pub bound_at: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Flag {
    pub at: f64,
    pub kind: String,
    pub detail: String,
    pub n: u32,
}

/// A person who sends requests through the pool.
#[derive(Clone, Debug)]
pub struct Consumer {
    pub id: String,
    pub name: String,
    /// Hash of the one-time setup key. It enrolls one device and authorizes nothing else.
    pub token_sha: String,
    pub created_at: f64,
    pub last_seen: Option<f64>,
    pub requests: i64,
    pub device: Option<Device>,
    pub budget: Budget,
    /// (minute, weighted tokens), last 24 hours.
    pub usage: Vec<(i64, f64)>,
    /// Newest first.
    pub flags: Vec<Flag>,
    pub flag_count: i64,
    pub last_ip: Option<String>,
    pub active: i64,
    /// When an unused setup key stops working; None never.
    pub key_expires: Option<f64>,
    /// The donor on this person's own machine. Their requests never go there.
    pub donor_id: Option<String>,
    /// The v2 app device using this consumer, if any.
    pub app: Option<AppLink>,
}

impl Consumer {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        token_sha: impl Into<String>,
        created_at: f64,
    ) -> Consumer {
        Consumer {
            id: id.into(),
            name: name.into(),
            token_sha: token_sha.into(),
            created_at,
            last_seen: None,
            requests: 0,
            device: None,
            budget: Budget::default(),
            usage: Vec::new(),
            flags: Vec::new(),
            flag_count: 0,
            last_ip: None,
            active: 0,
            key_expires: None,
            donor_id: None,
            app: None,
        }
    }

    pub fn used(&self, window: BudgetWindow, t: f64) -> i64 {
        let since = t - window.seconds();
        let sum: f64 = self
            .usage
            .iter()
            .filter(|(m, _)| (*m * 60) as f64 >= since)
            .map(|(_, n)| n)
            .sum();
        sum.round_ties_even() as i64
    }

    pub fn note_usage(&mut self, t: f64, weighted: f64) {
        let minute = (t / 60.0).floor() as i64;
        match self.usage.last_mut() {
            Some(last) if last.0 == minute => last.1 += weighted,
            _ => self.usage.push((minute, weighted)),
        }
        self.usage
            .retain(|(m, _)| (*m * 60) as f64 >= t - DAY_SECONDS);
    }

    /// The window whose budget is used up, or None.
    pub fn over_budget(&self, t: f64) -> Option<BudgetWindow> {
        BudgetWindow::ALL
            .into_iter()
            .find(|w| self.used(*w, t) >= self.budget.get(*w))
    }

    pub fn flag(&mut self, t: f64, kind: &str, detail: &str) {
        self.flag_count += 1;
        let detail = py_prefix(detail, 120).to_string();
        if let Some(latest) = self.flags.first_mut() {
            if latest.kind == kind && t - latest.at < 300.0 {
                latest.at = py_round(t, 3);
                latest.n += 1;
                latest.detail = detail;
                return;
            }
        }
        self.flags.insert(
            0,
            Flag {
                at: py_round(t, 3),
                kind: kind.to_string(),
                detail,
                n: 1,
            },
        );
        self.flags.truncate(MAX_FLAGS);
    }

    /// Signs of misuse seen in the last [`FLAG_RECENT_SECONDS`], repeats included. Budget
    /// refusals are expected, not misuse, and count in [`Consumer::budget_reached`] instead.
    pub fn recent_flags(&self, t: f64) -> u32 {
        self.flags
            .iter()
            .filter(|f| !f.kind.starts_with("budget_") && t - f.at < FLAG_RECENT_SECONDS)
            .map(|f| f.n)
            .sum()
    }

    /// The budget that is used up now (`hour` or `day`), else the one a request was refused
    /// for in the last [`BUDGET_FLAG_SECONDS`] (also `parallel`), else None.
    pub fn budget_reached(&self, t: f64) -> Option<&str> {
        if let Some(w) = self.over_budget(t) {
            return Some(w.as_str());
        }
        self.flags
            .iter()
            .find(|f| f.kind.starts_with("budget_") && t - f.at < BUDGET_FLAG_SECONDS)
            .map(|f| &f.kind["budget_".len()..])
    }

    /// The admin's Dismiss: the flags are forgotten.
    pub fn dismiss_flags(&mut self) {
        self.flags.clear();
        self.flag_count = 0;
    }

    /// Has the unused setup key expired? (`enroll` checks this.)
    pub fn key_expired(&self, t: f64) -> bool {
        self.key_expires.is_some_and(|e| e != 0.0 && t > e)
    }

    /// The consumer object of `/api/state` (see docs/API.md). Never includes the secret.
    pub fn public(&self, t: f64) -> serde_json::Value {
        let device = self
            .device
            .as_ref()
            .map(|d| serde_json::json!({"id": d.id, "bound_at": d.bound_at, "ip": d.ip}))
            .or_else(|| {
                self.app.as_ref().map(|a| {
                    serde_json::json!({"id": a.id, "bound_at": a.bound_at,
                                       "ip": self.last_ip.clone().unwrap_or_default(), "app": true})
                })
            });
        let bound = self.device.is_some() || self.app.is_some();
        let used: serde_json::Map<String, serde_json::Value> = BudgetWindow::ALL
            .iter()
            .map(|w| (w.as_str().to_string(), self.used(*w, t).into()))
            .collect();
        serde_json::json!({
            "id": self.id, "name": self.name, "created_at": self.created_at,
            "last_seen": self.last_seen, "requests": self.requests, "device": device,
            "budget": self.budget, "used": used,
            "active": self.active, "flags": &self.flags[..self.flags.len().min(5)], "flag_count": self.flag_count,
            "recent_flags": self.recent_flags(t), "budget_reached": self.budget_reached(t),
            "last_ip": self.last_ip, "donor_id": self.donor_id,
            "key_expires": if bound { None } else { self.key_expires },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_consumer_gets_20m_an_hour_100m_a_day_and_50_at_once() {
        let b = parse_budget(None, Budget::default()).expect("no budget means the defaults");
        assert_eq!((b.hour, b.day, b.parallel), (20_000_000, 100_000_000, 50));
    }

    #[test]
    fn flags_age_out_of_attention_and_budgets_show_while_reached() {
        let t = 1_800_000_000.0;
        let mut c = Consumer::new("csm_1", "Desk", "", t);
        c.flag(t - 3.0 * DAY_SECONDS, "refused_field", "old");
        c.flag(t - 600.0, "new_network", "");
        c.flag(t - 500.0, "new_network", "");
        assert_eq!(c.recent_flags(t), 2);
        assert_eq!(c.recent_flags(t + DAY_SECONDS), 0);
        assert_eq!(c.flags.len(), 2, "old flags are kept");

        // A budget refusal is not misuse: it shows for an hour, or while the budget is used up.
        c.flag(t - 60.0, "budget_day", "");
        assert_eq!(c.recent_flags(t), 2);
        assert_eq!(c.budget_reached(t), Some("day"));
        assert_eq!(c.budget_reached(t + 3600.0), None);
        c.budget.day = 100;
        c.note_usage(t + 3600.0, 150.0);
        assert_eq!(c.budget_reached(t + 3600.0), Some("day"));

        c.dismiss_flags();
        assert_eq!((c.flags.len(), c.flag_count, c.recent_flags(t)), (0, 0, 0));
        let public = c.public(t + 3600.0);
        assert_eq!(public["recent_flags"], 0);
        assert_eq!(public["budget_reached"], "day");
    }
}
