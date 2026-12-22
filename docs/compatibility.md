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

The [Dockerfile](../Dockerfile) pins its Rust and Debian multi-platform
indexes. The default `source` target compiles locked crates and keeps the
binary's loopback defaults. The release `prebuilt` target copies
`dist/linux/${TARGETARCH}/azforge` into Debian trixie (glibc 2.41) and
starts `serve --bind 0.0.0.0` **inside the container**. Admin always stays
on loopback. Use private networking only. Never publish admin or use host
networking. If a host client needs data access, publish **only**
`-p 127.0.0.1:10070:10070` on an unused port with the prebuilt image.

```sh
docker build --target source -t azforge-proof-source:0.1.0 .
python3 scripts/image-smoke.py azforge-proof-source:0.1.0 --platform linux/amd64
```

The [release smoke](../scripts/image-smoke.py) accepts a locally loaded
image, `--engine docker` or `--engine podman`, `--platform linux/amd64`
or `linux/arm64`, and `--version 0.1.0`. With Podman, build with
`--format docker` to retain the health check. The smoke requires the exact
version, `healthy`, non-root execution, a read-only root filesystem, a
successful `/readyz`, and the expected Git commit and heading with
`--network none`. It pushes 42 distinct synthetic branch tips and checks
the last tip in a fresh clone. It removes only its unique test containers.

## Transport regression checks

```sh
uv run --offline --no-project python scripts/proof.py transport --binary target/debug/azforge
```

Use this command only with a disposable local build. On both providers it
tests a fetch with 60 unpushed local commits after a remote change, a fresh
clone after pushing 42 distinct branch tips, and a single-branch clone with
12 MiB of incompressible files accumulated in **two 6 MiB pushes**. A single
upload larger than the 8 MiB request limit is not supported. It also checks
`Authorization: token` with a synthetic GitHub installation grant.

### Signed Azure and one stock image

