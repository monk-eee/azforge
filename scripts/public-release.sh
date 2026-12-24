#!/usr/bin/env bash
set -euo pipefail
if [[ ${1:-} == upgrade ]]; then
  for version in 0.1.3 "$VERSION"; do
    mkdir "$version"
    archive="azforge-$version-$TARGET"
    if [[ $archive == *.zip ]]; then
      "$(cygpath -S)/tar.exe" -xf "$archive" -C "$version"
    else
      tar -xzf "$archive" -C "$version"
    fi
    test -f "$version/LICENSE-APACHE"
    test -f "$version/LICENSE-MIT"
    test "$("./$version/azforge" --version)" = "azforge $version"
  done
  python=python3
  if [[ $TARGET == *.zip ]]; then python=python; fi
  for before in 0.1.3; do
    "$python" - "$before" <<'PY'
import contextlib
import json
import os
import subprocess
import sys
import urllib.request
from pathlib import Path

before = sys.argv[1]
root = Path.cwd()
work = root / ("from-" + before)
work.mkdir()
os.chdir(work)
settings = Path("azforge.toml")
settings.write_text("""\
[[github]]
owner = "fern"
installation = 17
permissions = { contents = "write", metadata = "read" }
repositories = [{ name = "guide", default_branch = "trunk" }]

[[azure]]
organization = "garden"
project = "web"
repositories = [{ name = "guide", default_branch = "trunk" }]

[[azure]]
organization = "garden"
project = "closed"
sample_logins = false
repositories = [{ name = "plans" }]
""", encoding="utf-8")
original = settings.read_bytes()

