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
CI runs Rust checks on Linux, Intel macOS and Windows and dependency policy
on Linux. A newer push to a PR cancels that PR's older checks only.
Release runs the full suite on Apple silicon before packaging its archive.
Linux and Windows archives and the image smoke tests can finish while a Mac
is queued. Publishing still requires all checks, six archives and both image tests.

## Release preparation

Keep the version in `Cargo.toml` and the matching `## X.Y.Z` heading in
`CHANGELOG.md` in sync. Once the container packaging is on the same revision,
run the **Release** workflow manually for a non-publishing preview. Inspect
the six native archives, SPDX inventory, `SHA256SUMS` and both Linux builds.
Linux binaries link inside Ubuntu 22.04. The workflow rejects GLIBC symbols
above 2.35 and smoke-tests the extracted binaries on Debian 12 and Ubuntu
22.04 and 24.04. It loads the same candidate OCI archive on native amd64 and
arm64 runners and checks version, non-root startup, health and a real Git
clone with networking disabled.

Only a matching `vX.Y.Z` tag push publishes the tested image by version and
the GitHub release with provenance. `latest` moves to that digest only after
the release succeeds. Never tag as part of validation. Crates.io and a
Homebrew tap are separate follow-ups, not part of 0.1.0.
