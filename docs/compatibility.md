# Azforge compatibility evidence

This tests a synthetic documentation flow, **not** GitHub or Azure parity,
production identity, or a downstream application build. Use only a disposable
local Azforge fixture. Never supply provider credentials. The proof changes
`main` in both fixture repositories.

## Reproduce

Build the integrated Azforge source with `cargo build --locked`. From the
repository root, with Python 3.12+, Git, curl 7.82+ and Pandoc on `PATH`:

```sh
uv run --offline --no-project python scripts/proof.py verify --binary target/debug/azforge
```

Use `target\debug\azforge.exe` on Windows or pass the actual build path.
The [proof](../scripts/proof.py) runs the binary with disposable storage,
OS-assigned loopback ports and no host registration. It checks private
`/health`, discovers both repositories, and refuses unexpected clone URLs.
Each run uses a new directory under `target`, an isolated home, no system
or user Git configuration, no interactive prompts, no proxy and no HTTP
redirects. Synthetic authentication travels via curl stdin and Git's process
environment, not URLs, arguments, receipts or persisted remote configuration.

For each provider, stock Git clones `main` twice, checks the seed, commits a
unique Markdown heading and pushes. The provider REST API must report that
commit and those exact bytes. The second reader fetches and a **fresh** clone
must select that commit. Pandoc renders the fresh checkout; curl retrieves
`/<commit>/index.html` from a short-lived loopback preview. The proof checks
the rendered heading and identical HTML bytes. Success prints an
`azforge.proof.v1` JSON receipt; failures exit nonzero. Commit IDs, markers
and HTML hashes intentionally change between runs.

### Reusable browser update

Launch `azforge serve --port 10070 --admin-port 10071`. For host discovery,
set `AZUNIVERSE_ADMIN_URL` to the local host admin URL **only for that
process**. Port `0` selects a free port; read the actual data port from the
first stdout JSON record's `git` URL. With the explorer open:

```sh
uv run --offline --no-project python scripts/proof.py push --port 10070 --provider github
uv run --offline --no-project python scripts/proof.py push --port 10070 --provider azure
```

Each call replaces `README.md` on `main` with UTF-8 `# {marker}\n` and prints
`provider`, `commit` and `marker` as JSON. Refresh `gh-docs` or `az-site`,
select the reported commit and compare that file. `push` does not launch or
stop the service, render a page, or assert browser behavior.

## Linux image

Build on a Linux container builder with access to the pinned toolchain,
Debian packages and locked crates. Run disconnected after building:

```sh
docker build -t localhost/azforge:0.1.0 .
docker run -d --rm --network none --name azforge-check localhost/azforge:0.1.0
docker inspect --format '{{.State.Health.Status}}' azforge-check
docker exec azforge-check git --version
docker stop azforge-check
```

Wait for `healthy` before accepting startup. The image runs non-root,
includes native Git and probes admin on container loopback. No host port,
volume or external dependency is needed at runtime. Each instance gets a new
seed. The default listener is private; port publishing alone won't reach it.
See the [provider handoff](../fstop/README.md) for managed networking and
staging gates.

## Observed matrix — 2026-12-22

Windows, unreleased Azforge `0.1.0` debug executable, Git
`2.56.1.windows.2`, curl `8.21.0`, Pandoc `3.15`, Python `3.14.11`.
Binary SHA-256:
`3827bf3cceeb6483294ea5caf8f61247827cda97702a969f89977a108372519b`.
The successful `azforge.proof.v1` run recorded:

| Provider | Selected commit | Rendered and retrieved HTML SHA-256 |
| --- | --- | --- |
| GitHub | `aeba9bd9310af488e88918995bbb36cd42c00a35` | `dd7691ea3ebabc0397e543298f1e860b196bb1222fea0011336215c40ec22ea0` |
| Azure Repos | `cf6eccd820f43fd131bc7b096dd5569c02d68f38` | `e186f3d16d221565a0924119c780336a3c5f59c9992bde8128ad64b777418cdb` |

| Check | Evidence and limit |
| --- | --- |
| GitHub | Installation lookup, scoped `contents:write` issuance, discovered clone URL, commit and contents reads, Git and local preview passed. This uses the built-in synthetic App fixture, not upstream App authentication. |
| Azure Repos | Both project-list forms, repository discovery, writer Git, commits and items reads, and local preview passed. No Entra sign-in. |
| Browser handoff | Both `push` commands passed. The admin explorer file API returned the exact heading at the reported commit. This is not a browser test. |
| Startup | Private health returned `status: ok`. Direct anonymous curl requests for both Smokey paths returned `401` and `message: Unauthorized`. This is not a Smokey receipt. |
| Linux and provider pack | Not run: no container engine, trusted FSTOP or Smokey CLI, staged image digests or approved network mapping. Component schema and runner topology still need operator validation. |
| Downstream | No private worker, application configuration or build service used. No approved loopback binding for GitHub CLI or Azure CLI provider commands was established; no provider login attempted. Private DNS, trusted TLS, independently blocked egress and actual downstream rendering remain unverified. |

The native proof used only loopback HTTP and offline tooling. That is not a
network-isolation attestation. Track E remains open for a consumer-owned run
on an isolated network with unchanged downstream clients and a matching
rendered commit. Keep private application inputs outside this repository.
