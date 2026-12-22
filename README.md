# Azforge

Azforge runs synthetic GitHub and Azure Repos repositories locally. Ordinary
Git clients clone, fetch and push over Smart HTTP; the provider APIs and the
read-only explorer use those same bare repositories.

**Azforge 0.1.0 has four fixed repositories.** You can push your own
synthetic content with write access, but you cannot add or rename
repositories. Each push is limited to **8 MiB**, with a **64 MiB storage
budget per repository** checked before each push, not a hard disk quota.

- GitHub: owner `octo`, App installation `42`, repositories `octo/docs`
  and `octo/other`.
- Azure Repos: organization `acme`, projects `site` and `private`, each
  with a `docs` repository (`/acme/site/_git/docs` and
  `/acme/private/_git/docs`). The public fixture labels only grant access
  to `site`.

## Run

Use synthetic data only. **Fixture credentials are public. Never expose the
port.** Choose one of the following ways to start Azforge 0.1.0.

### Container

The Linux image includes Git and supports x86-64 and Arm64. Run it on an
isolated machine. It listens on all interfaces inside the container; publish
only the data port and only on host loopback:

```sh
docker pull ghcr.io/monk-eee/azforge:0.1.0
docker run --rm -p 127.0.0.1:10070:10070 ghcr.io/monk-eee/azforge:0.1.0
```

### Native archives

Install Git on `PATH`. Download the [0.1.0 archive](https://github.com/monk-eee/azforge/releases/tag/v0.1.0)
for your OS and CPU (`x86_64` or `aarch64`). Linux requires glibc 2.35 or
later. Windows archives are ZIP files; macOS and Linux use `.tar.gz`.

For example, in an empty directory on x86-64 Linux with GitHub CLI and
GNU coreutils, verify the checksum and build provenance before extracting:

```sh
set -e
archive=azforge-0.1.0-x86_64-unknown-linux-gnu.tar.gz
gh release download v0.1.0 --repo monk-eee/azforge -p "$archive" -p SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify "$archive" --repo monk-eee/azforge --source-ref refs/tags/v0.1.0
tar -xzf "$archive"
./azforge serve
```

Windows and macOS binaries are not code-signed. On managed Windows PCs,
Microsoft Defender attack surface reduction rules may block `azforge.exe`
with `Access is denied`. Use the container or build from source instead.

### From source

With Git and the pinned Rust toolchain, run from the `v0.1.0` checkout:

```sh
cargo run --locked -- serve
```

### Try a clone

In another terminal, clone the seeded Azure Repos fixture as a reader:

```sh
git -c "http.extraHeader=Authorization: Bearer azforge-reader" clone http://127.0.0.1:10070/acme/site/_git/docs azforge-demo
```

The server's first output line reports `git` and `admin` URLs. Both bind to loopback
by default for native installs. Probe `/health` on the admin listener, or use the empty
unauthenticated `GET /readyz` on the data port for container startup. See
[synthetic clients and endpoints](docs/clients.md) for credentials, scopes
and clone paths. For fixed container commands, [configure `serve` via
environment variables](docs/clients.md#environment-only-containers),
including separate provider clone origins. To use a local issuer such as
[Azguard](https://github.com/monk-eee/azguard), start it first, then
[configure signed Azure requests](docs/clients.md#signed-azure-requests)
with its issuer, key endpoint and explicit project grants.

Stop with Ctrl+C, SIGTERM or, with `--shutdown-on-stdin-eof`,
by closing stdin. Without `--data-dir` (alias `--location`), including with
`--in-memory`, Git uses a disposable directory removed on clean exit.
For restart tests supply an empty dedicated directory and reuse it. Never
point it at existing Git data or let other users modify the directory.

[Azuniverse](https://github.com/monk-eee/azuniverse) is optional. Set
`AZUNIVERSE_ADMIN_URL` to the local host's HTTP loopback origin for
[registration and explorer access](docs/explorer.md). Registration retries
every three seconds, including after host restart. Discovery contains no
credentials. Graceful shutdown requests deregistration.

## Boundaries

Only use synthetic data on an isolated machine or network. The fixtures
are public labels, not a secret store. Do not use private repos, real
credentials, public endpoints or an exposed admin listener. Configure
[signed App requests](docs/clients.md#signed-app-requests) to replace
the fixture App label with a synthetic issuer and local RSA public key.
Optionally [validate synthetic Azure tokens](docs/clients.md#signed-azure-requests)
against a local key endpoint and explicit project memberships.
There is no upstream Git service, Azure token exchange, SSH, LFS or native
TLS termination. For HTTPS use a private TLS proxy with a trusted test
certificate, not disabled certificate verification.

Four concurrent operations, 8 MiB Git requests (before and after
single-member gzip decoding), a 64 MiB pre-push storage budget per
repository and 16,384 entries per inspection are intended for small
documentation sites. Request bodies have five seconds between chunks
and two minutes overall. Clone and fetch responses stream for up to
three minutes, with five seconds for a blocked client queue and 20 seconds
for Git to produce more output. Other Git commands have a 20-second cap.
Cancellation targets the whole Git process group on Unix and the Git
job object on Windows, including launchers and pack helpers.
Use a filesystem quota for a hard disk limit: ref/pack overhead can exceed
the budget during a push. Git runs without global/system config, templates,
hooks or remote transports. The explorer reads up to 50 commits, 1,024 refs,
4,096 tree entries and 256 KiB of text per file or diff.

## Verification

The signed App test also needs `openssl` on `PATH` to generate an ephemeral
test key. The server does not invoke OpenSSL.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo deny --all-features --locked check
```

| Scope | Reproducible evidence |
| --- | --- |
| Native Git for both providers | `push_fetch_clone_rest_and_restart`: compare SHA and bytes across fetch, REST, explorer and post-restart clone |
| Signed GitHub App | `signed_app_lookup_issue_read_and_fail_closed` and `invalid_or_partial_app_configuration_rejected_before_serving`: RS256, issuer and time checks, no label fallback |
| App permissions and Azure membership | `distinct_grants_rechecked_on_every_protocol` and `cached_token_expires_at_exact_boundary`: selectors, denial, revocation, expiry, both project URL forms |
| Optional host | `discovery_reannounces_after_registry_loss_and_deregisters`: loopback registry protocol fixture |
| Azure identity | `azure_signed_grants_private_ca_and_rotation`: ephemeral HTTPS issuer, claim checks, project scope and real Git |

See [unsupported operations](docs/clients.md#unsupported-in-010), including
Azure CLI discovery and REST writes.

Development baseline: Azforge 0.1.0, Rust 1.100.0, Git client/server
2.56.1.windows.2. These tests do not establish provider parity, packaging,
TLS hostname compatibility or downstream build success.

## Distribution and contributions

See the [changelog](CHANGELOG.md),
[contributor guide](CONTRIBUTING.md) and [security policy](SECURITY.md).

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option. This is an independent project, not affiliated with GitHub or Microsoft.
