"""Build deterministic synthetic Git repositories for the benchmark.

The same name always produces the same commits. Text is made from a generated
vocabulary and edited in place, so it deltas like source code. Binary assets
are random bytes, so they do not compress.
"""

import json
from pathlib import Path
import random
import subprocess

from common import client_env, git, link_tree, remove

MIB = 1024 * 1024

# Binary sizes are in MiB. "old" is how many commits behind the stale client is.
SHAPES = {
    "small": dict(files=80, commits=100, binary=1, largest=0, branches=5, tags=5, old=10),
    "medium": dict(files=3000, commits=7400, binary=150, largest=16, branches=40, tags=60, old=100),
    "large": dict(files=8000, commits=54000, binary=880, largest=64, branches=200, tags=300, old=100),
    "many-refs": dict(files=300, commits=2000, binary=4, largest=0, branches=10000, tags=0, old=100),
}


class Text:
    def __init__(self, rng):
        self.rng = rng
        letters = "etaoinshrdlucmfwypvbgkjqxz"
        words = ["".join(rng.choices(letters, weights=range(26, 0, -1), k=rng.randint(2, 10)))
                 for _ in range(4000)]
        joins = [" ", " ", " ", "_", ".", ", ", " = ", "(", ") ", " -> ", ": "]
        self.lines = []
        for _ in range(60000):
            parts = ["    " * rng.randint(0, 4)]
            for _ in range(rng.randint(2, 9)):
                parts += [rng.choice(words), rng.choice(joins)]
            self.lines.append("".join(parts).rstrip())

    def line(self):
        base = self.lines[int(self.rng.random() * len(self.lines))]
        return f"{base} {self.rng.getrandbits(24):x}" if self.rng.random() < 0.3 else base

    def file(self):
        return [self.line() for _ in range(max(5, int(self.rng.lognormvariate(4.6, 0.8))))]

    def edit(self, lines):
        at = int(self.rng.random() * len(lines))
        for offset in range(self.rng.randint(1, 5)):
            lines[min(at + offset, len(lines) - 1)] = self.line()
        if self.rng.random() < 0.4:
            lines.insert(at, self.line())


def binary_sizes(rng, total, largest):
    sizes = [largest] if largest else []
    left = total - largest
    while left > 0:
        size = max(512, min(left, int(rng.lognormvariate(12, 1.2)), 4 * MIB))
        sizes.append(size)
        left -= size
    rng.shuffle(sizes)
    return sizes


def stream(shape, seed, out):
    """Write a fast-import stream and return paths useful to the benchmark."""
    rng = random.Random(seed)
    text = Text(rng)
    commits, count = shape["commits"], shape["files"]
    modules = max(4, count // 40)
    paths = [f"src/module{i % modules:03d}/{'core' if i % 3 else 'tests'}/file{i:05d}.rs"
             for i in range(count)]
    # Touched only where stated below, to give known history depths.
    oldest, midway = "docs/guide.md", "docs/history.md"
    files = {path: text.file() for path in [*paths, oldest, midway]}
    sizes = binary_sizes(rng, shape["binary"] * MIB, shape["largest"] * MIB)
    clock = 1_600_000_000

    def data(value):
        out.write(b"data %d\n" % len(value))
        out.write(value)
        out.write(b"\n")

    def put(path, value):
        out.write(f"M 100644 inline {path}\n".encode())
        data(value)

    def body(path):
        return ("\n".join(files[path]) + "\n").encode()

    def commit(ref, number, base=None):
        nonlocal clock
        clock += 600
        who = f"Fixture {number % 37} <fixture{number % 37}@example.invalid> {clock} +0000"
        out.write(f"commit {ref}\nmark :{number}\nauthor {who}\ncommitter {who}\n".encode())
        data(f"Change {number}\n\n{text.line()}\n".encode())
        if base:
            out.write(f"from :{base}\n".encode())

    groups = {}
    for path in paths:
        groups.setdefault(path.rsplit("/", 2)[0], []).append(path)
    names = sorted(groups)
    placed = 0
    for number in range(1, commits + 1):
        commit("refs/heads/main", number)
        if number == 1:
            for path in files:
                put(path, body(path))
        else:
            # Changes cluster in one or two modules, as real commits do.
            touched = set()
            for name in rng.sample(names, rng.randint(1, 2)):
                group = groups[name]
                touched.update(rng.sample(group, min(len(group), rng.randint(1, 3))))
            for path in sorted(touched):
                text.edit(files[path])
                put(path, body(path))
            if number == commits // 2:
                text.edit(files[midway])
                put(midway, body(midway))
        # Spread assets evenly through history; some replace an earlier one.
        while placed < len(sizes) and placed * commits < number * len(sizes):
            slot = placed if placed % 3 else placed // 2
            put(f"assets/{slot % 32:02d}/image{slot:05d}.bin", rng.randbytes(sizes[placed]))
            placed += 1
        if number == commits - shape["old"]:
            out.write(f"reset refs/heads/bench/old\nfrom :{number}\n\n".encode())
    mark = commits
    for branch in range(shape["branches"]):
        mark += 1
        commit(f"refs/heads/topic/{branch:05d}", mark, rng.randint(max(1, commits // 2), commits))
        put(f"docs/topic{branch % 50}.md", ("\n".join(text.file()) + "\n").encode())
    for tag in range(shape["tags"]):
        out.write(f"reset refs/tags/v{tag:04d}\nfrom :{rng.randint(1, commits)}\n\n".encode())
    out.write(b"done\n")
    return {"file": paths[count // 2], "directory": paths[0].rsplit("/", 1)[0],
            "midway": midway, "oldest": oldest}


def build(root: Path, name: str):
    """Return the cached dataset, building it first if needed."""
    home = root / "data" / name
    meta = home / "meta.json"
    if meta.exists():
        return home, json.loads(meta.read_text())
    remove(home)
    repo = home / "repo.git"
    repo.mkdir(parents=True)
    shape = SHAPES[name]
    print(f"building the {name} repository", flush=True)
    git(["init", "--bare", "--quiet", "--initial-branch=main", "--template=", "."], cwd=repo)
    process = subprocess.Popen(["git", "fast-import", "--quiet", "--done"], cwd=repo,
                               env=client_env(), stdin=subprocess.PIPE)
    info = stream(shape, f"azforge-bench-1:{name}", process.stdin)
    process.stdin.close()
    if process.wait():
        raise RuntimeError("fast-import failed")
    git(["-c", "pack.windowMemory=256m", "-c", "pack.threads=4", "repack", "-a", "-d", "-f", "-q", "--window=10"], cwd=repo)
    git(["pack-refs", "--all"], cwd=repo)
    counts = dict(line.split(": ") for line in git(["count-objects", "-v"], cwd=repo).splitlines())
    info.update(name=name, main=git(["rev-parse", "main"], cwd=repo), objects=int(counts["in-pack"]),
                mib=round(int(counts["size-pack"]) / 1024, 1), commits=shape["commits"],
                files=shape["files"], branches=shape["branches"] + 2)
    # A client that stopped fetching a while ago, for the incremental fetch.
    client = home / "client-old.git"
    git(["init", "--bare", "--quiet", "--initial-branch=main", "--template=", str(client)])
    git(["fetch", "--quiet", "--no-tags", str(repo), "bench/old:refs/heads/main"], cwd=client)
    # An up-to-date client, for pushes.
    link_tree(repo, home / "client-push.git")
    meta.write_text(json.dumps(info, indent=1))
    print(json.dumps(info), flush=True)
    return home, info
