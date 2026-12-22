"""Exercise a locally loaded Linux image without publishing any ports."""

import argparse
import subprocess
from time import monotonic, sleep
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image")
    parser.add_argument("--engine", default="docker")
    parser.add_argument("--platform", required=True, choices=("linux/amd64", "linux/arm64"))
    parser.add_argument("--version", default="0.1.0")
    args = parser.parse_args()
    name = f"azforge-proof-{uuid.uuid4().hex}"

    def engine(*command, script=None):
        result = subprocess.run(
            [args.engine, *command], input=script.encode() if script else None,
            stdout=subprocess.PIPE, check=True, timeout=120,
        )
        return result.stdout.decode().strip()

    options = ("--pull", "never", "--platform", args.platform, "--network", "none", "--read-only")
    version = engine("run", "--rm", "--name", name + "-version", *options, args.image, "--version")
    if version != f"azforge {args.version}":
        raise SystemExit("unexpected version")
    engine("create", "--name", name, *options, "--tmpfs", "/proof:rw,mode=1777",
           "--env", "TMPDIR=/proof", args.image)
    try:
        engine("start", name)
        deadline = monotonic() + 90
        while engine("inspect", "--format", "{{.State.Health.Status}}", name) != "healthy":
            if monotonic() >= deadline:
                raise SystemExit("image did not become healthy")
            sleep(1)
        engine("exec", "-i", name, "sh", "-eu", script=r"""
test "$(id -u)" -ne 0
test "$(curl -q --noproxy '*' -sS --max-time 5 -o /dev/null -w '%{http_code}' http://127.0.0.1:10070/readyz)" = 200
export HOME=/proof GIT_CONFIG_COUNT=2
export GIT_CONFIG_KEY_0=http.extraHeader
export GIT_CONFIG_VALUE_0="Authorization: Basic $(printf 'fixture:azforge-reader' | base64)"
export GIT_CONFIG_KEY_1=http.followRedirects GIT_CONFIG_VALUE_1=false
git clone --quiet --branch main http://127.0.0.1:10070/acme/site/_git/docs /proof/site
test "$(git -C /proof/site rev-parse HEAD)" = 9fd04c603a4d6f81c92e3b2f4f1e0ab476f9bb89
test "$(cat /proof/site/README.md)" = '# Azforge'
cd /proof/site
for i in $(seq 1 42); do
  printf 'commit refs/heads/probe-%s\ncommitter Fixture <test@example.invalid> 17001000%02d +0000\ndata 4\ntip\nfrom refs/heads/main\n\n' "$i" "$i"
done | git fast-import --quiet
export GIT_CONFIG_VALUE_0="Authorization: Basic $(printf 'fixture:azforge-writer' | base64)"
git push --quiet origin 'refs/heads/probe-*:refs/heads/probe-*'
git clone --quiet "$(git remote get-url origin)" /proof/fresh
test "$(git -C /proof/fresh rev-parse origin/probe-42)" = "$(git rev-parse probe-42)"
""")
        print(f"{version} {args.platform}: healthy, non-root, isolated Git clone passed")
    finally:
        engine("rm", "--force", name)


if __name__ == "__main__":
    main()
