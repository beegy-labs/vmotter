"""Regression checks for the isolated load measurement."""

from contextlib import redirect_stdout
import io
import unittest

from load import fleet, measure


class LoadTests(unittest.TestCase):
    def test_worker_exception_fails_measurement(self):
        failed = False

        def request(url, **options):
            nonlocal failed
            if "ingest" in url and not failed:
                failed = True
                raise RuntimeError("fixture worker failure")
            return 200, b"{}"

        output = io.StringIO()
        with redirect_stdout(output), self.assertRaises(AssertionError):
            measure(request, lambda: "fixture", fleet(), "https://ingest", "http://read", None, 0.2)
        self.assertIn('"client_error_RuntimeError": 1', output.getvalue())


if __name__ == "__main__":
    unittest.main()
