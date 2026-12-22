# Will Azforge cope with my repository?

Very likely. Azforge doesn't limit the size of a repository, the number of
branches or how many people clone at once. For everyday Git work it takes about
as long as plain Git served over HTTP, and it was tested with a 1 GiB repository
and with 10,000 branches.

| What you do | 172 MiB repository | Plain Git | 1 GiB repository | Plain Git |
| --- | --- | --- | --- | --- |
| Clone | 2.1 s | 2.1 s | 17 s | 17 s |
| Fetch the last 100 commits | 0.07 s | 0.08 s | 0.16 s | 0.17 s |
| Push a small commit | 0.02 s | 0.03 s | 0.09 s | 0.07 s |
| Shallow clone | 1.9 s | 1.6 s | 11 s | 9.6 s |
| First push of everything | 2.4 s | 2.0 s | 22 s | 17 s |

These are middle values from several runs on a 4-CPU machine.

**Many people at once.** 32 people cloning the 172 MiB repository together took
32 seconds, the same as plain Git, and every clone finished. Someone on a slow
connection doesn't hold up the others, and neither do pushes during clones.

**Reading files through the API.** One file takes well under a millisecond. With
64 programs reading different files at once, each read takes 4 to 7 ms, or 8,500
to 16,000 reads a second. Finding the latest commit for a file takes 3 to 5 ms,
rising to 114 to 189 ms with 64 programs asking about different files.

**Memory.** Azforge streams data rather than holding it. Cloning the 1 GiB
repository used 14 MiB of memory for the server and Git together, and pushing it
for the first time used about 150 MiB. The system also keeps the repository's
files in spare memory, and takes that back when something else needs it.

## Where it's slower than plain Git

- **The first push of a large repository** takes about a fifth to a quarter
  longer. Part of that is a safety check: Azforge verifies every object it
  receives, which plain Git doesn't do unless you turn it on. Later pushes only
  send what's new, so they're quick.
- **Shallow clones** take 13% to 26% longer. For the 1 GiB repository that's
  a little over a second.
- **Thousands of branches.** With 10,000 branches, cloning and fetching are as
  fast as plain Git. But when 64 programs ask for the latest commit of different
  files at once, answers take 136 ms, about twice as long as running `git log`.
  The first push takes 45 seconds, the same as plain Git.

One limit to know about if you sign in as a GitHub App: 1,024 access tokens can be
active at the same time. Asking for more is refused until some expire, which
takes an hour by default.

## How this was measured

Azforge and plain Git took turns serving the same repository on the same
machine, a GitHub-hosted Ubuntu runner. "Plain Git" is `git http-backend`, Git's
own HTTP server, behind a minimal web server. The Linux container gave similar
results for the Git operations in the table.

The repositories are generated, so everyone measures the same thing:

| Repository | Size | Objects | Contents |
| --- | --- | --- | --- |
| small | 1.4 MiB | 1,100 | 100 commits |
| medium | 172 MiB | 71,000 | 3,000 source files, images, 7,400 commits |
| large | 1 GiB | 534,000 | 8,000 source files, images, a 64 MiB file, 54,000 commits |
| many-refs | 50 MiB | 60,000 | 10,000 branches |

Everything ran on one machine, so these times don't include a real network. Over
a network, large clones usually wait for the connection instead. Repositories
bigger than 1 GiB haven't been tested.

## Run it yourself

You need Git, a release build of Azforge and [uv](https://docs.astral.sh/uv/).
Generated repositories and results go in the folder you name.

```sh
cargo build --release --locked
uv run scripts/bench/bench.py run --server target/release/azforge --work target/bench
uv run scripts/bench/bench.py report --work target/bench
```

That covers every repository except the large one, and takes one to two hours.
Add `--datasets large` for that one, and allow 15 GiB of disk space.

- `--scenarios clone fetch` runs only those tests.
- `--minutes 10` stops after ten minutes. Run the same command again to carry on.
- `--old PATH` also measures another build, to see what a change did.

On a busy computer, trust the ratios rather than the times. Each ratio compares
runs made back to back, and the report shows how much CPU other programs used.

Maintainers can start the **Benchmark** workflow on GitHub instead. It runs every
repository and the container image, and writes the comparison to its summary page.
