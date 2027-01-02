# Changelog

## Unreleased

`azforge.exe` now has Windows version details. Its product name, version, description and
copyright show in Windows and in code-signing checks; see
[CONTRIBUTING](CONTRIBUTING.md#releasing).

A clone or fetch on Linux or macOS no longer fails with `upload-pack: not our ref 0000…`
when another process deletes a branch at the same moment. Git can list a branch whose file
disappears mid-listing with an all-zero ID. Azforge now holds every ref list until Git has
finished it, as it already did on Windows, and asks Git once more if the list has an
all-zero ID. If the second list has one too, it returns `503`. A Git v2 request for the list
is now limited to 1 MiB, about 20,000 branch names, on every system, not just Windows.
See [the client contract](docs/clients.md#your-own-repositories).

On Windows, a clone or fetch of a repository with thousands of loose refs is fast again.
Azforge now reads the refs while Git lists them, instead of before, to check that Git left
none out. If a ref looks missing, perhaps because it was created during the listing,
Azforge asks Git again and reads the refs first, as it did before, so a list with a
missing branch still never reaches a client.

CI replays the README's `<!-- replay -->` blocks (`azforge --version`, `azforge --help`,
and a disposable `serve` probed on the admin `/readyz` and `/healthz`) against the build on
every system the Rust checks run on, with Azuniverse's shared `replay-docs.py` and a new
[replay.toml](replay.toml); see
[CONTRIBUTING](CONTRIBUTING.md#replaying-documented-commands) (Azuniverse ADR-0032). The
server is unchanged.

The documentation now lists Homebrew (`brew install monk-eee/tap/azforge`) beside the image,
downloads and crates.io, shows the startup JSON line in the order Azforge prints it, uses the
0.1.7 image in the FSTOP example, covers Azuniverse 0.4.1 hosts in the explorer contract, and
notes in [CONTRIBUTING](CONTRIBUTING.md#releasing) that crates.io Trusted Publishing for
`azforge` is registered, so releases after 0.1.7 need no token.

## 0.1.7

Released on 31 December 2026.

Azforge runs GitHub and Azure Repos repositories on your machine, backed by Git. It's now
on crates.io too, so with Rust installed you can build and install it with
`cargo install azforge --locked`. Git still needs to be installed, in the versions the
[README](https://github.com/monk-eee/azforge/blob/v0.1.7/README.md#try-it) lists. The
Docker image and native downloads work as before.

The server behaves exactly as 0.1.6 did.

### Upgrading

There's nothing to do. Your repositories, tokens, certificate and configuration files
work as they are.

## 0.1.6

Released on 31 December 2026.

Azforge 0.1.5 stopped at startup under an Azuniverse 0.4.0 local stack, because that stack
gives every product an admin token in `AZFORGE_ADMIN_TOKEN` and Azforge refused the setting.
This release accepts the token and, like the other Azuniverse 0.4.0 products, requires it on
its admin port.

### What may break

**If something calls Azforge's admin port (`10071`), it now needs a token.** That
includes scripts, monitors and container health checks that read `/health`,
`/status` or `/explorer/...`. Git and the provider APIs on `10070` don't change.

- Send `Authorization: Bearer <token>`. Choose the token with `AZFORGE_ADMIN_TOKEN`,
  `AZFORGE_ADMIN_TOKEN_FILE` or `--admin-token-file`. Without any of them, Azforge
  makes a random one in `admin-token` in the data directory and keeps it, or in a
  temporary file with no `--data-dir`. The log names the file or the variable,
  never the token.
- **Health checks** use `/healthz` or `/readyz`, which need no token. `/health` now
  needs one like every other admin path. The image's health check uses `/healthz`.
- **Under Azuniverse:** an Azuniverse 0.4.0 local stack that sets
  `AZFORGE_ADMIN_TOKEN` no longer stops Azforge at startup with "unknown or blank
  environment setting" ([#81](https://github.com/monk-eee/azforge/issues/81)). When
  Azforge registers itself with a host token, it also gives the host its own admin
  token, so the workbench can still read repositories.
- Setting both `AZFORGE_ADMIN_TOKEN` and `AZFORGE_ADMIN_TOKEN_FILE`, a blank value, or
  a token that isn't 32 to 512 visible ASCII characters without spaces stops
  startup and names the setting. An unreadable token file does too.

### Upgrading

Stop Azforge, replace the binary or image and start it with the same options. Your
repositories, tokens, certificate and configuration files work as they are. Anything that
reads the admin port must now send the token, or use `/healthz` or `/readyz`. Azforge writes
the token to `admin-token` in the data directory on first start and keeps it; a repository
must not be named `admin-token`. If you go back to 0.1.5, your data works as it is; delete
`admin-token` if you like.

The FSTOP pack hasn't been tested with 0.1.6 yet.

## 0.1.5

Released on 30 December 2026.

On Linux and macOS, 0.1.4 didn't start when the public certificate in its data
directory belonged to root, for example after a backup was restored as root. This
release starts again in that case and says how to back up and restore. A request that
crashes no longer stops the whole server, and a revoked token can no longer work again
after a restart. Azforge also shows up again in the Azuniverse workbench with an
Azuniverse 0.4.0 host.

### What may break

- **A data directory that was restored completely as root still doesn't start.**
  Only the public certificate may belong to root, and only if nobody else can write
  to it. Token files, private keys and repositories must belong to the account that
  runs Azforge, as in 0.1.4. The message names the file. The
  [client guide](https://github.com/monk-eee/azforge/blob/v0.1.5/docs/clients.md#back-up-and-restore)
  says how to give them back with `chown`.
- **A request that crashes now gets `500`**, or a closed connection if the answer had
  already started, instead of stopping Azforge. Everybody else's clones and pushes go
  on. The log says where it happened, without the request's data. A crash anywhere
  else, for example in Git maintenance, still stops Azforge.

### Upgrading

Stop Azforge, replace the binary or image and start it with the same options. Your
repositories, tokens, certificate and configuration files work as they are. If 0.1.4
refused to start because `azforge-ca.pem` belonged to root, you no longer need to
delete it. If you still use 0.1.3 or older, read the notes for 0.1.4 as well.

If you go back to 0.1.4, your data works as it is, except a certificate that belongs
to root: delete it and 0.1.4 writes the same certificate again.

The FSTOP pack hasn't been tested with 0.1.5 yet.

### Tokens

- If saving a token change crashed, or never started, Azforge treated the change as
  saved. A revoked token could then work again after a restart. Now the change counts
  as unsaved, and the next save writes everything again.

### Fewer stops

- A crash while handling one request ends only that request.
- A push that crashes is cleaned up like any other failed push: Git is stopped,
  unfinished files are removed, and later pushes to that repository work.

### Data directory

- On Linux and macOS, Azforge starts when the public certificate in the data
  directory belongs to root and nobody else can write to it. It checks that the file
  matches its own certificate before it uses it
  ([#77](https://github.com/monk-eee/azforge/issues/77)).
- The client guide has a new section on backing up and restoring, with and without a
  container.

### Azuniverse

You only need this if you use the optional Azuniverse workbench.

- An Azuniverse 0.4.0 host refused to register Azforge 0.1.4, so it didn't appear in
  the workbench. Azforge now sends the host's admin token when it registers and
  leaves. `azuniverse up` passes it. If you start Azforge yourself, set
  `AZUNIVERSE_ADMIN_TOKEN_FILE` or `AZUNIVERSE_ADMIN_TOKEN`, not both. Without either,
  Azforge registers without a token, as older hosts expect.
- If the host refuses, or the token is missing or invalid, Azforge says so once in its
  log and keeps serving Git. It never logs the token.
- Azforge's own admin listener still doesn't ask for a token.

## 0.1.4

Released on 24 December 2026.

**Update if other people use the same computer.** Azforge didn't set permissions on
its data directory.

- **On Windows**, in a folder that others can write to, such as one directly on a
  drive, they could read your repositories and certificate keys, and change files.
  By changing a repository's settings, they could make Git run a program as you. A
  folder in your user profile was already closed to them.
- **On Linux and macOS**, others could read your repositories, but not change them.
  Tokens and keys were already closed.

If you can't update yet, stop Azforge and protect the data directory yourself:

- **On Windows**, copy it into your user profile, use the copy and delete the old
  one. Don't move it, because a moved folder keeps its old permissions.
  If you don't trust the other users, start with a new, empty data directory there
  instead, because a copy keeps anything they changed.
- **On Linux and macOS**, run `chmod 700` on it. Other users then can't read the
  public certificate in it either, so use `--tls-export` if they need it.

### What may break

- **On Windows, other accounts lose access to the data directory**, including the
  public certificate in it. Use `--tls-export` to put that somewhere else. Accounts
  that you gave access by name keep it.
- **On Linux and macOS, other accounts can't read the repository folders any more**,
  so run a backup as the account that runs Azforge, or as root. The data directory
  itself keeps its permissions, and so does the public certificate in it.
- **Azforge doesn't start if something it uses in the data directory belongs to
  another user**, because they may have put it there. The message names it.
- **Azforge doesn't start if a repository's `config` has settings that can start a
  program**, or that it doesn't know. The message names the file and the line.
  Azforge itself never writes such settings. The same goes for a repository that
  uses another one's objects through `objects/info/alternates`.

### Upgrading

Stop Azforge, replace the binary or image and start it with the same options. The
first start closes the data directory, which can take a few seconds. If it can't,
Azforge says why and doesn't start. On a drive without permissions, such as many USB
drives, it starts with a warning.

Other users who are signed in may still have files open. If you don't trust them,
sign them out or restart the computer before the first start.

If others could change your data directory, make a new certificate with
`--tls-replace`, because they may have copied its key.

If you go back to 0.1.3, your data works as it is. On Linux and macOS, other users
can then read the repositories that it adds. On Windows, the data directory stays
closed, unless it also holds other files. Then other users may be able to read and
change new repositories and tokens.

The FSTOP pack hasn't been tested with 0.1.4 yet.

## 0.1.3

Released on 24 December 2026.

Clones and fetches on Windows no longer fail, or miss a branch, while Git is
packing refs. Large requests need far less memory, GitHub tokens stay quick when
there are thousands of them, and you can refuse pushes above a size you choose.

### What may break

Most setups need no change. Check these if they apply to you:

- **Pages with huge commit messages.** If the commits on one page have more than
  64 MiB of text, you now get `422`. Ask for fewer at a time. 1,000 commits of the
  Linux kernel have under 2 MiB.
- **Folders that need more than 256 MiB of memory to read** now get `422`. Ordinary
  ones need far less. You can still clone the repository.
- **Azure batches that ask for more than 1,000 commits.** `count` now comes after
  `value`. If Git fails halfway, the connection closes early and the JSON is
  incomplete.
- **Many slow HTTPS clients.** At most 128 can be connecting at once. When that
  many are waiting, the oldest makes room for a new one.
- **Clones on Windows can get `503`** if the list of branches still isn't
  complete after a few retries. Run the command again. Before, the clone could
  fail or miss a branch without saying so.
- **Going back to an older version.** Stop Azforge normally first. After a kill,
  an older version can refuse to start and say that it cannot read
  `.azforge-grants.next`. Don't move or delete that file, whatever the message
  says. Start 0.1.3 once more, stop it normally and try again.

### Upgrading from 0.1.1 or 0.1.2

Stop Azforge, replace the binary or image and start it with the same options.
Your repositories, tokens, certificate and configuration files work as they are.
If you still use 0.1.0, read the notes for 0.1.1 as well.

The FSTOP pack hasn't been tested with 0.1.3 yet.

### Less memory

- Azure batches that ask for more than 1,000 commits are sent as Git finds them.
  50,000 commits of the Linux kernel took 2 GB before and take 16 MB now, in half
  the time.
- A page of 1,000 commits needs about half as much memory as before.
- Cloning or tidying up a repository with large text files needs less memory. With
  six files of 40 MiB that changed 60 times, a clone took 2 GB before and takes
  460 MB now, in less than half the time. Other clones take as long as before.
- A small file that Git stored as a change to a huge one no longer fills Azforge's
  own memory. If reading it needs more than 256 MiB, a separate Git process does it.

### Faster

- Issuing or revoking a GitHub installation token no longer slows down when
  thousands are live.
- Listing every file of a GitHub repository is much faster when many of its
  folders are identical and not packed yet.

### Fewer errors

- An API request no longer gets a `500` in the rare case that Git tidies up the
  repository at the same moment ([#72](https://github.com/monk-eee/azforge/issues/72)).

### Large pushes

- `--max-push-size 2g` refuses larger pushes, and Git tells the client why. There is
  no limit unless you set one. The client still sends the whole push before it sees
  the reason, but Azforge doesn't store the rest.

### HTTPS

- A generated certificate is no longer limited to 64 `--tls-host` names. It can
  now be up to 32 KiB, which is about 800 names of 35 characters.
- Clients that connect and send nothing can't use up all of the server's
  connections any more.
- If `--tls-replace` stops halfway, Azforge no longer says that nothing has
  changed when it has already replaced the trust file. Trying again with a
  mistake in the options no longer brings the old certificate back.

### Log

- If the log can't be written, for example because the disk is full, it later
  says how many lines are missing.

## 0.1.2

Listing deeply nested folders used far more memory than needed. This release
fixes that and changes nothing else in the server.

**Upgrading from 0.1.1:** stop Azforge, replace the binary or image and start it
with the same options. Your data and configuration files work as they are. If
you still use 0.1.0, read the notes for 0.1.1 as well.

The FSTOP pack hasn't been tested with 0.1.2 yet.

## 0.1.1

This release limits who can talk to Azforge, lets you replace an HTTPS
certificate without losing repositories, and fixes hangs and leftovers after a
kill.

### Upgrading from 0.1.0

Your data and configuration files work as they are.

- `github.com`, `api.github.com`, `dev.azure.com` and `<org>.visualstudio.com`
  for your configured organizations need no new setting. HTTPS still needs them
  on the certificate, for example with `--tls-host`.
- Any other name with a dot now gets `403`: for example `git.example.com` from
  a proxy, DNS or a container alias. Start with `--allowed-host git.example.com`
  or `AZFORGE_ALLOWED_HOST=git.example.com`. You don't need to if the name is in
  a public URL, `--tls-host` or your certificate, or ends in `.internal`,
  `.local`, `.localhost`, `.invalid` or `.test`.
- If you serve a web page through your own HTTPS proxy in front of Azforge, add
  the proxy's name the same way: Azforge sees plain HTTP and would refuse the
  page's requests. This doesn't open Azforge to other sites. It sends no CORS
  headers, so their pages still can't read its replies.
- Two rare HTTPS setups also need `--allowed-host`: your own certificate that has
  only a Common Name, and a saved `--tls-self-signed` certificate if you restart
  without its `--tls-host` names.
- Hand-written clients: an HTTP request without `Host` now gets `400`, and a Git
  `POST` without Git's content type gets `415`. Git and the SDKs send both.
- With your own repositories, a new line at start-up says what the sample logins
  can do. If `sample_logins = false` leaves nobody able to log in to anything,
  Azforge now stops with an explanation. If only GitHub or only Azure Repos is
  closed, it starts as before and says which.
- Recursive GitHub tree listings now come back in GitHub's order: a folder's
  contents follow the folder itself. The entries are the same, but if a listing
  has several pages, each page can hold different ones than on 0.1.0.
- If you run the container with `--network host` and your own `serve` arguments, it now listens on every address. Add `-e AZFORGE_BIND=127.0.0.1` to keep it on this computer.

The FSTOP pack hasn't been tested with 0.1.1 yet.

### Access

- The Git and REST port now answers only to names it knows. IP addresses,
  `localhost`, container names and your configured names still work. Add
  others with `--allowed-host` or `AZFORGE_ALLOWED_HOST`.
- Both ports refuse requests sent by web pages from other sites.
- Azforge says when the public sample logins work on your own repositories. Set
  `sample_logins` for either provider, or `--sample-logins` with `--import`, to
  keep them without the message or turn them off.

### HTTPS

- `--tls-replace` makes a new generated certificate and trust file and keeps
  your repositories and tokens. Use it to change the names on a directly
  trusted certificate or replace an expired one. Running clients need the new
  trust file. On 0.1.0, [delete two files instead](https://github.com/monk-eee/azforge/blob/v0.1.1/docs/clients.md#replace-a-generated-certificate).
- `--tls-self-signed` accepts wildcard names such as
  `--tls-host '*.example.com'`. If you pass more than 64 `--tls-host` names,
  the error suggests a wildcard.
- `--tls-cert` and `--tls-key` can be links or sit in a linked folder, such as
  `/tmp` on macOS.
- On Linux and macOS, Azforge warns at startup if other users can read the
  HTTPS key you supply.

### Fixes

- Azforge no longer stops answering when nothing reads its stderr. Imports log
  one line in total instead of two for each repository.
- Starting again right after Azforge is killed now works on Linux and macOS. Git
  may still be finishing a push, so Azforge waits up to 30 seconds and says why.
  Starting a second Azforge on the same data directory still fails, now with a
  clear message.
- Listing every file in a large GitHub repository no longer holds up other
  requests.
- Files that Git leaves unfinished when it is killed are removed at the next
  start. Your repositories are not affected. Don't start Azforge while you run
  your own Git command on its data directory: it could remove that command's
  unfinished files too.
- On Windows, killing Azforge while Git starts no longer leaves a suspended
  `git.exe` holding the server's output pipes open.
- The container image keeps listening on its published port when you pass your
  own `serve` arguments, and a new named volume on `/data` works with Docker.
- A bare repository you add later is imported with all your cores, even if the
  others were imported before.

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

When GitHub file history spans multiple pages, the `last` link is exact.
With `per_page=1`, its page number tells you how many commits changed the file.
Azforge indexes changed paths in the background after imports and pushes.
The first request for a file in a large repository can take longer while
the index is being built.

For everyday Git work, Azforge takes about as long as plain Git served over
HTTP. Cloning a 172 MiB repository took 2.2 seconds with either server.
With 32 clones at once, Azforge took 32 seconds and plain Git took 33.
The first push of a large repository took 6% to 11% longer because Azforge
checks every object. The first request for a file's history can also be
slower than plain Git because it includes an exact commit count.
[What to expect](https://github.com/monk-eee/azforge/blob/v0.1.0/docs/performance.md)
covers repositories up to 1 GiB, 10,000 branches and 5,000 repositories,
says where Azforge is slower, and shows how to run the comparison yourself.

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
