# Connecting a client

[Start Azforge](../README.md#try-it), then point your service at
`http://127.0.0.1:10070`. Git and both APIs use that address. You don't
need a GitHub or Azure account.

| What your service needs | Address |
| --- | --- |
| GitHub API | `http://127.0.0.1:10070` |
| Azure DevOps organization | `http://127.0.0.1:10070/acme` |
| Startup check | `http://127.0.0.1:10070/readyz` returns an empty `200` |
| Admin health check | `http://127.0.0.1:10071/health` on the server itself |

If you set either port to `0`, use the `git` and `admin` addresses Azforge
prints when it starts. In a container, `127.0.0.1` means that container.
Don't publish the admin port.

## Try the built-in logins

These logins are public. Keep the server on your machine and use test data
only. The examples use a shell like Bash, Git and curl. The GitHub example
also uses Python 3 to read the token from the response.

### GitHub

The App `azforge-app` is installed on `octo/docs` and `octo/other` as
installation `42`. Ask for a token, then use **that token** to clone.
The App login itself can't read files.

```sh
token=$(curl -fsS -H "Authorization: Bearer azforge-app" \
  -H "Content-Type: application/json" \
  -d '{"repositories":["docs"],"permissions":{"contents":"read"}}' \
  http://127.0.0.1:10070/app/installations/42/access_tokens |
  python -c 'import json,sys; print(json.load(sys.stdin)["token"])')
git -c "http.extraHeader=Authorization: Bearer $token" clone \
  http://127.0.0.1:10070/octo/docs.git github-docs
```

For a push, request `write` instead of `read`. Pass the same header to
each Git command that contacts Azforge. The token lasts an hour by default.
Get a new one after a restart.

### Azure Repos

`azforge-reader` can read `acme/site/docs`. `azforge-writer` can also push.
Neither can open `acme/private/docs`, so you can use that repository to
check how your service handles a `403`.

```sh
git -c "http.extraHeader=Authorization: Bearer azforge-reader" clone \
  http://127.0.0.1:10070/acme/site/_git/docs azure-docs
curl -fsS -H "Authorization: Bearer azforge-reader" \
  "http://127.0.0.1:10070/acme/site/_apis/git/repositories/docs/items?path=/README.md&api-version=7.0"
```

On a fresh server, both clones have `main` and `preview`. The last command
prints `# Azforge`, the contents of `README.md` on `main`.

## Your own repositories

Save this as `azforge.toml` and run `azforge serve --config azforge.toml`.
It replaces the samples with two empty repositories:

```toml
[[github]]
owner = "fern"
installation = 17
repositories = [{ name = "guide" }]

[[azure]]
organization = "garden"
project = "web"
repositories = [{ name = "guide" }]
```

Push `main` to `/fern/guide.git` or `/garden/web/_git/guide`. They have
separate histories. A push to an unknown name gets `404`. To use another
branch, add `default_branch = "trunk"` beside `name` before the first push.

Use one `[[github]]` section and a different installation number per owner.
Look up `17` at `/repos/fern/guide/installation`, `/users/fern/installation`
or `/orgs/fern/installation`. Tokens for `17` only work under `fern`.

Use one `[[azure]]` section per organization and project. The sample reader
and writer work unless you set `sample_logins = false` in that section.
Signed logins replace both. Grant access with
`--azure-member appid:viewer:garden/web:read`. A project name alone works
only if it's unique. Older clients can use `/DefaultCollection/web/_git/guide`
with `Host: garden.visualstudio.com`.

Use letters, digits, dots, hyphens and underscores in names. Leave off
`.git`. Add more entries to `repositories` for more names.

### Start with files or history

Add one of these beside `name`. Paths are relative to the TOML file.

- `folder = "pages"` makes one commit from regular files. It skips `.git`
  but includes ignored and untracked files. Use a separate test folder.
- `bare = "guide.git"` imports branches, tags and reachable history from a
  complete SHA-1 bare repository with loose or packed refs. Omit
  `default_branch`: the source's `HEAD` sets it. Don't use a checkout,
  shallow or partial clone, or a repository that borrows objects.

Keep inputs still during import. Read-only mounts work. Azforge doesn't
follow links, run source hooks, use source settings or fetch submodules.
If import stops, fix the input and start again. Progress goes to stderr.

The [one-repository commands](../README.md#use-your-own-repositories)
use installation `42` for GitHub or the sample Azure reader and writer.

### Run the container example

Mount just the file:

```sh
docker run --rm -p 127.0.0.1:10070:10070 \
  -v "$PWD/azforge.toml:/seed/azforge.toml:ro" \
  -e AZFORGE_CONFIG=/seed/azforge.toml ghcr.io/monk-eee/azforge:0.1.0
```

For [the example with a folder](../examples/garden/azforge.toml), use
`-v "$PWD/examples/garden:/seed:ro"` instead. For FSTOP,
[put the inputs in the image](../fstop/README.md#bring-your-own-repositories).

To keep pushes, mount a separate directory writable by UID 65534 at `/data`
and add `-e AZFORGE_DATA_DIR=/data`. On restart Azforge reapplies permissions
and imports only missing repositories. You can remove the original inputs.
Removing a repository from TOML hides it without deleting its data. Add it
back with the original default branch to reopen it.

## Environment variables

If you can't change the container's start command, set the options in its
environment. A flag wins over the matching variable. For example, the
release image starts with `--bind 0.0.0.0`, so setting `AZFORGE_BIND`
alone won't change it. Run `azforge serve --help` for the full list.

| Set this | When you need to |
| --- | --- |
| `AZFORGE_PORT`, `AZFORGE_ADMIN_PORT` | Change the Git and admin ports from `10070` and `10071`. |
| `AZFORGE_BIND` | Listen on a different IPv4 address. Use `0.0.0.0` only inside an isolated container. |
| `AZFORGE_DATA_DIR` | Keep your pushes across restarts. Use a dedicated empty directory the first time. |
| `AZFORGE_CONFIG` | Path to your TOML file. A blank value stops startup. |
| `AZFORGE_PUBLIC_URL` | Return a proxy's address in clone URLs instead of the local address. |
| `AZFORGE_GITHUB_PUBLIC_URL`, `AZFORGE_AZURE_PUBLIC_URL` | Override that address separately for GitHub's `clone_url` and Azure's `remoteUrl`. |
| `AZFORGE_TOKEN_TTL_SECONDS` | Shorten the lifetime of GitHub installation tokens to test expiry. |

Use an HTTP or HTTPS address with an optional port, without a path,
credentials, query or fragment. Changing the advertised address doesn't
set up DNS or HTTPS. Route both names to Azforge and have your client trust
the proxy's test certificate. The explorer still uses the local address.

Azforge won't start if you misspell an `AZFORGE_*` name, change its case
or leave a sign-in setting blank, even if it contains only spaces.
Remove unused settings.
Blank ports and public URLs are ignored. Use `true` or `false` for switches.

## Signed App requests

If your service already signs GitHub App requests, give Azforge the public
key from a test key pair. Keep the private key in your service. For an App
with ID `12345` and public key in `app-public.pem`, start Azforge like this:

```sh
azforge serve --github-app-issuer 12345 --github-app-public-key app-public.pem
```

In a container, set `AZFORGE_GITHUB_APP_ISSUER` and
`AZFORGE_GITHUB_APP_PUBLIC_KEY` to the ID and the path inside the container.

Send your signed JWT as a Bearer token instead of `azforge-app` when looking
up the installation or asking for a token. Use the installation token for
Git and repository reads, just like before.

## Signed Azure requests

If your service gets tokens from [Azguard](https://github.com/monk-eee/azguard),
start Azguard first. Azforge needs its public signing keys before it can start.
Use a local test tenant, not a cloud tenant.

For Azguard on the same machine, set `tenant` and `client_id` in your shell
to your test tenant ID and the application's client ID. This gives that app
read access to `site`:

```sh
authority="http://127.0.0.1:10050/$tenant"
AZFORGE_AZURE_ISSUER="$authority/v2.0" \
AZFORGE_AZURE_JWKS="$authority/discovery/v2.0/keys" \
AZFORGE_AZURE_MEMBER="appid:$client_id:site:read" \
azforge serve
```

The built-in Azure logins no longer work. Send the access token as Bearer
for both Git and REST, or use Basic with an empty username and the token
as the password.

| Setting | What to supply |
| --- | --- |
| `AZFORGE_AZURE_ISSUER` | The exact `iss` in your token, including any trailing slash. |
| `AZFORGE_AZURE_JWKS` | The `jwks_uri` from your issuer's OpenID configuration. Use HTTPS between containers. |
| `AZFORGE_AZURE_MEMBER` | `claim:ID:organization/project:permission`. Match `appid`, `oid` or `sub`. Choose `read` or `contribute` (includes push). |
| `AZFORGE_AZURE_CA_FILE` | Optional PEM file if your key endpoint uses a private test CA. |
| `AZFORGE_AZURE_AUDIENCE` | Optional extra audiences if your service doesn't request the Azure DevOps resource. |

Separate multiple memberships or audiences with commas and no spaces.
Matching memberships add up. A valid token with no matching membership gets
`403`. Roles in the token don't grant access.

Azforge looks up the key server's IP address at startup. Restart Azforge
if that address changes, for example after replacing the Azguard container.

## GitHub API

The API examples below use the samples. Substitute your own names and IDs
if you supplied a configuration file.

Use the App login or signed JWT for the first three rows. Use an installation
token for everything else. GitHub accepts installation tokens as `Bearer`,
`token` or a Basic password with username `x-access-token`.

| Method and path | What you get |
| --- | --- |
| `GET /users/octo/installation` or `GET /orgs/octo/installation` | Installation `42`. Other accounts return `404`. |
| `GET /repos/octo/{repo}/installation` | The installation for `docs` or `other`. |
| `POST /app/installations/42/access_tokens` | `token`, `expires_at` and `permissions`. |
| `DELETE /installation/token` | Revokes the token you sent. |
| `GET /rate_limit` | Sample `rate`, `resources.core` and `resources.graphql` values. Usage isn't metered. |

For these `GET` requests, start with `/repos/octo/docs` or `/repos/octo/other`.

| Append | What you get |
| --- | --- |
| Nothing | Repository details and `clone_url`. |
| `/branches` | Branch names and commit IDs. |
| `/git/ref/{ref}` or `/git/refs/{prefix}` | One ref or a list of matching refs. Use `heads/main` for the main branch. |
| `/commits` | History from `sha` or the default branch. Filter by `path` to see changes to one file. |
| `/commits/{ref}` | Commit ID, message and tree ID. Encode slashes in branch names as `%2F`. |
| `/compare/{base}...{head}` | How far ahead or behind, up to 250 commits by default and the first 300 changed file names on page one. |
| `/contents` or `/contents/{path}` | Directory entries or a base64 file. Use `ref` to choose a revision. |
| `/git/trees/{sha}` | Commit tree or subtree. Add `recursive=1` to include children. |
| `/git/blobs/{sha}` | Base64 file contents. |

Follow the URL marked `rel="next"` in the `Link` header. Branches and
commits default to 30 entries per page. For a long comparison, set
`per_page` (1–100) on the first request to keep the page size the same.

## Azure Repos API

Use `GET` and include `api-version=7.0` on each request. Start with `/acme`.
Add `/site` or `/private` before `/_apis` to choose a project.

| Append | What you get |
| --- | --- |
| `/_apis/projects` | Projects you can read. Use the organization address. |
| `/_apis/git/repositories` | Repositories you can read. |
| `/_apis/git/repositories/{id-or-name}` | Repository details and `remoteUrl`. If both `docs` repositories are visible, use the ID or choose a project. |

For the next requests, start with the repository address, such as
`/acme/site/_apis/git/repositories/docs`.

| Append | What you get |
| --- | --- |
| `/refs` | Branches and tags. Filter by prefix with `filter=heads/main` or `/refs/heads/main`, not both. |
| `/commits` | History with `commitId`, `comment` and `treeId`. Filter by `itemPath`, then page with `$top` (1–1,000, default 50) and `$skip`. Each also accepts the `searchCriteria.` prefix. |
| `/items` | A file selected by `path` or `scopePath`. |
| `/trees/{sha}` | `treeEntries` with `relativePath`, `objectId` and `gitObjectType`. Use `recursive=true` for children. |
| `/blobs/{sha}` | A file selected by object ID. |

For refs and trees, use `$top` to request up to 1,000 entries. If you get an
`x-ms-continuationtoken` header, repeat the same request with its value as
`continuationToken`. If refs change between pages, `409` means you need to
start again without the token.

Items and blobs return bytes. Request `Accept: application/json`, `$format=json`
or `includeContent=true` for JSON with UTF-8 item text or base64 blob content.
For items and commits, select a `version` and `versionType` (`branch`, `tag`
or `commit`). Without a revision, you get the default branch.

## What isn't supported

Push with Git, not the REST API. There's no SSH, Git LFS, pull requests,
issues, statuses, checks or webhooks. `az devops` and `az repos` need
`OPTIONS` discovery and get `405`. Use the Azure REST calls above instead.
Unsupported commit filters such as `since` get `400`.

## Reference

| If you're checking | Details |
| --- | --- |
| GitHub token scope | Send `repositories` or `repository_ids` (`101` for `docs`, `102` for `other`). Omit both to include both repositories. Empty body, `null` or `{}` requests read access. Empty lists, null fields and mixed selectors are invalid. Token lifetime: 1–3,600 seconds. |
| App key | One 2,048–8,192-bit RSA public key in SPKI PEM format (`PUBLIC KEY`), up to 8 KiB. Restart to change keys. |
| App JWT | RS256. `iss` must match the client ID or decimal App ID. Use integer Unix seconds. `iat` and optional `nbf` can't be in the future. `exp` must be in the next 10 minutes and at most 660 seconds after `iat`. |
| Azure access token | RS256, unexpired `exp`, no future `nbf`. `aud` must include `499b84ac-1321-427f-aa17-267ca6975798` or a configured audience. |
| Azure signing keys | Loopback HTTP or private HTTPS. No credentials, query, fragment, proxy or redirects. The optional CA file (64 KiB max) replaces system trust for this request only. Fetch limit: 3 seconds and 1 MiB. |
| Key rotation | Use a new `kid`. Unknown IDs trigger a refresh at most once every 5 seconds. After 5 minutes the keys expire. If refresh fails, Azure requests get `503` until keys are available. |
| Older Azure clients | Also accepts `1.0-preview.1`, `2.0-preview`, `4.1`, `6.0` and `7.1`. Use `/defaultcollection` instead of `/acme` with the local `Host: acme.visualstudio.com` header. Extra slashes work for REST, not Git. |
| Azure query names | `scopepath` also works. Both revision fields accept `versionDescriptor.` or `searchCriteria.itemVersion.` prefixes. |
| Git transfers | A client that stops sending or receiving for five minutes can time out. There's no total transfer deadline. Use a filesystem quota to limit disk use. |
| Errors | Look for `message` and GitHub `status` or Azure `typeKey`. |
