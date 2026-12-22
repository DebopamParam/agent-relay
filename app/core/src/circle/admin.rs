//! Who runs a circle, and what they recommend. Every friend checks both without a server.
//!
//! The founder's key is committed to in the circle ID. The founder signs a *grant* that names
//! up to three co-admins, a *handoff* that passes the role on, and the *policy*: a welcome text
//! and suggested caps, which any current admin may sign. None of it gives access to anything.
//! No code may use an admin role to authorise a request, an upload or quota, and a policy
//! changes a member's settings only when that member applies it.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

const ANCHOR_DOMAIN: &[u8] = b"agent-relay/circle/1/admin\0";
const TAG_DOMAIN: &[u8] = b"agent-relay/circle/1/tag\0";
const GRANT_DOMAIN: &[u8] = b"agent-relay/circle/1/grant\0";
const HANDOFF_DOMAIN: &[u8] = b"agent-relay/circle/1/handoff\0";
const POLICY_DOMAIN: &[u8] = b"agent-relay/circle/1/policy\0";
pub(super) const MAX_CO_ADMINS: usize = 3;
pub(super) const MAX_HANDOFFS: usize = 4;
/// Bytes of one signed body.
const MAX_BODY: usize = 1536;
/// Exact in JavaScript.
const MAX_COUNTER: u64 = 1 << 53;
const WELCOME_CHARS: usize = 280;
const WELCOME_BYTES: usize = 560;
/// How far past the last version it knows an admin starts again after losing its own copy.
const RESTART_EPOCHS: u64 = 1024;
/// The least time between two documents sent to one friend, the same version again to one that
/// did not take it, and between two checked from one friend.
const SEND_GAP: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 12 });
const RESEND: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 30 });
const CHECK_GAP: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 10_000 });

/// Exact signed text. The bytes are verified first and parsed after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Signed {
    /// JSON. The signature covers the document's domain and these bytes.
    pub body: String,
    pub by: EndpointId,
    pub sig: String,
}

/// Passes the role on. Signed by `from`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Handoff {
    /// [`circle_tag`], never the circle ID itself.
    pub circle: String,
    pub n: u32,
    pub from: EndpointId,
    pub to: EndpointId,
}

/// Says who the admins are. Signed by the current root.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Grant {
    pub circle: String,
    pub epoch: u64,
    pub root: EndpointId,
    #[serde(default)]
    pub root_name: String,
    #[serde(default)]
    pub admins: Vec<EndpointId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InviteRule {
    #[default]
    Anyone,
    Admins,
    /// A rule from a newer app: shown, never enforced.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CapHint {
    pub five_hours: u64,
    pub week: u64,
}

/// Advice. Signed by the root or a co-admin of the same epoch.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Policy {
    pub circle: String,
    pub epoch: u64,
    pub seq: u64,
    #[serde(default)]
    pub welcome: String,
    #[serde(default)]
    pub pool: Option<CapHint>,
    #[serde(default)]
    pub member: Option<CapHint>,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub invites: InviteRule,
    #[serde(default)]
    pub issued_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Governance {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<Signed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Signed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<Signed>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct GovVersion {
    #[serde(default)]
    pub handoffs: u32,
    #[serde(default)]
    pub epoch: u64,
    #[serde(default)]
    pub seq: u64,
}

/// What a heartbeat says about the sender's copy. The digest is what lets two friends notice
/// that they hold different documents of one version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct GovHave {
    #[serde(flatten)]
    pub version: GovVersion,
    #[serde(default)]
    pub digest: String,
}

impl Governance {
    pub fn is_empty(&self) -> bool {
        self.handoffs.is_empty() && self.grant.is_none() && self.policy.is_none()
    }

    fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for s in self.handoffs.iter().chain(&self.grant).chain(&self.policy) {
            hash.update((s.body.len() as u64).to_be_bytes());
            hash.update(s.body.as_bytes());
        }
        B64.encode(&hash.finalize()[..9])
    }
}

/// Why the named root is believed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Trust {
    /// The circle ID commits to the founder's key.
    Anchored,
    /// An older circle, and the person here chose to trust this key.
    Pinned,
    #[default]
    None,
}

impl Trust {
    fn as_str(self) -> &'static str {
        match self {
            Self::Anchored => "anchored",
            Self::Pinned => "pinned",
            Self::None => "none",
        }
    }
}

/// What a verified set of documents says. Always worked out from the signatures, never saved.
#[derive(Clone, Debug, Default)]
pub(super) struct Standing {
    pub root: Option<EndpointId>,
    pub trust: Trust,
    pub root_name: String,
    pub admins: Vec<EndpointId>,
    pub policy: Option<(Policy, EndpointId)>,
    pub version: GovVersion,
    /// The current root's grant is known. Without it an admin can only look.
    pub granted: bool,
}

impl Standing {
    pub fn trusted(&self) -> bool {
        self.root.is_some() && self.trust != Trust::None
    }

