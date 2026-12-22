# Explorer API

If you're building an explorer, send `GET` requests to the local admin address (default `http://127.0.0.1:10071`).

| Admin path | JSON response |
| --- | --- |
| `/explorer/repos` | `repos` with `id`, `provider`, `name`, `defaultBranch`, `cloneUrl` and `permissions`. GitHub adds `owner`; Azure adds `organization` and `project`. With signed logins, that provider returns `permissions: []` (not reported), since the explorer has no signed-in user. |
| `/explorer/repos/{id}/refs` | `branches` and `tags`, each with `name` and `sha`. Use the full commit ID below. |
| `/explorer/repos/{id}/commits?sha=...` | Up to 50 `commits` with `sha`, `subject`, `author` and `date`. |
| `/explorer/repos/{id}/tree?sha=...&path=...` | `entries` with `name`, `path` and `kind` (`file` or `dir`). Omit `path` for the root. |
| `/explorer/repos/{id}/file?sha=...&path=...` | UTF-8 `text`. Use a URL-encoded, repository-relative path. |
| `/explorer/repos/{id}/diff?sha=...` | `diff` against the first parent, or the empty tree for the first commit. |

`/explorer/repos` lists up to 100 repositories in configuration order,
GitHub first. Add `?q=fern` to find matches anywhere in `owner/repo` or
`organization/project/repo`, ignoring case.

To refresh one ref without paging, add `?branch=main` or `?tag=v1` to
`/explorer/repos/{id}/refs`. Send one name and no cursor. If it’s gone,
both arrays are empty. Annotated tags return the commit ID.

If you get `nextCursor`, repeat the same request with its value as `cursor`.
Keep the original commit ID even if the branch moves. If the ref list
or repository list changes and you get `409`, start that list again without a cursor.
Join file and diff chunks without adding newlines. A page can end mid-line.
