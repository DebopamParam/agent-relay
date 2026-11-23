"""Sticky routing rules, checked on the pure route() function with several donors."""
import json
import sys
import tempfile
import time
import unittest
from unittest import mock
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "gateway"))
import server  # noqa: E402
from server import (Consumer, Donor, Job, Refused, Relay, apply_policy, canonical_body,  # noqa: E402
                    client_allowed, model_allowed, prefix_chain, route, session_ids, session_key)


def donor(name, share=20.0, donated=0.0, providers=("codex",), slots=64):
    # Many slots by default: most tests here place requests without a donor ever taking them.
    d = Donor(name, name, "sha", 0.0, {p: {"5h": share, "week": 50.0} for p in providers})
    for p in providers:
        d.windows[p] = {"5h": {"base": 10.0, "pct": 10.0 + donated, "reset_at": time.time() + 3600}}
    d.last_seen = time.time()
    d.slots = slots
    return d


class Routing(unittest.TestCase):
    def test_new_session_goes_to_most_remaining_budget(self):
        a, b = donor("a", donated=18), donor("b", donated=2)
        self.assertEqual(route([a, b], None, time.time()), (b, "new"))

    def test_session_stays_pinned_even_when_another_donor_has_more_budget(self):
        a, b = donor("a", donated=18), donor("b")
        self.assertEqual(route([a, b], a, time.time()), (a, "pinned"))

    def test_switches_only_when_pinned_donor_uses_up_its_share(self):
        a, b = donor("a", donated=20), donor("b")
        self.assertEqual(route([a, b], a, time.time()), (b, "switched"))

    def test_switches_when_provider_limited_the_pinned_donor(self):
        a, b = donor("a"), donor("b")
        a.limited_until = {"codex": time.time() + 60}
        self.assertEqual(route([a, b], a, time.time()), (b, "switched"))

    def test_offline_and_paused_donors_are_skipped(self):
        a, b, c = donor("a"), donor("b"), donor("c")
        a.last_seen = 0
        b.paused = True
        self.assertEqual(route([a, b, c], a, time.time()), (c, "switched"))

    def test_share_counts_from_where_the_window_stood(self):
        a = Donor("a", "a", "sha", 0.0, {"codex": {"5h": 20.0, "week": 50.0}})
        t = time.time()
        a.note_quota("codex", {"primary_pct": 40.0, "primary_reset_at": t + 3600}, t)
        a.note_quota("codex", {"primary_pct": 55.0, "primary_reset_at": t + 3600}, t)
        self.assertEqual(a.donated("codex", "5h", t), 15.0)
        a.note_quota("codex", {"primary_pct": 61.0, "primary_reset_at": t + 3600}, t)
        self.assertLessEqual(a.headroom("codex", t), 0)

    def test_share_frees_when_the_window_resets(self):
        a = donor("a", donated=20)
        later = time.time() + 7200
        self.assertEqual(a.donated("codex", "5h", later), 0.0)
        a.note_quota("codex", {"primary_pct": 2.0, "primary_reset_at": later + 18000}, later)
        self.assertEqual(a.windows["codex"]["5h"]["base"], 2.0)

    def test_no_capacity(self):
        self.assertEqual(route([donor("a", donated=20)], None, time.time()), (None, None))

    def test_routes_only_to_donors_sharing_that_agent(self):
        a, b = donor("a", providers=("codex",)), donor("b", providers=("claude",))
        self.assertEqual(route([a, b], None, time.time(), "claude"), (b, "new"))
        self.assertEqual(route([a], None, time.time(), "claude"), (None, None))

    def test_agents_have_separate_shares(self):
        a = donor("a", providers=("codex", "claude"))
        a.windows["codex"]["5h"]["pct"] = 40.0  # Codex share used up, Claude untouched.
        t = time.time()
        self.assertEqual(route([a], None, t, "codex"), (None, None))
        self.assertEqual(route([a], None, t, "claude"), (a, "new"))
        self.assertEqual(a.state(t), "ready")

    def test_skips_an_agent_the_donor_device_is_not_signed_in_to(self):
        a = donor("a", providers=("codex", "claude"))
        a.logins = ["codex"]
        self.assertEqual(route([a], None, time.time(), "claude"), (None, None))
        self.assertEqual(a.public(time.time())["providers"]["claude"]["state"], "no_login")


