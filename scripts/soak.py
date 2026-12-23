# /// script
# requires-python = ">=3.12"
# dependencies = ["psutil==7.1.3"]
# ///
"""Run Azforge under steady mixed load and compare it with a model throughout.

    uv run --no-project scripts/soak.py --binary target/release/azforge --out soak --minutes 10

One server speaks HTTP and one HTTPS. Each has four repositories, one of them
imported from a folder and one from a bare repository. Every branch has one
writer, which records each value before pushing it and marks it acknowledged
afterwards. A read may return the newest acknowledged value or a later one,
never an older one. Logs, samples and, after a failure, the stores stay in --out.

For the follow-up on main use the instrumented build in soak.yml. See
measure.verdict for the quiet-hour criteria, including the 1 MiB flat band.
Only integrity and workload failures fail the job; handle trends are reported
separately. An offline control runs default Git GC then immediate expiry on
disposable stores after both server processes exit.

What counted as a memory leak in the five-hour Windows run on 0.1.1, decided
before the run. "At rest" means after the load has paused. Judge only the time
after the history cache is full, and compare the heap's in-use bytes with
private memory:

- Leak: in-use bytes at rest rise by more than 1 MB in every hour, including
  while only reads run.
- Not a leak: in-use bytes stay flat while private memory moves or rises. The
  heap is keeping memory that Azforge has freed.
- Anything between those two, or no in-use figure: private memory's lowest
  value in each hour must stop rising for the last two hours. Otherwise the
  question stays open, and the report says so.

Don't change these after seeing the results, and don't rerun to get a pass.
"""

import argparse
import base64
import http.client
import json
import os
from collections import Counter
from datetime import datetime
from pathlib import Path
import random
import re
import shutil
import socket
import ssl
import statistics
import stat
import subprocess
import sys
import threading
import time
import traceback
from urllib.parse import quote, urlsplit

import psutil
import measure

DOCS = 40
END = threading.Event()
LOCK = threading.RLock()
FAILURES, SERVERS, COUNTS, STARTED = [], [], Counter(), time.monotonic()
LOAD = [STARTED]
OUT = Path()


class Interrupted(Exception):
    """The server stopped or the connection was cut on purpose."""


def note(kind, text, **extra):
    text = re.sub(r"(?i)(?:authorization:|bearer |basic |azforge-(?:writer|app|reader)|ghs_)[^\r\n]*", "[redacted]", text)
    with LOCK, open(OUT / "events.jsonl", "a", encoding="utf-8") as out:
        json.dump({"t": round(time.monotonic() - STARTED, 1), "kind": kind, "text": text, **extra}, out)
        out.write("\n")
    if kind in ("FAIL", "restart", "check", "phase"):
        print(f"{time.monotonic() - STARTED:7.0f}s {kind}: {text}"[:1500], flush=True)


def fail(text, stop=False):
    with LOCK:
        text = re.sub(r"(?i)(?:authorization:|bearer |basic |azforge-(?:writer|app|reader)|ghs_)[^\r\n]*", "[redacted]", text)
        FAILURES.append(text)
        note("FAIL", text)
        # Wrong data stops the run so that the evidence stays fresh.
        if stop or len(FAILURES) >= 20:
            END.set()


def pause(low, high):
    END.wait(random.uniform(low, high))


def git(*args, cwd=None, env=None, data=None, check=True, timeout=600):
    base = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    base |= {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull, "GIT_TERMINAL_PROMPT": "0",
             "GIT_AUTHOR_NAME": "Soak", "GIT_AUTHOR_EMAIL": "soak@example.invalid",
             "GIT_COMMITTER_NAME": "Soak", "GIT_COMMITTER_EMAIL": "soak@example.invalid", "LC_ALL": "C"}
    settings = ["gc.auto=0", "maintenance.auto=false", "core.autocrlf=false"]
    if os.name == "nt":  # Elsewhere Git has only one TLS library and rejects the setting.
        settings.append("http.sslBackend=openssl")
    flags = [flag for setting in settings for flag in ("-c", setting)]
    done = subprocess.run(["git", *flags, *args], cwd=cwd, env=base | (env or {}), input=data,
                          capture_output=True, timeout=timeout)
    if check and done.returncode:
        raise RuntimeError(f"git {args[0]}: {done.stderr.decode(errors='replace')[-600:]}")
    return done if not check else done.stdout.decode(errors="replace").strip()


def remove(path):
    def writable(function, name, _):
        os.chmod(name, stat.S_IWRITE)
        function(name)
    for _ in range(50):
        try:
            return shutil.rmtree(path, onexc=writable) if Path(path).exists() else None
        except OSError:
            time.sleep(0.1)


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class Cut:
    """Relay to the server that drops the connection after some bytes."""

    def __init__(self, port, budget, upload):
        self.port, self.budget, self.upload = port, budget, upload
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.address = self.listener.getsockname()[1]
        self.open, self.fired = [self.listener], False
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                near = self.listener.accept()[0]
                far = socket.create_connection(("127.0.0.1", self.port))
            except OSError:
                return self.close()
            self.open += [near, far]
            for source, target, up in ((near, far, True), (far, near, False)):
                threading.Thread(target=self.relay, args=(source, target, up), daemon=True).start()

    def relay(self, source, target, up):
        try:
            while data := source.recv(16384):
                if up == self.upload:
                    self.budget -= len(data)
                    if self.budget < 0:
                        self.fired = True
                        return self.close()
                target.sendall(data)
            target.shutdown(socket.SHUT_WR)
        except OSError:
            self.close()

    def close(self):
        for item in list(self.open):
            try:
                item.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            item.close()


