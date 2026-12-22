"""Black-box Azguard and Azure Repos proof using isolated Linux containers.

Preload the published ghcr.io/monk-eee/azguard:0.2.0 image (digest below)
and a trusted Linux amd64 client image with python3, Git, curl and coreutils.
Use a stripped Linux executable, not a Windows host binary:

    uv run --no-project scripts/issuer-proof.py --binary target/release/azforge \
        --client-image localhost/azforge-proof-issuer:client

For both providers use --image instead of --binary, with gh and OpenSSL
installed in the client image. Run from the integrated packaging checkout.
Podman must support internal-network DNS. The containers share loopback
for JWKS. Only synthetic data is routed through the private provider aliases.
No ports are published. The issuer's synthetic directory and the client's
checkouts are discarded on exit. This tests client credentials, not a cloud
account, interactive sign-in or the Azure CLI.
"""

import argparse
import base64
from contextlib import ExitStack
import errno
import io
import ipaddress
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tarfile
import time
from urllib.parse import urlencode
import uuid


ISSUER_IMAGE = "ghcr.io/monk-eee/azguard@sha256:1386df55cc521d7f61dc51cf80f2010c83031c32da76ade51e88726ae083f6b2"
TENANT = "00000000-0000-4000-8000-000000000012"
RESOURCE = "499b84ac-1321-427f-aa17-267ca6975798"
OTHER = "00000000-0000-4000-8000-000000000099"
AUTHORITY = f"http://127.0.0.1:10050/{TENANT}"
HOST = "acme.visualstudio.com"
BASE = f"http://{HOST}:10070"
COLLECTION = "/defaultcollection/_apis//"
AZURE = "https://dev.azure.com"
GITHUB = "https://github.com"
API = "https://api.github.com"


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def command(*args, data=b"", env=None, denied=False):
    result = subprocess.run(args, input=data, capture_output=True, timeout=120, env=env)
    if denied:
        require(result.returncode != 0 and b"403" in result.stderr, "expected Git HTTP 403")
    elif result.returncode:
        message = f"{Path(args[0]).name} {args[1]} exit {result.returncode}"
        # Only the proof's own short errors may cross the container boundary.
        if args[1] == "exec" and result.stderr.startswith(b"proof: "):
            message += ": " + result.stderr[:200].decode(errors="replace").strip()
        raise RuntimeError(message)
    return result.stdout


def seed(clients):
    text = f'[[tenants]]\nid="{TENANT}"\nname="Fixture"\ndomain="fixture.invalid"\n'
    for app in (RESOURCE, OTHER):
        text += (f'[[apps]]\ntenant="Fixture"\nclient_id="{app}"\nobject_id="{app}"\n'
                 f'display_name="Resource {app}"\naccess_token_version=2\n')
    for role, (app, secret) in clients.items():
        text += (f'[[apps]]\ntenant="Fixture"\nclient_id="{app}"\nobject_id="{app}"\n'
                 f'display_name="{role}"\nclient_secret="{secret}"\n')
    content = text.encode()
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w") as tar:
        entry = tarfile.TarInfo("fixture.toml")
        entry.size = len(content)
        entry.mode = 0o444
        tar.addfile(entry, io.BytesIO(content))
    return archive.getvalue()


def launch(args):
    name = "azforge-proof-" + uuid.uuid4().hex[:12]
    issuer, client = name + "-issuer", name + "-client"
    clients = {r: (str(uuid.uuid4()), secrets.token_urlsafe(32))
               for r in ("writer", "reader", "outsider")}

    def engine(*params, data=b""):
        return command(args.engine, *params, data=data)

    with ExitStack() as cleanup:
        engine("network", "create", "--internal", name)
        cleanup.callback(engine, "network", "rm", name)
        hosts = [HOST]
        if args.image:
            hosts.extend(["github.com", "api.github.com", "dev.azure.com",
                          "azforge-proof-github", "azforge-proof-azure"])
        aliases = [value for host in hosts for value in ("--network-alias", host)]
        engine("create", "--pull=never", "--name", issuer, "--network", name,
               *aliases, ISSUER_IMAGE, "serve", "--in-memory",
               "--port", "10050", "--admin-port", "10051", "--seed", "/fixture.toml")
        cleanup.callback(engine, "rm", "-f", "-t", "1", issuer)
        engine("cp", "-", issuer + ":/", data=seed(clients))
        engine("start", issuer)
        engine("run", "-d", "--pull=never", "--name", client, "--read-only",
               "--network", "container:" + issuer, "--tmpfs", "/proof:rw,exec,size=192m,mode=1777",
               args.client_image, "sleep", "infinity")
        cleanup.callback(engine, "rm", "-f", "-t", "1", client)
        engine("cp", str(Path(__file__).resolve()), client + ":/proof/check.py")
        if args.image:
            for script in ("proof.py", "tls-fixture.py"):
                engine("cp", str(Path(__file__).resolve().with_name(script)), client + ":/proof/")
            stock(engine, cleanup, issuer, client, clients, args.image)
        else:
            engine("cp", str(args.binary.resolve(strict=True)), client + ":/proof/azforge")
            engine("exec", client, "chmod", "755", "/proof/azforge")
        mode = "--inside-tls" if args.image else "--inside"
        report = engine("exec", "-i", "--user", "65534:65534", client, "python3", "/proof/check.py", mode,
                        data=json.dumps(clients).encode())
    print(json.dumps(json.loads(report)))


