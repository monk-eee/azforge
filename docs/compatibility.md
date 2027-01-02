# What's been tested

You can push a commit with Git, read it back through either API and clone
the same files after a restart. For Azure Repos, use Git or curl rather
than the Azure CLI.

## Git on the server

The container includes Git. These minimums apply to the native server,
not to clients that clone or push:

- **Linux:** Git 2.34.1 or newer. The [native suite](https://github.com/monk-eee/azforge/actions/runs/51110513056/job/157829330704)
  passed with 2.34.1, 2.39.2, 2.43.0 and 2.47.1.
- **macOS:** Git 2.39.5 or newer. On [Intel macOS 15](https://github.com/monk-eee/azforge/actions/runs/51114249803/job/157842456037)
  both Apple Git 2.39.5 (Apple Git-154) and Homebrew Git 2.55.0 passed.
- **Windows:** Azforge won't start with Git for Windows older than 2.48.1.
  Use a local NTFS drive for the data directory. On a network drive,
  Azforge started with 2.48.1 but not with 2.56.1, which refused to open
  repositories there. Other drive types aren't fully tested. During concurrent
  reads, `git repack -ad` [couldn't replace a pack](https://github.com/monk-eee/azforge/actions/runs/51110513056/job/157829331461)
  with 2.34.1, 2.39.2, 2.43.0 or 2.47.1. The [same operation passed with 2.48.1](https://github.com/monk-eee/azforge/actions/runs/51112695384/job/157836976150).

## Clients

These client versions were recorded when 0.1.0 was tested.

| Client and version | What works | What doesn't |
| --- | --- | --- |
| Git 2.39.5 and 2.47.3 on Linux, 2.56.1 on Windows | Clone, fetch and push over HTTP or HTTPS, including repositories with many branches. | No SSH or Git LFS. |
| curl 7.88.1, 8.14.1 and 8.21.0 | Find repositories and read commits and files. The Azure Repos API also accepts the older `acme.visualstudio.com` address. | You can't edit files through the API. Push with Git instead. |
| GitHub CLI 2.23.0 and 2.46.0 | `gh api` reads repository details with an installation token. | No pull requests or issues. |
| Azure CLI 2.74.0 with `azure-devops` 1.0.11 | Use the Azure Repos API directly instead. | General CLI discovery isn't supported. Git discovery only covers five read operations. |
| Azguard 0.2.0 | Azforge accepts tokens from the local issuer. A writer can push; a reader can clone but can't push. | Azforge won't start if it can't read the certificate or fetch the signing keys. |

## Direct HTTPS

An [isolated Linux container check](https://github.com/monk-eee/azforge/actions/runs/51059476330)
used one listener for `github.com`, `api.github.com`, `dev.azure.com` and
`acme.visualstudio.com`, with no proxy. Git 2.47.3 pushed and cloned both
repositories, curl 8.14.1 checked provider routes, and PyGithub 2.6.1
read GitHub metadata. All three worked after restart with the same mounted
certificate. Windows Git and curl using Schannel rejected the private CA
when revocation was unavailable and passed with [direct trust](clients.md#https).

## Run the checks yourself

You'll need Python 3.12 or later, uv, Git, curl and Pandoc. From the
checkout, set `AZFORGE` to the path of your Azforge executable. You don't
need a running server or any credentials.

```sh
uv run --offline --no-project scripts/proof.py verify --binary "$AZFORGE"
uv run --offline --no-project scripts/proof.py transport --binary "$AZFORGE"
```

`verify` pushes to both sample repositories, renders the README with Pandoc
and checks the files again after a restart. `transport` tests larger transfers
and long branch lists. Both use disposable repositories.

### Optional SDK checks

With Node 22 or later, restore the pinned packages once. No network other
than loopback is needed after restore. These checks aren't part of `cargo test`.

```sh
npm ci --prefix scripts --ignore-scripts --no-audit --no-fund
uv run --offline --no-project scripts/proof.py sdk --binary "$AZFORGE"
```

The check keeps one Octokit REST 22.0.1 client with App auth 8.3.1 alive
across the restart. It checks mixed-case repository reads, file content,
commit details, comparisons, filtered history, `last` links, automatic
pagination and cached installation access before and after revocation.
The App signing key stays in memory. The `azure-devops-node-api` 17.0.2
`GitApi` client negotiates its routes directly against the local organization
and reads commit changes, batches, diffs and items at the root and by version.

To include Octokit.NET 12.0.0, build the optional console client with the
.NET 8 SDK or later and install the .NET 8 runtime. The build restores NuGet
packages. The proof supplies a synthetic installation token through stdin.

```sh
dotnet build scripts/octokit-net --artifacts-path target/dotnet
uv run --offline --no-project scripts/proof.py sdk --binary "$AZFORGE" --octokit-net target/dotnet/bin/Reads/debug/Reads.dll
```

For signed Azure tokens and HTTPS, see the [issuer check](../scripts/issuer-proof.py)
and [how to connect Azguard](../fstop/README.md).

## What these checks don't cover

- Signing in to a real GitHub or Azure account.
- Running a production build or starting a live FSTOP environment.
