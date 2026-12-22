"""Exercise the synthetic Azforge fixture using stock command-line clients."""

import argparse
import base64
from contextlib import contextmanager
from hashlib import file_digest, sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
from threading import Thread
from time import monotonic, sleep
import uuid


def run(args, env, *, data=b"", cwd=None):
    result = subprocess.run(
        args, env=env, input=data, cwd=cwd, capture_output=True, timeout=60
    )
    if result.returncode:
        # Client diagnostics may repeat headers, local paths or response bodies.
        operation = f" {args[1]}" if args[0] == "git" else ""
        raise RuntimeError(f"{Path(args[0]).name}{operation} failed ({result.returncode})")
    return result.stdout


def isolated_env(root):
    env = {
        key: os.environ[key]
        for key in ("PATH", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT")
        if key in os.environ
    }
    env.update(
        HOME=str(root),
        USERPROFILE=str(root),
        TMP=str(root),
        TEMP=str(root),
        TMPDIR=str(root),
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        GIT_TERMINAL_PROMPT="0",
        GIT_ALLOW_PROTOCOL="http",
        GIT_AUTHOR_NAME="Azforge",
        GIT_AUTHOR_EMAIL="proof@example.invalid",
        GIT_COMMITTER_NAME="Azforge",
        GIT_COMMITTER_EMAIL="proof@example.invalid",
    )
    return env


def request(env, url, token, body=None):
    args = [
        "curl", "-q", "--noproxy", "*", "--silent", "--fail", "--max-time", "10",
        "--max-filesize", "1048576", "--header", "@-", "--write-out", "%{http_code}",
    ]
    if body is not None:
        args.extend(["--json", json.dumps(body)])
    header = f"Authorization: Bearer {token}\n".encode()
    raw = run([*args, url], env, data=header)
    if raw[-3:] != (b"201" if body is not None else b"200"):
        raise RuntimeError("unexpected provider status")
    return json.loads(raw[:-3])


def credentials(env, base, provider):
    if provider == "github":
        app = "azforge-app"
        installation = request(env, base + "/repos/octo/docs/installation", app)
        if installation["id"] != 42:
            raise RuntimeError("unexpected installation")
        issued = request(
            env, base + "/app/installations/42/access_tokens", app,
            {"repositories": ["docs"], "permissions": {"contents": "write"}},
        )
        if not issued["expires_at"] or issued["permissions"]["contents"] != "write":
            raise RuntimeError("missing installation expiry or write grant")
        token = issued["token"]
        remote = request(env, base + "/repos/octo/docs", token)["clone_url"]
        if remote != base + "/octo/docs.git":
            raise RuntimeError("unexpected GitHub clone URL")
        return remote, token

    token = "azforge-writer"
    for prefix in ("acme", "defaultcollection"):
        projects = request(env, f"{base}/{prefix}/_apis/projects?api-version=7.0", token)
        if [p["name"] for p in projects["value"] if p["id"]] != ["site"]:
            raise RuntimeError("unexpected visible projects")
    repos = request(env, base + "/acme/site/_apis/git/repositories?api-version=7.0", token)
    urls = [repo["remoteUrl"] for repo in repos["value"] if repo["name"] == "docs"]
    if urls != [base + "/acme/site/_git/docs"]:
        raise RuntimeError("unexpected Azure Repos clone URL")
    return urls[0], token


def verify_api(env, base, provider, token, commit, content):
    if provider == "github":
        repo = base + "/repos/octo/docs"
        selected = request(env, repo + "/commits/main", token)["sha"]
        item = request(env, repo + "/contents/README.md?ref=main", token)
        data = base64.b64decode(item["content"], validate=True)
    else:
        repo = base + "/acme/site/_apis/git/repositories/docs"
        refs = request(env, repo + "/commits?api-version=7.0", token)
        selected = refs["value"][0]["commitId"]
        item = request(env, repo + "/items?path=/README.md&includeContent=true&api-version=7.0", token)
        data = item["content"].encode()
    if selected != commit or data != content:
        raise RuntimeError(f"{provider} REST commit or bytes differ from push")


def preview(env, commit, marker, content):
    page = run(["pandoc", "-f", "gfm", "-t", "html5", "--wrap=none"], env, data=content)
    if not re.search(rb"<h1[^>]*>" + marker.encode() + rb"</h1>", page):
        raise RuntimeError("rendered title did not match checkout")
    route = f"/{commit}/index.html"

    class Preview(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path != route:
                return self.send_error(404)
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)

    with HTTPServer(("127.0.0.1", 0), Preview) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}{route}"
            actual = run(["curl", "-q", "--noproxy", "*", "--fail", "--silent", url], env)
            if actual != page:
                raise RuntimeError("preview bytes differ from rendered HTML")
        finally:
            server.shutdown()
            thread.join()
    return sha256(page).hexdigest()