class SubAgents(unittest.TestCase):
    """Sub-agents send their parent's session id. Each is routed as a session of its own."""

    C = Consumer("csm_a", "a", "", 0.0)
    CODEX = {"session-id": "s1", "thread-id": "s1"}
    CLAUDE = {"x-claude-code-session-id": "s1"}

    def test_the_main_thread_keeps_its_session_key(self):
        self.assertEqual(session_ids("codex", self.CODEX, {}), ("s1", None))
        self.assertEqual(session_ids("claude", self.CLAUDE, {}), ("s1", None))
        self.assertEqual(session_key(self.C, "codex", self.CODEX, {}), session_key(self.C, "codex", {"session_id": "s1"}, {}))

    def test_each_sub_agent_gets_its_own_stable_key(self):
        for provider, main, name in (("codex", self.CODEX, "thread-id"), ("claude", self.CLAUDE, "x-claude-code-agent-id")):
            keys = [session_key(self.C, provider, {**main, name: sub}, {}) for sub in ("t1", "t2", "t1")]
            self.assertEqual(keys[0], keys[2], provider)
            self.assertEqual(len({session_key(self.C, provider, main, {}), keys[0], keys[1]}), 3, provider)

    def test_a_malformed_sub_agent_id_falls_back_to_the_parent_session(self):
        for bad in ("", "x" * 129, "caf\u00e9", "a\nb"):
            self.assertEqual(session_ids("claude", {**self.CLAUDE, "x-claude-code-agent-id": bad}, {}), ("s1", None), bad)

    def test_the_two_agents_never_share_a_session_key(self):
        same = {"session-id": "s1", "x-claude-code-session-id": "s1", "thread-id": "t1", "x-claude-code-agent-id": "t1"}
        self.assertNotEqual(session_key(self.C, "codex", same, {}), session_key(self.C, "claude", same, {}))
        other = Consumer("csm_b", "b", "", 0.0)
        self.assertNotEqual(session_key(self.C, "codex", same, {}), session_key(other, "codex", same, {}))

    def relay(self, donors):
        relay = Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
        relay.donors = {d.id: d for d in donors}
        return relay

    def test_sub_agents_of_one_thread_spread_evenly_and_stay_put(self):
        relay = self.relay([donor("a"), donor("b"), donor("c")])
        placed = {}
        for n in range(9):
            job = Job(self.C, "codex", "/responses", f"sub-{n}", {}, b"x" * 40000, sub=True)
            self.assertEqual(relay.assign(job), "new")
            placed[n] = job.donor.id
        self.assertEqual(sorted(list(placed.values()).count(d) for d in "abc"), [3, 3, 3])
        for n in range(9):
            job = Job(self.C, "codex", "/responses", f"sub-{n}", {}, b"")
            self.assertEqual(relay.assign(job), "pinned")
            self.assertEqual(job.donor.id, placed[n])
        self.assertTrue(all(s.sub for s in relay.sessions.values()))


    def test_a_request_only_ever_lands_on_a_donor_sharing_its_agent(self):
        codex_only, claude_only = donor("x", providers=("codex",)), donor("y", providers=("claude",))
        both = donor("z", providers=("codex", "claude"))
        relay = self.relay([codex_only, claude_only, both])
        for n in range(40):
            for provider, never in (("codex", "y"), ("claude", "x")):
                job = Job(self.C, provider, "/", f"{provider}-{n}", {}, b"", sub=bool(n % 2))
                self.assertIsNotNone(relay.assign(job))
                self.assertIn(provider, job.donor.shares)
                self.assertNotEqual(job.donor.id, never)
        # Heavy load on the only donors of one agent never spills that agent onto the other's donor.
        self.assertEqual(route([codex_only], None, time.time(), "claude"), (None, None))
        claude_only.note_load("claude", 10**9, time.time())
        self.assertEqual(route([codex_only, claude_only], None, time.time(), "claude"), (claude_only, "new"))

    def test_a_session_cannot_be_reused_by_the_other_agent(self):
        relay = self.relay([donor("z", providers=("codex", "claude"))])
        self.assertEqual(relay.assign(Job(self.C, "codex", "/responses", "same-key", {}, b"")), "new")
        self.assertIsNone(relay.assign(Job(self.C, "claude", "/v1/messages", "same-key", {}, b"")))

    def test_sub_agents_may_use_any_model_of_their_own_provider_only(self):
        for model in ("gpt-6.1-sol", "gpt-6-astra", "codex-mini-latest"):
            self.assertTrue(model_allowed("codex", model))
        for model in ("claude-haiku-5-5", "claude-sonnet-5-5"):
            self.assertTrue(model_allowed("claude", model))
            self.assertFalse(model_allowed("codex", model))
        self.assertFalse(model_allowed("claude", "gpt-6-astra"))


