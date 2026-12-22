# Changelog

## 0.1.0

- Start with a folder snapshot or import the history of a local bare
  repository. Folder imports preserve the owner's execute bit on Unix.
  Later runs keep your pushes without needing the original source.

- Use `--config` to choose GitHub owners, installations and repositories
  or Azure organizations, projects and repositories.

- Unknown Git destinations return `404`. A push never creates a repository.

- On Windows, Azforge needs Git for Windows 2.48.1 or newer and won't start
  with an older one. Branch reads no longer go back to an older commit while
  Git packs refs.

Azforge's first release candidate runs local GitHub and Azure Repos
fixtures over Git Smart HTTP. Use it with synthetic data only.

- Clone, fetch and push two seeded branches, then read the same commits,
  trees and files through provider APIs and a loopback explorer. Supply
  a dedicated data directory to preserve changes across restarts.
- Request scoped GitHub installation tokens with a fixture identity or
  signed RS256 App JWT. Azure service principals have separate project
  membership and repository permissions.
- Keep GitHub reads available during grant-file replacement and name
  damaged grant files with recovery instructions at startup.
- Run standalone or register with Azuniverse, including after a host restart.
- Accept compressed Git negotiations and stream clone and fetch responses
  across multiple pushes. Single-member gzip requests are limited to 8 MiB
  before and after decoding. Large negotiations can use flush-only probes.
- Keep slow transfers moving while timing out idle ones. Cancel Git helpers
  with their parent, retry failed accepts and reclaim idle header slots.
- Support GitHub installation `token` authorization, encoded refs, Azure
  refs prefix filters and `--public-url` for clients behind a TLS proxy.
- Keep readiness independent of the work queue, bound stalled requests
  and shutdown, and accept only loopback Host names on the admin listener.
- Validate synthetic Azure access tokens against an opt-in local JWKS
  with private CA support, rotation and explicit project grants.
- Configure every `serve` option through `AZFORGE_*` variables. Advertise
  distinct GitHub and Azure clone origins without changing local discovery.
- Read legacy Azure collections, refs, items, trees and blobs. GitHub
  supports account installation lookup, rate-limit metadata, refs,
  directories, blobs, commit lists and comparisons. Errors use provider
  JSON shapes. Azure CLI location discovery and REST writes remain unsupported.

Native installations require Git on `PATH`. There is no upstream proxy,
hosted-provider parity guarantee, SSH, LFS or built-in TLS termination.
