"""Sticky routing rules, checked on the pure route() function with several donors."""
import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "gateway"))
from server import Donor, canonical_body, client_allowed, model_allowed, route  # noqa: E402


def donor(name, share=20.0, donated=0.0, providers=("codex",)):
    d = Donor(name, name, "sha", 0.0, {p: {"5h": share, "week": 50.0} for p in providers})
    for p in providers:
        d.windows[p] = {"5h": {"base": 10.0, "pct": 10.0 + donated, "reset_at": time.time() + 3600}}
    d.last_seen = time.time()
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
        self.assertTrue(client_allowed("claude", claude))
        self.assertFalse(client_allowed("codex", claude))
        self.assertFalse(client_allowed("claude", codex))
        self.assertFalse(client_allowed("codex", {"originator": "codex_exec", "user-agent": "curl/8"}))


if __name__ == "__main__":
    unittest.main()
