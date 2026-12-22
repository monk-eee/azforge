# Changelog

## 0.1.0

The first release. Azforge is a local stand-in for GitHub and Azure Repos, so
you can test code that clones, pushes and calls their APIs without an account or
real tokens.

- `git clone`, `fetch` and `push` work as normal. What you push shows up straight
  away in the GitHub or Azure Repos API.
- Test access properly: read-only and write tokens, expired tokens, and projects
  you aren't allowed into.
- Use the built-in logins, or have Azforge check signed GitHub App requests and
  Azure tokens from a local issuer such as Azguard.
- One container serves both. Everything can be set with environment variables.

### Try it

```sh
docker run --rm -p 127.0.0.1:10070:10070 ghcr.io/monk-eee/azforge:0.1.0
```

Then, in another terminal:

```sh
git clone -c "http.extraHeader=Authorization: Bearer azforge-writer" \
  http://127.0.0.1:10070/acme/site/_git/docs demo
```

The [README](https://github.com/monk-eee/azforge/blob/v0.1.0/README.md) picks up
from there. There are also downloads for Linux, macOS and Windows below.

### Before you use it

- The built-in logins are public. Keep the port on `127.0.0.1` and don't put real
  code or credentials in it.
- There are four fixed repositories. You can push into them, but you can't add
  your own yet ([#6](https://github.com/monk-eee/azforge/issues/6)).
- Pushes over 8 MiB are refused, and each repository holds about 64 MiB.
- No pull requests, statuses, webhooks, SSH or Git LFS. `az devops` and
  `az repos` don't work.
- The Windows and macOS builds aren't code-signed. A company-managed Windows PC
  may block `azforge.exe` with "Access is denied". Use the container there.
