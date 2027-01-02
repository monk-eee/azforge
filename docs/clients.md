# Synthetic client contract

## Your own repositories

Pass `--config azforge.toml` or set `AZFORGE_CONFIG` to the file's path.
Start with the [README example](../README.md#use-your-own-repositories).
Add one `[[github]]` section per owner and one `[[azure]]` per organization
and project. Add entries to `repositories` for more names. Use letters,
digits, dots, hyphens and underscores. Don't append `.git` to a name.
GitHub repositories can start with a dot, as in
[`.github`](https://docs.github.com/en/communities/setting-up-your-project-for-healthy-contributions/creating-a-default-community-health-file).
[Azure Repos](https://learn.microsoft.com/en-us/azure/devops/organizations/settings/naming-restrictions?view=azure-devops)
doesn't allow a leading dot. Neither provider accepts `.` or `..`.
Set `default_branch = "trunk"` beside `name` before the first push if
your branch isn't `main`.

Installation `17` can issue tokens only for the repositories under `fern`.
Use a different installation number for each owner. Look it up at
`/repos/fern/guide/installation`, `/users/fern/installation` or
`/orgs/fern/installation`. The examples below use the sample names.
Owner, organization, project and repository names are case-insensitive in
REST and Git URLs. Returned names retain their configured spelling. Refs
and file paths remain case-sensitive.

Grant access with `--azure-member appid:viewer:garden/web:read`. A project
name alone works only if it's unique. Use `/garden/web/_git/guide` or
`/DefaultCollection/web/_git/guide` with `Host: garden.visualstudio.com`.

Use the same data directory on restart. Azforge applies the current access
rules and adds missing repositories without replacing pushes. Removing a
name hides it, not its data. Add it back with the original default branch
to reopen it. Once a folder or bare repository has been imported, Azforge
doesn't check its source again. Branch and tag lookups are case-sensitive,
even when the filesystem isn't, and a different Unicode form or a trailing
dot is a different name. If Git replaces refs during a read, Azforge tries
up to four times, then returns `503` rather than an older value.

Only one Azforge can use a data directory at a time. If you kill Azforge on
Linux or macOS during a push, Git keeps the directory until it finishes. The
next start waits up to 30 seconds for it, then stops with an explanation.

On Windows, Azforge needs Git for Windows 2.48.1 or newer on its `PATH` and
won't start with an older one. Older versions can't tidy up a repository
while Azforge has it open. This applies only to the Git that Azforge runs,
not to the Git that clones and pushes. We recommend a local NTFS drive for
the data directory; other drive types aren't fully tested.
On a network drive Azforge ran with Git 2.48.1 but didn't start with 2.56.1,
which refuses to open repositories there.

If another process deletes a branch while Git lists refs for a clone or fetch,
Git can list that branch with an all-zero ID, and a client that asks for it
fails with `not our ref`. On Windows, Git can also leave a branch or tag out
of its list while another Git process packs refs, and a client would then
delete its copy. Azforge holds each list until it's complete and checks it
before sending it. If a list is wrong, Azforge asks Git once more, then returns
`503`. Try again. Branches that come and go during the check are fine, and so
are empty repositories. The list isn't a snapshot of one moment.

Azforge packs refs after a push, and lets running lists finish first. If it
can't start within three seconds, it leaves packing to the next push. If your
own Git command is packing the data directory, a list can wait up to 15 seconds
each time it reads the refs, as long as packing makes progress. A Git v2 request
for the list can be at most 1 MiB, which is about 20,000 branch names. Fetches
and pushes have no such limit.

On Windows, Azforge starts in its own job so its Git processes exit even
if you forcibly stop the server during a Git launch. A launcher can put
Azforge in another job as long as it permits nested jobs. If Windows
refuses the private job, Azforge stops before starting Git.

Changing only the capitalization of an owner, organization, project or
repository keeps the same data and IDs. Two `[[github]]` owners that
differ only in case are duplicates and prevent startup.

### Sample logins

`azforge-app`, `azforge-writer` and `azforge-reader` are public names, not
secrets. They also work on your own repositories unless you say otherwise.
Any program on this PC or its container network that can reach the port can
use them to read, and to push where the repository's permissions allow it. Set
`sample_logins` in each `[[github]]` and `[[azure]]` section:

| Setting | What happens |
| --- | --- |
| Not set | The sample logins work. Azforge says so once when it starts. |
| `true` | The sample logins work, without the message. |
| `false` | They don't work there, and GitHub tokens made with them stop working. |

With `--import`, use `--sample-logins true` or `false`, or set
`AZFORGE_SAMPLE_LOGINS`. If `false` leaves GitHub or Azure Repos with no login
at all, Azforge says so when it starts; if nobody could log in to anything, it
doesn't start. To open a provider again, add a
[GitHub App key](#signed-app-requests) or an
[Azure token issuer](#signed-azure-requests). Signed logins replace the sample
ones for that whole provider.

### Start with a folder

Add `folder = "pages"` beside `name` to make one commit from that folder.
Paths in TOML are relative to the file, not your shell. Or skip TOML:

```sh
azforge serve --import github:fern/guide --folder ./pages --data-dir ./demo
```

This creates installation `42`. Use `azure:garden/web/guide` instead for
Azure's sample reader and writer. Use a separate folder of synthetic files:
Azforge skips `.git` but includes ignored and untracked files. It reads
regular files as bytes without running filters or writing to the source.
On Unix the owner's execute bit makes the file executable in Git. Windows
has no equivalent bit, so folder imports there use `100644` for every file.
Use a bare repository to keep the original Git modes on Windows.

Parent directories can be links, but the folder itself and its contents
can't be links or special files. Keep the input still during import.
If one import fails, Azforge finishes the others without serving a partial
set. Fix the reported path and restart with the same data directory.

### Start with history

```sh
azforge serve --import github:fern/guide --bare ./guide.git --data-dir ./history
```

Or put `bare = "guide.git"` beside `name` in TOML. Leave out `folder` and
`default_branch`: the source's `HEAD` names the default branch. Use a
complete, local bare Git repository with SHA-1 objects and loose or packed
refs. Don't point this at a checkout, a `.git` folder, a shallow or partial
clone, or a repository that borrows objects from another one.

Keep the source still during import. A read-only mount works. Azforge reads
the refs and streams reachable objects into its own store, without using
your Git settings, hooks or remotes. Submodule entries stay in the tree;
GitHub contents show `submodule`, while Git trees and Azure items show
`commit` with the recorded Gitlink SHA. Azforge never fetches them.
Invalid UTF-8 in commit authors, messages and filenames is displayed
as U+FFFD (`�`). These names aren't reversible; use Git to access the
original bytes. Binary file content still needs a raw or base64 read.
Azforge logs to stderr: progress for long imports, one line when they are done,
and errors. It never waits for a program that doesn't read them. Lines that
don't fit are dropped, and the log says how many. The start-up JSON line goes to
stdout and is never dropped.
If you stop it, start again with the same arguments. After a successful
import, you can remove the source. Later pushes change only the managed copy.

### Run the container example

The [garden example](../examples/garden/azforge.toml) starts with an empty
GitHub repository and an Azure repository containing `pages/README.md`.
From the checkout, with `AZFORGE_IMAGE` set to the provider image:

```sh
docker run --rm -p 127.0.0.1:10070:10070 \
  -v "$PWD/examples/garden:/seed:ro" \
  -e AZFORGE_CONFIG=/seed/azforge.toml "$AZFORGE_IMAGE"
```

This discards pushes when the container exits. To keep them, add
`-v azforge-data:/data -e AZFORGE_DATA_DIR=/data`. If you mount a folder
instead of a named volume, UID 65534 must be able to write to it. Never use
the input mount for data.
For a fixed startup command without a mount, use the
[FSTOP image example](../fstop/README.md#bring-your-own-repositories).

## Starting the server

Run `azforge serve --port 0 --admin-port 0 --data-dir DIR` (defaults
10070/10071; omit DIR flag for disposable state). First stdout line is JSON:
`{"admin":"http://127.0.0.1:5678","git":"http://127.0.0.1:1234"}`.
Admin `GET /healthz` returns 200 when ready, without a token. Every other admin
path needs `Authorization: Bearer <token>`; see the
[admin token](explorer.md) contract. A container startup probe may
use data `GET /readyz` without credentials (200, empty body); this does
not expose admin health details or grant repository access. For isolated containers only,
`--bind 0.0.0.0` exposes the data listener; admin stays loopback.
Set `--public-url https://git.example.invalid:8443` to advertise a different HTTP(S)
origin in GitHub `clone_url` and Azure `remoteUrl` (no credentials, path,
query or fragment). Override just one provider or both with
`--github-public-url` and `--azure-public-url`. Each falls back to
`--public-url`, then the local Git endpoint. Startup, discovery and
explorer URLs remain local. Both providers still accept requests at the
listener's own address if you override just one provider. Set `--github-api-public-url` (or
`AZFORGE_GITHUB_API_PUBLIC_URL`) for a separate REST origin. It defaults
to the GitHub clone origin and is used for REST links, not `clone_url`
or `html_url`.

The data port answers to any IP address, `localhost`, names without a dot
(such as a container name) and names ending in `.internal`, `.local`,
`.localhost`, `.invalid` or `.test`. It also answers to `github.com`,
`api.github.com`, `dev.azure.com`, `<org>.visualstudio.com` for your own
organizations, and the names in your public URLs, `--tls-host` or
certificate. Add others with `--allowed-host git.example.com` (repeatable)
or `AZFORGE_ALLOWED_HOST=git.example.com,docs.example.com`. Any other name
gets `403` and that hint. `GET /readyz` answers to every name.

Browsers add an `Origin` header; Git and the SDKs don't. If there is one, it
must match the scheme, host and port of the request, be a loopback address
or `localhost`, or use a name given with `--allowed-host`. The admin port
accepts only `localhost`, `127.0.0.1` and `::1` in both headers.

Publish container ports only on loopback (`-p 127.0.0.1:10070:10070`):
the synthetic credentials are public. Never expose the port.

Like Git's own server, a Git `POST` needs the matching
`application/x-git-*-request` content type, or it gets `415`. Git sends it.
Smart HTTP accepts identity or single-member gzip (`gzip` or `x-gzip`)
requests. Multiple members or
trailing bytes return 400. A successful flush-only upload-pack probe
returns 200 with an empty body, including when Git switches to a chunked
request for a large negotiation. Git transfers stream in both directions.
A client that stops sending or receiving data for five minutes can time
out. Set a filesystem quota if you need to limit disk use.

**Force pushes take disk space for at least two weeks.** Git keeps the commits they
replace for at least two weeks, so that you can still get them back. A later
automatic clean-up then removes them. If branches are rewritten all day, plan for
at least two weeks of that data.

To free the space sooner, stop Azforge and delete the data directory if you don't
need it any more. To keep your current branches and tags, stop Azforge and run
this in its data directory. On Windows, use Git Bash:

```sh
for repo in */; do
  if [ -f "$repo/HEAD" ]; then git --git-dir="$repo" gc --prune=now; fi
done
```

For a container, stop it and do the same in its volume:

```sh
docker run --rm -v azforge-data:/data --entrypoint sh ghcr.io/monk-eee/azforge:0.1.7 -c \
  'for repo in /data/*/; do if [ -f "$repo/HEAD" ]; then git --git-dir="$repo" gc --prune=now; fi; done'
```

This deletes replaced commits for good. Never do it while Azforge is running: a
push at the same moment could lose data.

A push can be as large as you like. To refuse large ones, start with
`--max-push-size 2g` or set `AZFORGE_MAX_PUSH_SIZE=2g`. It counts what the client
sends in one push, so the repository itself can grow larger. Git shows the client
why it refused. The client still sends the whole push before it sees that, but
Azforge doesn't store the rest.

**On a server that several people share, give the container a memory limit**, for
example `docker run --memory 4g`. Azforge and Git then can't take the memory that
other programs on the machine need. If they reach it, Linux stops Git or Azforge,
so the request fails or the container stops. Git needs most of it for tidying up
and for cloning large repositories, so try your largest one before you choose a
limit.

On GitHub lists, follow the `Link` header with `rel="next"` or `rel="last"`. Branches
and commits default to 30 entries. Use `per_page` (up to 100) and `page`
to choose a page. For Azure refs, pass `x-ms-continuationtoken` back as
`continuationToken` with the same filter. `$top` accepts up to 1,000 refs.
For Azure commits, use `$skip` and `$top`.
A page of commits can hold up to 64 MiB of text. Ordinary ones are far smaller:
1,000 commits of the Linux kernel have under 2 MiB. Above the limit you get `422`
and a hint to ask for fewer. The server needs about twice that size while it
prepares a page. After several large pages it can keep more than that for a
while. Azure batches of more than 1,000 commits are sent as Git finds them and
have no such limit in total.
A folder that needs more than 256 MiB of memory to read also gets `422`. Ordinary
ones need far less. You can still clone the repository.
GitHub `/git/refs/heads` and `/git/matching-refs/{ref}` return the whole
matching set, not a page. GitHub directory contents default to 1,000 children;
use Git trees for larger directories. Check `truncated` on recursive trees.

GitHub history requests with a path or filter count every matching commit,
so the `last` link is exact. `commits?path=README.md&per_page=1` therefore
gives both a file's latest commit and, as the last page, how many commits
changed it. Azforge indexes which files each commit changed in the background
after an import and after each push. Until that finishes, the first request
for a file in a large repository is slower. Other pages share that count for the same commit SHA,
path and filters. Each repository retains up to 1,024 counts and small pages
combined, enough for a 500-file build within a 2 MiB log-text budget.
Larger pages aren't cached. Plain pages have separate workers from filtered
walks. On commit lists a TLS `close_notify`, TCP close or reset cancels the
request even before Git writes a row; another waiter can restart an unfinished
walk. Keep the write side open until the response arrives. Git transfers still support
half-close. Unread pipelined requests can delay detection of a disconnect.

## HTTPS

HTTP is the default. Enabling HTTPS replaces HTTP for both Git and REST
on the data port. The same instance can't serve both schemes at once.

```sh
azforge serve --data-dir data --tls-generate --tls-export trust.pem \
  --tls-host github.com --tls-host api.github.com \
  --tls-host dev.azure.com --tls-host acme.visualstudio.com
```

Use private DNS on an isolated network only. `localhost`, `127.0.0.1`
and `::1` are included. Admin stays on plain HTTP loopback. The advertised
addresses use HTTPS unless you override them. To supply a PEM chain and
key instead, replace the TLS flags with `--tls-cert chain.pem --tls-key key.pem`
(private key mode `0600` on Unix). Azforge warns at startup if other users can
read the key. Either path can go through a link, such as a mounted secret.
Keep keys outside all import sources.

A generated certificate can hold `--tls-host` names up to a total size of 32 KiB,
the most that Windows clients accept. That's about 800 names of 35 characters.
If you need more, use a wildcard: `--tls-host '*.example.com'` covers every name
one level below `example.com`.

Mount **only** `trust.pem` read-only in clients, e.g. set `GIT_SSL_CAINFO`
to its mounted path. The export parent must exist. An existing file with
different contents is only overwritten when you
[replace the certificate](#replace-a-generated-certificate). Without `--tls-export`, startup JSON reports `trust`
inside the data directory (`azforge-ca.pem` or `azforge-leaf.pem`).
Keep `--data-dir` to reuse trust across restarts.

On HTTPS, `github.com` and `api.github.com` serve GitHub only.
`dev.azure.com` and `<org>.visualstudio.com` serve Azure only; the
legacy name must match the organization. Distinct advertised hosts follow
their provider. A shared origin can serve both by path. DNS names in TLS
and HTTP `Host` must agree. These checks do not replace authentication.

If revocation checks require a reachable CRL or OCSP service for a local CA,
add `--tls-self-signed` and trust the server certificate directly instead.
Windows Git and curl with Schannel rejected the local CA but accepted
the directly trusted certificate with revocation checks still enabled.
Keep verification enabled. Changing this certificate's names needs a
[new certificate](#replace-a-generated-certificate).

The private `local-ca.pem` or `local-leaf.pem` bundle lives in the
data directory, never in the separate export directory. Only you can open it,
see [Other users of the same computer](#other-users-of-the-same-computer). Never
mount it in clients. CA mode reuses its CA but issues a new server certificate on
startup for the requested names, valid for at most 30 days. Direct trust
reuses the same leaf. Both persisted identities last 3,650 days and an
expired or invalid bundle stops startup. Nothing is renewed automatically.

### Replace a generated certificate

You need a new certificate when it has expired, or when you use
`--tls-self-signed` and want to add a name. Stop Azforge and start it once with
`--tls-replace` and your usual options:

```sh
azforge serve --data-dir data --tls-generate --tls-self-signed \
  --tls-export trust.pem --tls-host git.example.com --tls-replace
```

Azforge makes a new certificate and replaces `trust.pem`. Repositories, tokens
and settings stay as they are. If it stops halfway, the next start finishes the
job, with or without the option. If it can't, the error names the file in the way
and says whether you can still cancel.

**Running clients need the new trust file.** Until they load it, they refuse the
new certificate. A container that mounts `trust.pem` as a single file keeps
seeing the old one until you restart it.

Remove `--tls-replace` (or `AZFORGE_TLS_REPLACE`) afterwards. Each start with it
makes another certificate. It won't overwrite a file that holds anything
other than one certificate.

You can also use it to switch between a local CA and `--tls-self-signed`. It
deletes the private key of the old one. If you switch without it, by exporting
to a new file, delete the old key yourself: `local-ca.pem` or `local-leaf.pem`.

Version 0.1.0 doesn't have this option. Stop it and delete two files: the trust
file, and `local-leaf.pem` in the data directory (`local-ca.pem` without
`--tls-self-signed`). The next start makes new ones and keeps your
repositories and tokens.

## Other users of the same computer

Only the account that runs Azforge can open its repositories, tokens and private
keys. On Windows, so can administrators, the system, and accounts that the
folder's permissions name. Azforge checks this at every start and closes what is
open.

- **On Windows** it closes the whole data directory, including the public
  certificate. To give that to other accounts, use `--tls-export` with a path
  outside. If the directory holds files that aren't Azforge's, it stays as it is,
  and Azforge closes only its repositories, tokens and private keys.
- **On Linux and macOS** the directory itself keeps its permissions, so others can
  read `azforge-ca.pem` or `azforge-leaf.pem` in it.
- **If something can't be closed**, for example on a drive without permissions, or
  if others can add files to the directory, the log has a warning.

If something in the data directory belongs to another user, Azforge doesn't start and
names it, because that user could have put it there. Look at what it is before you
move it away or make yourself its owner.

Git can start programs that a repository's `config` names. Azforge writes no such
settings and refuses to start if it finds one. The message names the file and the
line. Remove the line if you added it. If you didn't, someone else could change
your data directory, so check the repositories as well. Settings such as
`gc.auto`, `pack.threads` or the address of a remote may stay.

Azforge also refuses a repository that uses the objects of another one through
`objects/info/alternates`. Imports have never allowed that.

## Back up and restore

Stop Azforge first. A copy made while it runs can be incomplete. Keep the backup
private: it holds your repositories and the private key of a generated certificate.

**A container's volume.** The image does both as its own user, so the files belong to
the right one afterwards. In a Linux or macOS shell:

```sh
(umask 077; docker run --rm -v azforge-data:/data --entrypoint sh \
  ghcr.io/monk-eee/azforge:0.1.7 -c 'tar -C /data -cf - .' > azforge-backup.tar)
```

Restore it into a new volume, and use that one from then on:

```sh
docker run --rm -i -v azforge-restored:/data --entrypoint sh \
  ghcr.io/monk-eee/azforge:0.1.7 -c 'tar -C /data -xf -' < azforge-backup.tar
```

**If you restored it as root**, Azforge doesn't start and says that a file belongs to
another user. Git wouldn't use such a repository either. Give everything back to the
image's user, 65534. If you run the container with `--user`, use that number:

```sh
docker run --rm --user 0 -v azforge-data:/data --entrypoint chown \
  ghcr.io/monk-eee/azforge:0.1.7 -R 65534:65534 /data
```

**Without a container**, copy the data directory with the account that runs Azforge,
for example with `cp -a` or in Explorer. If you restored it as root, run
`sudo chown -R "$(id -u):$(id -g)" data` with that account.

## Environment-only containers

Every `serve` option accepts `AZFORGE_` followed by the canonical long
flag in uppercase with hyphens changed to underscores. For example,
`--admin-port` uses `AZFORGE_ADMIN_PORT` and `--data-dir` (also spelled
`--location`) uses `AZFORGE_DATA_DIR` with `AZFORGE_LOCATION` as a
fallback. `azforge serve --help` lists the
names. Blank identity or TLS settings and unknown or incorrectly capitalized
`AZFORGE_` names stop startup. Other blank settings are ignored.
The admin token is the exception: `AZFORGE_ADMIN_TOKEN` has no flag, and a blank
`AZFORGE_ADMIN_TOKEN` or `AZFORGE_ADMIN_TOKEN_FILE`, or both together, stop startup.
A command-line flag overrides the
corresponding environment setting, including the entire list for a
repeatable flag. Separate `AZFORGE_AZURE_AUDIENCE` and `AZFORGE_AZURE_MEMBER`
entries with commas, without spaces. Use `true` or `false` for switches.
The same validation, conflicts and required groups apply to both sources.
The server does not pass `AZFORGE_*` settings to Git subprocesses.

Example for a locally built image with a `serve` start command. Start
the synthetic issuer on the isolated network first. Mount its CA read-only
and give UID 65534 write access to an empty `public` directory. Clients
on that network trust the exported `public/azforge.pem` read-only:

```sh
docker run --rm --network isolated-fixtures -p 127.0.0.1:10070:10070 \
  --network-alias github.example.invalid --network-alias azure.example.invalid \
  -v "$PWD/test-ca.pem:/certs/test-ca.pem:ro" \
  -v "$PWD/public:/public" \
  -e AZFORGE_BIND=0.0.0.0 -e AZFORGE_PORT=10070 \
  -e AZFORGE_TLS_GENERATE=true -e AZFORGE_TLS_EXPORT=/public/azforge.pem \
  -e AZFORGE_TLS_HOST=github.example.invalid,azure.example.invalid \
  -e AZFORGE_GITHUB_PUBLIC_URL=https://github.example.invalid:10070 \
  -e AZFORGE_AZURE_PUBLIC_URL=https://azure.example.invalid:10070 \
  -e AZFORGE_AZURE_ISSUER=https://issuer.example.invalid \
  -e AZFORGE_AZURE_JWKS=https://issuer.example.invalid/keys \
  -e AZFORGE_AZURE_CA_FILE=/certs/test-ca.pem \
  -e AZFORGE_AZURE_MEMBER=appid:publisher:site:contribute,oid:viewer:site:read \
  azforge:local
```

The image sets `AZFORGE_BIND=0.0.0.0`, because a published port can't reach a
server on the container's loopback address. The native binary listens on
`127.0.0.1` unless you say otherwise. Keep admin on its private listener. To require signed
GitHub App requests, mount only the synthetic public key and set both
`AZFORGE_GITHUB_APP_PUBLIC_KEY` and `AZFORGE_GITHUB_APP_ISSUER`.

## GitHub reads

All credentials below are synthetic fixture labels, not upstream tokens.
Use `Authorization: Bearer azforge-app` for `GET /repos/octo/docs/installation`
and `POST /app/installations/42/access_tokens` with JSON
`{"repositories":["docs"],"permissions":{"contents":"write"}}`.
Alternatively select `repository_ids:[101]` or `["101"]`.
`octo/other` (102) is also installed. Empty and `null` request bodies
behave like `{}`; explicit null fields are invalid. Use the returned
token as Bearer, `Authorization: token <grant>` or Basic password
(username `x-access-token`) for `/octo/docs.git` (or `/octo/docs`) and
`GET /repos/octo/docs/contents/README.md?ref=main`.
For Octokit.NET clients using a custom host, `/api/v3/repos/...` is an
alias for the same scoped repository reads. Git clone URLs do not change.
`GET /repos/octo/docs/commits/main` returns `sha`. Other supported reads:
repository metadata, `/branches` and `/git/trees/{sha}`. Both commits
and trees accept encoded refs such as `feature%2Fx`. Omit both selectors
to request all installed repositories. Empty or mixed selectors, unknown
repositories and unsupported permissions fail.

**Omitting `permissions` grants all installed permissions, including write
on the samples.** Request `{"permissions":{"contents":"read"}}` for a
read-only token. An explicit permissions object without `contents` gives
no Git or file access. Metadata is always readable for selected repositories.
The defaults are `metadata = "read"` and `contents`, `pull_requests`,
`issues`, `statuses` and `workflows` set to `"write"`. Override the set on
each `[[github]]` with e.g. `permissions = { contents = "read", issues = "write" }`.
Asking for more than the installation grants returns 422.

Installation grants expire after `--token-ttl-seconds` (1–3600, default
3600) or on `DELETE /installation/token` authenticated with that grant.
Expiry is checked on every use. Background cleanup checks for expired
grants at least once per minute, even without new requests.
There is no 1,024-grant cap. Selecting more than 500 repositories returns
422. A repository outside the selection returns 404 on GitHub REST; a
readable repository without the necessary permission returns 403.
Only one GitHub App installation per owner is supported. A second
`[[github]]` for the same owner prevents startup.
With `--data-dir`, `.azforge-grants` preserves grant fingerprints,
scope and absolute expiry, not bearer values. While Azforge runs, or after
it was killed, `.azforge-grants.next` can hold newer changes, which are read
as well on restart. Keep both files together. A failed write
returns 500; a failed revocation still blocks the token in memory but
may not survive restart. Protect the data directory against modification.
If the grant file is damaged, restore both files from a consistent backup
or move both aside with the server stopped. The second option invalidates
all cached grants; issue new tokens after restarting. Repositories are separate.

**Going back to an older version.** Stop Azforge normally first. That moves
the newer changes into `.azforge-grants`, which older versions can read. If
Azforge was killed instead, an older version may refuse to start and say that
it can't read `.azforge-grants.next`. It does that so that revoked tokens stay
revoked. Start the newer version once more, stop it normally, then go back.
Don't delete `.azforge-grants.next` to get past the message: tokens that you
revoked could work again.

Restarting rechecks the installation, App key,
permissions and repository selection. Without `--data-dir`, grants are
disposable. The fixture
App bearer is not an installation grant and cannot clone or push.

App authentication also works at `/users/octo/installation` and
`/orgs/octo/installation`. Other accounts return 404. Use an installation
grant for `GET /rate_limit` (synthetic `rate`, `resources.core` and
`resources.graphql`, not metered quotas). Under `/repos/octo/docs`:

- `/git/ref/heads/main` returns a single ref; `/git/refs/heads/` an array.
- `/contents` and `/contents/docs` list directories. Pass an entry's `sha`
  to `/git/trees/{sha}` for directories or `/git/blobs/{sha}` for files.
  Blob content is base64.
- `/commits?sha=preview&per_page=1` returns the newest matching commit
  (1–100 results, default 30). Filter by `path`, `author`, `since` and
  `until` (RFC 3339). Match the whole author email or synthetic login
  (the email local part, or `login` in `id+login@users.noreply.github.com`),
  ignoring ASCII case. There is no upstream account lookup. Azure also
  accepts the exact display name. Time filters use the committer date,
  including when a parent has a later timestamp than its child.
  `/commits/preview` includes parents, author, committer and up to 300
  changed `files` per page by default; explicit `per_page` is 1–100.
  `/compare/main...preview` reports divergence and pages through commits
  (default 250), with the first 300 file names and statuses on page one.

## Azure Repos reads

Azure service principal `azforge-writer` (Bearer or Basic password) can
push and read `/acme/site/_git/docs`; `azforge-reader` can only read.
Neither can access `/acme/private/_git/docs`. Enumerate `/acme/_apis/projects`
or `/defaultcollection/_apis/projects` and `/acme/site/_apis/git/repositories`
with `?api-version=7.0`. The samples start with `main` and `preview`,
`README.md` containing `# Azforge\n` on main, and `docs/index.md`.
Use only synthetic content. Never send credentials to external hosts.

Azure repository reads under `/acme/site/_apis/git/repositories/docs`
include `/refs`, `/commits` (`value[0].commitId`) and
`/items?path=/README.md&includeContent=true&api-version=7.0` (`content`).
Supply `api-version` on Azure REST requests: `1.0-preview.1`, `2.0-preview`,
`4.1`, `6.0`, `7.0` or `7.1`. Use these paths on the local fixture only.
The Git SDK may instead send `Accept: application/json;api-version=7.1`.
Authenticated `OPTIONS /acme/_apis/git` advertises the commit, changes,
batch, diff and item routes at 7.1 for an organization the caller can read.
The legacy `Host: acme.visualstudio.com` header selects the same organization.
With this header both `/site/_git/docs` and `/DefaultCollection/site/_git/docs`
address the same repository. REST calls also accept either
`/site/_apis/git/repositories` or `/DefaultCollection/site/_apis/git/repositories`.
Other `*.visualstudio.com` organizations are denied. Empty path segments
are ignored only for REST, e.g. `/defaultcollection/_apis//projects`.

With `Host: garden.visualstudio.com`, `/garden/_apis/git/repositories`
selects the **project** `garden`, even though it's also the organization
name. Use `/DefaultCollection/_apis/git/repositories` for the whole organization.

With the default local host, `/acme/_apis/git/repositories` and `/defaultcollection/_apis/git/repositories`
list only readable projects' repositories. Append `/{id}` or `/{name}`;
if two readable projects contain `docs`, select by ID or scope to a project.
Filter refs by prefix with `/refs?filter=heads/main&api-version=7.0`.
`/refs/heads` and `/refs/heads/main` also select by prefix. Unsupported
refs query parameters return 400. `/trees/{sha}` exposes `treeEntries`
with `relativePath`, `gitObjectType` and `objectId`.

`/items?scopepath=/README.md&versionType=branch&version=preview&api-version=4.1`
and `/blobs/{sha}?api-version=7.0` return bytes by default. Request
`Accept: application/json`, `$format=json` or `includeContent=true` for
JSON (UTF-8 item text, base64 blob content). `path`, `versionDescriptor.version`
and `versionDescriptor.versionType` are also supported. Version types:
`branch`, `tag` or `commit`, in any case, or SDK values `0`, `1` or `2`
respectively. Omit `path` and `scopePath`
to get a list containing the root tree at the selected version. `path=/`
returns the root item directly. Add `recursionLevel=OneLevel` or `Full`
to an item list to enumerate descendants. Azure item lists and tree entries
stream in one response, including directories with more than 1,000 entries.

Append `api-version=7.1` to these repository-relative requests:

- `GET /commits/{id}?changeCount=10` includes change counts and the first
  ten changes, including folder entries. Paths start with `/`.
- `GET /commits/{id}/changes?top=10&skip=0` pages `changes` and reports
  whole-commit `changeCounts`. The default page size is 100.
- `POST /commitsBatch` accepts `{"ids":["<commit SHA>"]}` or a history
  query with `itemVersion`, optional `compareVersion` and `itemPath`.
  With both versions, walk from `compareVersion`, excluding the history
  reachable from `itemVersion`, as described by [Microsoft's batch query](https://learn.microsoft.com/en-us/rest/api/azure/devops/git/commits/get-commits-batch?view=azure-devops-rest-7.1#request-body).
  For example, `{"itemVersion":{"version":"preview","versionType":"branch"}}`.
  Use `$skip` and `$top` to page through `value`.
- `GET /diffs/commits?baseVersion=main&targetVersion=preview` returns
  `changes`, `changeCounts`, common/base/target commits and ahead/behind
  counts. Use `baseVersionType`, `targetVersionType`, `diffCommonCommit`,
  `$skip` and `$top` (default 100 changes). `diffCommonCommit` defaults to
  `true`; pass `false` to compare the two tips directly. Only the last
  page includes `allChangesIncluded: true`.

Changed-file pages count both the new path (`rename` or `edit, rename`)
and the old path (`delete, sourceRename`). Deletes carry `originalObjectId`
but not `objectId`. `changeCounts` covers the full change, including
folders. Rename detection follows Git's `-M` similarity rules. **Limitation:**
moved folders appear as an addition and a deletion, not a folder rename.
Batch summaries do not include changes.

The fixed seed commits are `9fd04c603a4d6f81c92e3b2f4f1e0ab476f9bb89`
on `main` and `9845e2e061c0cf571858384c03b6b1f8ff8f403e` on `preview`.

## Signed Azure requests

Use a **synthetic local issuer only**. For example, with a local HTTPS key
endpoint and a private test CA:

```sh
azforge serve --azure-issuer https://issuer.example.invalid \
  --azure-jwks https://127.0.0.1:8443/keys --azure-ca-file test-ca.pem \
  --azure-member appid:publisher:site:contribute \
  --azure-member oid:viewer:site:read
```

Supply an issuer, key endpoint and at least one membership together.
With these flags the Azure fixture labels stop working. Send a signed
access token as Bearer or Basic (empty username, token as password) for
both REST and Git. The server requires RS256, the exact issuer, unexpired
`exp`, no future `nbf`, and `aud` containing the Azure DevOps resource
`499b84ac-1321-427f-aa17-267ca6975798` or a repeatable `--azure-audience`
value. Identity validation uses `azuniverse-identity` 0.4.0.

Each `--azure-member` maps `appid`, `oid` or `sub` to a project
and `read` or `contribute`. Exact matches combine. A valid token without
membership gets 403. Only explicit `contribute` permits Git pushes.
Token roles do not grant access.

No JWKS request is made by default. When enabled, the endpoint is pinned
to all allowed loopback or private HTTPS addresses at startup. HTTP requires loopback.
Restart Azforge if the key server's container IP changes.
Do not include credentials, a query or fragment. Redirects and proxies
are disabled. For HTTPS, a PEM CA bundle (up to 64 KiB) replaces native
trust roots only for this endpoint. Verification is always enabled.
Startup requires a valid key set. Fetches have a three-second timeout and
1 MiB limit. Rotate with a new `kid`: unknown IDs trigger a refresh, limited
to one attempt per five seconds. Keys expire after five minutes; if refresh
fails then, requests fail closed until keys are available again.

## Signed App requests

For multiple Apps, put `app_issuer = "12345"` and
`app_public_key = "synthetic-public.pem"` on each `[[github]]` section
instead of using the global flags. Paths are relative to the TOML file.
Repeat the pair for installations of the same App. Different Apps must
use distinct issuers and keys. Each installation accepts only its own
App's JWT. Do not mix per-installation keys with global flags or fixture
App authentication.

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

## Unsupported in 0.1.7

Repository writes use Git only. Pull requests, issues, statuses, checks,
hooks, REST repository writes and general Azure DevOps service discovery
are not implemented. The five Git locations above do not support
`az devops project list` or `az repos list`. Use the
documented REST reads instead. Granting a permission does not implement
its API. Changed files do not include patches or line statistics.
Full Azure batch search criteria, push metadata, work items and linked
identities are not implemented. REST errors are JSON with a `message`
and GitHub `status` or Azure `typeKey`. Git denials use `text/plain`
so Git can display the provider reason as a `remote:` line.
