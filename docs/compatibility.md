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
The [proof](../scripts/proof.py) starts the binary twice with the same
run-specific `--data-dir`, OS-assigned loopback ports and no host registration.
On each start it checks private `/health` and sends anonymous requests to
`/repos/octo/docs/installation` and `/acme/_apis/projects?api-version=7.0`.
It then discovers both repositories and refuses unexpected clone URLs.
Each run uses a new directory under `target`, an isolated home, no system
or user Git configuration, no interactive prompts, no proxy and no HTTP
redirects. Synthetic authentication travels via curl stdin and Git's process
environment, not URLs, arguments, receipts or persisted remote configuration.

For each provider, stock Git clones `main` twice, checks the seed, commits a
unique Markdown heading and pushes. The provider REST API must report that
commit and those exact bytes. The second reader fetches and a **fresh** clone
must select that commit. Pandoc renders the fresh checkout; curl retrieves
`/<commit>/index.html` from a short-lived loopback preview. The proof checks
the rendered heading and identical HTML bytes.

The proof closes the service's stdin and requires a clean exit before
reopening the same data directory. It requests a new GitHub installation
token and repeats authenticated Azure project and repository discovery using
the synthetic writer. Each provider must return the **original pushed**
commit and exact `README.md` bytes via REST and a new Git clone. After
discarding the fixture, success prints an `azforge.proof.v2` JSON receipt
with `initial` and `restart` observations. Failures exit nonzero.
Commit IDs, markers and hashes intentionally change between runs.

### Opt-in signed synthetic App

Default `verify` and browser `push` still use the fixture label. To test
[signed App requests](clients.md#signed-app-requests), use Node.js 22+ and
run **from a private working directory outside any Git checkout**, supplying
the absolute paths of the proof script and executable:

```sh
uv run --offline --no-project python "$AZFORGE_SOURCE/scripts/proof.py" verify --binary "$AZFORGE_BINARY" --signed-app
```

The [Node helper](../scripts/sign-app.cjs) uses `node:crypto` to generate a
one-run 2048-bit RSA pair and sign a ten-minute RS256 App JWT. The private
key stays in the signer process. Azforge requires a regular public SPKI file;
the proof creates it exclusively in the external working directory and removes
it on exit. The JWT passes through a captured pipe and curl stdin, never
command arguments, Git or receipts. No user keys or login are required.

Both service starts receive the same synthetic public key and issuer. The
proof checks that the default App label is rejected, uses the JWT for
installation lookup and issuance, and uses only installation grants for Git
and repository reads. It obtains a new grant after restart. Azure Repos runs
unchanged in both modes. Signed receipts add `github_app: synthetic-rs256`
and the Node version. This is a test signer, not an unchanged downstream
application, private DNS binding, TLS test or upstream GitHub validation.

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
seed. `serve --bind 127.0.0.1` is the default; port publishing alone won't
reach it. The bind option affects only Git and REST, never admin.
See the [provider handoff](../fstop/README.md) for managed networking and
staging gates.

## Observed matrix — 2026-12-22

Windows, unreleased Azforge `0.1.0` debug executable, Git
`2.56.1.windows.2`, curl `8.21.0`, Pandoc `3.15`, Python `3.14.11`.
Signed mode also used Node `v26.13.0`.
Binary SHA-256:
`c50b87d41c6e8906ae0ab1c46108db9686b6b83d85173c3e4f29256464b250f5`.
The `azforge.proof.v2` receipts below record the pushed commit and exact
README bytes recovered through REST and fresh Git clones on both starts.

| Signed App mode | GitHub | Azure Repos |
| --- | --- | --- |
| Pushed and recovered commit | `69a40ea073f242b6e92c6fae815a05263fc5dc66` | `81a666ae0cd14243b7d80e658ba6b1e8e90eabcc` |
| README SHA-256, both starts | `20ec0ab5c0469561a8884faf01e84b774286d6e45997bbab04257d283d7ca3a0` | `66ca1c0482c3240d650284a1cf93a745fa1bb4507fcca598368d575a091e7510` |
| Initial preview HTML SHA-256 | `d2496074c6ba1a63c11e7f57cdab4f806ba83346bb6299f14b4f37cb10012e7c` | `544254bc9f33923d1a7698e777b1ce494e5dca18801588f4a87d4b6f0fe85499` |

| Default mode | GitHub | Azure Repos |
| --- | --- | --- |
| Pushed and recovered commit | `a1f50c29e0d7a44ba6f713ea650c41913ff6ff4e` | `e0435dce36f14327f2b80e302793dc92124eb1b7` |
| README SHA-256, both starts | `b6576d0becfd22119a59f004b16995fe4c2ccc1644b5bc47afc54d43012a57fb` | `6f05fb212c243f12b9d814aaa5e524ce1c70f655112bb48d4ab067da4bd01cbb` |
| Initial preview HTML SHA-256 | `57ed3472450efc8069a4cca990a451be48f986905b4da0cf5b8fe0c7d886590b` | `05cf452bdb2a4d374d2b21725fa6fa1aafd6e362e15dad2ed67db5cf3a0c5d37` |

| Check | Evidence and limit |
| --- | --- |
| GitHub | Installation lookup, scoped `contents:write` issuance, discovered clone URL, commit and contents reads, Git and local preview passed. Signed mode rejected the default fixture label on both starts and accepted the synthetic RS256 App JWT. |
| Azure Repos | Both project-list forms, repository discovery, writer Git, commits and items reads, and local preview passed. No Entra sign-in. |
| Browser handoff | Both `push` commands passed. The admin explorer file API returned the exact heading at the reported commit. This is not a browser test. |
| Startup | On both starts, private health returned `status: ok`. Anonymous curl requests for both Smokey paths returned `401`, `application/json` and `message: Unauthorized`. This tests wire behavior, not Smokey execution or schema validation. |
| Linux and provider pack | Not run: no container engine, trusted FSTOP or Smokey CLI, staged image digests or approved network mapping. Component schema and runner topology still need operator validation. |
| Downstream | No private worker, application configuration or build service used. No approved loopback binding for GitHub CLI or Azure CLI provider commands was established; no provider login attempted. Private DNS, trusted TLS, independently blocked egress and actual downstream rendering remain unverified. |

The native proof used only loopback HTTP and offline tooling. That is not a
network-isolation attestation. Track E remains open for a consumer-owned run
on an isolated network with unchanged downstream clients and a matching
rendered commit. Keep private application inputs outside this repository.
