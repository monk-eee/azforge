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
CI runs Rust checks on Linux, macOS and Windows and dependency policy on Linux.

## Release preparation

Keep the version in `Cargo.toml` and the matching `## X.Y.Z` heading in
`CHANGELOG.md` in sync. Once the container packaging is on the same revision,
run the **Release** workflow manually for a non-publishing preview. Inspect
the six native archives, SPDX inventory, `SHA256SUMS` and both Linux builds.
Only a matching `vX.Y.Z` tag push publishes the GHCR image and GitHub release
with provenance. Never tag as part of validation. Crates.io and a Homebrew
tap are separate follow-ups, not part of 0.1.0.
