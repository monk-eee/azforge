# Contributing to Azforge

Start a focused branch from `main`. Use Conventional Commits and
`git commit -s` to certify the [Developer Certificate of Origin](https://developercertificate.org/).
Contributions are dual licensed under MIT or Apache-2.0. Keep the public
crates.io lockfile committed. Follow the [code of conduct](CODE_OF_CONDUCT.md)
and [security policy](SECURITY.md).

## Validation

Install the pinned toolchain through rustup, Git, OpenSSL and cargo-deny.
Use only synthetic data. The tests launch the real server on ephemeral
loopback ports and generate an ephemeral RSA key in memory.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo deny --all-features --locked check
```

Add a regression for a fix and update the affected contract and changelog.
Give exact commands, outcomes and remaining gaps in the pull request.
CI runs Rust checks on Linux and Windows and dependency policy on Linux.
A newer push to a PR cancels that PR's older checks only.

Macs are scarce, so pull requests skip the Mac checks. They run on `main` after
every merge, and a release needs them to pass on its exact commit. If they fail,
hang or never get a Mac on `main`, an issue opens automatically. Cancelling a run
by hand doesn't open one. Run them before merging if you change:

- how files or folders are read, written, renamed, locked or deleted
- paths, links or temporary folders
- HTTPS, certificates or keys
- starting or stopping processes, including Git
- signals, sockets, pipes or shutdown

To do that, add the `mac` label to the pull request before your next push. The
label keeps the Mac checks on until you remove it. To test a branch without
pushing, run `gh workflow run ci.yml --ref your-branch` and link the run in the
pull request.

Release runs the full suite on Apple silicon before packaging its archive.
Only the release workflow (including previews) repeats the native suite
with Git 2.34.1 on Linux and Git for Windows 2.48.1. It reuses the test
binaries from the regular checks.
Linux and Windows archives and the image smoke tests can finish while a Mac
is queued. A preview still needs all checks, six archives and both image tests to pass.

## Replaying documented commands

A `console` block whose line before the fence is `<!-- replay -->` is checked against the build. CI replays every marked block after the Rust tests on each system it checks, using Azuniverse's shared [`replay-docs.py`](https://github.com/monk-eee/azuniverse/blob/242d415a8dc68de64cd3573f4098f30339ea68f6/scripts/replay-docs.py) pinned to a commit ([Azuniverse ADR-0032](https://github.com/monk-eee/azuniverse/blob/242d415a8dc68de64cd3573f4098f30339ea68f6/docs/adr.d/0032-replay-documented-commands-in-every-product.md)). A line starting `$ ` is a command and the lines after it are its output; `[..]` matches any text within a line, a line of `...` any number of lines, and `[version]` the crate version. Only `azforge` and loopback `curl` run, without a shell, with `AZFORGE_*` settings removed from the environment. A background `serve` is compared on its stdout only, and is ready once its JSON line has announced both ports that [replay.toml](replay.toml) maps. When a block fails, correct the page, not the product. To replay locally from the repository root, with Git on `PATH`:

```sh
uv run https://raw.githubusercontent.com/monk-eee/azuniverse/242d415a8dc68de64cd3573f4098f30339ea68f6/scripts/replay-docs.py --repo-root .
```

To skip the build, pass `--binary target/debug/azforge`; otherwise the script runs `cargo build --locked`. Don't copy the script into this repository; move the pin in this section and in [ci.yml](.github/workflows/ci.yml) to take a fix.

## Releasing

1. Set the version in `Cargo.toml` and write its section in `CHANGELOG.md`. The
   text under `## X.Y.Z` becomes the GitHub release page, so write it for someone
   who has never seen Azforge. Leave the docs naming the current release: they
   may only name a published one.
2. Run the **Release** workflow by hand on the commit you want to release. This
   preview runs all checks, builds every download, starts the container on x86-64
   and Arm64, and clones a repository from it. Nothing is published. Check the files
   it produces: they are the ones that get released. If a job fails, choose
   **Re-run failed jobs**. After **Re-run all jobs** it's unclear which files were
   tested, so a tag refuses them. A `RELEASE BLOCKER` anywhere in `CHANGELOG.md`
   warns on a preview and stops a tagged release.
3. Check that the notes link to the performance guide instead of the release
   blocker, and that the guide uses results from merged main. Push a `vX.Y.Z`
   tag on exactly the previewed commit. It publishes the preview's files in a few
   minutes and needs no Mac. It stops if that commit has no passed preview, if the
   preview's files have expired (after 90 days) or if the version is already
   released. If a job fails, fix the cause and choose **Re-run failed jobs**.
   `latest` never moves back to an older version. The release page links to the
   preview, because the signed provenance names the tag's run, which only fetched
   the files.
4. After the tag's **Release** run succeeds, publish the crate to crates.io from the tag:
   `gh workflow run publish-crates.yml --ref vX.Y.Z -f dry_run=false`. By default it signs
   in with crates.io Trusted Publishing (repository `monk-eee/azforge`, workflow
   `publish-crates.yml`, environment `release`), so no token is stored. 0.1.7, the first
   version on crates.io, was published with a bootstrap token; the Trusted Publisher has
   been registered since, so later versions need no token. It refuses a ref
   that isn't a `v*` tag matching `Cargo.toml` on `main` or a `release/*` branch, and a
   tag without a successful Release run. Use `-f auth_mode=bootstrap_token` only to create
   a crate that isn't on crates.io yet: put a short-lived `CARGO_REGISTRY_TOKEN` in the
   `release` environment, then remove it and revoke the token. Without `-f dry_run=false`
   the workflow runs the checks and `cargo publish --dry-run` from any branch.
5. From a clean directory, follow the [README](README.md) as a new user would,
   using the published downloads, image and crate.
6. Open a pull request that moves the docs to the new release. `cargo test --test docs`
   compares every image tag, release link and the `fstop/pack.yaml` version with the
   newest `vX.Y.Z` tag before the checked commit, not with `Cargo.toml`, so it fails on
   `main` from the moment the tag is pushed until this pull request merges. It reads the
   tags from Git: CI checks out with `fetch-depth: 0`. A line that names an older release
   on purpose, such as dated test evidence, ends with `<!-- keep-version X.Y.Z: why -->`;
   the test fails if the reason is missing or once the line stops naming that version.

`azforge.exe` carries a Windows version resource, which code signing and Windows security
tools read. The [build script](build.rs) embeds it for Windows targets only, using
[`winresource`](https://crates.io/crates/winresource) and the resource compiler of the
Windows SDK. It takes the file and product versions from the crate version and the company
and copyright from `LICENSE-MIT`, so they can't drift. The
[`version_resource` test](tests/native/version_resource.rs) reads them back from the built
executable in the Windows leg of CI. To check a downloaded executable, run
`(Get-Item azforge.exe).VersionInfo | Format-List` in PowerShell.

Linux builds must run on glibc 2.35, and the workflow fails if they don't. Homebrew
installs Azforge from the family tap (`brew install monk-eee/tap/azforge`), which is
updated after each release.
