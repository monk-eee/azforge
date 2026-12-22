# Changelog

## 0.1.0

Azforge lets you test a build that uses GitHub or Azure Repos without a
cloud account. Start with the samples or bring your own test repositories.
Import a folder as one commit, keep the history of a local bare Git
repository, or describe several repositories in one TOML file.

### What you can do

- Clone, fetch and push over HTTP or HTTPS with ordinary Git. Read the
  same branches, commits, changed files and file contents through the APIs.
- Use built-in logins or check signed GitHub App requests and Azure tokens
  from a local issuer. Try a read-only grant, revoke a token or let it expire.
- Keep pushes and unexpired installation grants across restarts with
  `--data-dir`. Azforge rechecks grants against your current configuration.
- Supply a certificate and key or generate a certificate for several host
  names on one listener. You can trust the generated certificate directly.
- Browse repositories and diffs with the optional Azuniverse explorer.

### Performance

**RELEASE BLOCKER: Run Benchmark on merged main, update docs/performance.md
with that run and the comparison with plain Git, then replace this paragraph
with a link to the guide before tagging v0.1.0.**

### Before you start

Keep the port on loopback. The built-in logins are public. Use synthetic
data only. Omitting `permissions` when requesting a GitHub token gives
the full installation grant, including write access on the samples.

Use Git for writes. There's no SSH, Git LFS, pull requests, issues, checks,
statuses or webhooks. Azure DevOps discovery covers selected Git reads,
not general Azure CLI commands. A full documentation service hasn't been
proven against Azforge yet.

The [quick start](https://github.com/monk-eee/azforge/blob/v0.1.0/README.md)
shows how to clone, push and read a file back. Choose the Linux container
or a native download for Linux, macOS or Windows. Native builds need Git.
Linux needs glibc 2.35 or newer. The macOS and Windows binaries aren't
code-signed; a managed device may block them.