class Repo:
    def __init__(self, server, name, github, source):
        self.server, self.name, self.github, self.source = server, name, github, source
        self.route = f"/fern/{name}.git" if github else f"/garden/web/_git/{name}"
        self.api = f"/repos/fern/{name}" if github else f"/garden/web/_apis/git/repositories/{name}"
        # Branch -> [every value tried, index of the oldest value still allowed].
        self.model = {"main": [[None], 0]}
        self.main, self.index, self.done, self.pushed, self.store = [], {}, -1, 0, None

    def begin(self, branch, sha):
        with LOCK:
            row = self.model.setdefault(branch, [[None], 0])
            row[0].append(sha)
            return len(row[0]) - 1

    def acknowledge(self, branch, index):
        with LOCK:
            self.model[branch][1] = max(self.model[branch][1], index)

    def certain(self, branch):
        """The current value, or False while an interrupted push is unresolved."""
        with LOCK:
            values, floor = self.model.get(branch, [[None], 0])
            return values[-1] if floor == len(values) - 1 else False

    def observe(self, read, what, only=None, settle=False):
        with LOCK:
            floors = {b: row[1] for b, row in self.model.items() if only in (None, b)}
        seen = read()
        with LOCK:
            for branch in set(seen) - set(self.model):
                fail(f"{self} {what}: unknown branch {branch}", stop=True)
            for branch, floor in floors.items():
                values, got = self.model[branch][0], seen.get(branch)
                if got not in values[floor:]:
                    older = "an OLDER value" if got in values else "a value never pushed"
                    fail(f"{self} {what}: {branch} is {got}, {older}; allowed {values[floor:][:4]}", stop=True)
                elif settle:
                    self.model[branch] = [[got], 0]
                else:
                    self.acknowledge(branch, values.index(got, floor))
        COUNTS[what] += 1
        return seen

    def changed(self, sha, doc):
        """Latest main version at or before sha that changed a document."""
        last = self.index[sha]
        return next((i for i in range(last, -1, -1) if self.main[i][1] == doc), None)

    def __str__(self):
        return f"{self.server.scheme} {self.name}"


