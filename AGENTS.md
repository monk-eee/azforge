# Working on Azforge

Read [the client contract](docs/clients.md), [explorer contract](docs/explorer.md)
and [security boundary](SECURITY.md) before changing the server.

- Share Git storage, not provider policy. Authorize at each REST and Git use.
  Keep discovery optional and admin reads on loopback.
- Use fixed Git operations and managed repository IDs, never shell commands,
  URL-derived filesystem paths, fixture hooks or upstream requests. Bound
  work, input, output and subprocess lifetimes.
- Use the pinned Rust toolchain, safe Rust and public crates.io dependencies.
  Preserve structured errors and keep blocking work off the async executor.
- Use only synthetic fixtures. Don't record keys, authorization headers,
  private content or host-specific configuration in logs or artifacts.
- Test observable behavior with real Git and the server binary. Follow
  [the contribution guide](CONTRIBUTING.md), update affected contracts and
  report what was actually validated. Keep publication separate from previews.
