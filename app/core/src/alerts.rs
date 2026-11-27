//! Slack alerts and the pool on the person's side: what `relay ask-donors` prints for the
//! gateway's answer, and what `relay pool` prints of the pool. The desktop app words the same
//! in its window (app/ui/app.js).

use crate::link::AskReply;
use protocol::messages::{AskOutcome, PoolDonor, PoolView, PoolWindow};

/// The line for the person, and whether the ask went out. `now` is Unix seconds.
pub fn outcome_text(reply: &AskReply, now: i64) -> (String, bool) {
    match reply.outcome {
        AskOutcome::Sent => (
            "Asked on Slack. Donors who are not sharing were told too.".into(),
            true,
        ),
        AskOutcome::Cooldown => (
            match reply.retry_at {
                Some(t) => format!(
                    "You asked recently. Next possible at {} ({}).",
                    utc(t),
                    left(t - now)
                ),
                None => "You asked recently. Try again later.".into(),
            },
            false,
        ),
        AskOutcome::Muted => (
            match reply.muted_until {
                Some(t) => format!("Your admin has paused your Slack alerts until {}.", utc(t)),
                None => "Your admin has paused your Slack alerts for now.".into(),
            },
            false,
        ),
        AskOutcome::NotSetUp => ("Slack is not set up on this relay.".into(), false),
        AskOutcome::NotAllowed => (
            "Only a device that uses the pool can ask donors to come online.".into(),
            false,
        ),
        AskOutcome::Failed => (
            "Slack did not take the message. Nothing was counted; try again later.".into(),
            false,
        ),
    }
}

/// A donor state of the `pool` summary, as the app says it.
fn state_text(d: &PoolDonor) -> String {
    match d.state.as_str() {
        "ready" => "available".into(),
        "busy" => "busy".into(),
        "exhausted" => "at its share".into(),
        "ceiling" => "its account is nearly used up".into(),
        "limited" => match d.until {
            Some(t) => format!("limited until {}", utc(t)),
            None => "limited".into(),
        },
        "paused" => "paused".into(),
        "owner_off" => "not shared by owner".into(),
        "unavailable" => "unavailable".into(),
        other => other.into(),
    }
}

fn agent_name(agent: &str) -> &str {
    provider::Provider::parse(agent).map_or(agent, |p| p.name())
}

fn pct(x: f64) -> String {
    let r = (x * 10.0).round() / 10.0;
    if r.fract() == 0.0 {
        format!("{r:.0}%")
    } else {
        format!("{r:.1}%")
    }
}

/// A donor's window, in percent of their own account (which they also use themselves).
fn window_text(label: &str, w: &PoolWindow) -> String {
    let mut s = format!(
        "{label} can give {} more of their account (share {})",
        pct(w.left),
        pct(w.share)
    );
    if let Some(r) = w.resets_at {
        s.push_str(&format!(", resets {}", utc(r)));
    }
    s
}

/// Weighted tokens: `1.2M`, `850k`, `12`.
fn tokens(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{}k", n / 1000),
        n => n.to_string(),
    }
}

