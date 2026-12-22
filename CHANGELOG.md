# Changelog

## 0.1.0

Azforge's first release candidate runs local GitHub and Azure Repos
fixtures over Git Smart HTTP. Use it with synthetic data only.

- Clone, fetch and push two seeded branches, then read the same commits,
  trees and files through provider APIs and a loopback explorer. Supply
  a dedicated data directory to preserve changes across restarts.
- Request scoped GitHub installation tokens with a fixture identity or
  signed RS256 App JWT. Azure service principals have separate project
  membership and repository permissions.
- Run standalone or register with Azuniverse, including after a host restart.

Native installations require Git on `PATH`. There is no upstream proxy,
hosted-provider parity guarantee, SSH, LFS or built-in TLS termination.
