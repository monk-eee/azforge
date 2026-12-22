# Changelog

## 0.1.0

Azforge runs local GitHub and Azure Repos fixtures without a cloud account.

- Clone, fetch and push `main` and `preview` with ordinary Git over Smart
  HTTP. Reuse a data directory to keep changes across restarts.
- Read the commits and files you pushed through GitHub or Azure Repos APIs,
  or browse them in the read-only Azuniverse explorer.
- Test GitHub App installation permissions and Azure project grants with
  public fixtures or signed synthetic tokens from local test identities.
- Run both providers in one container. Configure separate clone URLs and
  every server option through `AZFORGE_*` environment variables.

### Try it

**Container** (Linux x86-64 or Arm64):

```sh
docker run --rm -p 127.0.0.1:10070:10070 ghcr.io/monk-eee/azforge:0.1.0
```

**Native:** [verify and extract the archive](https://github.com/monk-eee/azforge/blob/v0.1.0/README.md#native-archives)
for your platform. Run `./azforge serve` (`.\azforge.exe serve` on Windows).

With either option running, try this read-only clone in another terminal:

```sh
git -c "http.extraHeader=Authorization: Bearer azforge-reader" clone http://127.0.0.1:10070/acme/site/_git/docs azforge-demo
```

### Known limits

- Use synthetic data only. Fixture credentials are public. Never expose the port.
- The fixtures are fixed. GitHub owner `octo` has `octo/docs` and `octo/other`
  under App installation `42`. Azure organization `acme` has two projects,
  `site` and `private`, each with a `docs` repository. With write access you
  can push your own synthetic content, but you cannot add or rename repositories.
  See [configurable fixtures and local seeding](https://github.com/monk-eee/azforge/issues/6).
- Native installs require Git on `PATH`. Windows and macOS binaries are not
  code-signed. On managed Windows PCs, Microsoft Defender attack surface
  reduction rules may block `azforge.exe` with `Access is denied`. Use the
  container or build from source instead.
- Each push is limited to 8 MiB. Azforge checks a 64 MiB storage budget per
  repository before each push. This is not a hard disk quota.
- No SSH, Git LFS or TLS termination.
- No `az devops`, `az repos`, pull requests, statuses or REST repository
  writes. Use Git to change repository contents.
