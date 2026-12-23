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
is queued. Publishing still requires all checks, six archives and both image tests.

## Releasing

1. Set the version in `Cargo.toml` and write its section in `CHANGELOG.md`. The
   text under `## X.Y.Z` becomes the GitHub release page, so write it for someone
   who has never seen Azforge.
2. Run the **Release** workflow by hand. It builds every download, starts the
   container on x86-64 and Arm64, and clones a repository from it. Nothing is
   published. Check the files it produces. A `RELEASE BLOCKER` anywhere
   in `CHANGELOG.md` warns on a manual preview and stops a tagged release.
3. Check that the notes link to the performance guide instead of the release
   blocker, and that the guide uses results from merged main. Push a `vX.Y.Z`
   tag on the previewed commit to publish.
   If a job fails, choose **Re-run failed jobs**. **Re-run all jobs** makes new
   files, so it stops if the version is already released. `latest` never moves
   back to an older version.
4. From a clean directory, follow the [README](README.md) as a new user would,
   using the published downloads and image.

Linux builds must run on glibc 2.35, and the workflow fails if they don't. Azforge
isn't on crates.io or Homebrew yet.
