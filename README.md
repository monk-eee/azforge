# Azforge

Azforge is a planned local emulator for GitHub and Azure Repos. The first
test is a Git round trip: clone a seeded repository, push a change, then read
the same commit through the provider API and a second clone.

This repository currently contains the Rust project scaffold. There is no
server or published release yet.

```sh
cargo run --locked -- --version
```

Azforge will run independently of the [Azuniverse](https://github.com/monk-eee/azuniverse)
host. Development and tests use synthetic repositories and local identities.
Don't supply real GitHub or Azure DevOps credentials.

This is an independent project, not affiliated with GitHub or Microsoft.
