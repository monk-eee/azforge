# Azforge

Azforge runs synthetic GitHub and Azure Repos repositories locally. Ordinary
Git clients clone, fetch and push over Smart HTTP; the provider APIs and the
read-only explorer use those same bare repositories. No published release yet.

## Run

Install Git on `PATH` and the pinned Rust toolchain. From this checkout:

```sh
cargo run --locked -- serve --port 0 --admin-port 0
```

The first output line reports `git` and `admin` URLs. Both bind to loopback
by default. Probe `/health` on the admin listener, or use the empty
unauthenticated `GET /readyz` on the data port for container startup. See
[synthetic clients and endpoints](docs/clients.md) for credentials, scopes
and clone paths. For fixed container commands, [configure `serve` via
environment variables](docs/clients.md#environment-only-containers),
including separate provider clone origins. Stop with Ctrl+C, SIGTERM or, with `--shutdown-on-stdin-eof`,
by closing stdin. Without `--data-dir` (alias `--location`), including with
`--in-memory`, Git uses a disposable directory removed on clean exit.
For restart tests supply an empty dedicated directory and reuse it. Never
point it at existing Git data or let other users modify the directory.

[Azuniverse](https://github.com/monk-eee/azuniverse) is optional. Set
`AZUNIVERSE_ADMIN_URL` to the local host's HTTP loopback origin for
[registration and explorer access](docs/explorer.md). Registration retries
every three seconds, including after host restart. Discovery contains no
credentials. Graceful shutdown requests deregistration.

## Use your own repository names

Save this as `azforge.toml`, then run `azforge serve --config azforge.toml --data-dir ./demo`.

```toml
[[github]]
owner = "fern"
installation = 17
repositories = [{ name = "guide" }]

[[azure]]
organization = "garden"
project = "web"
repositories = [{ name = "guide" }]
```

You now have two empty repositories: `/fern/guide.git` and
`/garden/web/_git/guide`. Push `main` to either one. They don't share
history. A typo won't create a repository. Leave out `--config` to use
the four samples. See [access and restarts](docs/clients.md#your-own-repositories).

For a container, set `AZFORGE_IMAGE` to an image with this feature. Mount
just the file, or [mount the folder with its inputs](docs/clients.md#run-the-container-example).

```sh
docker run --rm -p 127.0.0.1:10070:10070 \
  -v "$PWD/azforge.toml:/seed/azforge.toml:ro" \
  -e AZFORGE_CONFIG=/seed/azforge.toml "$AZFORGE_IMAGE"
```

Choose one of these to start with a folder or keep the history of a local bare repository:

```sh
azforge serve --import azure:garden/web/guide --folder ./pages --data-dir ./demo
azforge serve --import github:fern/guide --bare ./guide.git --data-dir ./history
```

Use a fresh data directory the first time. On restart your pushes take
precedence. The original [folder or repository](docs/clients.md#start-with-history) can be mounted read-only.

## Boundaries

Only use synthetic data on an isolated machine or network. The fixtures
are public labels, not a secret store. Do not use private repos, real
credentials, public endpoints or an exposed admin listener. Configure
[signed App requests](docs/clients.md#signed-app-requests) to replace
the fixture App label with a synthetic issuer and local RSA public key.
Optionally [validate synthetic Azure tokens](docs/clients.md#signed-azure-requests)
against a local key endpoint and explicit project memberships.
Use `azforge serve --tls-generate` for [HTTPS](docs/clients.md#https).
There is no upstream Git service, Azure token exchange, SSH or LFS.

Git transfers stream in both directions. There's no repository size or
transfer time limit. A client that stops sending or receiving data for
five minutes can time out. Set a filesystem quota if you need a disk limit.
Git runs without global or system configuration, templates, hooks or remote
transports. See [the explorer API](docs/explorer.md) for paging.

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
| Optional HTTPS | `cargo test --locked --test native tls::`: multiple names, explicit trust, real Git clone, supplied PEM and plain HTTP admin |
| Signed GitHub App | `signed_app_lookup_issue_read_and_fail_closed` and `invalid_or_partial_app_configuration_rejected_before_serving`: RS256, issuer and time checks, no label fallback |
| App permissions and Azure membership | `distinct_grants_rechecked_on_every_protocol` and `cached_token_expires_at_exact_boundary`: selectors, denial, revocation, expiry, both project URL forms |
| Optional host | `discovery_reannounces_after_registry_loss_and_deregisters`: loopback registry protocol fixture |
| Azure identity | `azure_signed_grants_private_ca_and_rotation`: ephemeral HTTPS issuer, claim checks, project scope and real Git |

See [unsupported operations](docs/clients.md#unsupported-in-010), including
Azure CLI discovery and REST writes.

Development baseline: Azforge 0.1.0, Rust 1.100.0, Git client/server
2.56.1.windows.2. These tests do not establish provider parity, packaging,
production DNS routing or downstream build success.

## Distribution and contributions

The 0.1.0 release plan targets native archives for x86-64 and Arm64 on
Linux, macOS and Windows, and a Linux image for both architectures at
`ghcr.io/monk-eee/azforge`. Linux archives target glibc 2.35 or later.
Unlike a direct `serve` invocation, the prebuilt container is intended for
an isolated network and binds its Git port to all container interfaces.
Publish only to loopback (`-p 127.0.0.1:10070:10070`). The synthetic
credentials are public: never expose this port to untrusted clients.
The release workflow requires the container
packaging to be present before preview or publication. Crates.io publishing
and a Homebrew tap are follow-ups. See the [changelog](CHANGELOG.md),
[contributor guide](CONTRIBUTING.md) and [security policy](SECURITY.md).

Licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option. This is an independent project, not affiliated with GitHub or Microsoft.
