# /// script
# requires-python = ">=3.12"
# ///
"""Compare Azforge with plain Git over HTTP on the same synthetic repositories.

    uv run scripts/bench/bench.py run --server target/release/azforge --work DIR
    uv run scripts/bench/bench.py report --work DIR

Each test runs back to back on both servers, swapping the order each time. The
ratio of each pair is what to trust on a busy machine. Every sample goes to
DIR/results.jsonl with the CPU other programs were using at the time.
"""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import socket
import statistics
import subprocess
import sys
from threading import Barrier, Event, Thread
from time import monotonic, sleep, time
from urllib.request import Request, urlopen

sys.dont_write_bytecode = True

from common import client_env, drop_cache, git, link_tree, remove
import datagen
from metrics import Meter, Tree, machine_busy

HERE = Path(__file__).parent
CLIENT_TIMEOUT = 1800
FULL = ["startup", "clone", "cold-clone", "shallow", "fetch", "push-small", "push-all", "pack",
        "parallel-clone", "parallel-pack", "clone-while-pushing", "slow-client", "rest"]
PLANS = {
    "small": dict(reps=7, scenarios=["startup", "clone", "shallow", "fetch", "push-small", "push-all",
                                     "parallel-clone", "rest"], parallel=[1, 4, 16, 32]),
    "medium": dict(reps=5, scenarios=FULL, parallel=[1, 4, 16, 32]),
    "large": dict(reps=3, scenarios=["startup", "clone", "cold-clone", "shallow", "fetch", "push-small",
                                     "push-all", "pack", "parallel-pack", "rest"], parallel=[1, 4, 16]),
    "many-refs": dict(reps=5, scenarios=["startup", "clone", "shallow", "fetch", "push-small", "push-all",
                                         "rest"], parallel=[]),
}


class WindowClosed(Exception):
    """The time allowed for this run is over."""


class Target:
    """One running server with a disposable copy of the dataset."""

    def __init__(self, bench, kind, home):
        self.bench, self.kind, self.home = bench, kind, home
        self.root = bench.work / "run" / f"{kind}-{time():.6f}"
        shutil.copytree(bench.template, self.root)
        remove(self.root / "gh-docs")
        link_tree(home / "repo.git", self.root / "gh-docs")
        (self.root / "gh-docs" / "azforge-fixture").write_text("gh-docs")
        self.start()

    def start(self):
        self.tree = Tree()
        if self.kind == "plain":
            args = [sys.executable, str(HERE / "baseline.py"), "--root", str(self.root)]
        else:
            args = self.bench.command(self.root)
        self.log = open(self.bench.work / f"{self.kind}.log", "ab")
        begin = monotonic()
        self.process = self.tree.spawn(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log,
                                       env=client_env())
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(f"{self.kind} did not start; see its log")
        self.url = json.loads(line)["git"]
        self.port = int(self.url.rsplit(":", 1)[1])
        self.token = None
        if self.kind == "azforge":
            urlopen(f"{self.url}/readyz", timeout=30).read()
            self.startup = monotonic() - begin
            if self.bench.image:
                # Account for the container, not for the client that started it.
                self.tree.roots = [int(self.bench.engine("inspect", "-f", "{{.State.Pid}}", self.bench.container))]
            request = Request(f"{self.url}/app/installations/42/access_tokens", method="POST",
                              data=b'{"permissions":{"contents":"write"}}',
                              headers={"Authorization": "Bearer azforge-app"})
            self.token = json.load(urlopen(request, timeout=30))["token"]
        else:
            self.startup = monotonic() - begin
        self.docs, self.other = f"{self.url}/octo/docs.git", f"{self.url}/octo/other.git"

    def stop(self):
        self.process.stdin.close()
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            if self.bench.image and self.kind == "azforge":
                self.bench.engine("kill", self.bench.container)
        self.tree.close()
        self.process.wait()
        self.process.stdout.close()
        self.log.close()

    def close(self):
        self.stop()
        for attempt in range(20):
            try:
                remove(self.root)
                return
            except OSError:
                sleep(0.25)
        print(f"could not remove {self.root}", flush=True)

    def empty_other(self):
        """Put back the empty push target. Restart, in case the server caches state."""
        self.stop()
        remove(self.root / "gh-other")
        shutil.copytree(self.bench.template / "gh-other", self.root / "gh-other")
        self.start()


