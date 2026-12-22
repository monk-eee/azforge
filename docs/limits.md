# Limits and timeouts

Azforge is sized for small documentation repositories on one machine. You're
unlikely to hit most of these.

| What | Limit |
| --- | --- |
| One push | 8 MiB, before and after decompression |
| One repository | 64 MiB, checked before each push |
| Work at the same time | 4 Git or API operations; others wait briefly |
| Slow uploads | Fine, as long as something arrives every 5 seconds; 2 minutes in total |
| Slow clones | 3 minutes in total; stops if the client accepts nothing for 5 seconds |
| Explorer | 50 commits, 1,024 branches and tags, 4,096 files in a tree, 256 KiB per file or diff |

The 64 MiB check runs before a push, so one push can take a repository a little
over. If you need a hard cap, put the data directory on a volume with a quota.

An oversized push fails with `HTTP 413` and changes nothing. The repository
still clones.

## What Git is allowed to do

Azforge runs your installed Git, but only on its own repositories. It ignores
your system and user Git configuration, never runs hooks, and never contacts
another Git server. When a request is cancelled or Azforge stops, the Git
processes it started stop too.