/// What `relay pool` prints: per agent who is online and what is left, then the person's own
/// budget. None: the admin does not show the pool.
pub fn pool_text(view: Option<&PoolView>) -> String {
    let Some(view) = view else {
        return "Your admin does not show the pool in the apps.".into();
    };
    let mut out = String::new();
    for a in &view.agents {
        let name = agent_name(&a.agent);
        let others: Vec<&PoolDonor> = a.donors.iter().filter(|d| !d.mine).collect();
        if others.is_empty() && a.donors.is_empty() {
            out.push_str(&format!("{name}: nobody is sharing it right now.\n"));
        } else if others.is_empty() {
            out.push_str(&format!(
                "{name}: only your own logins share it right now; the pool does not send you to them.\n"
            ));
        } else {
            let n = others.len();
            let ready = others
                .iter()
                .filter(|d| d.state == "ready" || d.state == "busy")
                .count();
            out.push_str(&format!(
                "{name}: {n} donor{} online, {ready} can take your requests now.\n",
                if n == 1 { "" } else { "s" },
            ));
        }
        for d in &a.donors {
            let who = if d.device.is_empty() {
                d.name.clone()
            } else {
                format!("{} ({})", d.name, d.device)
            };
            out.push_str(&format!(
                "  {who}{}: {}. {}; {}.\n",
                if d.mine { ", yours" } else { "" },
                state_text(d),
                window_text("5-hour", &d.windows.five_hour),
                window_text("weekly", &d.windows.week),
            ));
        }
    }
    if let Some(b) = &view.budget {
        out.push_str(&format!(
            "Your tokens: {} left of {} in the last hour, {} left of {} in the last 24 hours, {} of {} requests at once.\n",
            tokens((b.hour.limit - b.hour.used).max(0)),
            tokens(b.hour.limit),
            tokens((b.day.limit - b.day.used).max(0)),
            tokens(b.day.limit),
            b.parallel.used,
            b.parallel.limit,
        ));
    }
    out.trim_end().to_string()
}

/// `2026-11-24 09:30 UTC`.
pub fn utc(t: i64) -> String {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs / 60) % 60
    )
}

/// `in 11 h 58 min`, `in 3 min`, `now`.
fn left(secs: i64) -> String {
    let mins = (secs.max(0) + 59) / 60;
    match (mins / 60, mins % 60) {
        (0, 0) => "now".into(),
        (0, m) => format!("in {m} min"),
        (h, 0) => format!("in {h} h"),
        (h, m) => format!("in {h} h {m} min"),
    }
}