def git_client(env, token, checkout):
    auth = base64.b64encode(f"x-access-token:{token}".encode()).decode()
    git_env = dict(
        env, GIT_CONFIG_COUNT="3",
        GIT_CONFIG_KEY_0="http.extraHeader", GIT_CONFIG_VALUE_0=f"Authorization: Basic {auth}",
        GIT_CONFIG_KEY_1="http.followRedirects", GIT_CONFIG_VALUE_1="false",
        GIT_CONFIG_KEY_2="core.autocrlf", GIT_CONFIG_VALUE_2="false",
    )
    def git(*args, cwd=checkout):
        return run(["git", *args], git_env, cwd=cwd)

    return git


def read_back(root, env, base, receipt, phase):
    provider, commit, marker = receipt["provider"], receipt["commit"], receipt["marker"]
    remote, token = credentials(env, base, provider)
    content = f"# {marker}\n".encode()
    verify_api(env, base, provider, token, commit, content)
    fresh = root / f"{provider}-{phase}"
    git = git_client(env, token, fresh)
    git("clone", "--branch", "main", remote, str(fresh), cwd=root)
    selected = git("rev-parse", "HEAD").decode().strip()
    if selected != commit:
        raise RuntimeError(f"{provider} {phase} clone selected a different commit")
    checked_out = (fresh / "README.md").read_bytes()
    if checked_out != content:
        raise RuntimeError(f"{provider} {phase} clone has different bytes")
    if phase == "initial":
        receipt["preview_sha256"] = preview(env, commit, marker, checked_out)
    receipt[phase] = {"commit": selected, "readme_sha256": sha256(checked_out).hexdigest()}


def exercise(root, env, base, provider, *, verify=False):
    remote, token = credentials(env, base, provider)
    checkout = root / provider
    git = git_client(env, token, checkout)
    git("clone", "--branch", "main", remote, str(checkout), cwd=root)
    marker = f"Azforge {provider} {uuid.uuid4().hex}"
    content = f"# {marker}\n".encode()
    readme = checkout / "README.md"
    if readme.is_symlink() or not readme.is_file():
        raise RuntimeError("expected regular README.md")
    if verify and readme.read_bytes() != b"# Azforge\n":
        raise RuntimeError("unexpected seed")
    observer = root / f"{provider}-observer"
    if verify:
        git("clone", "--branch", "main", remote, str(observer), cwd=root)
    readme.write_bytes(content)
    git("commit", "-m", marker, "--", "README.md")
    commit = git("rev-parse", "HEAD").decode().strip()
    git("push", "origin", "HEAD:refs/heads/main")
    receipt = {"provider": provider, "commit": commit, "marker": marker}
    if verify:
        git("fetch", "origin", "main", cwd=observer)
        if git("rev-parse", "FETCH_HEAD", cwd=observer).decode().strip() != commit:
            raise RuntimeError("observer did not fetch the pushed commit")
        read_back(root, env, base, receipt, "initial")
    return receipt