class FairLoad(unittest.TestCase):
    """Where a session goes when it needs a donor: fair by load and share, and aware of the prompt cache."""

    C = Consumer("csm_a", "a", "", 0.0)

    def relay(self, donors):
        relay = Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
        relay.donors = {d.id: d for d in donors}
        return relay

    def job(self, session, body=None, size=40000):
        raw = json.dumps(body).encode() if body else b"x" * size
        job = Job(self.C, "codex", "/responses", session, {}, raw)
        job.chain = prefix_chain("codex", body)
        return job

    def run_turn(self, relay, job, tokens=(10000, 0, 500)):
        how = relay.assign(job)
        relay.finish(job, tokens, None)
        relay.release(job)
        return how

    def test_load_is_tokens_not_sessions(self):
        a, b = donor("a"), donor("b")
        t = time.time()
        a.note_load("codex", 50000, t)  # one heavy main thread
        for _ in range(3):
            b.note_load("codex", 2000, t)  # three small sub-agents
        self.assertEqual(route([a, b], None, t, size=5000), (b, "new"))

    def test_running_requests_count_before_they_finish(self):
        relay = self.relay([donor("a"), donor("b")])
        first, second = self.job("one"), self.job("two")
        relay.assign(first)
        relay.assign(second)
        self.assertNotEqual(first.donor.id, second.donor.id)
        relay.release(first)
        relay.release(second)
        self.assertEqual([d.pending["codex"] for d in relay.donors.values()], [0.0, 0.0])

    def test_a_rerouted_request_frees_the_load_it_held(self):
        relay = self.relay([donor("a"), donor("b")])
        job = self.job("one")
        relay.assign(job)
        first = job.donor
        self.assertTrue(relay.withdraw(job))
        self.assertEqual(first.pending["codex"], 0.0)

    def test_donors_are_used_in_proportion_to_the_share_they_have_left(self):
        relay = self.relay([donor("a", share=40), donor("b", share=20), donor("c", share=20)])
        for n in range(80):
            self.run_turn(relay, self.job(f"s{n}"))
        per = [sum(1 for s in relay.sessions.values() if s.donor_id == d) for d in "abc"]
        self.assertEqual(per, [40, 20, 20])

    def test_recent_load_fades(self):
        a = donor("a")
        t = time.time()
        a.note_load("codex", 8000, t)
        self.assertAlmostEqual(a.load("codex", t + 600), 4000)
        self.assertLess(a.load("codex", t + 7200), 5)

    def test_a_warm_session_never_moves_for_balance(self):
        a, b = donor("a"), donor("b")
        t = time.time()
        a.note_load("codex", 10**7, t)
        self.assertEqual(route([a, b], a, t, size=50000), (a, "pinned"))

    def test_an_idle_session_moves_to_a_much_less_loaded_donor_only(self):
        a, b = donor("a"), donor("b")
        t = time.time()
        a.note_load("codex", 60000, t)
        b.note_load("codex", 55000, t)
        self.assertEqual(route([a, b], a, t, size=5000, idle=True), (a, "pinned"))  # within the margin
        b.recent.clear()
        self.assertEqual(route([a, b], a, t, size=5000, idle=True), (b, "rebalanced"))

    def test_the_relay_treats_a_session_as_idle_once_its_cache_has_expired(self):
        relay = self.relay([donor("a"), donor("b")])
        self.run_turn(relay, self.job("main"), (60000, 0, 500))
        home = relay.sessions["main"].donor_id
        self.assertEqual(self.run_turn(relay, self.job("main"), (60000, 50000, 500)), "pinned")
        relay.sessions["main"].last_at -= server.CACHE_TTL_SECONDS + 1
        self.assertEqual(self.run_turn(relay, self.job("main")), "rebalanced")
        self.assertNotEqual(relay.sessions["main"].donor_id, home)

    def test_prompts_share_a_cached_start_as_far_as_they_agree(self):
        base = {"model": "gpt-6.1-sol", "instructions": "be brief", "input": [{"role": "user", "content": "x" * 4000}]}
        longer = {**base, "input": base["input"] + [{"role": "assistant", "content": "y" * 4000}]}
        other = {**base, "input": [{"role": "user", "content": "z" * 4000}]}
        a = donor("a")
        t = time.time()
        a.note_prefix("codex", prefix_chain("codex", base), t)
        whole = prefix_chain("codex", base)[-1][1]
        self.assertAlmostEqual(a.cached_prefix("codex", prefix_chain("codex", longer), t), whole)
        self.assertLess(a.cached_prefix("codex", prefix_chain("codex", other), t), 10)
        self.assertEqual(a.cached_prefix("codex", prefix_chain("codex", {**longer, "model": "gpt-6-astra"}), t), 0)
        self.assertEqual(a.cached_prefix("codex", prefix_chain("codex", longer), t + server.CACHE_TTL_SECONDS + 1), 0)

    def test_cache_markers_moving_between_turns_do_not_hide_the_shared_start(self):
        def turn(*texts):
            messages = [{"role": "user", "content": [{"type": "text", "text": x}]} for x in texts]
            messages[-1]["content"][0]["cache_control"] = {"type": "ephemeral"}
            return {"model": "claude-opus-5-5", "system": "s", "messages": messages}
        a = donor("a", providers=("claude",))
        t = time.time()
        first = prefix_chain("claude", turn("one" * 500))
        a.note_prefix("claude", first, t)
        self.assertAlmostEqual(a.cached_prefix("claude", prefix_chain("claude", turn("one" * 500, "two")), t), first[-1][1])

    def test_a_forked_sub_agent_leans_toward_the_donor_holding_its_history(self):
        relay = self.relay([donor("a"), donor("b"), donor("c")])
        history = [{"role": "user", "content": f"turn {i} " + "h" * 8000} for i in range(40)]  # about 80k tokens
        parent = {"model": "gpt-6.1-sol", "instructions": "be brief", "input": history}
        self.run_turn(relay, self.job("main", parent), (80000, 72000, 500))  # a turn well into the conversation
        home = relay.sessions["main"].donor_id
        forked = {**parent, "input": history + [{"role": "user", "content": "SUBTASK 1"}]}
        fresh = {"model": "gpt-6.1-sol", "instructions": "be brief", "input": [{"role": "user", "content": "SUBTASK 2 " + "f" * 8000}]}
        a, b = self.job("fork", forked), self.job("fresh", fresh)
        relay.assign(a)
        relay.assign(b)
        self.assertEqual(a.donor.id, home)      # the cached history is worth more than an idle donor
        self.assertNotEqual(b.donor.id, home)   # nothing cached for it, so it takes an idle donor
        self.assertLess(a.reserved[1], a.size / 5)

    def test_cache_affinity_can_be_turned_off_to_spread_regardless(self):
        relay = self.relay([donor("a"), donor("b")])
        history = [{"role": "user", "content": f"turn {i} " + "h" * 8000} for i in range(40)]
        parent = {"model": "gpt-6.1-sol", "instructions": "be brief", "input": history}
        self.run_turn(relay, self.job("main", parent), (80000, 72000, 500))
        home = relay.sessions["main"].donor_id
        job = self.job("fork", {**parent, "input": history + [{"role": "user", "content": "SUBTASK 1"}]})
        with mock.patch.object(server, "CACHE_AFFINITY", 0.0):
            relay.assign(job)
        self.assertNotEqual(job.donor.id, home)

    def test_forked_sub_agents_still_spread_once_the_cache_is_worth_less_than_the_imbalance(self):
        relay = self.relay([donor("a"), donor("b")])
        history = [{"role": "user", "content": "h" * 8000} for _ in range(4)]  # about 8k tokens
        parent = {"model": "gpt-6.1-sol", "instructions": "be brief", "input": history}
        self.run_turn(relay, self.job("main", parent), (8000, 0, 500))
        home = relay.sessions["main"].donor_id
        homes = []
        for n in range(30):
            job = self.job(f"fork-{n}", {**parent, "input": history + [{"role": "user", "content": f"SUBTASK {n}"}]})
            relay.assign(job)
            homes.append(job.donor.id)
        # A cached fork costs its donor about an eighth of a cold one, so the donor holding the
        # history takes more of them, and the load the two donors carry stays level.
        self.assertGreater(homes.count(home), len(homes) / 2)
        self.assertGreaterEqual(len(homes) - homes.count(home), 3)
        a, b = (d.load("codex", time.time()) for d in relay.donors.values())
        self.assertLess(abs(a - b), 9000)


def bare_relay(donors):
    relay = Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
    relay.donors = {d.id: d for d in donors}
    return relay