[issuer-proof.py](../scripts/issuer-proof.py) uses the published Azguard
0.2.0 image, not a test signer. Before going offline, pull
`ghcr.io/monk-eee/azguard@sha256:1386df55cc521d7f61dc51cf80f2010c83031c32da76ade51e88726ae083f6b2`
and prepare a trusted Linux amd64 client image with Python 3, Git, curl,
OpenSSL 3, gh and coreutils. Use Podman with internal-network DNS. From the
integrated checkout, set `CLIENT` to that local image, `IMAGE` to the
unmodified `prebuilt` image and `DERIVED` to the [consumer image](../fstop/README.md#consumer-owned-signed-mode-image).
Run the desired mode:

```sh
uv run --offline --no-project scripts/issuer-proof.py --binary target/release/azforge --client-image "$CLIENT"
uv run --offline --no-project scripts/issuer-proof.py --image "$IMAGE" --client-image "$CLIENT"
uv run --offline --no-project scripts/issuer-proof.py --derived-image "$DERIVED" --client-image "$CLIENT"
```

All modes seed a disposable issuer with random synthetic client secrets.
The client calls `/{tenant}/oauth2/v2.0/token` with `client_credentials`
and the Azure DevOps resource's `.default` scope. It requests
`/defaultcollection/_apis//projects` on `acme.visualstudio.com` without
normalizing the path. Git receives an empty Basic username and the issued
token. The writer pushes, then a fresh reader clone and REST items must
match its commit and bytes. Missing credentials, fixture labels and a wrong
audience must return 401. A nonmember, private REST and Git reads, and
a reader push must return 403.

`--binary` starts a Linux executable with explicit flags. `--image` leaves
the image's entrypoint and command intact. It first starts a separate
negative case with only `AZFORGE_AZURE_ISSUER`, requiring exit 2. The
positive case runs **one** Azforge instance with these environment inputs:

| Variable | Synthetic value |
| --- | --- |
| `AZFORGE_GITHUB_PUBLIC_URL` | `https://github.com` |
| `AZFORGE_AZURE_PUBLIC_URL` | `https://dev.azure.com` |
| `AZFORGE_AZURE_ISSUER` | `http://127.0.0.1:10050/{tenant}/v2.0` |
| `AZFORGE_AZURE_JWKS` | `http://127.0.0.1:10050/{tenant}/discovery/v2.0/keys` |
| `AZFORGE_AZURE_MEMBER` | `appid:{writer}:site:contribute,oid:{reader}:site:read` |

The proof supplies the tenant and per-run IDs. The containers share a
disposable network namespace for loopback-only JWKS. No ports are published.
All four provider hosts resolve privately to the TLS fixture. The client
requires curl to reject the untrusted certificate before loading the
ephemeral CA for curl, Git and gh. Both clone URLs come from discovery;
there are no URL rewrites. GitHub uses a fixture App and an installation
grant. This is not interactive Entra sign-in or an FSTOP-managed launch.

`--derived-image` uses HTTPS for the issuer, a read-only public CA volume
and the image's own settings. No runtime flags or environment overrides
are supplied to Azforge. This mode tests the [late issuer cases](../fstop/README.md#startup-order)
before starting the real issuer, checking its JWKS, restarting Azforge
and exercising the same two-provider TLS and Git flow.

### Earlier two-instance DNS and TLS fixture

Run the following topology only inside a disposable `--internal` network
with no external route. Do not change host DNS, host trust or client
verification settings.

1. Start two prebuilt instances with `serve --bind 0.0.0.0 --public-url URL`.
   Use private aliases `azforge-proof-github` and `azforge-proof-azure`,
   with URLs `https://github.com` and `https://dev.azure.com` respectively.
   Each instance advertises one public origin; the API and Git listeners
   still share its own repository store.
2. In a container with Python 3 and OpenSSL 3, run
   [tls-fixture.py](../scripts/tls-fixture.py) with writable memory at
   `/proof`. Assign network aliases `api.github.com`, `github.com` and
   `dev.azure.com` to that container only. The fixture creates a one-day CA,
   routes only to the two private backends and removes the signing keys
   after loading them. It is for small synthetic requests, not a general proxy.
3. Copy only `/proof/ca.pem` into the same path in a fresh client container
   with Git, curl, gh and Python. Place `proof.py` beside
   [container-client.py](../scripts/container-client.py) and run
   `python3 container-client.py tls`. It first requires external TCP to
   `1.1.1.1:443` to fail with `ENETUNREACH` and curl to reject the untrusted
   server. Only then does it configure process-local CA paths. Git uses the
   exact clone URLs returned by provider discovery, not URL substitutions.
4. For offline persistence, use `container-client.py local` instead in a
   container sharing the `--network none` service's network namespace.
   Mount a fresh volume writable by UID 65534 at `/data` and pass
   `serve --data-dir /data`. Restart the service and repeat with a new
   observer sharing its new namespace. Retain only `github.commit` and
   `azure.commit` in the observer's `/proof` between runs. Dispose of all
   proof containers, the volume and network after verification.

## Observed matrix — 2026-12-22

### Linux amd64 rerun at `30abd73`

Source `30abd738b6669984a3b7b7ea362f1afd243011b1`, Podman, Git 2.39.5,
curl 7.88.1, gh 2.23.0 and published Azguard 0.2.0. The Linux debug
executable used by the transport checks and the one inside `prebuilt`
both had SHA-256 `700a31333b70b0a96561fa6fb73496ca4eff1f060f967de27e64a418bf78ef8c`.
These are local image results, not evidence for a published binary or arm64.

| Check | Result |
| --- | --- |
| `proof.py transport` | All seven passed: GitHub installation `token` reads and, for both providers, fetch with 60 local commits, 42-branch clone and cumulative 12 MiB clone. |
| `image-smoke.py` | Version 0.1.0, non-root, healthy on a read-only root with `--network none`; real Git clone, 42-branch push and fresh clone passed. |
| `issuer-proof.py --image` | Issuer-only configuration exited 2. With complete settings, fresh Git clones and REST recovered Azure `2b48663ffd7835cfee5bdc4ec031db6603d7a601` and GitHub `f90c7730b0805936c536045d8cdc48be9802bb2b`. |
| `issuer-proof.py --derived-image` | Missing CA and unavailable issuer each exited 1. After issuer readiness and explicit restart, Git and REST recovered Azure `4a0bf45f3bf5f744217f1a397fd999c1b5f30b29` and GitHub `a037a9a9052531b408242cfacb3baa682d1f714e`. |
| Both issuer modes | Private DNS, rejection of the untrusted CA, trusted TLS, `gh api`, four project API versions, empty-username Basic Git and seven denials passed in each mode. |
| Azure slow link | A loopback relay paced both directions at about 1 MB/s. A 7 MiB incompressible push took 7.73 s. After five further 7 MiB pushes at normal speed, a throttled fresh clone took 46.95 s (44,081,310 response bytes). All six SHA-256 hashes and tip `cfb2a6979e5bd647bad8abe96b5979e2ecfea4fc` matched. This was a single progress check, not a throughput benchmark. |

### Earlier fixture and packaging runs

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
| Azure Repos, fixture mode | Both project-list forms, repository discovery, writer Git, commits and items reads, and local preview passed with fixture labels. |
| Azure Repos, signed mode | Linux amd64 `e5451ed`, Azguard 0.2.0, Git 2.39.5 and curl 7.88.1: project versions `1.0-preview.1`, `2.0-preview`, `4.1` and `7.0` passed. Empty-username Basic push, reader clone and REST recovered `ee0e0d193d5da67495e6182f28dab1a22d8f7362`; all seven denial checks passed. |
| Stock image, environment only | With only `AZFORGE_AZURE_ISSUER`, `e5451ed` kept running; `d57a463` exited 2. With complete settings, one Linux amd64 `prebuilt` container from `d57a463` and packaging `95aaec4` passed all seven denials, the four project versions, private DNS, curl 7.88.1 exit 60 without the CA, and trusted `gh api repos/octo/docs` (gh 2.23.0, ID 101). Git 2.39.5 push, fresh clone and REST agreed on Azure `4e45eec31283b25c36b4f83af1a50ba3c8570a93` and GitHub `fa2d0acc596f1ada8f6ccfea5d7fad99226b8e9a`. This was a local debug binary packaged without command overrides, not a released image. |
| Derived image | Same Linux base and clients, with the consumer Dockerfile's local `FROM` substituted for the unpublished digest. After the two expected startup failures, the same container recovered Azure `5cd435739dc02695dd09709196e2f1751f6395b2` and GitHub `b45aacc216fa22d66f411d197d16ba2a088785bc` via Git and REST. All seven denials passed. |
| Browser handoff | Both `push` commands passed. The admin explorer file API returned the exact heading at the reported commit. This is not a browser test. |
| Startup | On both starts, private health returned `status: ok`. Anonymous curl requests for both Smokey paths returned `401`, `application/json` and `message: Unauthorized`. This tests wire behavior, not Smokey execution or schema validation. |
| Linux packaging | Podman 6.2.1, Linux amd64, product `0800195`: the prebuilt release smoke passed as `65534:65534`. With no external network and a read-only root, fresh clones recovered GitHub `e10b676bcbf1e45dd977b6d29b373f48b860e8a2` and Azure `50d3385784bcc0aa0916be00b5d88b9928887278` plus the pushed bytes after a named-volume restart. No arm64 result claimed. |
| Smokey and FSTOP | Smokey 0.1.1 passed check, lint with warnings denied, list (three cases) and shuffled `local` run against `0800195`. FSTOP checked the exported pack, staged real local manifests and composed an isolated plan. See [handoff and validation limits](../fstop/README.md). |
| Before transport fixes | On `5b80bba`, Git 2.47.3 failed the 42-branch clone, 60-local-commit fetch and cumulative 12 MiB clone on **both** providers. The installation token scheme failed, gh 2.46.0 returned HTTP 401 and both discovered URLs were HTTP loopback behind TLS. |
| After transport fixes | All seven `transport` checks passed on Linux `0800195` with Git 2.47.3 and on the updated Windows debug build with Git 2.56.1.windows.2. Both use the default synthetic fixture. |
| DNS and TLS | Linux `0800195`, Git 2.47.3, curl 8.14.1 and gh 2.46.0: all three provider hosts resolved privately, TCP to `1.1.1.1:443` returned `ENETUNREACH`, and curl exited 60 without the fixture CA. With the CA, `gh api repos/octo/docs` returned ID 101. Native clones from unchanged HTTPS discovery URLs recovered GitHub `3800cd4a076545b084b5f452baf7e4760e175015` and Azure `4c86f340dd6f6203aaad9a24b0e3f02a4e09b07a` after push. |
| Azure CLI unsupported in 0.1.0 | Debian Azure CLI 2.74.0 with `azure-devops` 1.0.11 reached the trusted private TLS endpoint. `az devops project list` and `az repos list --project site` with `--organization https://dev.azure.com/acme --detect false` both exited 1. The CLI uses `OPTIONS` for API-location discovery, which returns HTTP 405. Successful Git and REST reads do not establish CLI compatibility. |
| Downstream | No private application, worker or build service ran. A synthetic checkout and local preview are not downstream production authentication or build evidence. |