    pub fn role(&self, id: &EndpointId) -> &'static str {
        if !self.trusted() {
            "unknown"
        } else if self.root.as_ref() == Some(id) {
            "admin"
        } else if self.admins.contains(id) {
            "co_admin"
        } else {
            "member"
        }
    }

    pub fn is_admin(&self, id: &EndpointId) -> bool {
        matches!(self.role(id), "admin" | "co_admin")
    }

    /// The new root has not signed its first grant yet.
    pub fn transfer_pending(&self) -> bool {
        self.version.handoffs > 0 && !self.granted
    }

    /// Whether the policy asks `id` not to invite anyone.
    pub fn may_invite(&self, id: &EndpointId) -> bool {
        self.is_admin(id)
            || self
                .policy
                .as_ref()
                .is_none_or(|(p, _)| p.invites != InviteRule::Admins)
    }
}

/// A new circle ID that commits to its founder: random, and a hash over it and the key.
/// Older apps take it as the opaque string it always was.
pub(super) fn new_circle(founder: &EndpointId) -> String {
    let random = protocol::token_urlsafe(24);
    let raw = B64.decode(&random).expect("our own base64");
    format!("c2_{random}_{}", commitment(founder, &raw))
}

fn commitment(founder: &EndpointId, random: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(ANCHOR_DOMAIN);
    hash.update(founder.as_bytes());
    hash.update(random);
    B64.encode(&hash.finalize()[..16])
}

/// The random part and the commitment of a circle ID made by [`new_circle`]; None for a circle
/// from before v0.2.6.
fn anchor(circle: &str) -> Option<(Vec<u8>, &str)> {
    let rest = circle.strip_prefix("c2_").filter(|r| r.len() == 55)?;
    let (random, proof) = rest.split_at_checked(32)?;
    let raw = B64.decode(random).ok().filter(|r| r.len() == 24)?;
    Some((raw, proof.strip_prefix('_')?))
}

pub(super) fn anchored(circle: &str) -> bool {
    anchor(circle).is_some()
}

pub(super) fn founded_by(circle: &str, key: &EndpointId) -> bool {
    anchor(circle).is_some_and(|(random, proof)| commitment(key, &random) == proof)
}

/// Binds a document to one circle without showing the ID, which is a secret shared by members.
pub(super) fn circle_tag(circle: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(TAG_DOMAIN);
    hash.update(circle.as_bytes());
    B64.encode(&hash.finalize()[..16])
}

/// Text another person wrote, safe to show: one line, with no control characters and nothing
/// that reorders or hides the text around it.
pub(super) fn clean_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| {
            !(c.is_control()
                || matches!(c,
                    '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}'
                    | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}'
                    | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}'
                    | '\u{E0000}'..='\u{E007F}'))
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// A circle name, or nothing when it is not one we would show.
pub(super) fn clean_name(name: &str) -> String {
    let name = clean_text(name);
    if control::valid_name(&name) {
        name
    } else {
        String::new()
    }
}

/// A self-chosen person display name (up to 40 characters), or nothing when invalid.
pub(super) fn clean_person_name(name: &str) -> String {
    let name = clean_text(name);
    if control::valid_person_name(&name) {
        name
    } else {
        String::new()
    }
}