/// The date of a day number since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(outcome: AskOutcome, retry_at: Option<i64>, muted_until: Option<i64>) -> AskReply {
        AskReply {
            outcome,
            retry_at,
            muted_until,
        }
    }

    #[test]
    fn dates_are_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!(utc(1_795_512_600), "2026-11-24 09:30 UTC");
    }

    #[test]
    fn every_outcome_has_its_line() {
        let now = 1_795_469_520; // 2026-11-23 21:32 UTC
        let (t, ok) = outcome_text(&reply(AskOutcome::Sent, None, None), now);
        assert!(ok && t.starts_with("Asked on Slack"), "{t}");
        let (t, ok) = outcome_text(
            &reply(AskOutcome::Cooldown, Some(now + 11 * 3600 + 58 * 60), None),
            now,
        );
        assert!(!ok);
        assert_eq!(
            t,
            "You asked recently. Next possible at 2026-11-24 09:30 UTC (in 11 h 58 min)."
        );
        let (t, _) = outcome_text(&reply(AskOutcome::Cooldown, Some(now + 30), None), now);
        assert!(t.ends_with("(in 1 min)."), "{t}");
        let (t, _) = outcome_text(&reply(AskOutcome::Muted, None, Some(1_795_512_600)), now);
        assert_eq!(
            t,
            "Your admin has paused your Slack alerts until 2026-11-24 09:30 UTC."
        );
        let (t, _) = outcome_text(&reply(AskOutcome::Muted, None, None), now);
        assert_eq!(t, "Your admin has paused your Slack alerts for now.");
        let (t, _) = outcome_text(&reply(AskOutcome::NotSetUp, None, None), now);
        assert_eq!(t, "Slack is not set up on this relay.");
        let (t, _) = outcome_text(&reply(AskOutcome::NotAllowed, None, None), now);
        assert!(t.contains("uses the pool"), "{t}");
        let (t, ok) = outcome_text(&reply(AskOutcome::Failed, None, None), now);
        assert!(!ok && t.contains("try again later"), "{t}");
    }

    /// A `pool` message as the gateway sends it, with a field and a state this app does not
    /// know yet.
    const POOL: &str = r#"{"type":"pool","view":{"agents":[
      {"agent":"claude","pool":{"5h":{"share":40.0,"left":32.5},"week":{"share":20.0,"left":11.0}},
       "donors":[
        {"name":"Ada","device":"Ada desk","state":"ready","windows":{
          "5h":{"share":40.0,"left":32.5,"resets_at":1795512600},"week":{"share":20.0,"left":11.0}}},
        {"name":"Bo","device":"Bo laptop","state":"limited","until":1795512600,"windows":{
          "5h":{"share":10.0,"left":0.0},"week":{"share":10.0,"left":4.0}}},
        {"name":"Cy","device":"","state":"sleeping","mine":true,"future":1,"windows":{
          "5h":{"share":5.0,"left":5.0},"week":{"share":5.0,"left":5.0}}}]},
      {"agent":"codex","pool":{"5h":{"share":0.0,"left":0.0},"week":{"share":0.0,"left":0.0}},
       "donors":[]}],
     "budget":{"hour":{"limit":5000000,"used":1200000},"day":{"limit":10000000,"used":3000000},
               "parallel":{"limit":30,"used":2}},
     "board":{"totals":{"requests":3}}}}"#;

    #[test]
    fn a_pool_of_only_your_own_logins_says_so() {
        let own = POOL.replace(
            r#""donors":[]}"#,
            r#""donors":[{"name":"Cy","device":"Cy desk","state":"ready","mine":true,"windows":{
              "5h":{"share":70.0,"left":70.0},"week":{"share":70.0,"left":70.0}}}]}"#,
        );
        let protocol::Control::Pool { view } = protocol::Control::decode(&own).unwrap() else {
            panic!("not a pool message");
        };
        let text = pool_text(view.as_ref());
        assert!(
            text.contains(
                "Codex: only your own logins share it right now; the pool does not send you to them.\n  Cy (Cy desk), yours: available."
            ),
            "{text}"
        );
    }

    #[test]
    fn the_pool_summary_parses_and_reads() {
        let protocol::Control::Pool { view } = protocol::Control::decode(POOL).unwrap() else {
            panic!("not a pool message");
        };
        let view = view.expect("a view");
        assert_eq!(view.agents[0].donors[2].state, "sleeping");
        assert!(view.agents[0].donors[2].mine);
        assert_eq!(view.board["totals"]["requests"], 3);
        let text = pool_text(Some(&view));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "Claude Code: 2 donors online, 1 can take your requests now."
        );
        assert_eq!(
            lines[1],
            "  Ada (Ada desk): available. 5-hour can give 32.5% more of their account (share 40%), resets 2026-11-24 09:30 UTC; weekly can give 11% more of their account (share 20%)."
        );
        assert!(
            lines[2].starts_with("  Bo (Bo laptop): limited until 2026-11-24 09:30 UTC."),
            "{text}"
        );
        assert!(lines[3].starts_with("  Cy, yours: sleeping."), "{text}");
        assert_eq!(lines[4], "Codex: nobody is sharing it right now.");
        assert_eq!(
            lines[5],
            "Your tokens: 3.8M left of 5.0M in the last hour, 7.0M left of 10.0M in the last 24 hours, 2 of 30 requests at once."
        );
        // Off: the app hides the view.
        let protocol::Control::Pool { view } =
            protocol::Control::decode(r#"{"type":"pool"}"#).unwrap()
        else {
            panic!("not a pool message");
        };
        assert_eq!(view, None);
        assert_eq!(
            pool_text(None),
            "Your admin does not show the pool in the apps."
        );
    }

    #[test]
    fn time_left_rounds_up_to_minutes() {
        assert_eq!(left(0), "now");
        assert_eq!(left(-5), "now");
        assert_eq!(left(61), "in 2 min");
        assert_eq!(left(3600), "in 1 h");
        assert_eq!(left(12 * 3600), "in 12 h");
    }
}
