from pathlib import Path
import json, subprocess, statistics, time, threading, urllib.request


def packet(line):
    return f"{len(line)+4:04x}{line}".encode()


request = packet("command=ls-refs\n")+b"0001"+packet("symrefs\n")+packet("ref-prefix refs/heads/\n")+b"0000"


def git(repo, *args):
    return subprocess.check_output(["git", *args], cwd=repo).decode().strip()


servers = []
for name in ("./baseline", "./target/release/azforge"):
    data = Path("baseline-data" if name == "./baseline" else "candidate-data")
    child = subprocess.Popen([name, "serve", "--port", "0", "--admin-port", "0", "--shutdown-on-stdin-eof", "--data-dir", data], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    base = json.loads(child.stdout.readline())["git"]
    repo = data / "az-site"
    req = urllib.request.Request(base + "/acme/site/_git/docs/git-upload-pack", data=request, headers={
        "Authorization": "Bearer azforge-reader", "Git-Protocol": "version=2", "Content-Type": "application/x-git-upload-pack-request"})
    servers.append((name, child, repo, req))

for size in (0, 1000, 100000):
    times = {name: [] for name, *_ in servers}
    for name, child, repo, req in servers:
        tip = git(repo, "rev-parse", "HEAD")
        (repo / "packed-refs").write_text("# pack-refs with: peeled fully-peeled sorted \n"+"".join(
            f"{tip} refs/heads/branch-{i:07}\n" for i in range(size)))
    for i in range(22 if size == 100000 else 102):
        for name, child, repo, req in servers[::1 if i%2 else -1]:
            t = time.monotonic()
            reply = urllib.request.urlopen(req, timeout=60).read()
            elapsed = (time.monotonic()-t)*1000
            assert reply.count(b" refs/heads/branch-") == size and b" refs/heads/main" in reply
            if i >= 2:
                times[name].append(elapsed)
    for name, values in times.items():
        print(name, size, "median ms", round(statistics.median(values), 3), "max", round(max(values), 3), flush=True)

for name, child, repo, req in servers:
    (repo / "packed-refs").unlink()
    tip = git(repo, "rev-parse", "HEAD")
    done = threading.Event()
    def change():
        while not done.is_set():
            git(repo, "update-ref", "refs/heads/transient", tip)
            git(repo, "update-ref", "-d", "refs/heads/transient")
    w = threading.Thread(target=change)
    w.start()
    try:
        zero = 0
        for _ in range(25000):
            reply = urllib.request.urlopen(req, timeout=10).read()
            zero += int(b"0"*40 in reply)
            assert b" refs/heads/main" in reply
        print(name, "zeros in 25000 replies", zero, flush=True)
        assert name == "./baseline" or not zero
    finally:
        done.set()
        w.join()
        child.stdin.close()
        child.wait()