class Slots(unittest.TestCase):
    """A: donors report their slots and stay alive while full; requests wait for a slot."""

    C = Consumer("csm_a", "a", "", 0.0)

    def job(self, session):
        return Job(self.C, "codex", "/responses", session, {}, b"x" * 8000)

    def test_a_full_donor_that_sends_heartbeats_is_not_offline(self):
        t = time.time()
        d = donor("a", slots=2)
        d.beats, d.active_jobs = True, 2
        d.last_seen = t - 10  # has not polled for a while: every slot is busy
        self.assertEqual(d.state(t), "busy")
        d.last_seen = t - server.HEARTBEAT_STALE_SECONDS - 1
        self.assertEqual(d.state(t), "offline")  # heartbeats stopped: gone within seconds

    def test_an_older_donor_without_heartbeats_keeps_the_longer_grace(self):
        d = Donor("a", "a", "sha", 0.0, {"codex": {"5h": 20.0, "week": 20.0}})
        self.assertEqual(d.slots, server.DEFAULT_SLOTS)
        t = time.time()
        d.last_seen = t - 30
        self.assertEqual(d.state(t), "ready")
        d.last_seen = t - server.DONOR_STALE_SECONDS - 1
        self.assertEqual(d.state(t), "offline")

    def test_a_new_session_goes_to_a_donor_with_a_free_slot(self):
        a, b = donor("a", slots=1), donor("b", slots=1)
        a.active_jobs = 1
        b.note_load("codex", 10**6, time.time())  # far more loaded, but it has a slot
        self.assertEqual(route([a, b], None, time.time()), (b, "new"))

    def test_a_warm_session_waits_for_its_own_full_donor(self):
        a, b = donor("a", slots=1), donor("b", slots=1)
        a.active_jobs = 1
        self.assertEqual(route([a, b], a, time.time()), (a, "pinned"))

    def test_when_every_donor_is_full_requests_wait_and_are_served_oldest_first(self):
        a, b = donor("a", slots=1), donor("b", slots=1)
        relay = bare_relay([a, b])
        jobs = [self.job(f"s{n}") for n in range(4)]
        self.assertEqual([relay.assign(j) for j in jobs], ["new", "new", "queued", "queued"])
        self.assertIs(relay.poll(jobs[0].donor), jobs[0])
        self.assertIs(relay.poll(jobs[1].donor), jobs[1])
        first = jobs[1].donor
        relay.release(jobs[1])
        self.assertIs(relay.poll(first), jobs[2])  # the oldest waiting request, on whichever donor frees up
        self.assertEqual(relay.sessions["s2"].donor_id, first.id)
        self.assertEqual(list(relay.waiting), [jobs[3]])

    def test_a_request_held_by_a_donor_that_went_silent_moves_at_once(self):
        a, b = donor("a", slots=1), donor("b", slots=1)
        a.beats = True
        relay = bare_relay([a, b])
        relay.donors = {"a": a}
        job = self.job("s")
        relay.assign(job)
        self.assertIs(relay.poll(a), job)
        relay.donors["b"] = b
        self.assertFalse(relay.tend(job))
        a.last_seen = time.time() - server.HEARTBEAT_STALE_SECONDS - 1
        self.assertTrue(relay.tend(job))
        self.assertEqual((a.active_jobs, a.inflight["codex"]), (0, 0.0))
        self.assertEqual(relay.assign(job), "switched")
        self.assertIs(job.donor, b)

    def test_a_warm_session_moves_after_the_pin_wait_only_to_a_free_slot(self):
        a, b = donor("a", slots=1), donor("b", slots=1)
        relay = bare_relay([a, b])
        relay.donors = {"a": a}
        first = self.job("s")
        relay.assign(first)
        relay.poll(a)
        relay.donors["b"] = b
        b.active_jobs = 1
        second = self.job("s")
        self.assertEqual(relay.assign(second), "pinned")
        second.placed_at -= server.PIN_WAIT_SECONDS + 1
        self.assertFalse(relay.tend(second))  # nowhere better to go
        b.active_jobs = 0
        self.assertTrue(relay.tend(second))
        self.assertEqual(relay.assign(second), "switched")
        self.assertIs(second.donor, b)


class Faults(unittest.TestCase):
    """B: donor-side faults before the first byte move the request and take the donor out."""

    def test_what_counts_as_a_donor_fault(self):
        provider = {"content-type": "application/json"}
        cases = [(429, {"relay-reason": "upstream_limit"}, "limit"), (429, provider, None),
                 (401, provider, "login_rejected"), (403, provider, "forbidden"),
                 (503, {"relay-reason": "login_unavailable"}, "login_unavailable"),
                 (503, {}, "login_unavailable"),   # an older donor's own refusal
                 (503, provider, None),            # the provider's own outage goes back as it is
                 (502, {"relay-reason": "unreachable"}, "unreachable"), (502, {}, "unreachable"),
                 (400, {}, None), (200, provider, None)]
        for status, meta, want in cases:
            self.assertEqual(server.donor_fault(status, meta), want, (status, meta))

    def test_a_rejected_login_is_skipped_until_the_donor_offers_it_again(self):
        a, b = donor("a"), donor("b")
        t = time.time()
        a.logins = ["codex"]
        a.note_fault("codex", "login_rejected", t)
        self.assertEqual(a.public(t)["providers"]["codex"]["state"], "login_rejected")
        self.assertEqual(route([a, b], a, t), (b, "switched"))
        a.note_logins(["codex"], t)  # a report from before the donor noticed: still rejected
        self.assertFalse(a.eligible("codex", t))
        a.note_logins([], t)         # the donor stopped offering it
        self.assertEqual(a.provider_state("codex", t), "login_rejected")
        a.note_logins(["codex"], t)  # and offers it again: the login on the device changed
        self.assertTrue(a.eligible("codex", t))

    def test_an_older_donor_is_tried_again_after_a_while(self):
        a = donor("a")
        t = time.time()
        a.note_fault("codex", "login_rejected", t)
        self.assertFalse(a.eligible("codex", t + server.LOGIN_RETRY_SECONDS - 1))
        self.assertEqual(a.provider_state("codex", t + server.LOGIN_RETRY_SECONDS + 1), "ok")

    def test_a_donor_that_cannot_reach_its_provider_rests_briefly(self):
        a = donor("a", providers=("codex", "claude"))
        t = time.time()
        a.note_fault("codex", "unreachable", t)
        self.assertEqual(a.provider_state("codex", t), "unreachable")
        self.assertTrue(a.eligible("claude", t))  # the other agent is unaffected
        self.assertEqual(a.provider_state("codex", t + server.UNREACHABLE_SECONDS + 1), "ok")



