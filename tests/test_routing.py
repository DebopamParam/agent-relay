"""Sticky routing rules, checked on the pure route() function with several donors."""
import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "gateway"))
from server import Donor, route  # noqa: E402


def donor(name, cap=1000, used=0):
    d = Donor(name, name, "sha", cap, 0.0, used_tokens=used)
    d.last_seen = time.time()
    return d


class Routing(unittest.TestCase):
    def test_new_session_goes_to_most_remaining_budget(self):
        a, b = donor("a", used=900), donor("b", used=100)
        self.assertEqual(route([a, b], None, time.time()), (b, "new"))

    def test_session_stays_pinned_even_when_another_donor_has_more_budget(self):
        a, b = donor("a", used=900), donor("b", used=0)
        self.assertEqual(route([a, b], a, time.time()), (a, "pinned"))

    def test_switches_only_when_pinned_donor_reaches_its_cap(self):
        a, b = donor("a", used=1000), donor("b")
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

    def test_no_capacity(self):
        self.assertEqual(route([donor("a", used=1000)], None, time.time()), (None, None))


if __name__ == "__main__":
    unittest.main()
