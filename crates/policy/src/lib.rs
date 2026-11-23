//! Agent Relay policy: the pure rules of the gateway and the donor, ported from
//! `gateway/server.py` and `donor/donor.py` with the same constants and function boundaries.
//!
//! Nothing here does I/O or reads the clock: every function that needs the time takes it as
//! `t` (seconds since the Unix epoch, as `time.time()`), and every random value (ids, tokens)
//! comes from the caller. See `PORTING.md` for what differs from the Python.

pub mod access;
pub mod config;
pub mod consts;
pub mod consumer;
pub mod donor;
pub mod donor_side;
pub mod json;
pub mod relay;
pub mod request;
pub mod routing;
pub mod spec;

pub use access::{AdminSessions, Attempts, Invite};
pub use config::{Config, ConfigError, ModelAllowlist};
pub use consumer::{parse_budget, AppLink, Budget, BudgetWindow, Consumer, Limit};
pub use donor::{
    clean_owner, parse_owner, Donor, DonorState, Fault, FaultState, Owner, ProviderState,
    WindowState,
};
pub use json::{Json, JsonError, Object};
pub use provider::{Provider, Quota, Window};
pub use relay::{Enrolled, Pool};
pub use request::{apply_policy, canonical_body, request_cost, session_ids, session_key, Refused};
pub use routing::{donor_fault, route, DonorFault, How, Job, Session};
pub use spec::{client_allowed, model_allowed, spec, Headers};
