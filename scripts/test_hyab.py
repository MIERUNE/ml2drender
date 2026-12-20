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
        self.assertIn("+20.000000 pp", text)
        self.assertIn("`line` +0.4472136 RMSE", text)

    def test_unchanged(self):
        self.assertIn("in 0 fixtures", self.summary(fixture(1, 0), fixture(1, 0)))

    def test_missing_reference(self):
        head = fixture(0, 20)
        del head["cases"]["line"]["refs"]["a"]
        self.assertIn("No matching baseline", self.summary(head, fixture(0, 20)))


if __name__ == "__main__":
    unittest.main()
