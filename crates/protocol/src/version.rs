//! App versions and the admin's minimum version.
//!
//! The admin picks a minimum and when it applies: now, after 24 hours, or never (warn only).
//! An older app connecting after it applies gets `upgrade_required` and the socket closes with
//! [`UPGRADE_CLOSE_CODE`] (the WebSocket form of HTTP 426). Before the deadline it gets
//! `welcome` plus a warning.

use std::cmp::Ordering;
use std::fmt;

/// Close code for an app below the minimum version.
pub const UPGRADE_CLOSE_CODE: u16 = 4426;
/// The admin's "in 24 hours" choice.
pub const UPGRADE_GRACE_SECONDS: i64 = 86400;
/// Longest version text accepted.
pub const MAX_VERSION_LEN: usize = 64;

/// `MAJOR.MINOR.PATCH` with an optional `-pre.release`, compared by semver precedence.
/// Build metadata (`+…`) is refused rather than ignored, so one version has one spelling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

fn number(part: &str) -> Option<u64> {
    let ok = !part.is_empty()
        && part.bytes().all(|c| c.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    if ok {
        part.parse().ok()
    } else {
        None
    }
}

impl Version {
    pub fn new(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
            pre: Vec::new(),
        }
    }

    pub fn parse(text: &str) -> Option<Version> {
        if text.is_empty() || text.len() > MAX_VERSION_LEN {
            return None;
        }
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (text, None),
        };
        let mut nums = core.split('.');
        let (major, minor, patch) = (
            number(nums.next()?)?,
            number(nums.next()?)?,
            number(nums.next()?)?,
        );
        if nums.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(String::from).collect();
                let valid = |id: &String| {
                    !id.is_empty()
                        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                        && (!id.bytes().all(|c| c.is_ascii_digit()) || number(id).is_some())
                };
                if !ids.iter().all(valid) {
                    return None;
                }
                ids
            }
        };
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater, // a release outranks its pre-releases
        (false, true) => return Ordering::Less,
        _ => {}
    }
    for (x, y) in a.iter().zip(b) {
        let o = match (number(x), number(y)) {
            (Some(m), Some(n)) => m.cmp(&n),
            (Some(_), None) => Ordering::Less, // numeric identifiers rank below alphanumeric
            (None, Some(_)) => Ordering::Greater,
            (None, None) => x.cmp(y),
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

impl Ord for Version {
    fn cmp(&self, other: &Version) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| cmp_pre(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Version) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// When the minimum applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enforce {
    Now,
    /// From this Unix time on; before it, older apps are warned.
    Deadline(i64),
    /// Never: older apps are only warned.
    Never,
}

/// The admin's minimum app version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MinVersion {
    pub min: Version,
    pub enforce: Enforce,
}

/// What the gateway does with a connecting app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Welcome it, with a warning; the minimum applies from `deadline` (None: never).
    Warn {
        min: Version,
        deadline: Option<i64>,
    },
    /// Send `upgrade_required` and close with 4426.
    UpgradeRequired {
        min: Version,
    },
}

impl MinVersion {
    /// The admin's "in 24 hours": the deadline is a day after they chose it.
    pub fn in_24h(min: Version, now: i64) -> MinVersion {
        MinVersion {
            min,
            enforce: Enforce::Deadline(now.saturating_add(UPGRADE_GRACE_SECONDS)),
        }
    }

    /// The verdict for an app reporting `app` at `now`. A version that does not parse counts
    /// as older than any minimum.
    pub fn check(&self, app: &str, now: i64) -> Verdict {
        if Version::parse(app).is_some_and(|v| v >= self.min) {
            return Verdict::Ok;
        }
        let min = self.min.clone();
        match self.enforce {
            Enforce::Now => Verdict::UpgradeRequired { min },
            Enforce::Deadline(at) if now >= at => Verdict::UpgradeRequired { min },
            Enforce::Deadline(at) => Verdict::Warn {
                min,
                deadline: Some(at),
            },
            Enforce::Never => Verdict::Warn {
                min,
                deadline: None,
            },
        }
    }

    /// The deadline as the `challenge` carries it.
    pub fn deadline(&self) -> Option<i64> {
        match self.enforce {
            Enforce::Now => Some(i64::MIN),
            Enforce::Deadline(at) => Some(at),
            Enforce::Never => None,
        }
    }
}
