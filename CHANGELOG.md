# Changelog

## 0.1.0

Azforge lets you test a build that uses GitHub or Azure Repos without a
cloud account. Start with the samples or bring your own test repositories.
Import a folder as one commit, keep the history of a local bare Git
repository, or describe several repositories in one TOML file.

### What you can do

- Clone, fetch and push over HTTP or HTTPS with ordinary Git. Read the
  same branches, commits, changed files and file contents through the APIs.
- Get all matching GitHub refs or a complete Azure Repos item or tree
  listing. Follow the next page for commit histories and branch lists.
  If Git keeps replacing refs during a lookup, Azforge tries up to four
  times, then returns `503` rather than an older commit. Retry the read.
- Keep executable scripts runnable when you import a folder on Unix.
  Windows folder imports treat files as non-executable. Use a bare Git
  repository to preserve file modes on either platform.
- Find a bad TOML setting by file, line and column. If one import fails,
  fix it and restart with the same data directory. Azforge keeps completed
  imports and no longer needs their original sources.
- Use built-in logins or check signed GitHub App requests and Azure tokens
  from a local issuer. Try a read-only grant, revoke a token or let it expire.
- Keep pushes and unexpired installation grants across restarts with
  `--data-dir`. Azforge rechecks grants against your current configuration.
  GitHub reads continue while grants are saved. If a grant file is damaged,
  startup tells you which file to recover.
- Supply a certificate and key or generate a certificate for several host
  names on one listener. You can trust the generated certificate directly.
- Browse repositories and diffs with the optional Azuniverse explorer.

### Performance

On Linux, Git can use all CPU cores available to Azforge for work such
as packing objects during a clone. When you import several bare repositories
at once, they share those cores so Git needs less memory than if each import
started a thread per core.

**RELEASE BLOCKER: Confirm the file-history change in #27 is on main
before keeping the next paragraph.**

GitHub file history returns an exact `last` page even with `per_page=1`.
Azforge indexes changed paths in the background after imports and pushes.
The first request for a file in a large repository can take longer while
the index is being built.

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
shows how to clone, push and read a file back. The Linux container includes
Git. The minimum server versions are Git 2.34.1 on Linux (glibc 2.35 or
newer), Git 2.39.5 on macOS and Git for Windows 2.48.1. Azforge won't start
with an older Git for Windows. Use a local NTFS drive for the Windows data
directory. Git for Windows 2.56.1 refused to open repositories on a network
drive that worked with 2.48.1.
The macOS and Windows binaries aren't code-signed; a managed device may
block them.
