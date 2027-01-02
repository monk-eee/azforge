# Azforge discovery and read-only explorer contract

Implementation contract for Azuniverse ADR-0014, not a release or parity claim.
`azforge serve --port 10070 --admin-port 10071 --data-dir DIR` runs on
loopback. Both ports accept `0` for assignment. Omit the directory for a
disposable seed. `AZUNIVERSE_ADMIN_URL` opts into the standard Azuniverse
registration lifecycle. Announce `azforge`, the actual admin URL and a
`git` endpoint at the data root, never credentials. Reannounce after host
restart and deregister on graceful shutdown. Admin `GET /healthz` supports
fleet probing. Neither a host nor registration success is required to serve Git.

Azuniverse 0.4 hosts (0.4.0 and later) require their admin token on registration (ADR-0031).
`azuniverse up` passes it to Azforge as `AZUNIVERSE_ADMIN_TOKEN_FILE` or
`AZUNIVERSE_ADMIN_TOKEN`; set one of them yourself when you start Azforge
separately. Azforge sends it as `Authorization: Bearer` when it registers and
deregisters, and never logs it. With neither, it registers without a token,
as older hosts expect. With both, or with an invalid token, it doesn't
register and says why. If the host refuses registration with `401` or `403`,
Azforge says so once and keeps trying. With a host token, the registration also
carries Azforge's own admin token, so the host can call the routes below. Without
one, it carries no token, as older hosts expect.

Azforge's admin listener follows the same contract (ADR-0031). Every admin path
except `/healthz` and `/readyz`, including `/health`, `/status` and the explorer,
needs `Authorization: Bearer <token>` and otherwise answers `401` with a `Bearer`
challenge. The Host and Origin checks still answer `403` first. Set the token with
`AZFORGE_ADMIN_TOKEN`, `AZFORGE_ADMIN_TOKEN_FILE` or `--admin-token-file` (the flag
wins; both variables stop startup). Without any, Azforge creates a random token in
`admin-token` in the data directory and reuses it, or in a private temporary file
without `--data-dir`. The startup log names the file or variable, never the token.
To rotate a generated token, stop Azforge, delete the file and start it again.

The native workbench uses `GET /ui/api/explore/azforge/<path>?__endpoint=admin`
with the following JSON resources on the separate loopback admin listener.
Use percent-encoded query values, immutable commit IDs for snapshots, UTF-8
text and bounded responses. The browser never supplies a filesystem path,
remote host, shell command or credential.

| Admin path | Response |
| --- | --- |
| `/explorer/repos` | `{"repos":[{"id":"gh-docs","provider":"github","owner":"octo","name":"docs","defaultBranch":"main","cloneUrl":"http://127.0.0.1:10070/octo/docs.git","permissions":["Contents: read"]}]}` |
| `/explorer/repos/{id}/refs` | `{"branches":[{"name":"main","sha":"..."}],"tags":[{"name":"v1","sha":"..."}]}` |
| `/explorer/repos/{id}/commits?sha=...` | `{"commits":[{"sha":"...","subject":"...","author":"...","date":"..."}]}` |
| `/explorer/repos/{id}/tree?sha=...&path=...` | `{"entries":[{"name":"README.md","path":"README.md","kind":"file"}]}` |
| `/explorer/repos/{id}/file?sha=...&path=...` | `{"text":"..."}` |
| `/explorer/repos/{id}/diff?sha=...` | `{"diff":"..."}` |

Azure Repos entries use `provider: "azure"`, `organization` and `project`
instead of `owner`. Directory entries use `kind: "dir"`; paths are relative
to the repository root (empty for the root). Diff is the selected commit
against its first parent, or the empty tree for a root commit. Permissions
are display-only synthetic summaries, not grants. Render all repository
content as text. Use non-2xx responses for invalid, missing, oversized or
unsupported content. No upstream requests or provider administration.

Gitlinks appear as `kind: "submodule"` with `type: "commit"` and the
recorded SHA. Don't follow them as directories or request their contents.
Invalid UTF-8 in displayed filenames, authors and subjects appears as
U+FFFD (`�`). Substituted paths carry `lossy: true`; never open one as a
file or directory. A literal U+FFFD without the marker is an ordinary
UTF-8 character and may identify a different entry in the same directory.

To find one ref without walking every page, add `?branch=main` or `?tag=v1`
to `/explorer/repos/{id}/refs`. Use one name and no cursor. A missing
name returns two empty arrays. Annotated tags return the commit ID.

`/explorer/repos?q=fern` finds names containing `fern` anywhere in
`owner/repo` or `organization/project/repo`, ignoring case. Each page
lists up to 100 repositories in configuration order, GitHub first.

For repositories, refs, commits, trees, files and diffs, pass `nextCursor` back as
`cursor` with the same URL and query parameters. Stop when `nextCursor`
is absent. Keep the original commit SHA to stay on the same snapshot
even if a branch moves. If refs change between pages, the next request
returns 409. Start again without the cursor.

Pages contain up to 100 refs (branches then tags), 50 commits, 100 tree
entries or 256 KiB of UTF-8. Concatenate text or diff chunks exactly,
without adding newlines. A page can end in the middle of a line.
