//! The constants of server.py that are not read from the environment, with the same names.

/// Share of each window when the device owner has not chosen a limit.
pub const DEFAULT_OWNER_SHARE: f64 = 70.0;

/// A donor's recent load fades with this half-life, so placement follows the last minutes.
pub const LOAD_HALF_LIFE_SECONDS: f64 = 600.0;
/// Every request counts as at least this many tokens of load while it runs.
pub const MIN_REQUEST_TOKENS: f64 = 1000.0;
/// An idle session moves only when its donor is this much more loaded than the best one.
pub const REBALANCE_MARGIN: f64 = 1.25;
/// Slots assumed for a donor that does not report its own.
pub const DEFAULT_SLOTS: i64 = 2;
/// Most slots a donor may claim (`X-Donor-Slots`, `status.slots`).
pub const MAX_SLOTS: i64 = 64;
/// One percent of any window is assumed to be at least this many weighted tokens.
pub const COLD_TOKENS_PER_PCT: f64 = 5000.0;
/// A learned bound replaces the cold assumption once it spans this many points.
pub const STRONG_POINTS: f64 = 5.0;
/// A request that finished more than this long before a reading is in that reading.
pub const METER_LAG_SECONDS: f64 = 5.0;
/// An idle donor's guess about unreported tokens lapses after this long.
pub const GUESS_SECONDS: f64 = 300.0;
/// A login kept out only by usage readings older than this gets one request, whose answer
/// brings a fresh reading: a window reset early (a banked reset, a plan change) shows at once.
pub const PROBE_AFTER_SECONDS: f64 = 300.0;
/// Each try that finds the account still full doubles the wait before the next, up to this.
pub const PROBE_MAX_WAIT_SECONDS: f64 = 3600.0;
/// How often a failed request may move to another donor because of a donor-side fault.
pub const MAX_FAILOVERS: u32 = 3;
/// A donor whose login the provider rejected is tried again after this long.
pub const LOGIN_RETRY_SECONDS: f64 = 600.0;
/// A donor that could not reach its provider gets no new work for this long.
pub const UNREACHABLE_SECONDS: f64 = 60.0;

/// Largest request body accepted.
pub const MAX_BODY: usize = 32 * 1024 * 1024;
/// Longest a legacy donor poll is held open.
pub const POLL_SECONDS: f64 = 25.0;
/// A donor that sends heartbeats (or v2 status) is offline once none arrived for this long.
pub const HEARTBEAT_STALE_SECONDS: f64 = 15.0;
/// A donor without heartbeats is offline once it has not polled for this long.
pub const DONOR_STALE_SECONDS: f64 = 45.0;
/// A donor that holds a request without answering it for this long gives it up.
pub const CLAIM_SECONDS: f64 = 120.0;
/// First wait after a provider limit with no full window and no retry-after; doubles per strike.
pub const LIMIT_BACKOFF_SECONDS: f64 = 60.0;
/// Longest such wait.
pub const EXHAUSTED_FALLBACK_SECONDS: f64 = 3600.0;
/// A window at or above this percent is full: the limit lifts when that window resets.
pub const FULL_PCT: f64 = 99.0;
/// Longest a provider stream may run.
pub const STREAM_LIMIT_SECONDS: f64 = 15.0 * 60.0;
/// Longest a provider stream may go without a byte.
pub const STREAM_IDLE_SECONDS: f64 = 5.0 * 60.0;
/// Longest retry-after honoured, in seconds.
pub const MAX_RETRY_AFTER_SECONDS: f64 = 7.0 * 86400.0;

/// Reasoning efforts, lowest first.
pub const EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
/// Cache reads cost a tenth of fresh input, so they count a tenth.
pub const CACHE_WEIGHT: f64 = 0.1;
/// Per-consumer budget defaults: tokens per hour, per day, requests at once.
pub const DEFAULT_BUDGET_HOUR: i64 = 20_000_000;
pub const DEFAULT_BUDGET_DAY: i64 = 100_000_000;
pub const DEFAULT_BUDGET_PARALLEL: i64 = 50;
pub const HOUR_SECONDS: f64 = 3600.0;
pub const DAY_SECONDS: f64 = 86400.0;
/// Seconds a signed request (or a v2 hello) may be early or late.
pub const SIGNATURE_SKEW: f64 = 300.0;
/// An admin login lasts this long.
pub const ADMIN_SESSION_SECONDS: f64 = 12.0 * 3600.0;
/// Wrong admin tokens, setup keys or invites from one address: after this many in the window,
/// refuse for the window.
pub const MAX_FAILED_ATTEMPTS: usize = 10;
pub const FAILED_WINDOW_SECONDS: f64 = 15.0 * 60.0;
/// Flags kept per consumer.
pub const MAX_FLAGS: usize = 20;
/// A flag needs the admin's attention this long after it was last seen.
pub const FLAG_RECENT_SECONDS: f64 = DAY_SECONDS;
/// A budget refusal shows this long after the last one, unless the budget is still used up.
pub const BUDGET_FLAG_SECONDS: f64 = 3600.0;
/// An invite (v2 join link) expires after this long, used or not.
pub const INVITE_SECONDS: f64 = 7.0 * 86400.0;
