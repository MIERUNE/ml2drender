import contextlib
import io
import unittest

from hyab import report


def sample(errors):
    return dict(diff=errors / 100, sum=errors, squares=errors, above=[errors])


def fixture(a, b):
    return {"levels": [0], "cases": {"line": {"size": [10, 10], "refs": {"a": sample(a), "b": sample(b)}}}}


class ReportTest(unittest.TestCase):
    def summary(self, head, base):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            report(head, base)
        return out.getvalue()

    def test_shift_to_another_valid_reference(self):
        # A one-pixel shift of a black column changes two columns of ten pixels.
        text = self.summary(fixture(20, 0), fixture(0, 20))
        self.assertIn("+20.000000 pp | +20 |", text)
        self.assertIn("`line` +0.4472136 RMSE", text)

    def test_unchanged(self):
        self.assertIn("in 0 fixtures", self.summary(fixture(1, 0), fixture(1, 0)))

    def test_rmse_precedes_histogram(self):
        text = self.summary(fixture(1, 20), fixture(4, 20))
        self.assertIn("HyAB RMSE 0.10000000", text)
        self.assertLess(text.index("↓ 50.00% vs base"), text.index("Cumulative histogram"))
        self.assertIn("↑ 100.00% vs base", self.summary(fixture(4, 20), fixture(1, 20)))

    def test_zero_and_missing_baselines(self):
        zero = fixture(0, 20)
        self.assertIn("↑ from zero", self.summary(fixture(1, 20), zero))
        self.assertIn("Unchanged vs base", self.summary(zero, zero))
        self.assertIn("No matching baseline", self.summary(zero, None))
        self.assertNotIn("█", self.summary(zero, zero))
        self.assertIn("█", self.summary(fixture(1, 20), None))

    def test_missing_reference(self):
        head = fixture(0, 20)
        del head["cases"]["line"]["refs"]["a"]
        self.assertIn("No matching baseline", self.summary(head, fixture(0, 20)))


if __name__ == "__main__":
    unittest.main()