class PackRequest:
    """Ask for a full pack and throw it away: the server's cost without the client's."""

    def __init__(self, target, commit, receive_buffer=None):
        body = (f"0098want {commit} side-band-64k thin-pack ofs-delta no-progress"
                " agent=bench/1").encode()
        body = f"{len(body) + 1:04x}".encode() + body[4:] + b"\n00000009done\n"
        head = (f"POST /octo/docs.git/git-upload-pack HTTP/1.1\r\nHost: 127.0.0.1:{target.port}\r\n"
                f"Authorization: Bearer {target.token}\r\nConnection: close\r\n"
                "Content-Type: application/x-git-upload-pack-request\r\n"
                f"Content-Length: {len(body)}\r\n\r\n").encode()
        self.socket = socket.socket()
        if receive_buffer:
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, receive_buffer)
        self.socket.settimeout(CLIENT_TIMEOUT)
        self.begin = monotonic()
        self.socket.connect(("127.0.0.1", target.port))
        self.socket.sendall(head + body)

    def drain(self):
        buffer = bytearray(1 << 20)
        first, size, tail, start = None, 0, b"", b""
        try:
            while count := self.socket.recv_into(buffer):
                size += count
                tail = (tail + bytes(buffer[max(0, count - 32):count]))[-32:]
                if len(start) < 64:
                    start += bytes(buffer[:64])
                elif first is None:
                    first = monotonic() - self.begin
        except OSError as error:
            return dict(ok=False, seconds=monotonic() - self.begin, error=str(error))
        finally:
            self.socket.close()
        seconds = monotonic() - self.begin
        ok = start.startswith(b"HTTP/1.1 200") and b"0000" in tail
        error = None if ok else (start.split(b"\r\n")[0].decode(errors="replace")
                                 if not start.startswith(b"HTTP/1.1 200") else f"cut off after {size} bytes")
        return dict(ok=ok, seconds=seconds, first_byte=first, mib=round(size / 1048576, 1), error=error)


class SlowClient:
    """Downloads a pack at 64 KiB/s until closed."""

    def __init__(self, target, commit):
        self.request = PackRequest(target, commit, receive_buffer=16384)
        self.stopping, self.dropped, self.read = Event(), False, 0
        self.thread = Thread(target=self._read, daemon=True)
        self.thread.start()

    def _read(self):
        try:
            while not self.stopping.wait(0.25):
                part = self.request.socket.recv(16384)
                self.read += len(part)
                if not part:
                    self.dropped = True
                    return
        except OSError:
            self.dropped = True

    def close(self):
        self.stopping.set()
        self.thread.join()
        self.request.socket.close()