class Owner(unittest.TestCase):
    """The device owner pauses agents and lowers limits. The admin's share stays the hard cap."""

    def test_the_lower_limit_wins(self):
        a = donor("a", share=20.0)
        a.owner = server.parse_owner('{"shares": {"codex": {"5h": 5}}}')
        self.assertEqual(a.share("codex", "5h"), 5.0)
        self.assertEqual(a.share("codex", "week"), 50.0)  # the owner left the week alone
        a.owner = server.parse_owner('{"shares": {"codex": {"5h": 90, "week": 100}}}')
        self.assertEqual((a.share("codex", "5h"), a.share("codex", "week")), (20.0, 50.0))

    def test_a_limit_already_used_keeps_the_donor_out(self):
        a, b = donor("a", donated=6), donor("b", donated=6)
        t = time.time()
        a.owner = server.parse_owner('{"shares": {"codex": {"5h": 5}}}')
        self.assertEqual(a.provider_state("codex", t), "exhausted")
        self.assertEqual(route([a, b], a, t), (b, "switched"))

    def test_a_paused_agent_is_skipped_and_the_other_still_serves(self):
        a = donor("a", providers=("codex", "claude"))
        t = time.time()
        a.owner = server.parse_owner('{"paused": ["codex"]}')
        self.assertFalse(a.eligible("codex", t))
        self.assertTrue(a.eligible("claude", t))
        self.assertEqual(a.public(t)["paused_by"], None)
        a.owner = server.parse_owner('{"paused": ["codex", "claude"]}')
        self.assertEqual((a.state(t), a.public(t)["paused_by"]), ("paused", "owner"))
        a.paused = True
        self.assertEqual(a.public(t)["paused_by"], "admin")

    def test_only_known_agents_windows_and_percents_are_kept(self):
        got = server.parse_owner(json.dumps({"paused": ["codex", "gemini", 3], "shares": {
            "codex": {"5h": 10, "week": 101, "day": 5}, "claude": {"5h": True}, "x": {"5h": 1}}}))
        self.assertEqual(got, {"paused": ["codex"], "shares": {"codex": {"5h": 10.0}}})
        for raw in ("[]", "nope", '{"paused": "codex"}', '{"shares": []}', "{" + " " * 3000 + "}"):
            self.assertIsNone(server.parse_owner(raw), raw)

    def test_a_pause_that_raced_a_request_moves_it_without_blaming_the_login(self):
        self.assertEqual(server.donor_fault(503, {"relay-reason": "donor_paused"}), "paused")


class Limits(unittest.TestCase):
    """A provider limit benches a donor until the limit it hit lifts, not until the latest reset."""

    def bench(self, d, meta, t):
        relay = Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
        relay.donors[d.id] = d
        return relay.bench(d, "claude", meta, t)

    def claude_meta(self, five, week, t):
        return {"anthropic-ratelimit-unified-5h-utilization": str(five),
                "anthropic-ratelimit-unified-7d-utilization": str(week),
                "anthropic-ratelimit-unified-5h-reset": str(int(t + 3600)),
                "anthropic-ratelimit-unified-7d-reset": str(int(t + 5 * 86400))}

    def test_a_full_five_hour_window_lifts_at_its_own_reset(self):
        d, t = donor("a", providers=("claude",)), time.time()
        self.assertEqual(self.bench(d, self.claude_meta(1.0, 0.4, t), t), int(t + 3600))

    def test_a_full_week_waits_for_the_weekly_reset(self):
        d, t = donor("a", providers=("claude",)), time.time()
        self.assertEqual(self.bench(d, self.claude_meta(1.0, 1.0, t), t), int(t + 5 * 86400))

    def test_retry_after_decides_when_no_window_is_full(self):
        d, t = donor("a", providers=("claude",)), time.time()
        meta = {**self.claude_meta(0.5, 0.4, t), "retry-after": "120"}
        self.assertEqual(self.bench(d, meta, t), t + 120)

    def test_without_a_hint_the_wait_starts_short_and_doubles(self):
        d, t = donor("a", providers=("claude",)), time.time()
        first = self.bench(d, {}, t)
        second = self.bench(d, {}, t)
        self.assertEqual((first - t, second - t), (server.LIMIT_BACKOFF_SECONDS, 2 * server.LIMIT_BACKOFF_SECONDS))
        for _ in range(20):
            last = self.bench(d, {}, t)
        self.assertEqual(last - t, server.EXHAUSTED_FALLBACK_SECONDS)

    def test_the_donors_own_stop_at_waits_for_the_week(self):
        d, t = donor("a", providers=("claude",)), time.time()
        d.windows["claude"]["week"] = {"base": 10.0, "pct": 80.0, "reset_at": t + 2 * 86400}
        self.assertEqual(self.bench(d, {"relay-reason": "donor_limit"}, t), t + 2 * 86400)


class OwnDonor(unittest.TestCase):
    """A consumer linked to the donor on their own machine is never sent there."""

    def relay(self, donors):
        relay = Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
        relay.donors = {d.id: d for d in donors}
        return relay

    def test_requests_skip_the_consumers_own_donor(self):
        mine, other = donor("mine", donated=0), donor("other", donated=15)
        relay = self.relay([mine, other])
        me = Consumer("csm_me", "me", "", 0.0, donor_id="mine")
        for n in range(5):
            job = Job(me, "codex", "/responses", f"s-{n}", {}, b"x" * 4000)
            relay.assign(job)
            self.assertIs(job.donor, other)

    def test_with_only_their_own_donor_nothing_is_routed(self):
        relay = self.relay([donor("mine")])
        me = Consumer("csm_me", "me", "", 0.0, donor_id="mine")
        job = Job(me, "codex", "/responses", "s", {}, b"x")
        self.assertIsNone(relay.assign(job))
        self.assertIsNone(job.donor)

    def test_a_queued_request_is_not_taken_by_their_own_donor(self):
        mine = donor("mine")
        relay = self.relay([mine])
        me = Consumer("csm_me", "me", "", 0.0, donor_id="mine")
        job = Job(me, "codex", "/responses", "s", {}, b"x")
        relay.waiting.append(job)
        self.assertIsNone(relay._next_for(mine, time.time()))


class Access(unittest.TestCase):
    """Admin logins, failed attempts and setup keys."""

    def test_a_logout_ends_the_session(self):
        sessions = server.AdminSessions()
        sid = sessions.start()
        self.assertTrue(sessions.valid(sid))
        self.assertFalse(sessions.valid(sid + "x"))
        sessions.end(sid)
        self.assertFalse(sessions.valid(sid))
        self.assertFalse(sessions.valid(""))

    def test_a_session_expires(self):
        sessions = server.AdminSessions()
        sid = sessions.start()
        with mock.patch.object(server, "now", return_value=time.time() + server.ADMIN_SESSION_SECONDS + 1):
            self.assertFalse(sessions.valid(sid))

    def test_repeated_failures_block_an_address_for_a_while(self):
        attempts = server.Attempts()
        for _ in range(server.MAX_FAILED_ATTEMPTS):
            self.assertFalse(attempts.blocked("1.2.3.4"))
            attempts.fail("1.2.3.4")
        self.assertTrue(attempts.blocked("1.2.3.4"))
        self.assertFalse(attempts.blocked("5.6.7.8"))
        with mock.patch.object(server, "now", return_value=time.time() + server.FAILED_WINDOW_SECONDS + 1):
            self.assertFalse(attempts.blocked("1.2.3.4"))

    def test_a_setup_key_expires_unused(self):
        relay = Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
        consumer, token = relay.add_consumer("c", dict(server.DEFAULT_BUDGET))
        with mock.patch.object(server, "now", return_value=time.time() + server.SETUP_KEY_SECONDS + 1):
            self.assertEqual(relay.enroll(token, "ip"), (consumer, "expired"))
        got, secret = relay.enroll(token, "ip")
        self.assertIs(got, consumer)
        self.assertEqual(len(secret), 43)
        self.assertEqual(relay.enroll(token, "ip"), (consumer, "used"))