def stock(engine, cleanup, issuer, client, clients, image):
    missing = issuer + "-incomplete"
    origin = "AZFORGE_AZURE_ISSUER=" + AUTHORITY + "/v2.0"
    engine("run", "-d", "--name", missing, "--pull=never", "--network", "none", "-e", origin, image)
    cleanup.callback(engine, "rm", "-f", "-t", "1", missing)
    for _ in range(30):
        state = json.loads(engine("inspect", "--format", "{{json .State}}", missing))
        if not state["Running"]:
            break
        time.sleep(0.2)
    require(state["ExitCode"] == 2 and not state["Running"], "incomplete configuration did not exit 2")
    service = issuer + "-forge"
    members = f"appid:{clients['writer'][0]}:site:contribute,oid:{clients['reader'][0]}:site:read"
    engine("run", "-d", "--pull=never", "--name", service, "--network", "container:" + issuer,
           "-e", origin, "-e", "AZFORGE_AZURE_JWKS=" + AUTHORITY + "/discovery/v2.0/keys",
           "-e", "AZFORGE_AZURE_MEMBER=" + members, "-e", "AZFORGE_GITHUB_PUBLIC_URL=" + GITHUB,
           "-e", "AZFORGE_AZURE_PUBLIC_URL=" + AZURE, image)
    cleanup.callback(engine, "rm", "-f", "-t", "1", service)
    engine("exec", client, "curl", "-q", "--noproxy", "*", "--retry", "5", "--retry-connrefused",
           "--max-time", "3", "-fsS", "http://127.0.0.1:10071/health")
    engine("exec", "-d", client, "python3", "/proof/tls-fixture.py")


def http(url, *, token=None, form=None, status=200):
    args = ["curl", "-q", "--noproxy", "*", "--path-as-is", "--silent",
            "--max-time", "10", "--max-filesize", "1048576", "--write-out", "%{http_code}"]
    data = b""
    if form:
        args += ["--data-binary", "@-"]
        data = urlencode(form).encode()
    if token:
        args += ["--header", "@-"]
        data = f"Authorization: Bearer {token}\n".encode()
    raw = command(*args, url, data=data)
    require(raw[-3:] == str(status).encode(), f"{url}: expected HTTP {status}, got {raw[-3:].decode()}")
    return json.loads(raw[:-3]) if status == 200 else None


def exercise(clients, base=BASE, clone_base=BASE):
    def issue(role, resource=RESOURCE):
        app, secret = clients[role]
        response = http(AUTHORITY + "/oauth2/v2.0/token", form={
            "client_id": app, "client_secret": secret, "grant_type": "client_credentials",
            "scope": resource + "/.default",
        })
        return response["access_token"]

    writer, reader = issue("writer"), issue("reader")
    projects = base + COLLECTION + "projects?api-version=1.0-preview.1"
    for token, status in ((None, 401), ("azforge-writer", 401), (issue("writer", OTHER), 401),
                          (issue("outsider"), 403)):
        http(projects, token=token, status=status)
    http(base + "/defaultcollection/private/_apis//git/repositories?api-version=7.0",
         token=writer, status=403)
    for version in ("1.0-preview.1", "2.0-preview", "4.1", "7.0"):
        result = http(base + COLLECTION + "projects?api-version=" + version, token=writer)
        require(result["count"] == 1 and [p["name"] for p in result["value"]] == ["site"],
                "project scope")
    repos = base + COLLECTION + "git/repositories"
    remote = http(repos + "?api-version=4.1", token=writer)["value"][0]["remoteUrl"]
    require(remote == clone_base + "/acme/site/_git/docs", "unexpected discovered Git URL")

    def git(token, *args, denied=False):
        basic = base64.b64encode((":" + token).encode()).decode()
        env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                   GIT_TERMINAL_PROMPT="0", GIT_CONFIG_COUNT="2",
                   GIT_CONFIG_KEY_0="http.extraHeader", GIT_CONFIG_VALUE_0="Authorization: Basic " + basic,
                   GIT_CONFIG_KEY_1="http.followRedirects", GIT_CONFIG_VALUE_1="false")
        return command("git", *args, env=env, denied=denied)

    git(writer, "ls-remote", clone_base + "/acme/private/_git/docs", denied=True)
    git(writer, "clone", "--branch", "main", remote, "writer")
    content = b"# Synthetic issuer proof\n"
    Path("writer/README.md").write_bytes(content)
    git(writer, "-C", "writer", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
        "commit", "-m", "Update synthetic site", "--", "README.md")
    commit = git(writer, "-C", "writer", "rev-parse", "HEAD").decode().strip()
    git(reader, "-C", "writer", "push", "origin", "HEAD:main", denied=True)
    git(writer, "-C", "writer", "push", "origin", "HEAD:main")
    git(reader, "clone", "--branch", "main", remote, "reader")
    require(git(reader, "-C", "reader", "rev-parse", "HEAD").decode().strip() == commit
            and Path("reader/README.md").read_bytes() == content, "fresh reader mismatch")
    item = http(base + COLLECTION + "git/repositories/docs/items?path=/README.md"
                "&includeContent=true&api-version=4.1", token=reader)
    require(item["commitId"] == commit and item["content"].encode() == content, "REST mismatch")
    return {"issuer_image": ISSUER_IMAGE, "commit": commit,
            "git": command("git", "--version").decode().strip(), "denials": 7}