class Bench:
    def __init__(self, args):
        self.args, self.work = args, args.work.resolve()
        self.server, self.server_args, self.image = args.server, args.server_arg, args.image
        self.containers, self.container = 0, None
        self.scratch = self.work / "run" / "clients"
        remove(self.work / "run")
        self.scratch.mkdir(parents=True)
        self.deadline = monotonic() + args.minutes * 60 if args.minutes else None
        log = self.work / "results.jsonl"
        self.done, self.failed = Counter(), Counter()
        for line in log.read_text(encoding="utf-8").splitlines() if log.exists() else []:
            row = json.loads(line)
            if row["label"] == args.label:
                self.tally(row)
        self.results = open(log, "a", encoding="utf-8")
        self.template = self.work / "run" / "template"
        self.template.mkdir()
        # Let Azforge lay out its own data directory; plain Git serves the same one.
        subprocess.run(self.command(self.template), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                       check=True, env=client_env())
        self.counter = 0

    def command(self, root):
        serve = ["serve", "--port", "0", "--admin-port", "0", "--shutdown-on-stdin-eof", *self.server_args]
        if not self.image:
            return [str(self.server.resolve()), *serve, "--data-dir", str(root)]
        self.containers += 1
        self.container = f"azforge-proof-perf-{os.getpid()}-{self.containers}"
        return [self.args.engine, "run", "--rm", "-i", "--name", self.container, "--network", "host",
                "--user", f"{os.getuid()}:{os.getgid()}", "-v", f"{root}:/data", self.image, *serve,
                "--data-dir", "/data"]

    def engine(self, *args):
        return subprocess.check_output([self.args.engine, *args], env=client_env(), text=True)

    def tally(self, row):
        key = (row["dataset"], row["scenario"], row["system"], row.get("n"))
        self.done[key] += 1
        self.failed[key] += not row["ok"]

    def record(self, scenario, system, **fields):
        row = dict(label=self.args.label, dataset=self.info["name"], scenario=scenario, system=system,
                   cpus=os.cpu_count(), **fields)
        self.tally(row)
        self.results.write(json.dumps(row) + "\n")
        self.results.flush()
        brief = {key: row[key] for key in ("n", "seconds", "median", "p50_ms", "rps", "server_cores", "peak_mib",
                                           "other_cores", "error") if row.get(key) is not None}
        print(f"{self.info['name']:9} {scenario:20} {system:8} {brief}", flush=True)

    def path(self, name="client"):
        self.counter += 1
        return self.scratch / f"{name}-{self.counter}"

    def client(self, tree, args, target, cwd=None):
        begin = monotonic()
        process = tree.spawn(["git", *args], cwd=cwd, env=client_env(target and target.token),
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            _, error = process.communicate(timeout=CLIENT_TIMEOUT)
        except subprocess.TimeoutExpired:
            process.kill()
            return dict(ok=False, seconds=monotonic() - begin, error="client timed out")
        seconds = monotonic() - begin
        lines = [line for line in error.decode(errors="replace").splitlines()
                 if line.startswith(("error:", "fatal:", "remote:", " !"))]
        return dict(ok=not process.returncode, seconds=seconds,
                    error="; ".join(lines[:3])[:300] if process.returncode else None)

    def clone(self, tree, target, *options, url=None, keep=False):
        path = self.path("clone")
        result = self.client(tree, ["clone", "--bare", "--quiet", *options, url or target.docs, str(path)], target)
        if result["ok"]:
            if git(["rev-parse", "main"], cwd=path) != self.info["main"]:
                raise RuntimeError("clone has the wrong commit")
            if not options:
                stats = git(["count-objects", "-v"], cwd=path)
                if f"in-pack: {self.info['objects']}" not in stats.replace("\r", "") and not self.pushed:
                    raise RuntimeError(f"clone is incomplete: {stats}")
        if not keep:
            remove(path)
        return result

    @contextmanager
    def meter(self, target):
        clients = Tree()
        try:
            with Meter(target.tree, clients) as meter:
                yield clients, meter.result
        finally:
            clients.close()

    def turns(self, scenario, reps, operation, systems=("plain", "azforge"), n=None):
        """Alternate between systems; stop trying one that keeps refusing."""
        keys = {system: (self.info["name"], scenario, system, n) for system in systems}
        for pair in range(min(self.done[key] for key in keys.values()), reps):
            for system in systems if pair % 2 == 0 else systems[::-1]:
                if self.done[keys[system]] > pair or self.failed[keys[system]] >= 2:
                    continue
                if self.deadline and monotonic() > self.deadline:
                    raise WindowClosed
                self.record(scenario, system, pair=pair, **operation(system))

    def single(self, scenario, reps, act, prepare=None):
        def operation(system):
            target = self.targets[system]
            context = prepare(target) if prepare else None
            with self.meter(target) as (clients, usage):
                result = act(clients, target, context)
            return {**usage, **result}
        self.turns(scenario, reps, operation)

    def parallel(self, scenario, n, reps, act, around=None):
        def operation(system):
            target = self.targets[system]
            barrier = Barrier(n)
            with (around(target) if around else contextmanager(lambda: iter([{}]))()) as extra:
                with self.meter(target) as (clients, usage), ThreadPoolExecutor(n) as pool:
                    def one(_):
                        barrier.wait()
                        return act(clients, target)
                    done = list(pool.map(one, range(n)))
            good = [r["seconds"] for r in done if r["ok"]]
            errors = Counter(r["error"] for r in done if not r["ok"])
            return dict(usage, n=n, ok=len(good) == n, completed=len(good), seconds=max(r["seconds"] for r in done),
                        median=statistics.median(good) if good else None, slowest=max(good, default=None),
                        error=dict(errors) or None, **extra)
        self.turns(scenario, reps, operation, n=n)

    # Scenarios

    def startup(self, reps):
        def operation(system):
            target = Target(self, system, self.home)
            sleep(1)
            memory = target.tree.snapshot()
            target.close()
            return dict(ok=True, seconds=target.startup, idle_mib=round(memory["memory"] / 1048576, 1))
        self.turns("startup", reps, operation)

    def push_client(self, _target):
        """Commit a small change on top of main in an up-to-date client."""
        path = self.push_repo
        branch = f"bench-{self.args.label}-{self.counter}"
        self.counter += 1
        stream = [f"commit refs/heads/{branch}\ncommitter Fixture <fixture@example.invalid> {1_700_000_000 + self.counter}"
                  f" +0000\ndata 13\nSmall change\n\nfrom {self.info['main']}\n"]
        for name in (self.info["file"], self.info["oldest"], "docs/new.md"):
            text = "".join(f"small change {self.counter} line {line}\n" for line in range(60))
            stream.append(f"M 100644 inline {name}\ndata {len(text)}\n{text}\n")
        git(["fast-import", "--quiet", "--force"], cwd=path, data="".join(stream).encode())
        return branch

    def push_small(self, clients, target, branch):
        self.pushed = True
        return self.client(clients, ["push", "--quiet", target.docs, f"refs/heads/{branch}"], target, self.push_repo)

    def push_all(self, reps):
        def prepare(target):
            target.empty_other()

        def act(clients, target, _):
            result = self.client(clients, ["push", "--quiet", "--force", target.other, "refs/heads/main",
                                           "refs/heads/topic/*:refs/heads/topic/*", "refs/tags/*:refs/tags/*"],
                                 target, self.home / "client-push.git")
            if result["ok"] and git(["rev-parse", "main"], cwd=target.root / "gh-other") != self.info["main"]:
                raise RuntimeError("push reported success but main is wrong")
            return result
        self.single("push-all", reps, act, prepare)

    def fetch(self, reps):
        def prepare(_target):
            path = self.path("fetch")
            link_tree(self.home / "client-old.git", path)
            return path

        def act(clients, target, path):
            result = self.client(clients, ["fetch", "--quiet", "--no-tags", target.docs,
                                           "+refs/heads/main:refs/heads/main"], target, path)
            if result["ok"] and git(["rev-parse", "main"], cwd=path) != self.info["main"]:
                raise RuntimeError("fetch has the wrong commit")
            remove(path)
            return result
        self.single("fetch", reps, act, prepare)

    @contextmanager
    def pushing(self, target):
        """Push small branches in a loop for as long as the block runs."""
        stop, times, errors, clients = Event(), [], Counter(), Tree()

        def loop():
            while not stop.is_set():
                result = self.push_small(clients, target, self.push_client(target))
                times.append(result["seconds"]) if result["ok"] else errors.update([result["error"]])
        thread = Thread(target=loop, daemon=True)
        thread.start()
        extra = {}
        try:
            yield extra
        finally:
            stop.set()
            thread.join()
            clients.close()
            extra.update(pushes=len(times), push_median=statistics.median(times) if times else None,
                         push_errors=dict(errors))

    @contextmanager
    def slow(self, target):
        client = SlowClient(target, self.info["main"])
        sleep(2)
        extra = {}
        try:
            yield extra
        finally:
            extra.update(slow_client_dropped=client.dropped, slow_client_kib=client.read // 1024)
            client.close()

    def rest(self, reps, seconds=5):
        info = self.info
        base = "/repos/octo/docs"
        paths = {"file": f"{base}/contents/{info['file']}", "directory": f"{base}/contents/{info['directory']}",
                 "commit-recent": f"{base}/commits?path={info['file']}&per_page=1",
                 "commit-old": f"{base}/commits?path={info['midway']}&per_page=1",
                 "branches": f"{base}/branches", "harness-limit": "/readyz"}
        commands = {"file": ["cat-file", "blob", f"main:{info['file']}"],
                    "directory": ["ls-tree", f"main:{info['directory']}"],
                    "commit-recent": ["log", "-1", "--format=%H", "main", "--", info["file"]],
                    "commit-old": ["log", "-1", "--format=%H", "main", "--", info["midway"]],
                    "branches": ["for-each-ref", "refs/heads"]}
        reps = min(reps, 3)
        for name, path in paths.items():
            for n in (1, 16, 64):
                def operation(system):
                    target = self.targets["azforge" if system == "azforge" else "plain"]
                    with self.meter(target) as (clients, usage):
                        if system == "azforge":
                            samples = self.load(clients, target, path, n, seconds)
                        else:
                            samples = self.command_load(clients, target, commands[name], n, seconds)
                    return {**usage, **summarise(samples, n, seconds)}
                systems = ("azforge",) if name == "harness-limit" else ("git", "azforge")
                self.turns(f"rest-{name}", reps, operation, systems, n)

    def load(self, clients, target, path, n, seconds):
        workers = min(8, n)
        processes = []
        for index in range(workers):
            share = n // workers + (index < n % workers)
            process = clients.spawn([sys.executable, str(HERE / "load.py"), str(target.port), path, "--connections",
                                     str(share), "--seconds", str(seconds)], stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, env=client_env())
            process.stdin.write(f"{target.token}\n".encode())
            process.stdin.close()
            processes.append(process)
        with ThreadPoolExecutor(workers) as pool:
            samples = [row for rows in pool.map(lambda p: json.loads(p.stdout.read()), processes) for row in rows]
        for process in processes:
            process.wait()
            process.stdout.close()
        return samples

    def command_load(self, clients, target, command, n, seconds):
        """The same read as one plain `git` process per request."""
        samples, start = [], monotonic()

        def loop(_):
            while (begin := monotonic()) < start + seconds:
                process = clients.spawn(["git", *command], cwd=target.root / "gh-docs", env=client_env(),
                                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
                output, _ = process.communicate()
                samples.append((500 if process.returncode else 200, monotonic() - begin, len(output),
                                monotonic() - start))
        with ThreadPoolExecutor(n) as pool:
            list(pool.map(loop, range(n)))
        return samples

    def fresh(self):
        """Give both servers a clean copy, in case one accepted pushes the other refused."""
        for target in self.targets.values():
            target.close()
        self.targets = {kind: Target(self, kind, self.home) for kind in ("plain", "azforge")}
        self.pushed = False

    def run(self, name):
        plan = PLANS[name]
        self.home, self.info = datagen.build(self.args.data or self.work, name)
        self.pushed = False
        self.push_repo = self.path("pusher")
        link_tree(self.home / "client-push.git", self.push_repo)
        reps = self.args.reps or plan["reps"]
        wanted = [s for s in plan["scenarios"] if not self.args.scenarios or s in self.args.scenarios]
        self.targets = {}
        try:
            if "startup" in wanted:
                self.startup(reps)
            self.fresh()
            PackRequest(self.targets["plain"], self.info["main"]).drain()  # Warm the file cache.
            main = self.info["main"]
            for scenario in wanted:
                if self.pushed:
                    self.fresh()
                if scenario == "clone":
                    self.single(scenario, reps, lambda c, t, _: self.clone(c, t))
                    source = (self.home / "repo.git").as_uri()
                    self.turns("clone", reps, lambda _: self.local_clone(source), ("file",))
                elif scenario == "cold-clone":
                    self.single(scenario, min(reps, 3), lambda c, t, _: self.clone(c, t),
                                lambda t: drop_cache(t.root / "gh-docs"))
                elif scenario == "shallow":
                    self.single(scenario, reps, lambda c, t, _: self.clone(c, t, "--depth=1"))
                elif scenario == "pack":
                    self.single(scenario, reps, lambda _c, t, _: PackRequest(t, main).drain())
                elif scenario == "parallel-clone":
                    for n in plan["parallel"]:
                        self.parallel(scenario, n, min(reps, 3), self.clone)
                elif scenario == "parallel-pack":
                    for n in plan["parallel"]:
                        self.parallel(scenario, n, min(reps, 3), lambda _c, t: PackRequest(t, main).drain())
                elif scenario == "clone-while-pushing":
                    for n in (1, 4):
                        self.fresh()
                        self.parallel(scenario, n, min(reps, 3), self.clone, self.pushing)
                elif scenario == "slow-client":
                    for n in (1, 4):
                        self.parallel(scenario, n, min(reps, 3), self.clone, self.slow)
                elif scenario == "push-small":
                    self.single(scenario, reps, self.push_small, self.push_client)
                elif scenario == "rest":
                    self.rest(reps)
                elif scenario in ("fetch", "push-all"):
                    getattr(self, scenario.replace("-", "_"))(reps)
        finally:
            for target in self.targets.values():
                target.close()
            remove(self.push_repo)

    def local_clone(self, source):
        clients = Tree()
        try:
            return self.clone(clients, None, url=source)
        finally:
            clients.close()


def summarise(samples, n, seconds):
    good = sorted(row[1] * 1000 for row in samples if row[0] == 200)
    refused = Counter(f"HTTP {row[0]}" if row[0] else "connection lost" for row in samples if row[0] != 200)
    elapsed = max([seconds, *(row[3] for row in samples)])

    def percentile(p):
        return round(good[min(len(good) - 1, int(len(good) * p))], 3) if good else None
    return dict(n=n, ok=bool(good), rps=round(len(good) / elapsed, 1), p50_ms=percentile(0.5), p95_ms=percentile(0.95),
                p99_ms=percentile(0.99), bytes=max((row[2] for row in samples if row[0] == 200), default=None),
                requests=len(samples), refused=sum(refused.values()), error=dict(refused) or None)


def report(args):
    """Print medians, spread and paired ratios as Markdown tables."""
    groups = {}
    for line in (args.work / "results.jsonl").read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        if not args.labels or row["label"] in args.labels:
            key = (row["scenario"].startswith("rest-"), row["dataset"], row["scenario"], row.get("n"), row["label"])
            system = "plain" if row["system"] == "git" else row["system"]
            groups.setdefault(key, {}).setdefault(system, []).append(row)

    def spread(values, digits=2):
        values = [value for value in values if value is not None]
        if not values:
            return "-"
        middle = f"{statistics.median(values):.{digits}f}"
        return middle if len(values) == 1 else f"{middle} ({min(values):.{digits}f} to {max(values):.{digits}f})"

    def column(rows, field, digits=2):
        return spread([row.get(field) for row in rows if row["ok"]], digits)

    def ratio(plain, azforge, field):
        base = {row["pair"]: row[field] for row in plain if row["ok"]}
        return spread([row[field] / base[row["pair"]] for row in azforge if row["ok"] and base.get(row["pair"])])

    def outcome(rows, rest):
        errors = Counter()
        for row in rows:
            error = row.get("error")
            errors.update(error if isinstance(error, dict) else [error] if error else [])
        if rest:
            total, good = sum(r["requests"] for r in rows), sum(r["requests"] - r["refused"] for r in rows)
        else:
            total = sum(row.get("n", 1) for row in rows)
            good = sum(row.get("completed", int(row["ok"])) for row in rows)
        if any("pushes" in row for row in rows):
            refused = Counter()
            for row in rows:
                refused.update(row["push_errors"])
            errors.update({f"concurrent push: {error}": count for error, count in refused.items()})
            total = f"{total} clones, {sum(row['pushes'] for row in rows)} pushes"
        reasons = "; ".join(f"{error} (x{count})" for error, count in errors.most_common(2))
        return f"{good}/{total}" + (f": {reasons}" if reasons else "").replace("|", "/").replace("\n", " ")

    def table(headings, rest):
        print("\n| " + " | ".join(headings) + " |\n|" + " --- |" * len(headings))
        for (is_rest, dataset, scenario, n, label), systems in groups.items():
            if is_rest != rest:
                continue
            plain, azforge = systems.get("plain", []), systems.get("azforge", [])
            test = f"{dataset} {scenario.removeprefix('rest-')}" + (f", {n} at once" if n else "")
            other = spread([100 * row["other_cores"] / row["cpus"] for row in plain + azforge if "other_cores" in row], 0)
            field, digits = ("p50_ms", 1) if rest else ("seconds", 2)
            cells = [test, label, column(plain, field, digits), column(azforge, field, digits),
                     ratio(plain, azforge, field)]
            if rest:
                cells += [column(azforge, "p95_ms", 1), column(azforge, "p99_ms", 1), column(plain, "rps", 0),
                          column(azforge, "rps", 0)]
            else:
                cells += [column(systems.get("file", []), "seconds"), column(plain, "peak_mib", 0)]
            cells += [column(azforge, "peak_mib", 0)]
            if not rest:
                cells += [column(plain, "server_cores", 1)]
            cells += [column(azforge, "server_cores", 1), column(azforge, "peak_processes", 0),
                      outcome(azforge, rest), other]
            print("| " + " | ".join(cells) + " |")

    tail = ["Azforge CPU cores", "Azforge peak processes", "Azforge completed", "Other load, % of CPU"]
    table(["Git test", "Build", "Plain Git, s", "Azforge, s", "Ratio", "Local clone, s", "Plain peak MiB",
           "Azforge peak MiB", "Plain CPU cores", *tail], False)
    table(["REST test", "Build", "One git command, p50 ms", "Azforge p50 ms", "Ratio", "Azforge p95 ms",
           "Azforge p99 ms", "git commands/s", "Azforge requests/s", "Azforge peak MiB", *tail], True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    run = commands.add_parser("run", help="measure a server build")
    source = run.add_mutually_exclusive_group(required=True)
    source.add_argument("--server", type=Path, help="path to the azforge binary")
    source.add_argument("--image", help="container image to measure instead (Linux hosts only)")
    run.add_argument("--engine", default="docker", help="container command used with --image")
    run.add_argument("--server-arg", action="append", default=[], help="extra `azforge serve` argument")
    run.add_argument("--work", type=Path, required=True, help="scratch and results; large needs 25 GiB free")
    run.add_argument("--data", type=Path, help="where generated repositories are cached (default: --work)")
    run.add_argument("--label", default="current", help="name stored with the results")
    run.add_argument("--datasets", nargs="+", choices=PLANS, default=["small", "many-refs", "medium"])
    run.add_argument("--scenarios", nargs="+", choices=FULL)
    run.add_argument("--reps", type=int)
    run.add_argument("--minutes", type=float, help="start nothing new after this long; rerun to continue")
    show = commands.add_parser("report", help="summarise saved results")
    show.add_argument("--work", type=Path, required=True)
    show.add_argument("--labels", nargs="+")
    show.set_defaults(action=report)
    run.set_defaults(action=None)
    args = parser.parse_args()
    if args.action:
        args.action(args)
        return
    bench = Bench(args)
    try:
        for name in args.datasets:
            bench.run(name)
        print("complete")
    except WindowClosed:
        print("time is up; run the same command again to continue")
    finally:
        bench.results.close()
        remove(bench.work / "run")


if __name__ == "__main__":
    main()