class Ceiling(unittest.TestCase):
    """C: the account's own total use caps the relay, whatever the share says."""

    def test_no_new_work_at_or_above_the_ceiling_in_either_window(self):
        t = time.time()
        a = Donor("a", "a", "sha", 0.0, {"codex": {"5h": 20.0, "week": 20.0}})
        a.last_seen = t
        a.note_quota("codex", {"primary_pct": 85.0, "secondary_pct": 40.0}, t)
        self.assertTrue(a.eligible("codex", t))
        a.note_quota("codex", {"primary_pct": server.ACCOUNT_CEILING, "secondary_pct": 40.0}, t)
        self.assertEqual(a.provider_state("codex", t), "ceiling")
        self.assertLess(a.donated("codex", "5h", t), a.share("codex", "5h"))  # the share alone would allow it
        b = Donor("b", "b", "sha", 0.0, {"codex": {"5h": 20.0, "week": 20.0}})
        b.last_seen = t
        b.note_quota("codex", {"primary_pct": 10.0, "secondary_pct": 95.0}, t)
        self.assertEqual(route([a, b], None, t), (None, None))
        self.assertEqual((a.state(t), b.state(t)), ("ceiling", "ceiling"))  # the owner, not the relay

    def test_a_donor_out_of_share_is_exhausted_not_at_ceiling(self):
        t = time.time()
        a = Donor("a", "a", "sha", 0.0, {"codex": {"5h": 20.0, "week": 20.0},
                                          "claude": {"5h": 20.0, "week": 20.0}})
        a.last_seen = t
        a.note_quota("codex", {"primary_pct": 95.0}, t)
        a.note_quota("claude", {"primary_pct": 10.0}, t)
        a.note_quota("claude", {"primary_pct": 31.0}, t + 1)  # 21 points: its share is used
        self.assertEqual(a.state(t + 1), "exhausted")

    def test_the_ceiling_counts_what_is_still_running(self):
        t = time.time()
        a = Donor("a", "a", "sha", 0.0, {"codex": {"5h": 50.0, "week": 50.0}})
        a.last_seen = t
        a.note_quota("codex", {"primary_pct": 88.0}, t)
        a.inflight["codex"] = 3 * server.COLD_TOKENS_PER_PCT  # about 3 points on the way
        self.assertEqual(a.provider_state("codex", t), "ceiling")

    def test_the_ceiling_is_part_of_the_state(self):
        snap = bare_relay([donor("a")]).snapshot()
        self.assertEqual(snap["gateway"]["policy"]["account_ceiling"], server.ACCOUNT_CEILING)