fn clean_welcome(text: &str) -> String {
    let mut out = String::new();
    for c in clean_text(text).chars().take(WELCOME_CHARS) {
        if out.len() + c.len_utf8() > WELCOME_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

/// Reads a field that must never make the rest unreadable: anything unexpected is its default.
pub(super) fn lenient<'de, D, T>(de: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let raw = Value::deserialize(de)?;
    Ok(serde_json::from_value(raw).unwrap_or_default())
}

fn sign<T: Serialize>(key: &SecretKey, domain: &[u8], doc: &T) -> Result<Signed> {
    let body = serde_json::to_string(doc).map_err(failed)?;
    if body.len() > MAX_BODY {
        return Err("The circle policy is too long. Shorten the welcome text.".into());
    }
    let sig = key.sign(&[domain, body.as_bytes()].concat());
    Ok(Signed {
        body,
        by: key.public(),
        sig: B64.encode(sig.to_bytes()),
    })
}

fn open<T: DeserializeOwned>(signed: &Signed, domain: &[u8]) -> Option<T> {
    if signed.body.len() > MAX_BODY || signed.sig.len() > 128 {
        return None;
    }
    let sig: [u8; 64] = B64.decode(&signed.sig).ok()?.try_into().ok()?;
    signed
        .by
        .verify(
            &[domain, signed.body.as_bytes()].concat(),
            &iroh::Signature::from_bytes(&sig),
        )
        .ok()?;
    serde_json::from_str(&signed.body).ok()
}

/// Checks a set of documents against its circle. `pin` is the root a person chose to trust in an
/// older circle. Without a pin an older circle's documents can agree with each other and still
/// prove nothing, so they come back with [`Trust::None`]. None: some document is not valid.
pub(super) fn verify(circle: &str, pin: Option<EndpointId>, gov: &Governance) -> Option<Standing> {
    if gov.handoffs.len() > MAX_HANDOFFS {
        return None;
    }
    let tag = circle_tag(circle);
    let mut handoffs = Vec::new();
    for s in &gov.handoffs {
        let h: Handoff = open(s, HANDOFF_DOMAIN)?;
        if h.circle != tag || h.from != s.by {
            return None;
        }
        handoffs.push(h);
    }
    let grant: Option<Grant> = match &gov.grant {
        Some(s) => {
            let g: Grant = open(s, GRANT_DOMAIN)?;
            let mut unique = g.admins.clone();
            unique.sort();
            unique.dedup();
            if g.circle != tag
                || g.root != s.by
                || !(1..=MAX_COUNTER).contains(&g.epoch)
                || g.admins.len() > MAX_CO_ADMINS
                || unique.len() != g.admins.len()
                || g.admins.contains(&g.root)
            {
                return None;
            }
            Some(g)
        }
        None => None,
    };
    let start = handoffs
        .first()
        .map(|h| h.from)
        .or(grant.as_ref().map(|g| g.root))?;
    let trust = if anchored(circle) {
        if !founded_by(circle, &start) {
            return None;
        }
        Trust::Anchored
    } else {
        match pin {
            Some(pin) if pin == start => Trust::Pinned,
            Some(_) => return None,
            None => Trust::None,
        }
    };
    let mut root = start;
    for (i, h) in handoffs.iter().enumerate() {
        if h.n as usize != i + 1 || h.from != root || h.to == root {
            return None;
        }
        root = h.to;
    }
    let mut standing = Standing {
        root: Some(root),
        trust,
        version: GovVersion {
            handoffs: handoffs.len() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let Some(grant) = grant else {
        // A policy means nothing without the grant that says who may write one.
        return gov.policy.is_none().then_some(standing);
    };
    if grant.root != root {
        return None;
    }
    standing.granted = true;
    standing.version.epoch = grant.epoch;
    standing.root_name = clean_person_name(&grant.root_name);
    standing.admins = grant.admins;
    if let Some(s) = &gov.policy {
        let mut p: Policy = open(s, POLICY_DOMAIN)?;
        if p.circle != tag
            || p.epoch != grant.epoch
            || !(1..=MAX_COUNTER).contains(&p.seq)
            || !(s.by == root || standing.admins.contains(&s.by))
        {
            return None;
        }
        p.welcome = clean_welcome(&p.welcome);
        p.providers.retain(|n| Provider::parse(n).is_some());
        p.providers.sort();
        p.providers.dedup();
        for cap in [&mut p.pool, &mut p.member] {
            *cap = cap.filter(|c| c.five_hours <= c.week && c.week <= control::MAX_CAP);
        }
        standing.version.seq = p.seq;
        standing.policy = Some((p, s.by));
    }
    Some(standing)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Merge {
    /// The same documents, or older ones.
    Nothing,
    Newer,
    /// An admin signed two different things as one version. Neither is preferred.
    Conflict,
    Invalid,
}

/// What `incoming` changes, given the documents already held.
pub(super) fn merge(
    circle: &str,
    pin: Option<EndpointId>,
    held: (&Governance, &Standing),
    incoming: &Governance,
) -> Merge {
    let (held, now) = held;
    let Some(next) = verify(circle, pin, incoming) else {
        return Merge::Invalid;
    };
    if held
        .handoffs
        .iter()
        .zip(&incoming.handoffs)
        .any(|(a, b)| a.body != b.body)
    {
        return Merge::Conflict;
    }
    if (next.version.handoffs, next.version.epoch) == (now.version.handoffs, now.version.epoch)
        && held.grant.as_ref().map(|g| &g.body) != incoming.grant.as_ref().map(|g| &g.body)
    {
        return Merge::Conflict;
    }
    match next.version.cmp(&now.version) {
        std::cmp::Ordering::Less => Merge::Nothing,
        std::cmp::Ordering::Greater => Merge::Newer,
        std::cmp::Ordering::Equal
            if held.policy.as_ref().map(|p| &p.body)
                != incoming.policy.as_ref().map(|p| &p.body) =>
        {
            Merge::Conflict
        }
        std::cmp::Ordering::Equal => Merge::Nothing,
    }
}

/// The next grant of `key`, with the policy signed again for it, so that what a removed
/// co-admin signed no longer counts.
fn regrant(
    key: &SecretKey,
    circle: &str,
    handoffs: Vec<Signed>,
    epoch: u64,
    name: &str,
    admins: Vec<EndpointId>,
    policy: Option<Policy>,
) -> Result<Governance> {
    if epoch > MAX_COUNTER {
        return Err("This circle's admin record cannot change any more.".into());
    }
    let tag = circle_tag(circle);
    let grant = Grant {
        circle: tag.clone(),
        epoch,
        root: key.public(),
        root_name: clean_person_name(name),
        admins,
    };
    let policy = match policy {
        Some(p) => Some(sign(
            key,
            POLICY_DOMAIN,
            &Policy {
                circle: tag,
                epoch,
                seq: 1,
                ..p
            },
        )?),
        None => None,
    };
    Ok(Governance {
        handoffs,
        grant: Some(sign(key, GRANT_DOMAIN, &grant)?),
        policy,
    })
}

/// The first grant of a new circle.
pub(super) fn found(key: &SecretKey, circle: &str, name: &str) -> Result<Governance> {
    regrant(key, circle, vec![], 1, name, vec![], None)
}

impl Record {
    /// Who runs this circle, as far as its saved documents and known keys show.
    pub(super) fn standing(&self) -> Standing {
        if !self.governance.is_empty() {
            if let Some(s) = verify(&self.circle, self.admin_pin, &self.governance) {
                return s;
            }
        }
        // No documents (they come from a friend who has them), but the founder can still be
        // recognised by key.
        if let Some(pin) = self.admin_pin.filter(|_| !anchored(&self.circle)) {
            return Standing {
                root: Some(pin),
                trust: Trust::Pinned,
                ..Default::default()
            };
        }
        let founder = std::iter::once(&self.id)
            .chain(self.peers.keys())
            .find(|id| founded_by(&self.circle, id))
            .copied();
        Standing {
            root: founder,
            trust: if founder.is_some() {
                Trust::Anchored
            } else {
                Trust::None
            },
            ..Default::default()
        }
    }

    /// Takes `next` in and, when it makes this device the root, signs its first grant with the
    /// co-admins and policy the circle had.
    fn adopt(&mut self, key: &SecretKey, before: &Standing, next: Governance) -> Result<()> {
        self.governance = next;
        let now = self.standing();
        if now.transfer_pending() && now.root == Some(self.id) {
            let admins = before.admins.iter().filter(|a| **a != self.id);
            self.governance = regrant(
                key,
                &self.circle,
                std::mem::take(&mut self.governance.handoffs),
                // A handoff outranks any epoch, so one that ran out may start again.
                before.version.epoch % MAX_COUNTER + 1,
                &self.my_name,
                admins.copied().collect(),
                before.policy.as_ref().map(|(p, _)| p.clone()),
            )?;
        }
        Ok(())
    }
}

/// Documents exchanged with one friend.
#[derive(Default)]
pub(super) struct Exchange {
    /// What the friend last said it has. None: an app from before v0.2.6.
    have: Option<GovHave>,
    sent: Option<(GovHave, Instant)>,
    checked: Option<Instant>,
}

#[cfg(test)]
impl Exchange {
    pub(super) fn sent_for_test(&self) -> Option<u64> {
        self.sent.as_ref().map(|(have, _)| have.version.epoch)
    }

    pub(super) fn have_for_test(&self) -> Option<&GovHave> {
        self.have.as_ref()
    }
}

/// Admin claims in a circle from before v0.2.6, by the key they start from. Nothing here is
/// trusted until the person pins it.
pub(super) type Claims = BTreeMap<EndpointId, (Governance, Standing)>;

pub(super) fn have(record: &Record, standing: &Standing) -> GovHave {
    GovHave {
        version: standing.version,
        digest: if record.governance.is_empty() {
            String::new()
        } else {
            record.governance.digest()
        },
    }
}

impl Node {
    /// The two heartbeat fields for an approved friend.
    pub(super) fn governance_for(
        &self,
        st: &mut State,
        id: EndpointId,
    ) -> (Option<Value>, Option<Value>) {
        let mine = have(&st.record, &st.standing);
        let field = serde_json::to_value(&mine).ok();
        let ex = st.runtime.exchange.entry(id).or_default();
        let wants = ex.have.as_ref().is_some_and(|theirs| {
            theirs.version < mine.version
                || (theirs.version == mine.version && theirs.digest != mine.digest)
        });
        let due = ex
            .sent
            .as_ref()
            .is_none_or(|(last, at)| at.elapsed() >= if *last == mine { RESEND } else { SEND_GAP });
        if !wants || !due || st.record.governance.is_empty() {
            return (field, None);
        }
        ex.sent = Some((mine, Instant::now()));
        (field, serde_json::to_value(&st.record.governance).ok())
    }

    /// Takes in what a friend's heartbeat carried. A bad document is dropped and the connection
    /// kept: it must not be able to end running work.
    pub(super) fn governance_from(
        &self,
        st: &mut State,
        id: EndpointId,
        theirs: Option<Value>,
        doc: Option<Value>,
    ) -> Result<()> {
        let ex = st.runtime.exchange.entry(id).or_default();
        ex.have = theirs.and_then(|v| serde_json::from_value(v).ok());
        let Some(doc) = doc else { return Ok(()) };
        if ex.checked.is_some_and(|at| at.elapsed() < CHECK_GAP) {
            return Ok(());
        }
        ex.checked = Some(Instant::now());
        let Ok(gov) = serde_json::from_value::<Governance>(doc) else {
            return Ok(());
        };
        self.take_governance(st, gov)
    }

    pub(super) fn take_governance(&self, st: &mut State, gov: Governance) -> Result<()> {
        if gov.is_empty() {
            return Ok(());
        }
        let circle = st.record.circle.clone();
        if !anchored(&circle) {
            if let Some(claim) = verify(&circle, None, &gov) {
                let start = gov.handoffs.first().or(gov.grant.as_ref()).map(|s| s.by);
                if let Some(start) = start.filter(|s| Some(*s) != st.record.admin_pin) {
                    let claims = &mut st.runtime.claims;
                    let newer = claims
                        .get(&start)
                        .is_none_or(|(_, existing)| claim.version > existing.version);
                    if newer && (claims.len() < FRIENDS || claims.contains_key(&start)) {
                        claims.insert(start, (gov, claim));
                    }
                    return Ok(());
                }
            }
            if st.record.admin_pin.is_none() {
                return Ok(());
            }
        }
        let held = (&st.record.governance, &st.standing);
        match merge(&circle, st.record.admin_pin, held, &gov) {
            Merge::Nothing | Merge::Invalid => Ok(()),
            Merge::Conflict if st.record.admin_conflict => Ok(()),
            Merge::Conflict => {
                crate::say("! circle: two different admin records of the same version. Ask the circle's admin which is right.");
                self.update(st, |r| {
                    r.admin_conflict = true;
                    Ok(())
                })
            }
            Merge::Newer => {
                let before = st.standing.clone();
                self.update(st, |r| {
                    r.admin_conflict = false;
                    r.adopt(self.endpoint.secret_key(), &before, gov)
                })?;
                crate::say("○ circle: the admin record was updated");
                Ok(())
            }
        }
    }

    /// The admin operations of `POST /circle`. Only `policy_apply` touches this device's own
    /// limits, and only the caps the person asked for.
    pub(super) fn admin_action(&self, op: &str, args: &Value) -> Result<()> {
        let mut st = self.lock();
        let st = &mut *st;
        let me = st.record.id;
        let key = self.endpoint.secret_key();
        let was = st.standing.clone();
        let root = || -> Result<()> {
            if was.role(&me) != "admin" {
                return Err("Only this circle's admin can do that.".into());
            }
            if !was.granted && !args["start_again"].as_bool().unwrap_or(false) {
                return Err("This device has lost its saved admin record. Wait for a friend who has it to connect, or confirm starting again (`--start-again`), which drops the co-admins and policy.".into());
            }
            Ok(())
        };
        // Where the next grant starts: after the last one, or well past anything lost.
        let next_epoch = if was.granted {
            was.version.epoch.saturating_add(1)
        } else {
            was.version.epoch.saturating_add(RESTART_EPOCHS)
        };
        let policy = was.policy.as_ref().map(|(p, _)| p.clone());
        match op {
            "policy_set" => {
                if !was.is_admin(&me) {
                    return Err("Only this circle's admins can change its policy.".into());
                }
                if was.role(&me) == "admin" {
                    root()?;
                }
                if let Some(expected) = args.get("expected_policy") {
                    let matches = if expected.is_null() {
                        was.policy.is_none()
                    } else {
                        was.policy.is_some()
                            && (expected["epoch"].as_u64(), expected["seq"].as_u64())
                                == (Some(was.version.epoch), Some(was.version.seq))
                    };
                    if !matches {
                        return Err("The circle's policy changed elsewhere while you were editing. Reload and try again.".into());
                    }
                }
                let next = edited(policy.unwrap_or_default(), args)?;
                self.update_settings(st, |r| {
                    let gov = if was.granted && was.version.seq < MAX_COUNTER {
                        let next = Policy {
                            circle: circle_tag(&r.circle),
                            epoch: was.version.epoch,
                            seq: was.version.seq + 1,
                            ..next
                        };
                        Governance {
                            policy: Some(sign(key, POLICY_DOMAIN, &next)?),
                            ..r.governance.clone()
                        }
                    } else if was.role(&me) == "admin" {
                        // A co-admin can use up the counter. A new epoch starts it again.
                        let handoffs = r.governance.handoffs.clone();
                        let admins = was.admins.clone();
                        let next = Some(next);
                        regrant(
                            key, &r.circle, handoffs, next_epoch, &r.my_name, admins, next,
                        )?
                    } else {
                        return Err("Ask the circle's admin to change the policy.".into());
                    };
                    r.governance = gov;
                    r.admin_conflict = false;
                    r.policy_ack = r.standing().version;
                    Ok(())
                })
            }
            "policy_ack" => {
                let seen = version_of(args, &was)?;
                self.update(st, |r| {
                    r.policy_ack = r.policy_ack.max(seen);
                    Ok(())
                })
            }
            "policy_apply" => {
                if args["expected_revision"]
                    .as_u64()
                    .is_some_and(|rev| rev != st.record.settings_revision)
                {
                    return Err(
                        "Your local limits or friends changed while you were reviewing this policy. Reload and try again."
                            .into(),
                    );
                }
                let Some(policy) = policy else {
                    return Err("This circle has no recommended limits.".into());
                };
                if (args["epoch"].as_u64(), args["seq"].as_u64())
                    != (Some(was.version.epoch), Some(was.version.seq))
                {
                    return Err("The circle's policy changed. Read the new one first.".into());
                }
                let pool = args["pool"].as_bool().unwrap_or(false);
                let member = args["member"].as_bool().unwrap_or(false);
                if !pool && !member {
                    return Err("Choose which recommended caps to use.".into());
                }
                self.update_settings(st, |r| {
                    r.apply(&policy, pool, member)?;
                    r.policy_ack = was.version;
                    Ok(())
                })
            }
            "admin_add" | "admin_remove" => {
                root()?;
                let mut admins = was.admins.clone();
                if op == "admin_add" {
                    let id = find(args, st.record.peers.keys())?;
                    if !st.record.peers.get(&id).is_some_and(|p| p.approved) {
                        return Err("Compare the four words and approve this friend first.".into());
                    }
                    if admins.contains(&id) {
                        return Err("This friend is already a co-admin.".into());
                    }
                    if admins.len() >= MAX_CO_ADMINS {
                        return Err("A circle can have three co-admins.".into());
                    }
                    admins.push(id);
                } else {
                    let id = find(args, admins.iter())?;
                    admins.retain(|a| *a != id);
                }
                self.update_settings(st, |r| {
                    let handoffs = r.governance.handoffs.clone();
                    r.governance = regrant(
                        key, &r.circle, handoffs, next_epoch, &r.my_name, admins, policy,
                    )?;
                    r.admin_conflict = false;
                    if r.policy_ack == was.version {
                        r.policy_ack = r.standing().version;
                    }
                    Ok(())
                })
            }
            "admin_transfer" => {
                root()?;
                if args["confirm"] != true {
                    return Err("Handing over the admin role cannot be undone. Confirm it.".into());
                }
                let to = find(args, st.record.peers.keys())?;
                if !st.record.peers.get(&to).is_some_and(|p| p.approved) {
                    return Err("Compare the four words and approve this friend first.".into());
                }
                let online = st.runtime.live.get(&to).is_some_and(Live::fresh);
                let ex = st.runtime.exchange.get(&to);
                if !online || ex.is_none_or(|e| e.have.is_none()) {
                    return Err(
                        "This friend must be online with Agent Relay 0.2.6 or later to take over."
                            .into(),
                    );
                }
                if ex.and_then(|e| e.have.as_ref()) != Some(&have(&st.record, &st.standing)) {
                    return Err(
                        "Wait a moment for this friend to finish syncing the latest admin record, then try again."
                            .into(),
                    );
                }
                if st.record.governance.handoffs.len() >= MAX_HANDOFFS {
                    return Err(
                        "This circle's admin role was handed over four times already.".into(),
                    );
                }
                self.update_settings(st, |r| {
                    let next = Handoff {
                        circle: circle_tag(&r.circle),
                        n: r.governance.handoffs.len() as u32 + 1,
                        from: me,
                        to,
                    };
                    let mut handoffs = r.governance.handoffs.clone();
                    handoffs.push(sign(key, HANDOFF_DOMAIN, &next)?);
                    r.governance = Governance {
                        handoffs,
                        ..Default::default()
                    };
                    Ok(())
                })
            }
            "admin_claim" | "admin_pin" if anchored(&st.record.circle) => {
                Err("This circle's admin is already verified by its ID.".into())
            }
            "admin_claim" => {
                if st.record.admin_pin.is_some() {
                    return Err("You already trust an admin for this circle.".into());
                }
                self.update_settings(st, |r| {
                    r.governance = found(key, &r.circle, &r.my_name)?;
                    r.admin_pin = Some(me);
                    Ok(())
                })
            }
            "admin_pin" => {
                let mut known: Vec<EndpointId> = st
                    .record
                    .peers
                    .iter()
                    .filter(|(_, p)| p.approved)
                    .map(|(id, _)| *id)
                    .collect();
                for (start, (_, standing)) in &st.runtime.claims {
                    if !known.contains(start) {
                        known.push(*start);
                    }
                    if let Some(root_id) = standing.root {
                        if !known.contains(&root_id) {
                            known.push(root_id);
                        }
                    }
                }
                let matched = find(args, known.iter())?;
                let (pin_id, claim) = if let Some((g, _)) = st.runtime.claims.get(&matched) {
                    (matched, Some(g.clone()))
                } else if let Some((start, (g, _))) = st
                    .runtime
                    .claims
                    .iter()
                    .find(|(_, (_, standing))| standing.root == Some(matched))
                {
                    (*start, Some(g.clone()))
                } else {
                    (matched, None)
                };
                self.update_settings(st, |r| {
                    r.governance = claim.unwrap_or_default();
                    r.admin_pin = Some(pin_id);
                    r.admin_conflict = false;
                    r.policy_ack = GovVersion::default();
                    Ok(())
                })?;
                st.runtime.claims.remove(&pin_id);
                Ok(())
            }
            _ => Err("Unknown circle action".into()),
        }
    }

    /// The part of the live view about the admins.
    pub(super) fn admin_fields(&self, st: &State) -> Value {
        fields(&st.record, &st.standing, &st.runtime.claims, |id| {
            st.runtime.live.get(id).is_some_and(Live::fresh)
        })
    }
}

impl Record {
    /// Copies recommended caps into this device's own limits, on the person's request. Nothing
    /// else changes: what is shared, with whom, and every switch stay as they are.
    pub(super) fn apply(&mut self, policy: &Policy, pool: bool, member: bool) -> Result<()> {
        let missing = "The policy recommends no such cap.";
        if pool {
            let cap = policy.pool.ok_or(missing)?;
            self.limits = control::limits(&json!({"limits": {
                "five_hours": cap.five_hours, "week": cap.week, "slots": self.limits.slots}}))?;
        }
        if member {
            let cap = policy.member.ok_or(missing)?;
            for p in self.peers.values_mut() {
                p.limits = control::limits(&json!({"limits": {
                    "five_hours": cap.five_hours, "week": cap.week, "slots": p.limits.slots}}))?;
                p.custom_limits = true;
            }
        }
        Ok(())
    }
}

fn version_of(args: &Value, was: &Standing) -> Result<GovVersion> {
    match (args["epoch"].as_u64(), args["seq"].as_u64()) {
        (Some(epoch), Some(seq)) => Ok(GovVersion {
            handoffs: was.version.handoffs,
            epoch: epoch.min(was.version.epoch),
            seq: if epoch == was.version.epoch {
                seq.min(was.version.seq)
            } else {
                seq.min(MAX_COUNTER)
            },
        }),
        _ => Err("Name the policy version by epoch and seq.".into()),
    }
}

/// One key out of `keys`, by at least its first eight characters.
fn find<'a>(args: &Value, keys: impl Iterator<Item = &'a EndpointId>) -> Result<EndpointId> {
    let prefix = args["id"]
        .as_str()
        .filter(|s| s.len() >= 8)
        .ok_or("Supply at least eight characters of the friend ID")?;
    let found: Vec<_> = keys
        .filter(|id| id.to_string().starts_with(prefix))
        .collect();
    match found.as_slice() {
        [id] => Ok(**id),
        _ => Err("Unknown or ambiguous friend".into()),
    }
}

/// `old` with the fields `args` names. A missing field keeps its value and null clears it.
fn edited(old: Policy, args: &Value) -> Result<Policy> {
    let cap = |field: &str, old: Option<CapHint>| -> Result<Option<CapHint>> {
        match args.get(field) {
            None => Ok(old),
            Some(Value::Null) => Ok(None),
            Some(v) => {
                let l = control::limits(&json!({"limits": v}))?;
                Ok(Some(CapHint {
                    five_hours: l.five_hours,
                    week: l.week,
                }))
            }
        }
    };
    let pool = cap("pool", old.pool)?;
    let member = cap("member", old.member)?;
    let welcome = match args.get("welcome") {
        None => old.welcome,
        Some(Value::Null) => String::new(),
        Some(v) => {
            let text = clean_text(v.as_str().ok_or("Write the welcome as text")?);
            if text.chars().count() > WELCOME_CHARS || text.len() > WELCOME_BYTES {
                return Err("Shorten the welcome to 280 characters (560 bytes).".into());
            }
            text
        }
    };
    let providers = match args.get("providers") {
        None => old.providers,
        Some(Value::Null) => vec![],
        Some(v) => {
            let all: Vec<Provider> =
                serde_json::from_value(v.clone()).map_err(|_| "Select known agents")?;
            let mut names: Vec<_> = all.iter().map(|p| p.as_str().to_string()).collect();
            names.sort();
            names.dedup();
            names
        }
    };
    let invites = match args.get("invites") {
        None => old.invites,
        Some(Value::Null) => InviteRule::Anyone,
        Some(v) => match v.as_str() {
            Some("anyone") => InviteRule::Anyone,
            Some("admins") => InviteRule::Admins,
            _ => return Err("Choose who may invite: anyone or admins".into()),
        },
    };
    Ok(Policy {
        welcome,
        pool,
        member,
        providers,
        invites,
        issued_at: now(),
        ..old
    })
}

fn short(id: &EndpointId) -> String {
    id.to_string().chars().take(12).collect()
}

/// What to call an admin: your own live name, this person's local label, the friend's live
/// self-chosen name, the founder's signed name, then the key prefix.
fn label(record: &Record, standing: &Standing, id: &EndpointId) -> String {
    if *id == record.id && !record.my_name.is_empty() {
        return record.my_name.clone();
    }
    let own = record.peers.get(id).map(|p| p.label.as_str());
    if let Some(own) = own.filter(|l| !l.is_empty()) {
        return own.into();
    }
    let remote = record.peers.get(id).and_then(|p| p.remote_name.as_deref());
    if let Some(remote) = remote.filter(|n| !n.is_empty()) {
        return remote.into();
    }
    let chosen = if standing.root.as_ref() == Some(id) {
        standing.root_name.as_str()
    } else {
        ""
    };
    match chosen {
        "" => short(id),
        name => name.into(),
    }
}

fn policy_json(policy: &Option<(Policy, EndpointId)>) -> Value {
    match policy {
        Some((p, by)) => json!({
            "epoch": p.epoch, "seq": p.seq, "signed_by": by, "issued_at": p.issued_at,
            "welcome": p.welcome, "providers": p.providers, "invites": p.invites,
            "pool": p.pool, "member": p.member,
        }),
        None => Value::Null,
    }
}

/// The admin fields of a circle's view. Never the circle ID.
pub(super) fn fields(
    r: &Record,
    s: &Standing,
    claims: &Claims,
    online: impl Fn(&EndpointId) -> bool,
) -> Value {
    let paired = |id: &EndpointId| r.peers.contains_key(id);
    // In an older circle a claim is shown, marked as unverified, until the person decides.
    let claim = claims.iter().next().filter(|_| !s.trusted());
    let shown = claim.map_or(s, |(_, (_, claim))| claim);
    let admin = shown.root.map(|id| {
        json!({
            "id": id,
            "label": label(r, shown, &id),
            "is_me": id == r.id,
            "verified": shown.trust.as_str(),
            "paired": paired(&id),
            "online": id == r.id || online(&id),
        })
    });
    let admins: Vec<_> = s
        .admins
        .iter()
        .map(|id| {
            json!({"id": id, "label": label(r, s, id), "is_me": *id == r.id, "paired": paired(id)})
        })
        .collect();
    let role = s.role(&r.id);
    let is_admin = s.is_admin(&r.id);
    json!({
        "role": role,
        "is_admin": is_admin,
        "admin": admin,
        "admins": admins,
        "admin_conflict": r.admin_conflict
            || claims.len() > 1
            || (s.trusted() && !claims.is_empty()),
        "transfer_pending": s.transfer_pending(),
        "policy": policy_json(&s.policy),
        "policy_unseen": s.policy.is_some() && s.version > r.policy_ack,
        "can": {
            "invite": s.may_invite(&r.id),
            "edit_policy": is_admin && s.granted,
            "manage_admins": role == "admin" && s.granted,
        },
        "joined_via": r.joined_via,
        "created_at": r.created_at,
    })
}

/// The admin fields of one friend in the view.
pub(super) fn peer_fields(s: &Standing, id: &EndpointId, peer: &Peer, out: &mut Value) {
    out["role"] = json!(match s.role(id) {
        "unknown" => "member",
        role => role,
    });
    out["is_admin"] = json!(s.is_admin(id));
    out["remote_name"] = json!(peer.remote_name);
    let joined = peer
        .joined_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or_else(|| {
            (peer.approved
                && peer.remote_name.is_some()
                && s.root == Some(*id)
                && !s.root_name.is_empty())
            .then_some(s.root_name.as_str())
        });
    out["joined_name"] = json!(joined);
    out["revoked_by_remote"] = json!(peer.revoked_by_remote);
}

/// The documents an invitation carries, if they hold up, and how to describe them.
pub(super) fn of_invite(invite: &control::Invite) -> (Governance, Standing, &'static str) {
    let founder = || Standing {
        root: Some(invite.addr.id),
        trust: Trust::Anchored,
        ..Default::default()
    };
    let none = if founded_by(&invite.circle, &invite.addr.id) {
        founder()
    } else {
        Standing::default()
    };
    let Some(raw) = &invite.governance else {
        return (Governance::default(), none, "absent");
    };
    let gov: Option<Governance> = serde_json::from_value(raw.clone()).ok();
    match gov.and_then(|g| verify(&invite.circle, None, &g).map(|s| (g, s))) {
        Some((g, s)) if s.trusted() => (g, s, "verified"),
        // An older circle: a claim to look at, and nothing to act on before the person pins it.
        Some((_, mut s)) => {
            s.policy = None;
            s.admins.clear();
            (Governance::default(), s, "absent")
        }
        None => (Governance::default(), none, "invalid"),
    }
}

/// What an invitation says, for the person to read before anything happens: no file is written,
/// nothing is stopped and no connection is opened.
pub(super) fn preview(base: &Paths, code: &str) -> Result<Value> {
    let invite = control::Invite::decode(code)?;
    let (_, s, governance) = of_invite(&invite);
    let inviter = invite.addr.id;
    let label = |id: &EndpointId| match s.root_name.as_str() {
        name if !name.is_empty() && s.root.as_ref() == Some(id) => name.to_string(),
        _ => short(id),
    };
    let already_joined = service::circle_ids(base)
        .iter()
        .filter_map(|id| service::read_record(base, id))
        .any(|r| r.circle == invite.circle);
    Ok(json!({
        "name": clean_name(&invite.name),
        "expires_at": invite.expires,
        "inviter": {"id": inviter, "role": s.role(&inviter)},
        "admin": s.root.map(|id| json!({
            "id": id, "label": label(&id), "is_me": false, "verified": s.trust.as_str(),
            "paired": false, "online": false,
        })),
        "admins": s.admins.iter().map(|id| json!({
            "id": id, "label": label(id), "is_me": false, "paired": false,
        })).collect::<Vec<_>>(),
        "policy": policy_json(&s.policy),
        "governance": governance,
        "already_joined": already_joined,
    }))
}
