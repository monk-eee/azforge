# /// script
# requires-python = ">=3.12"
# ///
"""Start Azforge with thousands of small repositories that it has never indexed.

    uv run scripts/bench/many.py --server target/release/azforge --work DIR

Prints a Markdown table. Needs about 2 GiB of disk space.
"""

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
from threading import Thread
from time import monotonic, sleep
from urllib.request import Request, urlopen

sys.dont_write_bytecode = True

from common import client_env, remove
import datagen
from load import Connection, get
from metrics import Tree
from summary import spread, table


class Server:
    def __init__(self, binary, root, config):
        self.tree, begin = Tree(), monotonic()
        self.process = self.tree.spawn(
            [str(binary.resolve()), "serve", "--port", "0", "--admin-port", "0", "--shutdown-on-stdin-eof",
             "--data-dir", str(root), "--config", str(config)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=client_env())
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("the server did not start")
        url = json.loads(line)["git"]
        urlopen(f"{url}/readyz", timeout=30).read()
        self.ready = monotonic() - begin
        self.port = int(url.rsplit(":", 1)[1])
        request = Request(f"{url}/app/installations/42/access_tokens", method="POST",
                          data=b'{"permissions":{"contents":"read"}}', headers={"Authorization": "Bearer azforge-app"})
        self.token = json.load(urlopen(request, timeout=30))["token"]
        self.peak, self.watching = 0, True
        self.watcher = Thread(target=self.watch, daemon=True)
        self.watcher.start()

    def watch(self):
        while self.watching:
            self.peak = max(self.peak, self.tree.snapshot()["memory"])
            sleep(0.1)

    def read(self, seconds, file, count):
        """One client reading small things from 50 of the repositories."""
        connection, times, end = Connection(("127.0.0.1", self.port)), [], monotonic() + seconds
        while monotonic() < end:
            for what in ("branches", f"contents/{file}", "commits?per_page=5"):
                begin = monotonic()
                status, _ = connection.fetch(get(self.port, f"/repos/octo/r{len(times) % min(50, count)}/{what}", self.token))
                if status != 200:
                    raise RuntimeError(f"{what}: HTTP {status}")
                times.append((monotonic() - begin) * 1000)
        connection.close()
        times.sort()
        return times[len(times) // 2], times[int(len(times) * 0.99)]

    def stop(self):
        self.watching = False
        self.watcher.join()
        self.process.stdin.close()
        self.process.wait(60)
        self.tree.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--server", type=Path, required=True, help="path to the azforge binary")
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--count", type=int, default=5000)
    parser.add_argument("--reps", type=int, default=3)
    args = parser.parse_args()
    work = args.work.resolve()
    home, info = datagen.build(work, "small")
    root, config = work / "many", work / "many.toml"
    remove(root)
    root.mkdir()
    names = "".join(f'  {{ name = "r{i}" }},\n' for i in range(args.count))
    config.write_text(f'[[github]]\nowner = "octo"\ninstallation = 42\nrepositories = [\n{names}]\n', encoding="utf-8")
    # Let Azforge create the empty repositories, then give each one the same history.
    Server(args.server, root, config).stop()
    stores = [marker.parent for marker in root.glob("*/azforge-fixture")]
    if len(stores) != args.count:
        raise RuntimeError(f"found {len(stores)} repositories")

    def graphs():
        return [p for store in stores for p in (store / "objects" / "info").rglob("*graph*") if p.is_file()]
    for store in stores:
        (store / "packed-refs").write_bytes((home / "repo.git" / "packed-refs").read_bytes())
        (store / "objects" / "pack").mkdir(exist_ok=True)
        for file in (home / "repo.git" / "objects" / "pack").iterdir():
            os.link(file, store / "objects" / "pack" / file.name)
    rows = []
    try:
        for _ in range(args.reps):
            for file in graphs():
                file.chmod(0o600)
                file.unlink()
            server = Server(args.server, root, config)
            begin = monotonic()
            busy = server.read(10, info["oldest"], args.count)
            while len(graphs()) < args.count:
                if monotonic() - begin > 1200:
                    raise RuntimeError(f"only {len(graphs())} of {args.count} indexes were finished in 20 minutes")
                sleep(0.5)
            took = monotonic() - begin
            sleep(2)
            quiet = server.read(5, info["oldest"], args.count)
            server.stop()
            again = Server(args.server, root, config)
            again.stop()
            rows.append((server.ready, took, *busy, *quiet, server.peak / 1048576, again.ready))
            print(f"round {len(rows)}: {[round(value, 2) for value in rows[-1]]}", file=sys.stderr, flush=True)
    finally:
        remove(root)
    labels = (("Ready after starting", " s"), ("Every index finished", " s"),
              ("One small read, first 10 seconds", " ms"), ("Slowest 1% of those", " ms"),
              ("One small read, once indexed", " ms"), ("Slowest 1% of those", " ms"),
              ("Peak private memory", " MiB"), ("Ready after the next start", " s"))
    print(f"\n#### {args.count:,} repositories of {info['mib']:.0f} MiB, none indexed yet, {os.cpu_count()} CPUs")
    table(["", f"Median of {args.reps}"], [[label, spread(values, unit)] for (label, unit), values in zip(labels, zip(*rows))])


if __name__ == "__main__":
    main()