class Estimate(unittest.TestCase):
    """D: requests in flight and use not yet reported count against the share."""

    def reading(self, d, pct, t):
        d.note_quota("codex", {"primary_pct": pct}, t)

    def fresh(self, share=20.0):
        d = Donor("a", "a", "sha", 0.0, {"codex": {"5h": share, "week": 100.0}})
        d.last_seen = time.time()
        return d

    def warm(self, share=20.0):
        """14 points donated, at 150000 / (14 + 1) = 10000 tokens a point; 6 points left.
        The second reading, at the returned t + 3, came well after those tokens finished."""
        d, t = self.fresh(share), time.time() - server.METER_LAG_SECONDS
        self.reading(d, 10.0, t)
        d.note_sent("codex", 150000, t + 1, t + 2)
        t += server.METER_LAG_SECONDS
        self.reading(d, 24.0, t + 3)
        return d, t

    def test_before_any_step_one_point_is_worth_at_least_what_was_sent(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        self.assertEqual(d.tokens_per_pct("codex", "5h", t), server.COLD_TOKENS_PER_PCT)
        d.note_sent("codex", 40000, t + 1, t + 2)
        self.reading(d, 10.0, t + 3)
        self.assertEqual(d.tokens_per_pct("codex", "5h", t + 3), 40000)

    def test_steps_give_a_low_estimate(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 300000, t + 1, t + 2)
        self.reading(d, 13.0, t + 3)
        self.assertEqual(d.tokens_per_pct("codex", "5h", t + 3), 300000 / 4)  # rounding: up to 4 points

    def test_a_small_bound_never_goes_below_the_cold_assumption(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 4000, t + 1, t + 2)
        self.reading(d, 11.0, t + 3)            # 4000 / 2 is a true bound, but a weak one
        self.assertEqual(d.tokens_per_pct("codex", "5h", t + 3), server.COLD_TOKENS_PER_PCT)

    def test_a_bound_over_many_points_may_go_below_the_cold_assumption(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 30000, t + 1, t + 2)
        self.reading(d, 20.0, t + 3)            # a small account: 10 points for 30000 tokens
        self.assertAlmostEqual(d.tokens_per_pct("codex", "5h", t + 3), 30000 / 11)

    def test_the_best_bound_of_any_reading_is_kept(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 300000, t + 1, t + 2)
        self.reading(d, 10.0, t + 3)            # 300000 tokens moved it by less than a point
        d.note_sent("codex", 10000, t + 4, t + 5)
        self.reading(d, 11.0, t + 6)            # 310000 / 2 alone would say 155000
        self.assertEqual(d.tokens_per_pct("codex", "5h", t + 6), 300000)

    def test_a_later_reading_can_be_the_base(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 210000, t - 5, t + 2)  # running at the first reading: left out
        self.reading(d, 17.0, t + 3)
        d.note_sent("codex", 60000, t + 4, t + 5)
        self.reading(d, 18.0, t + 6)            # from 17: 60000 / 2; from 10 it would be 60000 / 9
        self.assertEqual(d.tokens_per_pct("codex", "5h", t + 6), 30000)

    def test_the_owners_own_use_only_lowers_the_estimate(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 300000, t + 1, t + 2)
        self.reading(d, 20.0, t + 3)  # the owner used 7 points meanwhile
        self.assertLess(d.tokens_per_pct("codex", "5h", t + 3), 300000 / 4)

    def test_requests_started_before_the_first_reading_count_on_top(self):
        d, t = self.fresh(), time.time()
        self.reading(d, 10.0, t)
        d.note_sent("codex", 30000, t - 5, t + 2)  # may already be in the first reading
        self.reading(d, 13.0, t + 3)
        w = d.windows["codex"]["5h"]
        self.assertEqual((w["pre"], w["recent"]), (30000, []))

    def test_running_and_unreported_tokens_count_against_the_share(self):
        d, t = self.warm()
        self.assertAlmostEqual(d.tokens_per_pct("codex", "5h", t + 3), 10000)
        d.note_sent("codex", 20000, t + 4, t + 5)  # finished, not yet in a reading
        self.assertAlmostEqual(d.predicted("codex", "5h", t + 5)[0], 14 + 2)  # idle: still counted
        d.inflight["codex"] = 25000
        self.assertAlmostEqual(d.predicted("codex", "5h", t + 5)[0], 14 + 4.5)
        self.assertEqual(d.provider_state("codex", t + 5), "ok")
        d.inflight["codex"] = 45000
        self.assertEqual(d.provider_state("codex", t + 5), "exhausted")

    def test_a_later_reading_retires_what_finished_well_before_it(self):
        d, t = self.warm()
        d.note_sent("codex", 20000, t + 4, t + 5)
        self.reading(d, 24.0, t + 5 + server.METER_LAG_SECONDS - 1)  # may not be metered yet
        self.assertGreater(d.predicted("codex", "5h", t + 20)[0], 14.5)
        self.reading(d, 24.0, t + 6 + server.METER_LAG_SECONDS)      # in it, or under a point
        self.assertAlmostEqual(d.predicted("codex", "5h", t + 20)[0], 14)

    def test_a_cold_start_with_concurrent_requests_does_not_bench_the_donor(self):
        # Plan-sized account; two large first requests run together, then small turns.
        d, t = self.fresh(), time.time()
        self.reading(d, 0.0, t)                    # came with the first answer
        d.note_sent("codex", 22000, t - 1, t + 1)  # both were running at that reading
        d.note_sent("codex", 22000, t - 1, t + 1)
        for n in range(4):
            d.note_sent("codex", 2000, t + 2 + n, t + 3 + n)
        self.reading(d, 1.0, t + 8)                # the percent ticked
        for n in range(4):
            d.note_sent("codex", 2000, t + 9 + n, t + 10 + n)
        self.reading(d, 1.0, t + 30)               # a later reading, no tick
        expected, _ = d.predicted("codex", "5h", t + 30)
        # Reported 1 point; the two first requests still count (44000 tokens, at most 8.8
        # points at the cold rate), the small turns no longer do.
        self.assertLessEqual(expected, 1 + 44000 / server.COLD_TOKENS_PER_PCT)
        self.assertEqual(d.provider_state("codex", t + 30), "ok")

    def test_a_lapsed_guess_stays_lapsed_after_the_next_reading(self):
        d, t = self.warm()
        d.note_sent("codex", 30000, t - 10, t + 2)  # running at the first reading: "pre"
        d.note_sent("codex", 40000, t + 4, t + 5)   # 7 points by the estimate: over the share
        self.assertEqual(d.provider_state("codex", t + 5), "exhausted")
        later = t + 4 + server.GUESS_SECONDS
        self.assertEqual(d.provider_state("codex", later), "ok")  # no reading since: try again
        d.inflight["codex"] = 100
        self.assertEqual(d.provider_state("codex", later), "exhausted")  # running: guess counts
        self.reading(d, 25.0, later + 1)            # the request it let through answers
        d.inflight["codex"] = 0.0
        self.assertAlmostEqual(d.predicted("codex", "5h", later + 2)[0], 15)
        self.assertEqual(d.provider_state("codex", later + 2), "ok")

    def test_a_request_must_fit_beside_what_runs_unless_nothing_runs(self):
        d, t = self.warm()
        self.assertTrue(d.fits("codex", 500000, t + 3))   # idle: one request may always start
        d.inflight["codex"] = 20000
        self.assertTrue(d.fits("codex", 40000, t + 3))
        self.assertFalse(d.fits("codex", 40001, t + 3))

    def test_a_request_waits_for_a_donor_kept_out_only_by_what_it_runs(self):
        d, t = self.warm()
        d.inflight["codex"] = 90000
        self.assertFalse(d.eligible("codex", t + 3))
        self.assertTrue(d.eligible_soon("codex", t + 3))
        self.assertEqual(route([d], None, t + 3), (None, "queued"))
        self.reading(d, 31.0, t + 4)            # the share is used up as reported
        self.assertEqual(route([d], None, t + 4), (None, None))

    def test_a_window_that_resets_starts_from_nothing(self):
        d, t = self.warm()
        self.reading(d, 2.0, t + 4)  # far below the last reading: a new window
        w = d.windows["codex"]["5h"]
        self.assertEqual((w["base"], w["recent"], w["pre"]), (2.0, [], 0.0))
        self.assertEqual(d.tokens_per_pct("codex", "5h", t + 4), server.COLD_TOKENS_PER_PCT)

    def test_share_overshoot_is_prevented_while_requests_really_run(self):
        d, t = self.warm()
        d.slots = 8
        relay = bare_relay([d])
        jobs = [Job(Consumer("c", "c", "", 0.0), "codex", "/responses", f"s{n}", {}, b"x" * 80000)
                for n in range(4)]
        for j in jobs:
            relay.assign(j)
        taken = []
        while (job := relay._next_for(d, time.time())) is not None:
            job.claimed = True
            d.inflight["codex"] = d.inflight.get("codex", 0.0) + job.reserved[1]
            taken.append(job)
        self.assertEqual(len(taken), 3)  # 20000 tokens (2 points) each: a fourth would pass the share
        self.assertLessEqual(d.predicted("codex", "5h", time.time())[0], 20)


class Models(unittest.TestCase):
    def test_each_agent_only_takes_its_own_providers_models(self):
        for model in ("gpt-6.1-sol", "gpt-5-codex", "o3", "codex-mini-latest"):
            self.assertTrue(model_allowed("codex", model), model)
            self.assertFalse(model_allowed("claude", model), model)
        for model in ("claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"):
            self.assertTrue(model_allowed("claude", model), model)
            self.assertFalse(model_allowed("codex", model), model)

    def test_missing_or_odd_models_are_refused(self):
        for model in (None, "", 42, "gpt", "anthropic/claude-opus-5-5", "claude-opus-5-5 gpt-6"):
            self.assertFalse(model_allowed("codex", model), model)
            self.assertFalse(model_allowed("claude", model), model)


class Reshaping(unittest.TestCase):
    def test_body_is_reencoded_from_what_was_checked(self):
        parsed, out = canonical_body(b'{ "model" : "gpt-6.1-sol",\n "input": ["\\u00e9"] }')
        self.assertEqual(parsed["model"], "gpt-6.1-sol")
        self.assertEqual(out, b'{"model":"gpt-6.1-sol","input":["\\u00e9"]}')

    def test_ambiguous_bodies_are_refused(self):
        for raw in (b'{"model":"gpt-6","model":"claude-opus-5-5"}', b'{"a":{"x":1,"x":2}}',
                    b'{"model":"gpt-6","t":Infinity}', b'["gpt-6"]', b'{"model":"gpt-6"} trailing'):
            with self.assertRaises(ValueError, msg=raw):
                canonical_body(raw)

    def test_client_must_match_the_route(self):
        codex = {"originator": "codex_cli_rs", "user-agent": "codex_cli_rs/0.164.0 (Mac OS)"}
        claude = {"user-agent": "claude-cli/2.1.310 (external, cli)", "x-app": "cli"}
        self.assertTrue(client_allowed("codex", codex))
        self.assertTrue(client_allowed("codex", {"originator": "codex-tui", "user-agent": "codex-tui/0.164.0 (Ubuntu)"}))
        self.assertTrue(client_allowed("claude", claude))
        self.assertFalse(client_allowed("codex", claude))
        self.assertFalse(client_allowed("claude", codex))
        self.assertFalse(client_allowed("codex", {"originator": "codex_exec", "user-agent": "curl/8"}))

    def test_named_codex_apps(self):
        """Apps that run `codex app-server` send their own name; only names in RELAY_CODEX_CLIENTS pass."""
        t3 = {"originator": "T3 Code", "user-agent": "T3 Code/0.170.0 (Debian 12.0.0; aarch64) unknown (T3 Code; 1)"}
        self.assertFalse(client_allowed("codex", t3))
        with mock.patch.object(server, "CODEX_CLIENTS", frozenset({"T3 Code"})):
            self.assertTrue(client_allowed("codex", t3))
            self.assertFalse(client_allowed("codex", {**t3, "user-agent": "curl/8"}))
            self.assertFalse(client_allowed("codex", {"originator": "T3", "user-agent": "T3/1"}))
            self.assertFalse(client_allowed("claude", t3))


class Policy(unittest.TestCase):
    """What a modified client can send. It gets what the gateway allows, not what it asks for."""

    def claude(self, **extra):
        return {"model": "claude-opus-5-5", "max_tokens": 1000, "messages": [], **extra}

    def test_unknown_fields_are_refused(self):
        with self.assertRaises(Refused):
            apply_policy("claude", "/v1/messages", self.claude(mcp_servers=[]))
        with self.assertRaises(Refused):
            apply_policy("codex", "/responses", {"model": "gpt-6.1-sol", "stream": True, "background": True})

    def test_nothing_is_capped_by_default(self):
        body = self.claude(max_tokens=500000, output_config={"effort": "max"})
        self.assertEqual(apply_policy("claude", "/v1/messages", body), [])
        self.assertEqual((body["max_tokens"], body["output_config"]["effort"]), (500000, "max"))

    @mock.patch.object(server, "MAX_OUTPUT_TOKENS", 64000)
    @mock.patch.object(server, "MAX_EFFORT", "high")
    def test_caps_are_applied(self):
        body = self.claude(max_tokens=500000, output_config={"effort": "max"},
                           thinking={"type": "enabled", "budget_tokens": 400000})
        adjusted = apply_policy("claude", "/v1/messages", body)
        self.assertEqual(body["max_tokens"], 64000)
        self.assertEqual(body["output_config"]["effort"], "high")
        self.assertLess(body["thinking"]["budget_tokens"], body["max_tokens"])
        self.assertTrue(adjusted)

    def test_values_within_the_caps_are_left_alone(self):
        body = self.claude(output_config={"effort": "low"})
        self.assertEqual(apply_policy("claude", "/v1/messages", body), [])
        self.assertEqual(body["output_config"]["effort"], "low")

    def test_codex_storage_and_priority_tier_are_decided_by_the_gateway(self):
        body = {"model": "gpt-6.1-sol", "stream": True, "store": True, "service_tier": "priority"}
        apply_policy("codex", "/responses", body)
        self.assertIs(body["store"], False)
        self.assertNotIn("service_tier", body)

    def test_hosted_tools_beyond_search_are_refused(self):
        for tool in ({"type": "code_execution_20250825", "name": "x"}, {"type": "mcp_toolset"}, {"type": 5}):
            with self.assertRaises(Refused):
                apply_policy("claude", "/v1/messages", self.claude(tools=[tool]))
        apply_policy("claude", "/v1/messages", self.claude(tools=[{"name": "Bash", "input_schema": {}},
                                                                  {"type": "web_search_20250305", "name": "web_search"}]))


class Budgets(unittest.TestCase):
    def test_usage_counts_against_the_hour_and_the_day(self):
        c = Consumer("c", "c", "", 0.0, budget={"hour": 100, "day": 150, "parallel": 1})
        t = time.time()
        c.note_usage(t - 7200, 90)
        self.assertIsNone(c.over_budget(t))
        c.note_usage(t, 60)
        self.assertEqual(c.over_budget(t), "day")
        self.assertEqual(c.used("hour", t), 60)

    def test_usage_older_than_a_day_is_dropped(self):
        c = Consumer("c", "c", "", 0.0)
        t = time.time()
        c.note_usage(t - 90000, 10**9)
        c.note_usage(t, 1)
        self.assertEqual(c.used("day", t), 1)


if __name__ == "__main__":
    unittest.main()
