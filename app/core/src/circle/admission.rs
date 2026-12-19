//! Active reservations count against both rolling windows. A crash, lost stream
//! or absent usage report leaves the conservative debit in place.
use super::*;
use protocol::messages::Usage;

const WEEK: u64 = 7 * 86400;
#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Ledger {
    charges: Vec<Charge>,
    pub(super) bench: BTreeMap<Provider, u64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Charge {
    peer: EndpointId,
    at: u64,
    id: String,
    tokens: u64,
}

impl Ledger {
    pub(super) fn prune(&mut self) {
        let t = now();
        self.charges.retain(|c| c.at + WEEK > t);
        self.bench.retain(|_, until| *until > t);
    }
    pub(super) fn is_empty(&self) -> bool {
        self.charges.is_empty() && self.bench.is_empty()
    }
    pub fn served(&self, id: EndpointId) -> u64 {
        self.charges
            .iter()
            .filter(|c| c.peer == id && c.at + WEEK > now())
            .map(|c| c.tokens)
            .fold(0, u64::saturating_add)
    }
    fn fits(&self, peer: Option<EndpointId>, limits: Limits, cost: u64) -> bool {
        let t = now();
        let (mut short, mut week) = (cost, cost);
        for c in &self.charges {
            if peer.is_some_and(|id| id != c.peer) {
                continue;
            }
            if c.at + 18000 > t {
                short = short.saturating_add(c.tokens);
            }
            if c.at + WEEK > t {
                week = week.saturating_add(c.tokens);
            }
        }
        short <= limits.five_hours && week <= limits.week
    }
}

pub(super) struct Reservation<'a> {
    node: &'a Node,
    peer: EndpointId,
    id: String,
    provider: Provider,
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut st = self.node.lock();
        if let Some(active) = st.runtime.active.get_mut(&self.peer) {
            *active -= 1;
            if *active == 0 {
                st.runtime.active.remove(&self.peer);
            }
        }
    }
}

impl Reservation<'_> {
    pub fn settle(&self, usage: Usage, bench: Option<u64>) -> Result<()> {
        let total = usage.input.saturating_add(usage.output);
        if total == 0 && bench.is_none() {
            return Ok(());
        }
        self.node.update(&mut self.node.lock(), |r| {
            if let Some(seconds) = bench {
                r.ledger
                    .bench
                    .insert(self.provider, now() + seconds.clamp(5, 86400));
                r.ledger.charges.retain(|c| c.id != self.id);
            } else if let Some(c) = r.ledger.charges.iter_mut().find(|c| c.id == self.id) {
                c.tokens = total;
            }
            Ok(())
        })
    }
}

pub(super) fn cost(provider: Provider, bytes: usize) -> u64 {
    // Charge canonical bytes as input plus an output allowance. Codex has no
    // configurable output cap in the Responses subscription API.
    bytes as u64
        + if provider == Provider::Codex {
            128_000
        } else {
            8192
        }
}
impl Node {
    fn available(&self, st: &State, id: EndpointId, p: Provider, cost: u64) -> bool {
        let r = &st.record;
        let Some(friend) = r.peers.get(&id) else {
            return false;
        };
        !r.paused
            && friend.approved
            && friend.may_consume
            && r.providers.contains(&p)
            && st.runtime.active.get(&id).copied().unwrap_or_default() < friend.limits.slots
            && st.runtime.active.values().sum::<u32>() < r.limits.slots
            && r.ledger.bench.get(&p).is_none_or(|until| *until <= now())
            && r.ledger.fits(None, r.limits, cost)
            && r.ledger.fits(Some(id), friend.limits, cost)
            && !self.donor.paused(p)
            && !self.donor.limited(p)
    }
    pub(super) fn offers(&self, st: &State, id: EndpointId) -> Vec<Provider> {
        Provider::ALL
            .iter()
            .copied()
            .filter(|&p| self.available(st, id, p, cost(p, 1)) && st.runtime.logins.contains(&p))
            .collect()
    }
    pub(super) fn reserve(
        &self,
        conn: &Connection,
        p: Provider,
        bytes: usize,
    ) -> Result<Reservation<'_>> {
        let mut st = self.lock();
        let peer = conn.remote_id();
        let tokens = cost(p, bytes);
        if !st.current(conn)
            || !self.available(&st, peer, p, tokens)
            || !st.runtime.logins.contains(&p)
        {
            return Err("Busy".into());
        }
        let id = protocol::RequestId::random().to_string();
        self.update(&mut st, |r| {
            r.ledger.charges.retain(|c| c.at + WEEK > now());
            if r.ledger.charges.len() >= 50_000 {
                return Err("Ledger full".into());
            }
            r.ledger.charges.push(Charge {
                peer,
                at: now(),
                id: id.clone(),
                tokens,
            });
            Ok(())
        })?;
        *st.runtime.active.entry(peer).or_default() += 1;
        Ok(Reservation {
            node: self,
            peer,
            id,
            provider: p,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_windows_and_friend_debits_are_independent() {
        let peer = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let limits = Limits {
            five_hours: 100,
            week: 150,
            slots: 2,
        };
        let mut ledger = Ledger::default();
        for (id, age, tokens) in [
            (peer, 10, 50),
            (other, 10, 40),
            (peer, 19000, 60),
            (other, WEEK + 1, 500),
        ] {
            ledger.charges.push(Charge {
                peer: id,
                at: now() - age,
                id: protocol::new_request_id(),
                tokens,
            });
        }
        assert!(ledger.fits(Some(peer), limits, 40));
        assert!(!ledger.fits(Some(peer), limits, 41)); // Weekly balance is binding.
        assert!(ledger.fits(Some(other), limits, 60));
        assert!(!ledger.fits(Some(other), limits, 61)); // Five-hour balance is binding.
        assert!(!ledger.fits(None, limits, 1));
    }
}
