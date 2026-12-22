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

If you get `nextCursor`, pass it back as `cursor` with the same query.
Keep the original commit ID to read one snapshot. If refs change, `409`
means you need to start the ref list again without a cursor.

Each page has up to 100 refs (branches first), 50 commits, 100 tree entries
or 256 KiB of UTF-8. Join file and diff chunks without adding newlines.
A page can end in the middle of a line.
