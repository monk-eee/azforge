# Will Azforge cope with my repository?

Very likely. Azforge doesn't limit the size of a repository, the number of
branches or how many people clone at once. For everyday Git work it takes about
as long as plain Git served over HTTP. It was tested with a 1 GiB repository,
with 10,000 branches and with 5,000 repositories on one server.

| What you do | 172 MiB repository | Plain Git | 1 GiB repository | Plain Git |
| --- | --- | --- | --- | --- |
| Clone | 2.2 s | 2.2 s | 13.6 s | 13.7 s |
| Clone over HTTPS | 2.2 s | 2.3 s | not tested | not tested |
| Fetch the last 100 commits | 77 ms | 80 ms | 114 ms | 117 ms |
| Push a small commit | 25 ms | 26 ms | 51 ms | 55 ms |
| Shallow clone | 1.6 s | 1.7 s | 7.8 s | 7.9 s |
| First push of everything | 2.4 s | 2.3 s | 16 s | 14 s |

These are middle values from several runs on a 4-CPU machine.

**Many people at once.** 32 people cloning the 172 MiB repository together took
32 seconds, against 33 for plain Git, and every clone finished. Someone on a slow
connection doesn't hold up the others. Clones during constant pushes took 3% to
9% longer than plain Git doing the same.

**Reading files through the API.** One file takes about 0.2 ms. With 64 programs
reading different files at once, each read takes 3 to 4 ms, or 14,000 to 19,000
reads a second.

**Finding the latest commit for a file.** The first request for a file takes 5 ms
in the 172 MiB repository and 27 ms in the 1 GiB one. Asking again takes about
0.1 ms until the branch changes. The answer includes an exact count of the
commits that changed the file, which is why a long history takes longer.

**Memory.** Azforge streams data rather than holding it. Cloning the 1 GiB
repository used 15 MiB of memory for the server and Git together, and pushing it
for the first time used about 150 MiB, slightly less than plain Git. 32 clones
at once used 108 MiB, against 77 MiB for plain Git. Building the file history
index for the 1 GiB repository used 123 MiB. The system also keeps the
repository's files in spare memory, and takes that back when something else
needs it.

## Where it's slower than plain Git

- **The first push of a large repository** took 6% longer for 172 MiB and 11%
  longer for 1 GiB. Azforge verifies every object it receives, which plain Git
  doesn't do unless you turn it on. With that check on, plain Git took about as
  long as Azforge. Later pushes only send what's new, so they're quick.
- **Commit counts for one file in a very long history.** With 54,000 commits and
  64 programs asking about different files, a typical first answer took 0.8
  seconds, against 0.6 for plain `git log -1`, which doesn't count. Getting
  through all 500 files was still faster, 6.5 seconds against 7.7. With one
  program asking, one of two tests came out 16% slower and the other faster.
- **The same request on a short history.** `git log -1` is so quick there that
  counting costs more than it saves. Getting through every file once took 1.3 to
  1.8 times as long in the 1.4 MiB repository and the one with 10,000 branches.
  With 64 programs asking at once, a typical first answer from the second took
  106 ms, against 26.
- **The first file history request after an import.** Azforge indexes which files
  each commit changed, in the background. Before that finishes, a request took
  about twice as long as `git log -1`: 0.27 seconds for the 1 GiB repository.
- **The first half minute with thousands of new repositories.** With 5,000, the
  server was ready in 1.6 seconds and finished indexing in about 30. Meanwhile a
  small read took 0.33 ms instead of 0.21, and the slowest 1% took 5 ms. This
  happens once, not at every start.
- **Sending a large pack.** Without a Git client to slow things down, Azforge
  typically took up to 6% longer. In the container that was 7% for one download
  and 10% for four at once, but no extra time with 16 or 32. Real clones
  took the same time as plain Git, because the Git client does most of the work.
- **Cloning 1 GiB with nothing cached.** This typically took 6% longer, but
  ranged from 5% faster to 11% slower.
- **A clone during constant pushes, in the container.** One clone typically took
  17% longer, but ranged from 5% faster to 19% slower.

Listing every file in a large repository also slows down other requests while it
runs. That's [a known problem](https://github.com/monk-eee/azforge/issues/25).

## How this was measured

Azforge and plain Git took turns serving the same repository on the same
machine, a GitHub-hosted Ubuntu runner. "Plain Git" is `git http-backend`, Git's
own HTTP server, behind a minimal web server. For API reads it's one `git`
command per request.

In the file history tests Azforge had already built its index, except in the one
right after an import. Plain Git had none, but Git can build the same index with
`git commit-graph write --reachable --changed-paths`.

Every figure on this page comes from
[one run](https://github.com/monk-eee/azforge/actions/runs/51172381182) of
[this commit](https://github.com/monk-eee/azforge/commit/a9444ec51dc6eb0ff85a8459276ad1fd18836122),
the 0.1.0 candidate. Its summary has the spread of every measurement.

The same tests on the 172 MiB repository inside the Linux container gave the
same picture as the table, apart from HTTPS, which wasn't tested there.

Clones and shallow clones of the 1.4 MiB repository varied too much to trust, so
they aren't quoted here. Repeats of the same test differed by ten times or more,
for plain Git as well as Azforge.

The repositories are generated, so everyone measures the same thing:

| Repository | Size | Objects | Contents |
| --- | --- | --- | --- |
| small | 1.4 MiB | 1,100 | 100 commits |
| medium | 172 MiB | 71,000 | 3,000 source files, images, 7,400 commits |
| large | 1 GiB | 534,000 | 8,000 source files, images, a 64 MiB file, 54,000 commits |
| many-refs | 50 MiB | 60,000 | 10,000 branches, 2,000 commits |

Everything ran on one machine, so these times don't include a real network. Over
a network, large clones usually wait for the connection instead. Repositories
bigger than 1 GiB haven't been tested, and neither has speed on Windows or macOS.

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

To try thousands of repositories, run `many.py`. It needs about 2 GiB of disk
space:

```sh
uv run scripts/bench/many.py --server target/release/azforge --work target/bench
```

On a busy computer, trust the ratios rather than the times. Each ratio compares
runs made back to back, and the report shows how much CPU other programs used.

Maintainers can start the **Benchmark** workflow on GitHub instead. It runs every
repository and the container image, and writes the comparison to its summary page.
