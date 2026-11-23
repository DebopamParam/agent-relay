//! Slack alerts on the person's side: what `relay ask-donors` prints for the gateway's
//! answer. The desktop app words the same outcomes in its window (app/ui/app.js).

use crate::link::AskReply;
use protocol::messages::AskOutcome;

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

    #[test]
    fn time_left_rounds_up_to_minutes() {
        assert_eq!(left(0), "now");
        assert_eq!(left(-5), "now");
        assert_eq!(left(61), "in 2 min");
        assert_eq!(left(3600), "in 1 h");
        assert_eq!(left(12 * 3600), "in 12 h");
    }
}