def tls(clients):
    from proof import credentials, git_client, verify_api

    ips = {socket.gethostbyname(host) for host in
           (HOST, "github.com", "api.github.com", "dev.azure.com")}
    require(len(ips) == 1 and ipaddress.ip_address(ips.pop()).is_private, "unexpected DNS")
    probe = subprocess.run(["curl", "-q", "--noproxy", "*", "--retry", "4", "--retry-connrefused",
                            "--max-time", "5", "-fsS", API + "/readyz"], capture_output=True, timeout=30)
    require(probe.returncode == 60, "untrusted CA not rejected")
    ca = "/proof/ca.pem"
    os.environ.update(CURL_CA_BUNDLE=ca, GIT_SSL_CAINFO=ca, SSL_CERT_FILE=ca, GIT_TERMINAL_PROMPT="0")
    result = exercise(clients, "https://" + HOST, AZURE)
    remote, grant = credentials(os.environ, API, "github", "azforge-app", clone_base=GITHUB)
    gh = command("gh", "api", "repos/octo/docs", env=dict(os.environ, GH_TOKEN=grant,
                 GH_NO_UPDATE_NOTIFIER="1", GH_PROMPT_DISABLED="1"))
    require(json.loads(gh)["id"] == 101, "unexpected GitHub repository")
    git = git_client(os.environ, grant, Path.cwd())
    git("clone", "--branch", "main", remote, "octo")
    content = b"# Synthetic GitHub proof\n"
    Path("octo/README.md").write_bytes(content)
    git("-C", "octo", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
        "commit", "-m", "Update synthetic docs", "--", "README.md")
    git("-C", "octo", "push", "origin", "HEAD:main")
    sha = git("-C", "octo", "rev-parse", "HEAD").decode().strip()
    git("clone", "--branch", "main", remote, "fresh")
    require(git("-C", "fresh", "rev-parse", "HEAD").decode().strip() == sha
            and Path("fresh/README.md").read_bytes() == content, "GitHub fresh clone mismatch")
    verify_api(os.environ, API, "github", grant, sha, content)
    return dict(result, github=sha, incomplete_exit=2)


def inside():
    os.chdir("/proof")
    os.environ.clear()
    os.environ.update(HOME="/proof", PATH="/usr/local/bin:/usr/bin:/bin", LC_ALL="C")
    with socket.socket() as probe:
        probe.settimeout(3)
        require(probe.connect_ex(("192.0.2.1", 443)) == errno.ENETUNREACH, "egress not isolated")
    require(ipaddress.ip_address(socket.gethostbyname(HOST)).is_private, "non-private Git DNS")
    clients = json.load(sys.stdin)
    discovery = http(AUTHORITY + "/v2.0/.well-known/openid-configuration")
    jwks = discovery["jwks_uri"]
    require(jwks == AUTHORITY + "/discovery/v2.0/keys", "unexpected JWKS endpoint")
    if sys.argv[1] == "--inside-tls":
        print(json.dumps(tls(clients)))
        return
    args = ["./azforge", "serve", "--data-dir", "/proof/data", "--bind", "0.0.0.0", "--public-url", BASE,
            "--shutdown-on-stdin-eof", "--azure-issuer", discovery["issuer"], "--azure-jwks", jwks,
            "--azure-member", f"appid:{clients['writer'][0]}:site:contribute",
            "--azure-member", f"oid:{clients['reader'][0]}:site:read"]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as service:
        try:
            require(service.stdout.readline(4096), "service failed to start")
            result = exercise(clients)
        finally:
            service.stdin.close()
            try:
                service.wait(timeout=15)
            except subprocess.TimeoutExpired:
                service.kill()
                raise RuntimeError("shutdown timeout") from None
    require(service.returncode == 0, "service exit failure")
    print(json.dumps(result))


if __name__ == "__main__":
    if sys.argv[1:] in (["--inside"], ["--inside-tls"]):
        try:
            inside()
        except RuntimeError as exc:
            sys.exit(f"proof: {exc}")
    else:
        parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
        source = parser.add_mutually_exclusive_group(required=True)
        source.add_argument("--binary", type=Path, help="Linux amd64 Azforge binary")
        source.add_argument("--image", help="stock prebuilt image; also needs gh and OpenSSL in client")
        parser.add_argument("--client-image", required=True, help="local Linux Python + Git + curl image")
        parser.add_argument("--engine", default="podman")
        launch(parser.parse_args())
