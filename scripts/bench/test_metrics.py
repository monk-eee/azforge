"""Check the measurements against processes of known size.

    python3 scripts/bench/test_metrics.py
"""

import subprocess
import sys
from time import sleep
import unittest

sys.dont_write_bytecode = True

from common import WINDOWS
from metrics import Meter, Tree

MIB = 1 << 20
HOLD = "import sys; data = bytearray(b'x') * (60 << 20); print('ready', flush=True); sys.stdin.read()"
PARENT = f"""
import subprocess, sys
data = bytearray(b'x') * (40 << 20)
child = subprocess.Popen([sys.executable, '-c', {HOLD!r}], stdin=sys.stdin, stdout=sys.stdout)
child.wait()
"""
# Four threads that keep starting children which hold 20 MiB for about 5 ms.
BUSY = """
import subprocess, sys, threading, time
code = "import time; data = bytearray(b'x') * (20 << 20); time.sleep(0.005)"
end = time.monotonic() + 3
def loop():
    while time.monotonic() < end:
        subprocess.run([sys.executable, '-S', '-E', '-c', code])
threads = [threading.Thread(target=loop) for _ in range(4)]
[t.start() for t in threads]; [t.join() for t in threads]
"""


class MetricsTest(unittest.TestCase):
    def setUp(self):
        self.tree = Tree()
        self.addCleanup(self.tree.close)

    def test_counts_the_parent_and_its_child(self):
        process = self.tree.spawn([sys.executable, "-c", PARENT], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        process.stdout.readline()
        with Meter(self.tree) as meter:
            sleep(0.4)
        process.communicate()
        result = meter.result
        self.assertGreaterEqual(result["peak_processes"], 2)
        self.assertGreater(result["private_mib"], 100)
        self.assertLess(result["private_mib"], 150)
        if not WINDOWS:
            self.assertGreater(result["total_mib"], result["private_mib"])
            self.assertLess(result["total_mib"], result["private_mib"] + 30)

    def test_sees_children_that_live_for_milliseconds(self):
        with Meter(self.tree) as meter:
            self.tree.spawn([sys.executable, "-c", BUSY]).wait()
        self.assertGreaterEqual(meter.result["peak_processes"], 4)
        self.assertGreater(meter.result["private_mib"], 40)
        self.assertGreater(meter.result["server_cpu"], 0.5)


if __name__ == "__main__":
    unittest.main()
