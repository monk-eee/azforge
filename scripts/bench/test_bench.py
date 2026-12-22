"""Check that a run with missing or refused measurements can't look like a good one.

    python3 scripts/bench/test_bench.py
"""

from collections import Counter
import contextlib
import io
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest import mock

sys.dont_write_bytecode = True

import bench


class ExitTest(unittest.TestCase):
    def run_with(self, **row):
        """Run the command line with one measurement in place of the real ones."""
        class OneRow(bench.Bench):
            def __init__(self, args):
                self.work, self.results = args.work, io.StringIO()
                self.done, self.failed, self.problems = Counter(), Counter(), Counter()

            def run(self, name):
                self.tally({"dataset": name, "scenario": "clone", "ok": True, **row})

        arguments = ["bench.py", "run", "--server", "azforge", "--work", "missing", "--datasets", "small"]
        with mock.patch.object(bench, "Bench", OneRow), mock.patch.object(sys, "argv", arguments), \
                contextlib.redirect_stdout(io.StringIO()):
            bench.main()

    def test_fails_when_a_server_under_test_fails_or_refuses(self):
        for system in ("new", "plain", "checked"):
            for problem in ({"ok": False}, {"refused": 1}, {"push_errors": {"HTTP 503": 1}}):
                with self.subTest(system=system, **problem), self.assertRaises(SystemExit) as stopped:
                    self.run_with(system=system, **problem)
                self.assertIn(f"small clone {system}", str(stopped.exception.code))

    def test_accepts_success_and_refusals_from_an_earlier_build(self):
        self.run_with(system="new", refused=0, push_errors={})
        self.run_with(system="old", ok=False, refused=3)


class IndexTest(unittest.TestCase):
    def test_fails_without_a_finished_index(self):
        with TemporaryDirectory(dir=Path(__file__).parent) as root:
            info = Path(root) / "objects" / "info"
            (info / "commit-graphs").mkdir(parents=True)
            (info / "commit-graph.lock").touch()
            with self.assertRaisesRegex(RuntimeError, "no path index"):
                bench.wait_for_index(Path(root), seconds=0.1)
            (info / "commit-graphs" / "commit-graph-chain").touch()
            bench.wait_for_index(Path(root), seconds=0.1)


if __name__ == "__main__":
    unittest.main()
