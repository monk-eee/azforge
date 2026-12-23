# /// script
# requires-python = ">=3.12"
# ///
"""Compare Azforge with plain Git over HTTP on the same synthetic repositories.

    uv run scripts/bench/bench.py run --server target/release/azforge --work DIR
    uv run scripts/bench/bench.py report --work DIR

Add --old PATH to compare with an earlier build too. Each test runs back to back
on every server, changing the order each time, so trust the ratio within a round
over absolute times. Every sample goes to DIR/results.jsonl with the CPU other
programs were using at the time.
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
import ssl
import statistics
import subprocess
import sys
from threading import Barrier, Event, Thread
from time import monotonic, sleep, time
from urllib.request import Request, urlopen

sys.dont_write_bytecode = True

from common import WINDOWS, client_env, drop_cache, git, link_tree, remove
import datagen
from load import Connection, get
from metrics import Meter, Tree, mib
import summary
import syscalls

HERE = Path(__file__).parent
CLIENT_TIMEOUT = 1800
FULL = ["startup", "clone", "cold-clone", "shallow", "fetch", "push-small", "push-all", "pack",
        "parallel-clone", "parallel-pack", "clone-while-pushing", "slow-client", "clone-https", "history", "rest"]
# "rest-commit" is the part of "rest" that reads path history.
CHOICES = [*FULL, "rest-commit"]
PLANS = {
    "small": dict(reps=7, scenarios=["startup", "clone", "shallow", "fetch", "push-small", "push-all",
                                     "parallel-clone", "clone-https", "history", "rest"], parallel=[1, 4, 16, 32]),
    "medium": dict(reps=5, scenarios=FULL, parallel=[1, 4, 16, 32]),
    "large": dict(reps=3, scenarios=["startup", "clone", "cold-clone", "shallow", "fetch", "push-small",
                                     "push-all", "pack", "parallel-pack", "history", "rest"], parallel=[1, 4, 16]),
    "many-refs": dict(reps=5, scenarios=["startup", "clone", "shallow", "fetch", "push-small", "push-all",
                                         "history", "rest"], parallel=[]),
}


class WindowClosed(Exception):
    """The time allowed for this run is over."""


def wait_for_index(repository, seconds=60):
    """Wait until Azforge has saved the index that makes file history quick."""
    end = monotonic() + seconds
    while not any(path.is_file() and path.suffix != ".lock"
                  for path in (repository / "objects" / "info").rglob("*graph*")):
        if monotonic() > end:
            raise RuntimeError(f"no path index after {seconds} seconds, so this would time the wrong thing")
        sleep(0.05)


class Target:
    """One running server with a disposable copy of the dataset."""

    def __init__(self, bench, kind, home, tls=None):
        self.bench, self.kind, self.home, self.tls = bench, kind, home, tls
        self.settings = {"http.sslCAInfo": str(tls[0])} if tls else {}
        if tls and WINDOWS:
            # Windows' own TLS wants a revocation server for this certificate.
            self.settings["http.sslBackend"] = "openssl"
        self.root = bench.work / "run" / f"{kind}-{time():.6f}"
        shutil.copytree(bench.template, self.root)
        remove(self.root / "gh-docs")
        link_tree(home / "repo.git", self.root / "gh-docs")
        (self.root / "gh-docs" / "azforge-fixture").write_text("gh-docs")
        if os.environ["REFCASE"] != "ordinary":
            count, layout = os.environ["REFCASE"].split("-")
            repo = self.root / "gh-docs"
            lines = git(["for-each-ref", "--format=%(objectname) %(refname)"], cwd=repo).splitlines()
            tip = git(["rev-parse", "main"], cwd=repo)
            lines.extend(f"{tip} refs/heads/test-{i:05d}" for i in range(int(count)-len(lines)))
            (repo / "packed-refs").unlink()
            if layout == "packed":
                (repo / "packed-refs").write_bytes(("# pack-refs with: sorted \n" + "".join(
                    row + "\n" for row in sorted(lines, key=lambda r: r.split()[1]))).encode())
            else:
                for row in lines:
                    oid, name = row.split()
                    (repo / name).parent.mkdir(parents=True, exist_ok=True)
                    (repo / name).write_bytes((oid + "\n").encode())
            assert len(git(["for-each-ref"], cwd=repo).splitlines()) == int(count)
        self.start()

    def start(self):
        self.tree = Tree()
        if self.kind not in self.bench.builds:
            args = [sys.executable, str(HERE / "baseline.py"), "--root", str(self.root)]
            args += ["--check-objects"] if self.kind == "checked" else []
            args += ["--tls", *map(str, self.tls)] if self.tls else []
        else:
            args = self.bench.command(self.kind, self.root)
            args += ["--tls-cert", str(self.tls[0]), "--tls-key", str(self.tls[1])] if self.tls else []
        self.log = open(self.bench.work / f"{self.kind}.log", "ab")
        begin = monotonic()
        self.process = self.tree.spawn([*self.bench.wrap, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log,
                                       env=client_env())
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(f"{self.kind} did not start; see its log")
        self.url = json.loads(line)["git"]
        self.port = int(self.url.rsplit(":", 1)[1])
        self.token = None
        if self.kind in self.bench.builds:
            trust = ssl.create_default_context(cafile=self.tls[0]) if self.tls else None
            urlopen(f"{self.url}/readyz", timeout=30, context=trust).read()
            self.startup = monotonic() - begin
            request = Request(f"{self.url}/app/installations/42/access_tokens", method="POST",
                              data=b'{"permissions":{"contents":"write"}}',
                              headers={"Authorization": "Bearer azforge-app"})
            self.token = json.load(urlopen(request, timeout=30, context=trust))["token"]
        else:
            self.startup = monotonic() - begin
        self.docs, self.other = f"{self.url}/octo/docs.git", f"{self.url}/octo/other.git"

    def stop(self):
        self.process.stdin.close()
        try:
            self.process.wait(10)
        except subprocess.TimeoutExpired:
            self.process.kill()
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
        self.builds = {"old": args.old, "new": args.server} if args.old else {"new": args.server}
        self.systems = ("plain", *self.builds)
        self.wrap = []
        self.scratch = self.work / "run" / "clients"
        remove(self.work / "run")
        self.scratch.mkdir(parents=True)
        self.deadline = monotonic() + args.minutes * 60 if args.minutes else None
        log = self.work / "results.jsonl"
        self.done, self.failed, self.problems = Counter(), Counter(), Counter()
        for line in log.read_text(encoding="utf-8").splitlines() if log.exists() else []:
            row = json.loads(line)
            if row["place"] == args.place:
                self.tally(row)
        self.results = open(log, "a", encoding="utf-8")
        self.template = self.work / "run" / "template"
        self.template.mkdir()
        # Let Azforge lay out its own data directory; plain Git serves the same one.
        subprocess.run(self.command("new", self.template), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                       check=True, env=client_env())
        self.counter = 0

    def command(self, kind, root):
        return [str(self.builds[kind].resolve()), "serve", "--port", "0", "--admin-port", "0",
                "--shutdown-on-stdin-eof", *self.args.server_arg, "--data-dir", str(root)]

    def tally(self, row):
        key = (row["dataset"], row["scenario"], row["system"], row.get("n"))
        self.done[key] += 1
        self.failed[key] += not row["ok"]
        # An earlier build may refuse work. That's often why it's being compared.
        if row["system"] != "old" and (not row["ok"] or row.get("refused") or row.get("push_errors")):
            self.problems[f"{row['dataset']} {row['scenario']} {row['system']}"] += 1

    def record(self, scenario, system, **fields):
        row = dict(place=self.args.place, dataset=self.info["name"], scenario=scenario, system=system,
                   cpus=os.cpu_count(), **fields)
        if system == "old":
            row["name"] = self.args.old_name
        self.tally(row)
        self.results.write(json.dumps(row) + "\n")
        self.results.flush()
        brief = {key: row[key] for key in ("n", "seconds", "median", "typical_ms", "p50_ms", "rps", "server_cores", "private_mib", "total_mib",
                                           "other_cores", "error") if row.get(key) is not None}
        print(f"{self.info['name']:9} {scenario:20} {system:8} {brief}", flush=True)

    def path(self, name="client"):
        self.counter += 1
        return self.scratch / f"{name}-{self.counter}"

    def client(self, tree, args, target, cwd=None):
        begin = monotonic()
        process = tree.spawn(["git", *args], cwd=cwd,
                             env=client_env(target and target.token, target and target.settings),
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

    def turns(self, scenario, reps, operation, systems=None, n=None):
        """Rotate through the systems; stop trying one that keeps refusing."""
        systems = systems or self.systems
        keys = {system: (self.info["name"], scenario, system, n) for system in systems}
        for pair in range(min(self.done[key] for key in keys.values()), reps):
            start = pair % len(systems)
            for system in systems[start:] + systems[:start]:
                if self.done[keys[system]] > pair or self.failed[keys[system]] >= 2:
                    continue
                if self.deadline and monotonic() > self.deadline:
                    raise WindowClosed
                self.record(scenario, system, pair=pair, **operation(system))

    def single(self, scenario, reps, act, prepare=None, systems=None):
        def operation(system):
            target = self.targets[system]
            context = prepare(target) if prepare else None
            with self.meter(target) as (clients, usage):
                result = act(clients, target, context)
            return {**usage, **result}
        self.turns(scenario, reps, operation, systems)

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
            memory, target_total = target.tree.snapshot(), target.tree.footprint()
            target.close()
            return dict(ok=True, seconds=target.startup, private_mib=mib(memory["memory"]),
                        total_mib=mib(target_total))
        self.turns("startup", reps, operation)

    def push_client(self, _target):
        """Commit a small change on top of main in an up-to-date client."""
        path = self.push_repo
        branch = f"bench-{self.counter}"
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
        # Azforge checks every pushed object. Git can too, but does not by default.
        self.targets["checked"] = Target(self, "checked", self.home)
        self.single("push-all", reps, act, prepare, (*self.systems, "checked"))
        self.targets.pop("checked").close()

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

    def history(self, reps):
        """Latest commit for a file when the server cannot have the answer ready."""
        path = self.info["midway"]

        def ask(target, ref):
            connection = Connection(("127.0.0.1", target.port))
            begin = monotonic()
            status, _ = connection.fetch(get(target.port, f"/repos/octo/docs/commits?sha={ref}&path={path}&per_page=1",
                                             target.token))
            seconds = monotonic() - begin
            connection.close()
            return dict(ok=status == 200, seconds=seconds, error=None if status == 200 else f"HTTP {status}")

        def command(target, ref):
            begin = monotonic()
            git(["log", "-1", "--format=%H", ref, "--", path], cwd=target.root / "gh-docs")
            return dict(ok=True, seconds=monotonic() - begin)

        def first(system):
            # A new copy each time, because the server may save an index in the repository.
            target = Target(self, system, self.home)
            try:
                return (command if system == "plain" else ask)(target, "main")
            finally:
                target.close()

        def after_push(system):
            target = self.targets[system]
            clients = Tree()
            try:
                branch = self.push_client(target)
                pushed = self.push_small(clients, target, branch)
            finally:
                clients.close()
            return (command if system == "plain" else ask)(target, branch) if pushed["ok"] else pushed

        files = self.source_files()

        def each(system, n):
            """Ask for every file once, so no answer can come from memory."""
            target = Target(self, system, self.home)
            try:
                if system == "new":
                    wait_for_index(target.root / "gh-docs")
                    sleep(1)

                def one(index):
                    results = []
                    connection = None if system == "plain" else Connection(("127.0.0.1", target.port))
                    for name in files[index::n]:
                        begin = monotonic()
                        if connection:
                            status, _ = connection.fetch(get(
                                target.port, f"/repos/octo/docs/commits?path={name}&per_page=1", target.token))
                        else:
                            git(["log", "-1", "--format=%H%n%s%n%an%n%aI%n%T", "main", "--", name], cwd=target.root / "gh-docs")
                            status = 200
                        results.append((status, monotonic() - begin))
                    if connection:
                        connection.close()
                    return results
                begin = monotonic()
                with ThreadPoolExecutor(n) as pool:
                    done = [row for rows in pool.map(one, range(n)) for row in rows]
                seconds = monotonic() - begin
                errors = Counter(f"HTTP {status}" for status, _ in done if status != 200)
                return dict(n=n, ok=not errors, seconds=seconds, error=dict(errors) or None, files=len(done),
                            typical_ms=round(statistics.median(taken for _, taken in done) * 1000, 2))
            finally:
                target.close()
        self.turns("history-first", reps, first)
        self.turns("history-after-push", reps, after_push)
        for n in (1, 16, 64):
            self.turns("history-each", min(reps, 3), lambda system, n=n: each(system, n), n=n)

    def source_files(self):
        files = git(["ls-tree", "-r", "--name-only", "main", "src/"], cwd=self.home / "repo.git").splitlines()
        return files[::max(1, len(files) // 500)][:500]

    def clone_https(self, reps):
        """The same clone with both servers encrypting, using one certificate."""
        supported = subprocess.run([str(self.builds["new"].resolve()), "serve", "--help"], capture_output=True, text=True)
        if "--tls-cert" not in supported.stdout or not shutil.which("openssl"):
            print("no HTTPS test: it needs openssl and a build with --tls-cert", flush=True)
            return
        pair = (self.work / "run" / "cert.pem", self.work / "run" / "key.pem")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                        "-days", "30", "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost,IP:127.0.0.1",
                        "-keyout", str(pair[1]), "-out", str(pair[0])], check=True, capture_output=True)
        pair[1].chmod(0o600)
        usual, self.targets = self.targets, {}
        try:
            for kind in ("plain", "new"):
                self.targets[kind] = Target(self, kind, self.home, pair)
            self.single("clone-https", reps, lambda c, t, _: self.clone(c, t), systems=("plain", "new"))
        finally:
            for target in self.targets.values():
                target.close()
            self.targets = usual

    def rest(self, reps, seconds=5):
        """Time reads through the API, and the Git command that fetches the same data."""
        info = self.info
        base = "/repos/octo/docs"
        log = ["log", "-1", "--format=%H%n%s%n%an%n%aI%n%T", "main", "--"]
        files = self.source_files()

        def file(paths):
            return [(f"contents/{path}", ["cat-file", "blob", f"main:{path}"]) for path in paths]

        def commit(paths):
            return [(f"commits?path={path}&per_page=1", [*log, path]) for path in paths]
        # Asking for one file repeatedly favours a server that caches answers, so also ask for many.
        reads = {
            "file": file([info["file"]]), "file-varied": file(files),
            "directory": [(f"contents/{info['directory']}", ["ls-tree", f"main:{info['directory']}"])],
            "commit-recent": commit([info["file"]]), "commit-old": commit([info["midway"]]),
            "commit-varied": commit(files), "branches": [("branches", ["for-each-ref", "refs/heads"])],
        }
        if "rest" not in (self.args.scenarios or ["rest"]):
            reads = {name: requests for name, requests in reads.items() if name.startswith("commit")}
        for name, requests in reads.items():
            paths = [f"{base}/{path}" for path, _ in requests]
            commands_used = [command for _, command in requests]
            for n in (1, 16, 64):
                def operation(system):
                    if system in self.builds:
                        target = self.targets[system]
                        with self.meter(target) as (clients, usage):
                            samples = self.load(clients, target, paths, n, seconds)
                        return {**usage, **summarise(samples, n, seconds)}
                    # Many of these commands finish too quickly to sample, so report no memory for them.
                    commands = Tree()
                    try:
                        with Meter(commands) as meter:
                            run = self.batch_load if system == "batch" else self.command_load
                            samples = run(commands, commands_used, n, seconds)
                    finally:
                        commands.close()
                    return {"other_cores": meter.result["other_cores"], **summarise(samples, n, seconds)}
                extra = ("batch",) if name.startswith("file") else ()
                self.turns(f"rest-{name}", min(reps, 3), operation, (*self.systems, *extra), n)
        # The most this load generator can drive, using a request that does no work.
        for n in (1, 16, 64):
            def ceiling(system):
                target = self.targets[system]
                with self.meter(target) as (clients, usage):
                    return {**usage, **summarise(self.load(clients, target, ["/readyz"], n, seconds), n, seconds)}
            self.turns("rest-harness-limit", 1, ceiling, ("new",), n)

    def load(self, clients, target, paths, n, seconds):
        workers = min(8, n)
        processes = []
        for index in range(workers):
            share = n // workers + (index < n % workers)
            process = clients.spawn([sys.executable, str(HERE / "load.py"), str(target.port), "--connections",
                                     str(share), "--first", str(index * 61), "--seconds", str(seconds)], stdin=subprocess.PIPE,
                                    stdout=subprocess.PIPE, env=client_env())
            process.stdin.write("\n".join([target.token, *paths]).encode())
            process.stdin.close()
            processes.append(process)
        with ThreadPoolExecutor(workers) as pool:
            samples = [row for rows in pool.map(lambda p: json.loads(p.stdout.read()), processes) for row in rows]
        for process in processes:
            process.wait()
            process.stdout.close()
        return samples

    def command_load(self, commands, choices, n, seconds):
        """The same read as one plain `git` process per request."""
        samples, start = [], monotonic()

        def loop(turn):
            while (begin := monotonic()) < start + seconds:
                turn += 1
                process = commands.spawn(["git", *choices[turn % len(choices)]], cwd=self.targets["plain"].root / "gh-docs",
                                         env=client_env(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
                output, _ = process.communicate()
                samples.append((500 if process.returncode else 200, monotonic() - begin, len(output),
                                monotonic() - start))
        with ThreadPoolExecutor(n) as pool:
            list(pool.map(loop, range(0, 37 * n, 37)))
        return samples

    def batch_load(self, commands, choices, n, seconds):
        """The same read from one long-running `git cat-file --batch` per client."""
        samples = []
        workers = [commands.spawn(["git", "cat-file", "--batch"], cwd=self.targets["plain"].root / "gh-docs",
                                  env=client_env(), stdin=subprocess.PIPE, stdout=subprocess.PIPE)
                   for _ in range(n)]
        start = monotonic()

        def loop(index):
            process, turn = workers[index], index * 37
            while (begin := monotonic()) < start + seconds:
                turn += 1
                process.stdin.write(f"{choices[turn % len(choices)][-1]}\n".encode())
                process.stdin.flush()
                size = int(process.stdout.readline().split()[2])
                process.stdout.read(size + 1)
                samples.append((200, monotonic() - begin, size, monotonic() - start))
            process.communicate()
        with ThreadPoolExecutor(n) as pool:
            list(pool.map(loop, range(n)))
        return samples

    def fresh(self):
        """Give every server a clean copy, in case one accepted pushes another refused."""
        for target in self.targets.values():
            target.close()
        self.targets = {kind: Target(self, kind, self.home) for kind in self.systems}
        self.pushed = False

    def run(self, name):
        plan = PLANS[name]
        self.home, self.info = datagen.build(self.args.data or self.work, name)
        self.pushed = False
        self.push_repo = self.path("pusher")
        link_tree(self.home / "client-push.git", self.push_repo)
        reps = self.args.reps or plan["reps"]
        chosen = self.args.scenarios or plan["scenarios"]
        wanted = [s for s in plan["scenarios"] if s in chosen or (s == "rest" and "rest-commit" in chosen)]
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
                elif scenario in ("fetch", "push-all", "clone-https", "history"):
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


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    run = commands.add_parser("run", help="measure a server build")
    run.add_argument("--server", type=Path, required=True, help="path to the azforge binary")
    run.add_argument("--old", type=Path, help="an earlier azforge binary to compare with")
    run.add_argument("--old-name", default="Old", help="what to call it in the report")
    run.add_argument("--server-arg", action="append", default=[], help="extra `azforge serve` argument")
    run.add_argument("--work", type=Path, required=True, help="scratch and results; large needs 15 GiB free")
    run.add_argument("--data", type=Path, help="where generated repositories are cached (default: --work)")
    run.add_argument("--place", default="this machine", help="where this ran, for the report")
    run.add_argument("--datasets", nargs="+", choices=PLANS, default=["small", "many-refs", "medium"])
    run.add_argument("--scenarios", nargs="+", choices=CHOICES)
    run.add_argument("--reps", type=int)
    run.add_argument("--minutes", type=float, help="start nothing new after this long; rerun to continue")
    run.add_argument("--trace", action="store_true", help="count system calls with strace instead of timing (Linux)")
    show = commands.add_parser("report", help="summarise every results.jsonl below a directory")
    show.add_argument("--work", type=Path, required=True)
    args = parser.parse_args()
    if "server" not in args:
        summary.report(args.work)
        return
    bench = Bench(args)
    try:
        if args.trace:
            syscalls.run(bench, args.datasets[0], Target, PackRequest)
            return
        for name in args.datasets:
            bench.run(name)
        print("complete")
    except WindowClosed:
        print("time is up; run the same command again to continue")
    finally:
        bench.results.close()
        remove(bench.work / "run")
    if bench.problems:
        sys.exit("failed or refused: " + ", ".join(f"{name} ({count})" for name, count in bench.problems.items()))


if __name__ == "__main__":
    main()
