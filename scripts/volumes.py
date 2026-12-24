"""Compare synthetic storage on the hosted Linux runners only."""
import os
from pathlib import Path
import subprocess
import time


def command(*args, check=True):
    return subprocess.run(args, capture_output=True, text=True, timeout=75, check=check)


def docker(*args):
    return command("docker", *args).stdout.strip()


image = os.environ["IMAGE"]
new = image + "@" + os.environ["DIGEST"]
old = image + ":0.1.3"
older = image + ":0.1.2"
default = "65534:65534"
root = "0:0"
assert os.environ["GITHUB_ACTIONS"] == "true"
for tag in (new, old, older):
    docker("pull", tag)
    assert docker("inspect", "-f", "{{.Config.User}}", tag) == default
sample = Path.cwd() / "fixture"
sample.mkdir()
(sample / "README").write_text("imported")


def check(label, tag, mount, user, kind, previous):
    opts = [] if user == default else ["--user", user]
    args = ["serve", "--data-dir", "/data"]
    route = "/acme/site/_git/docs"
    scheme = "http"
    if kind == "import":
        opts.extend(["-v", f"{sample}:/seed:ro"])
        args.extend(["--import", "azure:garden/web/guide", "--folder", "/seed",
                     "--sample-logins", "true"])
        route = "/garden/web/_git/guide"
    if kind == "ca":
        args.append("--tls-generate")
        scheme = "https"
    name = docker("run", "-d", "--network", "none", "-v", f"{mount}:/data", *opts, tag, *args)
    result = "timeout"
    tip = previous
    try:
        for _ in range(40):
            if docker("inspect", "-f", "{{.State.Running}}", name) != "true":
                result = "startup refused"
                break
            if command("docker", "exec", name, "curl", "-kfsS", "--max-time", "2",
                       f"{scheme}://127.0.0.1:10070/readyz", check=False).returncode == 0:
                result = "started"
                break
            time.sleep(.25)
        logs = command("docker", "logs", name)
        for line in (logs.stderr + logs.stdout).splitlines():
            if not line.startswith("{") and any(word in line.lower() for word in
                    ("error", "warning", "belongs", "permission", "dubious", "denied", "fatal")):
                print(label, line[:600])
        if result == "started":
            client = ["docker", "run", "--rm", "--network", "container:" + name,
                      "--tmpfs", "/work:uid=1001,gid=1001", "--user", "1001:1001", "--entrypoint", "sh"]
            if kind == "ca":
                client += ["-v", f"{mount}:/trust:ro", "-e", "GIT_SSL_CAINFO=/trust/azforge-ca.pem"]
            run = command(*client, new, "-ec", """
                export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=http.extraHeader
                export GIT_CONFIG_VALUE_0="Authorization: Bearer azforge-writer"
                git clone -q "$1" /work/demo
                cd /work/demo
                git rev-parse HEAD
                echo test >> marker
                git add marker
                git -c user.name=Example -c user.email=example@example.invalid commit -qm test
                git push -q
                git rev-parse HEAD
            """, "test", f"{scheme}://127.0.0.1:10070{route}", check=False)
            if run.returncode:
                print(label, "client", run.stderr[:300])
                result = "started, client failed"
            else:
                initial, tip = run.stdout.strip().splitlines()
                assert not previous or previous == initial
                result = "clone and push passed"
        print("RESULT", label, user, result)
        return result, tip
    finally:
        docker("stop", "-t", "3", name)
        docker("rm", name)


passed = "clone and push passed"
failures = []


def compare(label, creator=default, user=default, kind="sample", bind=None, first=old):
    if bind:
        owner, mode = bind
        folder = Path.cwd() / label
        folder.mkdir()
        command("sudo", "chown", owner, str(folder))
        command("sudo", "chmod", mode, str(folder))
        mount = str(folder)
    else:
        mount = docker("volume", "create")
    status, tip = check(label + "-seed", first, mount, creator, kind, None)
    assert status == passed, label
    if label == "restore":
        original = mount
        mount = docker("volume", "create")
        docker("run", "--rm", "--network", "none", "--user", root, "--entrypoint", "sh",
               "-v", original + ":/source:ro", "-v", mount + ":/data", new, "-ec",
               "tar -C /source -cf - . | tar --no-same-owner -C /data -xf -")
    if label == "public-ca-owner":
        docker("run", "--rm", "--network", "none", "--user", root, "--entrypoint", "chown",
               "-v", mount + ":/data", new, root, "/data/azforge-ca.pem")
    print(label, docker("run", "--rm", "--network", "none", "--user", root, "--entrypoint", "sh",
                        "-v", mount + ":/data:ro", new, "-ec",
                        "stat -c '%n %u:%g %a' /data /data/*"))
    a, tip = check(label + "-013", old, mount, user, kind, tip)
    b, tip = check(label + "-014", new, mount, user, kind, tip)
    if "timeout" in (a,b) or ((a != passed or b != passed) and
            (bind or (creator == user and label not in ("restore", "public-ca-owner")))):
        failures.append(label)


for label, kwargs in [
    ("named", {}),
    ("older", dict(first=older)),
    ("bind-other", dict(bind=("1000:1000", "0777"))),
    ("bind-same", dict(bind=("1000:1000", "0777"), creator="1000:1000", user="1000:1000")),
    ("group", dict(bind=("0:2000", "2775"), creator="1000:2000", user="1000:2000")),
    ("to-root", dict(user=root)),
    ("from-root", dict(creator=root)),
    ("import-to-root", dict(user=root, kind="import")),
    ("import-from-root", dict(creator=root, kind="import")),
    ("restore", {}),
    ("shared-ca", dict(kind="ca")),
    ("public-ca-owner", dict(kind="ca")),
]:
    try:
        compare(label, **kwargs)
    except Exception as error:
        print(label, type(error).__name__, getattr(error, "stderr", "")[:300])
        failures.append(label)
assert not failures, failures