def challenges(env, base):
    observed = {}
    for path in ("/repos/octo/docs/installation", "/acme/_apis/projects?api-version=7.0"):
        raw = run([
            "curl", "-q", "--noproxy", "*", "--silent", "--max-time", "3",
            "--max-filesize", "16384", "--write-out", "\n%{http_code}\n%{content_type}",
            base + path,
        ], env)
        body, status, mime = raw.decode().rsplit("\n", 2)
        media_type = mime.split(";", 1)[0].lower()
        if status != "401" or media_type != "application/json":
            raise RuntimeError(f"unexpected challenge status or media type at {path}")
        message = json.loads(body)["message"]
        if message != "Unauthorized":
            raise RuntimeError(f"unexpected challenge message at {path}")
        observed[path] = {"status": int(status), "content_type": media_type, "message": message}
    return observed


@contextmanager
def serve(root, env, binary):
    args = [
        binary, "serve", "--port", "0", "--admin-port", "0",
        "--data-dir", root / "data", "--shutdown-on-stdin-eof",
    ]
    log = root / "startup"
    with log.open("wb") as output, subprocess.Popen(
        args, env=env, cwd=root, stdin=subprocess.PIPE, stdout=output, stderr=subprocess.DEVNULL
    ) as process:
        try:
            deadline = monotonic() + 30
            while monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError("Azforge exited during startup")
                with log.open("rb") as stream:
                    line = stream.readline(4096)
                if line.endswith(b"\n"):
                    break
                sleep(0.05)
            else:
                raise RuntimeError("no startup record")
            endpoints = json.loads(line)
            for name in ("git", "admin"):
                if not re.fullmatch(r"http://127\.0\.0\.1:\d{1,5}", endpoints[name]):
                    raise RuntimeError("expected loopback endpoint")
            health = run([
                "curl", "-q", "--noproxy", "*", "--silent", "--fail",
                endpoints["admin"] + "/health",
            ], env)
            if json.loads(health)["status"] != "ok":
                raise RuntimeError("unexpected admin health response")
            yield endpoints["git"]
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                raise RuntimeError("Azforge did not shut down") from None
            if process.returncode:
                raise RuntimeError("Azforge exited unsuccessfully")


def verify(root, env, binary):
    with binary.open("rb") as source:
        digest = file_digest(source, "sha256").hexdigest()
    versions = {
        client: run([command, "--version"], env).decode().splitlines()[0]
        for client, command in (
            ("azforge", binary), ("git", "git"), ("curl", "curl"), ("pandoc", "pandoc")
        )
    }
    with serve(root, env, binary) as base:
        probes = {"initial": challenges(env, base)}
        results = [exercise(root, env, base, p, verify=True) for p in ("github", "azure")]
    with serve(root, env, binary) as base:
        probes["restart"] = challenges(env, base)
        for receipt in results:
            read_back(root, env, base, receipt, "restart")
    return {
        "schema": "azforge.proof.v2",
        "binary_sha256": digest,
        "versions": versions,
        "anonymous_challenges": probes,
        "results": results,
    }


def remove_readonly(function, path, exc):
    # Git for Windows makes pack files read-only.
    if not isinstance(exc, PermissionError):
        raise exc
    os.chmod(path, stat.S_IWRITE)
    function(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True, dest="command")
    proof = commands.add_parser("verify", help="start a disposable fixture and verify both providers")
    proof.add_argument("--binary", type=Path, required=True)
    push = commands.add_parser("push", help="update README.md on a running synthetic fixture")
    push.add_argument("--port", type=int, default=10070)
    push.add_argument("--provider", choices=("github", "azure"), required=True)
    args = parser.parse_args()
    if args.command == "push" and not 0 < args.port < 65536:
        parser.error("invalid loopback port")
    root = Path(__file__).resolve().parents[1] / "target" / f"proof-{uuid.uuid4().hex}"
    root.mkdir(parents=True, mode=0o700)
    try:
        env = isolated_env(root)
        if args.command == "verify":
            result = verify(root, env, args.binary.resolve(strict=True))
        else:
            result = exercise(root, env, f"http://127.0.0.1:{args.port}", args.provider)
    finally:
        shutil.rmtree(root, onexc=remove_readonly)
    print(json.dumps(result))


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.TimeoutExpired, ValueError, KeyError, TypeError) as exc:
        sys.exit(str(exc) if isinstance(exc, RuntimeError) else type(exc).__name__)