class Server:
    def __init__(self, scheme, args):
        self.scheme, self.args = scheme, args
        self.root = OUT / scheme
        self.store, self.temp, self.work = self.root / "store", self.root / "temp", self.root / "work"
        for path in (self.temp, self.work):
            path.mkdir(parents=True)
        self.port, self.admin = free_port(), free_port()
        self.repos = [Repo(self, "alpha", True, None), Repo(self, "beta", True, "bare"),
                      Repo(self, "gamma", False, "folder"), Repo(self, "delta", False, None)]
        paths = {"bare": "history.git", "folder": "pages"}
        rows = {True: [], False: []}
        for repo in self.repos:
            extra = f', {repo.source} = "{paths[repo.source]}"' if repo.source else ""
            rows[repo.github].append(f'{{ name = "{repo.name}"{extra} }}')
        # Import paths are relative to the configuration file.
        self.config = OUT / f"{scheme}.toml"
        self.config.write_text(f'''[[github]]
owner = "fern"
installation = 17
repositories = [{", ".join(rows[True])}]

[[azure]]
organization = "garden"
project = "web"
repositories = [{", ".join(rows[False])}]
''')
        self.ttl = max(60, min(600, int(args.minutes * 12)))
        self.live, self.revoked, self.dead = [], [], []
        self.go, self.active, self.epoch, self.up = threading.Event(), 0, 0, False
        self.child, self.life, self.grant, self.context = None, 0, None, None
        self.trust, self.requests = self.root / "trust.pem", 0
        self.next_pack = 0
        self.pack_number = 0

    # Running the server

    def start(self):
        command = [self.args.binary, "serve", "--config", self.config, "--data-dir", self.store,
                   "--port", self.port, "--admin-port", self.admin, "--token-ttl-seconds", self.ttl,
                   "--shutdown-on-stdin-eof"]
        if self.scheme == "https":
            command += ["--tls-generate", "--tls-export", self.trust]
        env = {k: v for k, v in os.environ.items() if not k.startswith(("AZFORGE_", "AZUNIVERSE_"))}
        env |= dict.fromkeys(("TMP", "TEMP", "TMPDIR"), str(self.temp))
        begun, attempts = time.monotonic(), 0
        while time.monotonic() - begun < 60:
            attempts += 1
            self.life += 1
            child = subprocess.Popen(list(map(str, command)), env=env, stdin=subprocess.PIPE,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            log = []
            threading.Thread(target=self.follow, args=(child, log, self.life), daemon=True).start()
            while child.poll() is None and time.monotonic() - begun < 60:
                try:
                    if self.fetch("/health", None, port=self.admin)[0] == 200:
                        self.child, self.process = child, psutil.Process(child.pid)
                        self.up, self.born = True, time.monotonic()
                        note("restart", f"{self.scheme} ready in {time.monotonic() - begun:.1f} s, attempt {attempts}")
                        return
                except (OSError, http.client.HTTPException):
                    time.sleep(0.1)
            time.sleep(0.5)
            note("restart", f"{self.scheme} attempt {attempts} exited {child.poll()}: {' '.join(log)[-300:]}")
        fail(f"{self.scheme} did not become ready within 60 s", stop=True)
        raise Interrupted

    def follow(self, child, log, life):
        for line in child.stderr:
            text = line.decode(errors="replace").strip()
            if text == "synthetic soak heartbeat":
                COUNTS["log heartbeats"] += 1
                continue
            log.append(text)
            note("server", text, scheme=self.scheme, life=life, up=self.up)
            expected = text.startswith(("Import", "GitHub installation")) or not self.up
            if not expected:
                fail(f"{self.scheme} server log: {text}")

    def halt(self, kill):
        self.hold()
        self.epoch += 1
        self.up = False
        begun = time.monotonic()
        if kill:
            self.child.kill()
        else:
            self.child.stdin.close()
        try:
            code = self.child.wait(120)
        except subprocess.TimeoutExpired:
            fail(f"{self.scheme} did not stop within 120 s", stop=True)
            self.child.kill()
            code = self.child.wait()
        if not kill and code:
            fail(f"{self.scheme} exited {code} on a normal stop")
        note("restart", f"{self.scheme} {'killed' if kill else 'stopped'} in {time.monotonic() - begun:.1f} s")

    def hold(self):
        with LOCK:
            self.go.clear()

    def children(self):
        try:
            return self.process.children(recursive=True)
        except psutil.Error:
            return []

    def read_only(self):
        """Near the end only reads go on: memory that follows the size of the
        repositories goes flat, a leak in each request doesn't."""
        return time.monotonic() > LOAD[0] + (self.args.minutes - self.args.read_only_minutes) * 60

    # Requests

    def connection(self, port):
        self.requests += 1
        if self.scheme == "http" or port == self.admin:
            return http.client.HTTPConnection("127.0.0.1", port, timeout=120)
        if self.context is None:
            self.context = ssl.create_default_context(cafile=str(self.trust))
        return http.client.HTTPSConnection("127.0.0.1", port, timeout=120, context=self.context)

    def fetch(self, path, token, method="GET", body=None, port=None):
        conn = self.connection(port or self.port)
        try:
            headers = {"authorization": f"Bearer {token}"} if token else {}
            conn.request(method, path, json.dumps(body) if body is not None else None, headers)
            reply = conn.getresponse()
            data = reply.read()
            is_json = "json" in reply.headers.get("content-type", "")
            return reply.status, json.loads(data) if is_json and data else data
        finally:
            conn.close()

    def ask(self, path, token, *allowed, **options):
        """A request that must work unless the server is being restarted."""
        epoch = self.epoch
        repo = next((r for r in self.repos if r.store and path.startswith((r.api + "/", r.route + "/"))), None)
        before = packing_state(repo) if repo else None
        try:
            status, data = self.fetch(path, token, **options)
        except (OSError, http.client.HTTPException) as error:
            if self.epoch != epoch or not self.up:
                raise Interrupted from error
            fail(f"{self.scheme} {path}: {type(error).__name__} {error}")
            raise Interrupted from error
        COUNTS[f"HTTP {status}"] += 1
        if status not in (allowed or (200,)):
            if status >= 500 and (self.epoch != epoch or not self.up):
                note("5xx", f"{self.scheme} {status} {path} while stopping")
                raise Interrupted
            after = packing_state(repo) if repo else None
            overlap = repo and (before != after or before[1] or after[1])
            bucket = "during packing" if overlap else "other"
            COUNTS[f"unexpected HTTP {status}: {bucket}"] += 1
            fail(f"{self.scheme} {options.get('method', 'GET')} {path}: HTTP {status} {reply_reason(status)} ({bucket})")
            raise Interrupted
        return status, data

    def issue(self, permissions=None):
        body = {"permissions": permissions} if permissions else {}
        data = self.ask("/app/installations/17/access_tokens", "azforge-app", 201, method="POST", body=body)[1]
        expires = datetime.fromisoformat(data["expires_at"]).timestamp()
        with LOCK:
            self.live.append((data["token"], expires))
        return data["token"], expires

    def token(self, repo):
        if not repo.github:
            return "azforge-writer"
        with LOCK:
            grant = self.grant
        if grant is None or grant[1] - time.time() < self.ttl / 2:
            grant = self.grant = self.issue()
        return grant[0]

    def git(self, repo, *args, port=None, cwd=None):
        """Returns (succeeded, interrupted, stderr) for a networked Git command."""
        self.requests += 2
        epoch = self.epoch
        login = base64.b64encode(f"x-access-token:{self.token(repo)}".encode()).decode()
        url = f"{self.scheme}://127.0.0.1:{port or self.port}{repo.route}"
        env = {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "http.extraHeader",
               "GIT_CONFIG_VALUE_0": f"Authorization: Basic {login}", "NO_PROXY": "127.0.0.1"}
        if self.scheme == "https":
            env["GIT_SSL_CAINFO"] = str(self.trust)
        before = packing_state(repo)
        try:
            done = git(*(url if a == "URL" else a for a in args), cwd=cwd, env=env, check=False)
        except subprocess.TimeoutExpired:
            fail(f"{repo} git {args[0]} hung for 10 minutes", stop=True)
            raise Interrupted from None
        error = done.stderr.decode(errors="replace")[-600:]
        if done.returncode:
            after = packing_state(repo)
            overlap = before != after or before[1] or after[1]
            kind = "intentional relay" if port else "during packing" if overlap else "other"
            COUNTS[f"failed {args[0]}: {kind}"] += 1
            note("git-failure", f"{repo} {args[0]}: {kind}: {error}")
            if not port and overlap and args[0] in ("clone", "fetch") and re.search(
                r"\b503\b|zero[- ]id|0000000000000000000000000000000000000000|not our ref", error, re.I
            ):
                COUNTS["packing #45 candidates"] += 1
                fail(f"{repo} possible regression during packing: {error}")
                raise Interrupted
        return done.returncode == 0, self.epoch != epoch or not self.up, error

    def run(self, action, writes):
        """Repeat an action, standing aside while the server restarts."""
        while not END.is_set():
            if not self.go.wait(0.5) or writes and self.read_only():
                END.wait(0.5)
                continue
            with LOCK:
                if not self.go.is_set():
                    continue
                self.active += 1
            try:
                action()
            except Interrupted:
                COUNTS["interrupted"] += 1
            except Exception:
                fail(f"{self.scheme} {action.__name__}: {traceback.format_exc()[-900:]}")
            finally:
                with LOCK:
                    self.active -= 1
            pause(*self.args.pace)


# Writers

def reply_reason(status):
    return http.client.responses.get(status, "unexpected response")


def packing_state(repo):
    path = repo.server.store / repo.store / "packed-refs"
    try:
        stamp = path.stat().st_mtime_ns
    except FileNotFoundError:
        stamp = None
    return stamp, path.with_suffix(".lock").exists()


def pack(server):
    if time.monotonic() < server.next_pack:
        return
    server.next_pack = time.monotonic() + 90
    repo = server.repos[server.pack_number % len(server.repos)]
    server.pack_number += 1
    start = time.monotonic()
    git("pack-refs", "--all", "--prune", cwd=server.store / repo.store, timeout=60)
    COUNTS["pack-refs"] += 1
    note("pack", str(repo), start=round(start - STARTED, 3), end=round(time.monotonic() - STARTED, 3))

def push(repo, branch, sha, work, link=None):
    index = repo.begin(branch, sha)
    target = f"{sha}:refs/heads/{branch}" if sha else f":refs/heads/{branch}"
    done, interrupted, error = repo.server.git(
        repo, "push", "-q", "--force", "URL", target, port=link and link.address, cwd=work)
    if done:
        repo.acknowledge(branch, index)
        COUNTS["push acknowledged"] += 1
    elif not interrupted and not (link and link.fired):
        fail(f"{repo} push {branch}: {error}")
    return done


class Writer:
    def __init__(self, repo):
        self.repo, self.work, self.waiting = repo, repo.server.work / f"writer-{repo.name}", None
        git("init", "-q", "-b", "main", str(self.work))
        (self.work / "soak").mkdir()
        if repo.source:
            done, _, error = repo.server.git(repo, "pull", "-q", "URL", "main", cwd=self.work)
            if not done:
                raise RuntimeError(f"{repo} first pull: {error}")

    def commit(self, size=0):
        """An unrelated commit that shares nothing but the clone's objects."""
        blob = git("hash-object", "-w", "--stdin", cwd=self.work, data=os.urandom(size or 40).hex().encode())
        tree = git("mktree", cwd=self.work, data=f"100644 blob {blob}\tdata\n".encode())
        self.repo.pushed += size
        return git("commit-tree", tree, "-m", "side", cwd=self.work)

    def step(self):
        repo, pick = self.repo, random.random()
        name = f"topic-{random.randrange(8)}"
        if self.waiting or pick < 0.6 or not repo.main:
            if not self.waiting:
                doc, version = random.randrange(DOCS), len(repo.main)
                (self.work / "soak" / f"{doc}.md").write_text(f"{version}\n", newline="\n")
                git("add", "soak", cwd=self.work)
                git("commit", "-q", "-m", f"version {version}", cwd=self.work)
                self.waiting = git("rev-parse", "HEAD", cwd=self.work)
                with LOCK:
                    repo.index[self.waiting] = version
                    repo.main.append((self.waiting, doc))
            if push(repo, "main", self.waiting, self.work):
                self.waiting, repo.done = None, len(repo.main) - 1
        elif pick < 0.75:
            push(repo, name, repo.main[-1][0], self.work)
        elif pick < 0.87:
            if repo.certain(name):
                push(repo, name, None, self.work)
        elif pick < 0.97:
            push(repo, "forced", self.commit(), self.work)
        else:
            # Hex text, so Git stores about half of this.
            push(repo, "large", self.commit(random.choice((2, 2, 2, 2, 12)) << 20), self.work)

    def cut(self):
        size = 150_000
        link = Cut(self.repo.server.port, random.randrange(2 * size), random.random() < 0.7)
        try:
            push(self.repo, "cut", self.commit(size), self.work, link)
            COUNTS["push cut off" if link.fired else "push not cut"] += 1
        finally:
            link.close()


# Readers

def branches(repo):
    server, token = repo.server, repo.server.token(repo)
    if repo.github:
        rows = server.ask(f"{repo.api}/branches?per_page=100", token)[1]
        return {row["name"]: row["commit"]["sha"] for row in rows}
    rows = server.ask(f"{repo.api}/refs?filter=heads/&api-version=7.1", token)[1]["value"]
    return {row["name"].removeprefix("refs/heads/"): row["objectId"] for row in rows}


def one_branch(repo, branch):
    server, token = repo.server, repo.server.token(repo)
    if repo.github:
        status, data = server.ask(f"{repo.api}/git/ref/heads/{branch}", token, 200, 404)
        return {branch: data["object"]["sha"]} if status == 200 else {}
    rows = server.ask(f"{repo.api}/refs?filter=heads/{branch}&api-version=7.1", token)[1]["value"]
    return {branch: row["objectId"] for row in rows if row["name"] == f"refs/heads/{branch}"}


def read(repo):
    server, token = repo.server, repo.server.token(repo)
    pick = random.random()
    if pick < 0.3:
        repo.observe(lambda: branches(repo), "REST branch list")
        return
    if pick < 0.6:
        branch = random.choice(list(repo.model))
        repo.observe(lambda: one_branch(repo, branch), "REST branch", only=branch)
        return
    if repo.done < 0:
        return
    sha = repo.main[random.randint(max(0, repo.done - 30), repo.done)][0]
    doc = random.randrange(DOCS)
    last = repo.changed(sha, doc)
    path, azure = f"soak/{doc}.md", f"versionDescriptor.version={sha}&versionDescriptor.versionType=commit&api-version=7.1"
    if pick < 0.75:
        if repo.github:
            rows = server.ask(f"{repo.api}/commits?sha={sha}&path={path}&per_page=1", token)[1]
            got = [row["sha"] for row in rows]
        else:
            query = f"searchCriteria.itemPath=/{path}&$top=1&searchCriteria.itemVersion.version={sha}" \
                    "&searchCriteria.itemVersion.versionType=commit&api-version=7.1"
            got = [row["commitId"] for row in server.ask(f"{repo.api}/commits?{query}", token)[1]["value"]]
        wanted, what = [] if last is None else [repo.main[last][0]], "file history"
    elif pick < 0.88:
        url = f"{repo.api}/contents/{path}?ref={sha}" if repo.github else \
            f"{repo.api}/items?path=/{path}&includeContent=true&{azure}"
        status, data = server.ask(url, token, 200, 404)
        got = None if status == 404 else data["content"]
        got = base64.b64decode(got).decode() if got and repo.github else got
        wanted, what = None if last is None else f"{last}\n", "file content"
    else:
        if repo.github:
            rows = server.ask(f"{repo.api}/git/trees/{sha}?recursive=1", token)[1]["tree"]
            got = {row["path"] for row in rows if row["path"].startswith("soak/")}
        else:
            rows = server.ask(f"{repo.api}/items?recursionLevel=Full&{azure}", token)[1]["value"]
            got = {row["path"][1:] for row in rows if row["path"].startswith("/soak/")}
        wanted = {f"soak/{d}.md" for d in range(DOCS) if repo.changed(sha, d) is not None}
        what = "tree listing"
    if got != wanted:
        fail(f"{repo} {what} at {sha} {path}: got {str(got)[:300]}, expected {str(wanted)[:300]}", stop=True)
    COUNTS[what] += 1


def refs(where, *args):
    prefix = "refs/remotes/origin/" if not args else args[0]
    rows = git("for-each-ref", "--format=%(refname) %(objectname)", prefix, cwd=where).splitlines()
    return {r.split()[0].removeprefix(prefix): r.split()[1] for r in rows if not r.split()[0].endswith("/HEAD")}


def clone(repo, serial=[0]):
    server, pick = repo.server, random.random()
    serial[0] += 1
    target = server.work / f"clone-{serial[0]}"
    mirror = server.work / f"mirror-{repo.name}"
    if not mirror.exists():
        git("init", "-q", str(mirror))

    def network(what, *args, cwd=None):
        done, interrupted, error = server.git(repo, *args, cwd=cwd)
        if not done:
            if not interrupted:
                fail(f"{repo} {what}: {error}")
            raise Interrupted

    def fetched():
        network("fetch", "fetch", "-q", "--prune", "URL", "+refs/heads/*:refs/remotes/origin/*", cwd=mirror)
        return refs(mirror)

    def cloned():
        network("clone", "clone", "-q", "URL", str(target))
        return refs(target)

    def shallow():
        network("shallow clone", "clone", "-q", "--depth", "1", "-b", "main", "URL", str(target))
        if git("rev-list", "--count", "HEAD", cwd=target) != "1":
            fail(f"{repo} shallow clone has more than one commit")
        return refs(target)

    try:
        if pick < 0.45 or repo.certain("main") is None:
            repo.observe(fetched, "fetch")
        elif pick < 0.75:
            repo.observe(shallow, "shallow clone", only="main")
        else:
            repo.observe(cloned, "clone")
            head = git("rev-parse", "HEAD", cwd=target)
            if head in repo.index:
                doc = repo.main[repo.index[head]][1]
                text = (target / "soak" / f"{doc}.md").read_text()
                if text != f"{repo.index[head]}\n":
                    fail(f"{repo} clone has the wrong {doc}.md at {head}: {text!r}", stop=True)
    finally:
        remove(target)


def leave(repo):
    """Disconnect during a clone or a REST response."""
    server = repo.server
    link = Cut(server.port, random.randrange(1, 400_000), False)
    target = server.work / f"cut-{repo.name}"
    try:
        if random.random() < 0.5:
            done, interrupted, error = server.git(
                repo, "clone", "-q", "--bare", "URL", str(target), port=link.address)
            if not done and not interrupted and not link.fired:
                fail(f"{repo} clone through a relay: {error}")
        else:
            link.budget = random.randrange(1, 6000)
            path = f"{repo.api}/commits?per_page=100" if repo.github else f"{repo.api}/commits?$top=1000&api-version=7.1"
            try:
                server.fetch(path, server.token(repo), port=link.address)
            except (OSError, http.client.HTTPException, ValueError):
                pass
        COUNTS["read cut off" if link.fired else "read not cut"] += 1
    finally:
        link.close()
        remove(target)


def connect(server):
    """Many short connections, each with its own TLS handshake."""
    token = server.token(server.repos[0])
    for _ in range(25):
        server.ask("/readyz", None)
        server.ask("/repos/fern/nothing/branches", token, 404)


def abandon(repo, serial=[0]):
    """Leave a search for a file nobody asked about before it can answer."""
    serial[0] += 1
    server, path = repo.server, f"nobody/{serial[0]}.md"
    query = f"/commits?path={path}" if repo.github else f"/commits?searchCriteria.itemPath=/{path}&api-version=7.1"
    conn = server.connection(server.port)
    try:
        conn.request("GET", repo.api + query, headers={"authorization": f"Bearer {server.token(repo)}"})
        time.sleep(random.uniform(0.005, 0.05))
        COUNTS["search abandoned"] += 1
    except (OSError, http.client.HTTPException) as error:
        raise Interrupted from error
    finally:
        conn.close()


def fill(repo):
    """Fill 1,024 cells with real pages before collecting quiet samples."""
    history = OUT / "history.git"
    sha = git("rev-parse", "main", cwd=history)
    if not push(repo, "warm", sha, history):
        return
    if repo.source != "bare" and not push(repo, "pages", git("rev-parse", "pages", cwd=history), history):
        return
    for i in range(1100):
        query = f"sha=warm&per_page=2&page={i+1}" if repo.github else \
            f"searchCriteria.itemVersion.version=warm&searchCriteria.itemVersion.versionType=branch&$top=2&$skip={2*i}&api-version=7.1"
        data = repo.server.ask(f"{repo.api}/commits?{query}", repo.server.token(repo))[1]
        if len(data if repo.github else data["value"]) != 2:
            raise RuntimeError(f"{repo} missing warmup history page {i}")
    COUNTS["stores warmed"] += 1


def large_reads(server):
    """Alternate provider history, streamed batches and repeated subtrees."""
    if time.monotonic() < getattr(server, "next_large", 0):
        return
    server.next_large = time.monotonic() + 90
    stop = threading.Event()
    peak = Counter()
    def monitor():
        while not stop.is_set():
            info = server.process.memory_info()
            private = info.private if os.name == "nt" else info.rss - info.shared
            peak["private"] = max(peak["private"], private)
            peak["rss"] = max(peak["rss"], info.rss)
            stop.wait(0.1)
    watcher = threading.Thread(target=monitor, daemon=True)
    watcher.start()
    try:
        pages_and_trees(server)
    finally:
        stop.set()
        watcher.join()
        note("page-peak", server.scheme, load_s=round(time.monotonic() - LOAD[0]), **peak)


def pages_and_trees(server):
    for repo in (server.repos[1], server.repos[2]):
        token = server.token(repo)
        def get(path):
            return server.ask(repo.api + path, token)[1]
        if repo.github:
            rows = get("/commits?sha=pages&per_page=100")
            tree = get("/git/trees/warm?recursive=1")["tree"]
        else:
            rows = get("/commits?version=pages&versionType=branch&$top=1000&api-version=7.1")["value"]
            if sum(len(row["comment"]) for row in rows) < 56 * 2**20:
                fail(f"{repo} unexpectedly short history text", stop=True)
            tree = get("/items?recursionLevel=Full&version=warm&versionType=branch&api-version=7.1")["value"]
            batch = server.ask(repo.api + "/commitsBatch?api-version=7.1", token, method="POST",
                body={"itemVersion": {"version": "pages", "versionType": "branch"}, "$top": 1200})[1]["value"]
            if len(batch) != 1200 or batch[0]["commitId"] != rows[0]["commitId"]:
                fail(f"{repo} streamed batch differs", stop=True)
            ids = [row["commitId"] for row in batch]
            del batch
            by_id = server.ask(repo.api + "/commitsBatch?api-version=7.1", token, method="POST",
                                body={"ids": ids})[1]["value"]
            if [row["commitId"] for row in by_id] != ids:
                fail(f"{repo} batch by ID differs", stop=True)
            COUNTS["batches by ID"] += 1
            COUNTS["streamed batches"] += 1
        if len(rows) != (100 if repo.github else 1000):
            fail(f"{repo} incomplete large history", stop=True)
        files = {row["path"].lstrip("/") for row in tree}
        if any(f"copies/{i}/item-{j}.txt" not in files for i in range(80) for j in range(12)):
            fail(f"{repo} missing repeated tree entries", stop=True)
        COUNTS["large pages and repeated trees"] += 1
    server.fetch("/health", None, port=server.admin)


def tokens(server):
    probe = "/repos/fern/alpha/branches"
    level = random.choice(("read", "write"))
    token, expires = server.issue({"contents": level})
    server.ask(probe, token)
    server.ask("/fern/alpha.git/info/refs?service=git-receive-pack", token, 200 if level == "write" else 403)
    if random.random() < 0.6:
        with LOCK:
            server.live.remove((token, expires))
        server.ask("/installation/token", token, 204, method="DELETE")
        with LOCK:
            server.revoked.append((token, expires))
        COUNTS["token revoked"] += 1
    check_tokens(server, 3)


def check_tokens(server, count=None):
    """Live tokens work, revoked and expired ones don't, even after a crash."""
    now, probe = time.time(), "/repos/fern/alpha/branches"
    with LOCK:
        server.dead += [row for row in server.live if row[1] < now - 1]
        server.live = [row for row in server.live if row[1] >= now - 1]
        groups = [([r for r in server.live if r[1] > now + 10], 200, "live"),
                  ([r for r in server.revoked if r[1] > now], 401, "revoked"), (server.dead[-20:], 401, "expired")]
    for rows, wanted, kind in groups:
        for token, _ in random.sample(rows, min(count or len(rows), len(rows))):
            status = server.ask(probe, token, 200, 401)[0]
            if status != wanted:
                fail(f"{server.scheme} {kind} token gives {status}", stop=True)
            COUNTS[f"{kind} token checked"] += 1


# Checks and measurements

def files(server):
    """Size, packs, loose objects and graph layers per store, and temporary files."""
    sizes, temporary = {}, [str(p) for p in server.temp.rglob("*")]
    for repo in (r for r in server.repos if r.store):
        size = packs = loose = graphs = 0
        for folder, dirs, names in os.walk(server.store / repo.store):
            temporary += [f"{folder}/{d}" for d in dirs if "incoming-" in d]
            for name in names:
                try:
                    size += os.path.getsize(f"{folder}/{name}")
                except OSError:
                    continue
                packs += name.endswith(".pack")
                graphs += name.endswith(".graph")
                loose += len(name) == 38 and len(Path(folder).name) == 2
                if name.endswith(".lock") or re.match(r"\.?tmp[_-]", name):
                    temporary.append(f"{folder}/{name}")
        sizes[repo.name] = [round(size / 2**20, 1), packs, loose, graphs]
    temporary += [str(p) for p in server.store.glob(".azforge-grants-tmp*")]
    return sizes, temporary


def sample(server):
    with server.process.oneshot():
        memory = server.process.memory_info()
        private = memory.private if os.name == "nt" else memory.rss - memory.shared
        handles = server.process.num_handles() if os.name == "nt" else server.process.num_fds()
        threads = server.process.num_threads()
    sizes, temporary = files(server)
    sockets = Counter(c.status for c in server.process.net_connections("tcp"))
    return {"sockets": sockets, "private_bytes": private, "private_mb": round(private / 2**20, 1), "rss_mb": round(memory.rss / 2**20, 1), "handles": handles,
            "threads": threads, "children": len(server.children()), "temporary": len(temporary), "stores": sizes}


def record(server, rest):
    row = sample(server) | {"t": round(time.monotonic() - STARTED), "load_s": round(time.monotonic() - LOAD[0]), "scheme": server.scheme,
                            "life": server.life, "rest": rest, "requests": server.requests, "read_only": server.read_only()}
    if rest:
        row["types"] = measure.handles(server.child.pid)
        row["heap"] = server.fetch("/health", None, port=server.admin)[1]["heap"]
    with LOCK, open(OUT / "samples.jsonl", "a", encoding="utf-8") as out:
        out.write(json.dumps(row) + "\n")
    if shutil.disk_usage(OUT).free < 2 * 2**30:
        fail("less than 2 GiB left on the runner", stop=True)
    return row


def sampler(servers):
    while not END.wait(30):
        for server in servers:
            if server.up:
                try:
                    record(server, False)
                except (psutil.Error, OSError):
                    continue


def check(server, label):
    """Stop the load, then compare everything with the model."""
    server.hold()
    begun = time.monotonic()
    while server.active and time.monotonic() - begun < 700:
        time.sleep(0.1)
    if server.active:
        fail(f"{server.scheme} {label}: {server.active} clients never finished", stop=True)
    # Indexing follows maintenance after a push, so one empty moment isn't idle.
    waited = quiet = time.monotonic()
    while time.monotonic() - quiet < 5:
        if left := server.children():
            quiet = time.monotonic()
            if quiet - waited > 180:
                fail(f"{server.scheme} {label}: Git never went idle: {left}", stop=True)
                break
        time.sleep(0.2)
    state = record(server, True)
    if busy := {k: n for k, n in state["sockets"].items() if k not in ("LISTEN", "TIME_WAIT")}:
        fail(f"{server.scheme} {label}: connections left open when idle: {busy}")
    for repo in server.repos:
        found = repo.observe(lambda: branches(repo), "check", settle=True)
        stored = refs(server.store / repo.store, "refs/heads/")
        if stored != found:
            fail(f"{repo} {label}: REST and the store differ", stop=True)
        done = git("fsck", "--full", "--no-dangling", "--no-progress", cwd=server.store / repo.store, check=False)
        text = (done.stdout + done.stderr).decode(errors="replace").strip()
        if done.returncode or text:
            fail(f"{repo} {label}: git fsck exited {done.returncode}: {text[:600]}", stop=True)
    check_tokens(server)
    if state["temporary"] or state["children"]:
        fail(f"{server.scheme} {label}: left behind when idle: {files(server)[1][:5]}")
    COUNTS["full checks"] += 1
    note("check", f"{server.scheme} {label} took {time.monotonic() - begun:.0f} s: {json.dumps(state)}", state=state)


def strays():
    """Git processes that Azforge started and nobody owns any more."""
    rows = {}
    for process in psutil.process_iter(["cmdline", "status"]):
        line = process.info["cmdline"] or []
        if "--no-replace-objects" in line:
            rows[process.pid] = f"{process.pid} {process.info['status']} {' '.join(line[-3:])}"
    owned = {child.pid for server in SERVERS for child in server.children()}
    return {text for pid, text in rows.items() if pid not in owned}


def operate(server, args):
    """Rest, restart and kill on schedule. Kills are offset from restarts."""
    due = []
    for what, minutes, offset in (("rest", args.rest_minutes, 0), ("restart", args.restart_minutes, 0),
                                  ("kill", args.kill_minutes, -2 / 3)):
        due += [((n + offset) * minutes * 60, what) for n in range(1, 1000) if minutes]
    begun = LOAD[0]
    finish = begun + args.minutes * 60
    for at, what in sorted(due):
        if begun + at > finish - 60 or END.wait(max(0, begun + at - time.monotonic())):
            break
        if what != "rest":
            server.halt(what == "kill")
            server.start()
        check(server, f"after a {what}")
        COUNTS[f"after a {what}"] += 1
        if what == "kill" and (rows := strays()):
            time.sleep(30)
            if rows := rows & strays():
                fail(f"{server.scheme} left Git processes behind: {sorted(rows)}")
        server.go.set()
    END.wait(max(0, finish - time.monotonic()))
    if not END.is_set():
        check(server, "at the end")
        # Distinguish resources kept between requests from pools that quiesce
        # later. Keep this sample outside the predeclared hourly comparison.
        if not END.wait(90):
            final = sample(server)
            final["types"] = measure.handles(server.child.pid)
            server.tail = final["types"]
            final["heap"] = server.fetch("/health", None, port=server.admin)[1]["heap"]
            note("idle-tail", server.scheme, state=final)


def sources(root):
    pages = root / "pages"
    for i in range(200):
        path = pages / f"part-{i % 10}" / f"{i}.md"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(f"# Page {i}\n".encode() * (i + 1))
    bare, stream = root / "history.git", bytearray()
    git("init", "-q", "--bare", "-b", "main", str(bare))
    for i in range(3000):
        text = f"revision {i}\n" * 20
        stream += (f"commit refs/heads/main\ncommitter Soak <soak@example.invalid> {1700000000 + i} +0000\n"
                   f"data 6\nimport\nM 100644 inline src/{i % 300}.txt\ndata {len(text)}\n{text}\n").encode()
        if i == 0:
            for folder in range(80):
                for item in range(12):
                    stream += f"M 100644 inline copies/{folder}/item-{item}.txt\ndata 4\nsame\n".encode()
    for i in range(1200):
        # Separate the short subject from the body: Git's %s and %B are both
        # present in the log. A thousand bodies total about 57 MiB.
        message = f"Page {i:04d}\n\n" + "synthetic text.\n" * 3740
        stream += (f"commit refs/heads/pages\ncommitter Soak <soak@example.invalid> {1700100000 + i} +0000\n"
                   f"data {len(message)}\n{message}\n").encode()
    git("fast-import", "--quiet", cwd=bare, data=bytes(stream))
    git("branch", "imported", "main~100", cwd=bare)
    return {"pages": {p.relative_to(pages).as_posix(): p.read_bytes() for p in pages.rglob("*.md")},
            "refs": refs(bare, "refs/heads/")}


def check_imports(server, original):
    for repo in server.repos:
        found = branches(repo)
        repo.model = {b: [[sha], 0] for b, sha in found.items()} or repo.model
        if repo.source == "bare" and found != original["refs"]:
            fail(f"{repo}: imported branches differ from the source", stop=True)
        if repo.source == "folder":
            target = server.work / "import"
            done, _, error = server.git(repo, "clone", "-q", "URL", str(target))
            if not done:
                raise RuntimeError(f"{repo} first clone: {error}")
            got = {p.relative_to(target).as_posix(): p.read_bytes() for p in target.rglob("*.md")}
            if got != original["pages"]:
                fail(f"{repo}: imported files differ from the source", stop=True)
            remove(target)


def levels(args, servers):
    """Trend across each server's longest life, at rest and once it is warm."""
    path = OUT / "samples.jsonl"
    rows = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
    table = ["| Server | Measure | Start | Middle | End | Peak under load | Per hour | Per 1,000 requests |",
             "| --- | --- | --- | --- | --- | --- | --- | --- |"]
    # At least twice the scatter seen at rest in ten-minute trials.
    limits = {"private_mb": 5, "handles": 15, "threads": 8, "children": 0.5, "temporary": 0.5}
    for scheme in ("http", "https"):
        lives = {}
        for row in rows:
            if row["scheme"] == scheme:
                lives.setdefault(row["life"], []).append(row)
        mine = max(lives.values(), key=len, default=[])
        rest = [row for row in mine if row["rest"]]
        if not rest:
            table.append(f"| {scheme} | open: no rest samples | | | | | | |")
            continue
        verdict, reason = measure.verdict(rest, args.minutes)
        table.append(f"| {scheme} | **{verdict}**: {reason} | | | | | | |")
        for kind in sorted(set().union(*(r["types"] for r in rest))):
            server = next(s for s in servers if s.scheme == scheme)
            tail = server.tail.get(kind, 0) if hasattr(server, "tail") else None
            trend = measure.type_trend(rest, kind, args.minutes, tail)
            table.append(f"| {scheme} {kind} | {trend} | | | | | | |")
        span = mine[-1]["t"] - mine[0]["t"]
        warm = [row for row in rest if row["t"] - mine[0]["t"] >= min(1800, span / 4)]
        pairs = [(x, y) for i, x in enumerate(warm) for y in warm[i + 1:]]
        late = [f"{row['private_mb']:g}" for row in rest if row["read_only"]]
        for key, limit in limits.items():
            values = [row[key] for row in rest]
            line = f"| {scheme}, {span // 60} min, {len(rest)} rests | {key} | {values[0]:g} | {values[len(values) // 2]:g} " \
                   f"| {values[-1]:g} | {max(row[key] for row in mine):g} "
            if len(warm) < 3:
                table.append(line + "| | |")
                continue
            # The median slope of all pairs ignores a few odd points.
            hourly = statistics.median((y[key] - x[key]) / (y["t"] - x["t"]) * 3600 for x, y in pairs)
            each = statistics.median((y[key] - x[key]) / max(1, y["requests"] - x["requests"]) * 1000 for x, y in pairs)
            table.append(line + f"| {hourly:+.2f} | {each:+.4f} |")
            rising = sum(y[key] > x[key] for x, y in pairs) / len(pairs)
            if key != "private_mb" and len(warm) >= 6 and rising > 0.7 and hourly * (warm[-1]["t"] - warm[0]["t"]) / 3600 > limit:
                table.append(f"| {scheme} | {key} trend flagged at rest: {values} | | | | | | |")
        if late:
            table.append(f"| {scheme}, reads only | private_mb | {' '.join(late)} | | | | | |")
    return table


def storage(server, repo):
    # No active writers: use only this run's disposable stores after shutdown.
    path = server.store / repo.store
    states = {}
    for label, flags in (("as_served", None), ("default_gc", []), ("immediate_gc", ["--prune=now"])):
        if flags is not None:
            git("gc", "--quiet", *flags, cwd=path)
            git("fsck", "--full", "--no-dangling", "--no-progress", cwd=path)
        states[label] = measure.disk(path, git, repo.original)
        with open(OUT / "storage.jsonl", "a", encoding="utf-8") as out:
            print(json.dumps({"repo": str(repo), "phase": label, **states[label]}), file=out)
    start = states["as_served"]
    values = [start[k] for k in ("received_blob", "received", "total", "packs", "loose", "reachable", "unreachable")]
    values += [states[k]["total"] for k in ("default_gc", "immediate_gc")]
    return f"| {repo} | " + " | ".join(f"{v / 2**20:.2f}" for v in values) + " |"


def summary(args, servers):
    lines = [f"## Soak: {args.minutes:g} minutes, restart every {args.restart_minutes:g}, kill every {args.kill_minutes:g}", ""]
    lines += levels(args, servers) + ["", "Distinct received content and disk use (MiB); last two columns are offline controls.",
        "", "| Store | Received blobs | All received | Disk | Packs | Loose | Reachable | Unreachable | Default GC | Immediate GC |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    for server in servers:
        for name, (size, packs, loose, graphs) in files(server)[0].items():
            repo = next(r for r in server.repos if r.name == name)
            if not FAILURES:
                lines.append(storage(server, repo))
            # Git repacks at 50 packs and 6,700 loose objects.
            if packs > 60 or loose > 7000:
                fail(f"{repo} store is not being maintained: {size} MB, {packs} packs, {loose} loose")
    lines += ["", "Counts: " + ", ".join(f"{k} {v}" for k, v in sorted(COUNTS.items())), ""]
    lines += [f"**Integrity: {'FAILED' if FAILURES else 'PASSED'}**", *(f"- {text[:500]}" for text in FAILURES)]
    return "\n".join(lines) + "\n"


def main():
    global OUT
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", required=True, type=lambda p: str(Path(p).resolve()))
    parser.add_argument("--out", required=True, type=Path, help="new directory for data and evidence")
    parser.add_argument("--minutes", type=float, default=120)
    parser.add_argument("--restart-minutes", type=float, default=15, help="0 for none")
    parser.add_argument("--kill-minutes", type=float, default=30, help="0 for none")
    parser.add_argument("--rest-minutes", type=float, default=0, help="stop the load and check; 0 for never")
    parser.add_argument("--read-only-minutes", type=float, default=0, help="stop pushing for this long at the end")
    parser.add_argument("--pace", type=float, nargs=2, default=(0.5, 2.5), help="seconds between a client's actions")
    parser.add_argument("--seed", type=int, default=random.randrange(10**6))
    args = parser.parse_args()
    OUT = args.out.resolve()
    OUT.mkdir(parents=True)
    random.seed(args.seed)
    note("phase", f"{subprocess.check_output([args.binary, '--version'], text=True).strip()}, "
                  f"{git('--version')}, seed {args.seed}")
    original = sources(OUT)
    servers = SERVERS
    servers += [Server(scheme, args) for scheme in ("http", "https")]
    jobs = []
    try:
        for server in servers:
            server.start()
            found = server.fetch("/explorer/repos", None, port=server.admin)[1]["repos"]
            for repo in server.repos:
                repo.store = next(row["id"] for row in found if row["name"] == repo.name)
                repo.original = set(git("cat-file", "--batch-all-objects", "--batch-check=%(objectname)",
                                        cwd=server.store / repo.store).splitlines())
            check_imports(server, original)
            writers = [Writer(repo) for repo in server.repos]
            for writer in writers:
                writer.step()
            warm = [threading.Thread(target=fill, args=(repo,)) for repo in server.repos]
            for thread in warm:
                thread.start()
            for thread in warm:
                thread.join()
            jobs += [(server, writer.step, True) for writer in writers]
            jobs += [(server, lambda s=server: pack(s), True)]
            jobs += [(server, lambda w=writers: random.choice(w).cut(), True)]
            jobs += [(server, action, False) for action in (
                lambda s=server: read(random.choice(s.repos)), lambda s=server: read(random.choice(s.repos)),
                lambda s=server: clone(random.choice(s.repos)), lambda s=server: leave(random.choice(s.repos)),
                lambda s=server: abandon(random.choice(s.repos)), lambda s=server: connect(s),
                lambda s=server: large_reads(s),
                lambda s=server: tokens(s))]
        if COUNTS["stores warmed"] != sum(len(s.repos) for s in servers):
            raise RuntimeError("history warm-up did not complete")
        note("phase", "imports match their sources; all eight histories warmed; starting the load")
        LOAD[0] = time.monotonic()
        threads = [threading.Thread(target=server.run, args=(action, writes), daemon=True)
                   for server, action, writes in jobs]
        threads += [threading.Thread(target=sampler, args=(servers,), daemon=True)]
        for thread in threads:
            thread.start()
        for server in servers:
            server.go.set()
        guards = [threading.Thread(target=guard, args=(server, args), daemon=True) for server in servers]
        for thread in guards:
            thread.start()
        for thread in guards:
            thread.join()
        END.set()
        for thread in threads:
            thread.join(700)
        for server in servers:
            if server.up:
                server.halt(False)
    except Exception:
        fail(traceback.format_exc()[-1500:])
    finally:
        END.set()
        for server in servers:
            if server.child and server.child.poll() is None:
                server.child.kill()
                server.child.wait()
    text = summary(args, servers)
    (OUT / "summary.md").write_text(text, encoding="utf-8")
    print(text)
    for server in servers:
        remove(server.work)
        if not FAILURES:
            remove(server.store)
    sys.exit(bool(FAILURES))


def guard(server, args):
    try:
        operate(server, args)
    except Interrupted:
        fail(f"{server.scheme} was interrupted during a check", stop=True)
    except Exception:
        fail(traceback.format_exc()[-1500:], stop=True)


if __name__ == "__main__":
    main()
