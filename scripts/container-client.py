"""Run only inside isolated Linux proof containers, never against remote accounts."""

import base64
import errno
import ipaddress
import json
import os
from pathlib import Path
import socket
import subprocess
import sys

from proof import credentials


def run(*args, data=b"", env=None, expected=0):
    child = subprocess.run(
        args, input=data, capture_output=True, timeout=45, env=env or os.environ
    )
    if child.returncode != expected:
        raise RuntimeError(f"{args[0]} exited {child.returncode}, expected {expected}")
    return child.stdout


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def no_egress():
    try:
        with socket.create_connection(("1.1.1.1", 443), timeout=3):
            raise RuntimeError("external network reachable")
    except OSError as exc:
        if exc.errno != errno.ENETUNREACH:
            raise
    print("External TCP: network unreachable", flush=True)


def verify(tls):
    os.chdir("/proof")
    no_egress()
    local = "http://127.0.0.1:10070"
    github = "https://api.github.com" if tls else local
    azure = "https://dev.azure.com" if tls else local
    if tls:
        addresses = {
            socket.gethostbyname(host) for host in ("api.github.com", "github.com", "dev.azure.com")
        }
        require(len(addresses) == 1 and ipaddress.ip_address(addresses.pop()).is_private,
                "expected only private proxy DNS")
        run("curl", "-q", "--noproxy", "*", "-fsS", github + "/readyz", expected=60)
        print("Private DNS; untrusted certificate rejected", flush=True)
        ca = "/proof/ca.pem"
        os.environ.update(CURL_CA_BUNDLE=ca, GIT_SSL_CAINFO=ca, SSL_CERT_FILE=ca,
                          REQUESTS_CA_BUNDLE=ca)
    os.environ.update(HOME="/proof", GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0")
    for host in (github, azure):
        require(run("curl", "-q", "--noproxy", "*", "-fsS", host + "/readyz") == b"",
                "unexpected readiness response")
    gh_url, grant = credentials(os.environ, github, "github", "azforge-app",
                                clone_base="https://github.com" if tls else local)
    az_url, writer = credentials(os.environ, azure, "azure", None)
    for provider, remote, token in (
        ("github", gh_url, grant),
        ("azure", az_url, writer),
    ):
        auth = base64.b64encode(f"x-access-token:{token}".encode()).decode()
        env = dict(os.environ, GIT_CONFIG_COUNT="2", GIT_CONFIG_KEY_0="http.extraHeader",
                   GIT_CONFIG_VALUE_0=f"Authorization: Basic {auth}",
                   GIT_CONFIG_KEY_1="http.followRedirects", GIT_CONFIG_VALUE_1="false")

        def git(*args):
            return run("git", *args, env=env)

        receipt = Path(provider + ".commit")
        first = not receipt.exists()
        repo = provider if first else provider + "-restart"
        git("clone", "-q", "--branch", "main", remote, repo)
        file = Path(repo) / "README.md"
        content = f"# Azforge {provider} {'tls' if tls else 'local'}\n".encode()
        if first:
            require(file.read_bytes() == b"# Azforge\n", "wrong seed")
            file.write_bytes(content)
            git("-C", repo, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                "commit", "-m", "Document local check", "--", "README.md")
            git("-C", repo, "push", "origin", "HEAD:main")
            receipt.write_bytes(git("-C", repo, "rev-parse", "HEAD"))
            repo += "-fresh"
            git("clone", "-q", "--branch", "main", remote, repo)
        commit = receipt.read_bytes()
        require(git("-C", repo, "rev-parse", "HEAD") == commit, "commit mismatch")
        require((Path(repo) / "README.md").read_bytes() == content, "content mismatch")
        print(provider, "fresh" if first else "restart", commit.decode().strip(), flush=True)
    if tls:
        gh = dict(os.environ, GH_TOKEN=grant, GH_NO_UPDATE_NOTIFIER="1", GH_PROMPT_DISABLED="1")
        metadata = run("gh", "api", "repos/octo/docs", env=gh)
        require(json.loads(metadata)["id"] == 101, "unexpected gh repository")
        print("gh api: repository 101")


if __name__ == "__main__":
    if sys.argv[1:] not in (["local"], ["tls"]):
        sys.exit("choose local or tls inside an isolated proof container")
    verify(sys.argv[1] == "tls")