@contextlib.contextmanager
def serve(version):
    binary = root / version / ("azforge.exe" if os.name == "nt" else "azforge")
    with subprocess.Popen([binary, "serve", "--config", settings, "--data-dir", "store",
                           "--port", "0", "--admin-port", "0", "--shutdown-on-stdin-eof",
                           *([] if version == before else ["--max-push-size", "1m"])],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        try:
            yield json.loads(process.stdout.readline())["git"]
        finally:
            process.stdin.close()
            try:
                code = process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                raise
            if code:
                raise SystemExit(f"server {version} exited with status {code}")

def api(path, login, data=None):
    request = urllib.request.Request(url + path, data=data, headers={
        "Authorization": "Bearer " + login, "Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=15) as response:
        return json.load(response)

def git(*args):
    env = dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_CONFIG_COUNT="2",
               GIT_CONFIG_KEY_0="http.extraHeader", GIT_CONFIG_VALUE_0="Authorization: Bearer " + grant,
               GIT_CONFIG_KEY_1="core.autocrlf", GIT_CONFIG_VALUE_1="false")
    return subprocess.check_output(["git", *args], env=env, timeout=45, text=True).strip()

def check():
    assert settings.read_bytes() == original
    repo = api("/repos/fern/guide", grant)
    assert repo["default_branch"] == "trunk"
    visible = api("/garden/_apis/git/repositories?api-version=7.1", "azforge-writer")
    assert visible["count"] == 1
    azure = visible["value"][0]
    assert azure["name"] == "guide" and azure["defaultBranch"] == "refs/heads/trunk"
    assert git("ls-remote", url + "/fern/guide.git", "refs/heads/trunk").split()[0] == tip
    return repo["id"], azure["id"]

with serve(before) as url:
    grant = api("/app/installations/17/access_tokens", "azforge-app",
                b'{"repositories":["guide"],"permissions":{"contents":"write"}}')["token"]
    git("init", "-b", "trunk", "source")
    Path("source/upgrade.txt").write_text("Synthetic upgrade\n", encoding="utf-8")
    git("-C", "source", "add", "upgrade.txt")
    git("-C", "source", "-c", "user.name=Example", "-c", "user.email=example@example.invalid",
        "commit", "-m", "Before upgrade")
    tip = git("-C", "source", "rev-parse", "HEAD")
    git("-C", "source", "push", url + "/fern/guide.git", "trunk")
    ids = check()
for phase in ("upgrade", "restart"):
    with serve(os.environ["VERSION"]) as url:
        assert check() == ids
        git("clone", url + "/fern/guide.git", phase)
        assert Path(phase, "upgrade.txt").read_bytes() == Path("source/upgrade.txt").read_bytes()
        print(before, phase, "preserved the commit, both IDs, grant, branch and project visibility")
        if phase == "upgrade":
            target = url + "/fern/guide.git"
            git("-C", "source", "push", target, "HEAD:refs/heads/small")
            Path("source/noise").write_bytes(os.urandom(3 << 20))
            git("-C", "source", "add", "noise")
            git("-C", "source", "-c", "user.name=Example", "-c", "user.email=example@example.invalid",
                "commit", "-m", "Over the limit")
            env = dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_CONFIG_COUNT="1",
                       GIT_CONFIG_KEY_0="http.extraHeader", GIT_CONFIG_VALUE_0="Authorization: Bearer " + grant)
            result = subprocess.run(["git", "-C", "source", "push", target, "HEAD:refs/heads/large"],
                                    env=env, capture_output=True, timeout=45, text=True)
            assert result.returncode and "maximum allowed size" in result.stderr
            print(next(line for line in result.stderr.splitlines() if "maximum allowed size" in line))
        assert not git("ls-remote", url + "/fern/guide.git", "refs/heads/large")
        assert git("ls-remote", url + "/fern/guide.git", "refs/heads/small").split()[0] == tip
PY
  done
  exit
fi
if [[ ${1:-} == replace ]]; then
  mkdir replacement
  cd replacement
  awk '/^```sh$/ {out=++n ".sh";next} /^```$/ {out="";next} out {print > out}' "../$VERSION/README.md"
  grep -Fq 'azforge-data:/data' 2.sh
  grep -Fq "$IMAGE:$VERSION" 2.sh
  grep -Fq 'git clone' 4.sh
  grep -Fq 'includeContent=true' 5.sh
  if docker volume inspect azforge-data >/dev/null 2>&1; then exit 1; fi
  trap 'docker rm -f azforge >/dev/null 2>&1 || true; docker volume rm azforge-data >/dev/null' EXIT
  start() {
    sed "s|$IMAGE:$VERSION|$IMAGE:$2|" 2.sh | bash -e &
    server=$!
    curl -qfsS --retry 6 --retry-connrefused http://127.0.0.1:10070/readyz
    docker inspect --format '{{.Id}}' azforge > "$1"
    test "$(docker inspect --format '{{.Image}}' azforge)" = "$(docker inspect --format '{{.Id}}' "$IMAGE:$2")"
  }
  docker pull "$IMAGE:0.1.3"
  start first 0.1.3
  bash -e 4.sh
  bash -e 5.sh | grep -Fq 'Hello from Azforge'
  tip=$(git -C demo rev-parse HEAD)
  docker stop azforge
  wait "$server" || test "$?" = 143
  start second "$VERSION"
  test "$(cat first)" != "$(cat second)"
  bash -e 5.sh | grep -Fq 'Hello from Azforge'
  test "$(git -C demo ls-remote origin refs/heads/main | cut -f1)" = "$tip"
  echo 'The README push survived container replacement.'
  exit
fi
mkdir bin native image
tar -xzf "downloads/$PRODUCT-$VERSION-x86_64-unknown-linux-gnu.tar.gz" -C bin
export PATH="$PWD/bin:$PATH" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
if [[ $PRODUCT == azuifer ]]; then
  azuifer serve --in-memory &
  pid=$!
  curl -qfsS --retry 5 --retry-connrefused http://127.0.0.1:10005/readyz
  kill "$pid"
  wait "$pid" || true
  AZUIFER_ACCOUNT_KEY=$(openssl rand -base64 32)
  export AZUIFER_ACCOUNT_KEY
  docker run --detach --rm --name azuifer-quickstart --read-only \
    -p 127.0.0.1:10000:10000 -p 127.0.0.1:10005:10005 \
    -e AZUIFER_ACCOUNT_KEY "$IMAGE:$VERSION" serve --bind 0.0.0.0 --in-memory
  curl -qfsS --retry 5 --retry-connrefused http://127.0.0.1:10005/readyz
  docker stop azuifer-quickstart
  exit
fi

for archive in downloads/*.zip downloads/*.tar.gz; do
  tarfile=$(if [[ $archive == *.zip ]]; then unzip -Z1 "$archive"; else tar -tzf "$archive"; fi)
  for license in LICENSE-MIT LICENSE-APACHE; do grep -Eq "(^|/)$license\$" <<< "$tarfile"; done
done
# Use the published README's shell blocks rather than a second copy of its examples.
cd bin
awk '/^```sh$/ {out=++n ".sh";next} /^```toml$/ {out="azforge.toml";next}
     /^```$/ {out="";next} out {print > out}' README.md
cd ../image
ready() { curl -qfsS --retry 6 --retry-connrefused "$@" ; }
exercise() {
  ready http://127.0.0.1:10070/readyz
  bash -e ../bin/3.sh
  bash -e ../bin/4.sh | grep -F 'Hello from Azforge'
}
bash -e ../bin/1.sh &
exercise
docker stop azforge-demo
cd ../native
for n in 2 5 6 7 8; do
  if [[ $n == 7 ]]; then cp ../bin/azforge.toml .; fi
  setsid bash -e ../bin/$n.sh &
  pid=$!
  case $n in
    2) exercise ;;
    8) for i in {1..100}; do [[ -s trust.pem ]] && break; sleep .2; done
       ready --cacert trust.pem https://127.0.0.1:10070/readyz ;;
    *) ready http://127.0.0.1:10070/readyz ;;
  esac
  kill -TERM -- "-$pid"
  wait "$pid" || test "$?" = 143
done
