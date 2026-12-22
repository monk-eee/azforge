# Synthetic client contract

Run `azforge serve --port 0 --admin-port 0 --data-dir DIR` (defaults
10070/10071; omit DIR flag for disposable state). First stdout line is JSON:
`{"git":"http://127.0.0.1:1234","admin":"http://127.0.0.1:5678"}`.
Admin `GET /health` returns 200 when ready. A container startup probe may
use data `GET /readyz` without credentials (200, empty body); this does
not expose admin health details or grant repository access. For isolated containers only,
`--bind 0.0.0.0` exposes the data listener; admin stays loopback.
Terminate TLS at an isolated trusted proxy; retain client certificate checks.
Set `--public-url https://git.example.invalid:8443` to advertise its HTTP(S)
origin in GitHub `clone_url` and Azure `remoteUrl` (no credentials, path,
query or fragment). Startup, discovery and explorer URLs remain loopback.
Publish container ports only on loopback (`-p 127.0.0.1:10070:10070`):
the synthetic credentials are public. Never expose the port.

All credentials below are synthetic fixture labels, not upstream tokens.
Use `Authorization: Bearer azforge-app` for `GET /repos/octo/docs/installation`
and `POST /app/installations/42/access_tokens` with JSON
`{"repositories":["docs"],"permissions":{"contents":"write"}}`.
Alternatively select `repository_ids:[101]` or `["101"]`. Default read;
`octo/other` (102) is also installed. Empty and `null` request bodies
behave like `{}`; explicit null fields are invalid. Use the returned
token as Bearer, `Authorization: token <grant>` or Basic password
(username `x-access-token`) for `/octo/docs.git` (or `/octo/docs`) and
`GET /repos/octo/docs/contents/README.md?ref=main`.
`GET /repos/octo/docs/commits/main` returns `sha`. Other supported reads:
repository metadata, `/branches` and `/git/trees/{sha}`. Both commits
and trees accept encoded refs such as `feature%2Fx`. Omit both selectors
to request all installed repositories. Empty or mixed selectors, unknown
repositories and unsupported permissions fail. Installation grants expire
after `--token-ttl-seconds` (1–3600, default 3600), on restart, or on
`DELETE /installation/token` authenticated with that grant. The fixture
App bearer is not an installation grant and cannot clone or push.

Azure service principal `azforge-writer` (Bearer or Basic password) can
push and read `/acme/site/_git/docs`; `azforge-reader` can only read.
Neither can access `/acme/private/_git/docs`. Enumerate `/acme/_apis/projects`
or `/defaultcollection/_apis/projects` and `/acme/site/_apis/git/repositories`
with `?api-version=7.0`. All repositories start with `main` and `preview`,
`README.md` containing `# Azforge\n` on main, and `docs/index.md`.
Use only synthetic content. Never send credentials to external hosts.

Azure repository reads under `/acme/site/_apis/git/repositories/docs`
include `/refs`, `/commits` (`value[0].commitId`) and
`/items?path=/README.md&includeContent=true&api-version=7.0` (`content`).
Supply `api-version=7.0` or `7.1` on Azure REST requests.
Filter refs by prefix with `/refs?filter=heads/main&api-version=7.0`.
Unsupported refs query parameters return 400.
The fixed seed commits are `9fd04c603a4d6f81c92e3b2f4f1e0ab476f9bb89`
on `main` and `9845e2e061c0cf571858384c03b6b1f8ff8f403e` on `preview`.

## Signed App requests

For a client that already signs GitHub App JWTs, give Azforge only the
**public** half of a local synthetic test key pair:

```sh
azforge serve --port 0 --admin-port 0 --github-app-public-key synthetic-public.pem --github-app-issuer 12345
```

Supply both flags or neither. Use one 2048–8192-bit RSA SubjectPublicKeyInfo
PEM (`PUBLIC KEY`, at most 8 KiB). Azforge reads it once at startup, never
fetches keys and does not accept private keys. Restart to change keys.
Never point a real App at Azforge or share signing material in logs or Git.

In this mode the installation lookup and issuance requests require
`Authorization: Bearer <JWT>` instead of `azforge-app`. Azforge uses
`ring` to verify RS256 against the configured key. `iss` must exactly match
the configured client ID or decimal App ID (string or integer). `iat` and
`exp` are required integer Unix seconds. `iat` and optional `nbf` cannot
be in the future; `exp` must be strictly after now and no more than ten
minutes ahead. Maximum `exp - iat` is 660 seconds to allow a one-minute
backdate. No label fallback, alternate algorithm, or Basic App login.
Use the resulting installation token, not the JWT, for repository reads
and Git. Repository scope and Azure authentication are unchanged.

`cargo test --locked --test native signed_app_lookup_issue_read_and_fail_closed`
exercises the flow without writing private signing keys to disk.
