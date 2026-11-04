"""Sticky routing rules, checked on the pure route() function with several donors."""
import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "gateway"))
from server import Donor, route  # noqa: E402


def donor(name, share=20.0, donated=0.0):
    d = Donor(name, name, "sha", 0.0, share_5h=share, share_week=50.0)
    d.windows = {"5h": {"base": 10.0, "pct": 10.0 + donated, "reset_at": time.time() + 3600}}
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
        a.limited_until = time.time() + 60
        self.assertEqual(route([a, b], a, time.time()), (b, "switched"))

    def test_offline_and_paused_donors_are_skipped(self):
        a, b, c = donor("a"), donor("b"), donor("c")
        a.last_seen = 0
        b.paused = True
        self.assertEqual(route([a, b, c], a, time.time()), (c, "switched"))

    def test_share_counts_from_where_the_window_stood(self):
        a = Donor("a", "a", "sha", 0.0, share_5h=20.0, share_week=50.0)
        t = time.time()
        a.note_quota({"primary_pct": 40.0, "primary_reset_at": t + 3600}, t)
        a.note_quota({"primary_pct": 55.0, "primary_reset_at": t + 3600}, t)
        self.assertEqual(a.donated("5h", t), 15.0)
        a.note_quota({"primary_pct": 61.0, "primary_reset_at": t + 3600}, t)
        self.assertLessEqual(a.headroom(t), 0)

    def test_share_frees_when_the_window_resets(self):
        a = donor("a", donated=20)
        later = time.time() + 7200
        self.assertEqual(a.donated("5h", later), 0.0)
        a.note_quota({"primary_pct": 2.0, "primary_reset_at": later + 18000}, later)
        self.assertEqual(a.windows["5h"]["base"], 2.0)

    def test_no_capacity(self):
        self.assertEqual(route([donor("a", donated=20)], None, time.time()), (None, None))


if __name__ == "__main__":
    unittest.main()
