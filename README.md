# Azforge

Azforge is a local stand-in for GitHub and Azure Repos. Point a build, script
or service at it, and `git clone`, `fetch` and `push` work without an account,
real tokens or a network connection.

Use the samples or [bring your own repositories](#use-your-own-repositories).
Push a commit with Git, then read it back through the GitHub or Azure Repos
API. You can also check what happens when a token has expired or can't write.

## Try it

You need Docker or Podman, and Git.

```sh
docker run --rm -p 127.0.0.1:10070:10070 ghcr.io/monk-eee/azforge:0.1.0
```

In another terminal, clone one of the sample repositories:

```sh
git clone -c "http.extraHeader=Authorization: Bearer azforge-writer" \
  http://127.0.0.1:10070/acme/site/_git/docs demo
```

Change something and push it:

```sh
cd demo
echo "Hello from Azforge" > hello.txt
git add hello.txt
git commit -m "Say hello"
git push
```

Then read it back through the Azure Repos API:

```sh
curl -H "Authorization: Bearer azforge-writer" \
  "http://127.0.0.1:10070/acme/site/_apis/git/repositories/docs/items?path=/hello.txt&api-version=7.0"
```

Stop the container and everything resets.

> `azforge-writer` isn't a secret. The built-in logins are the same for everyone,
> so keep the port on `127.0.0.1` and don't put real code or credentials in here.

## Use your own repositories

With the [binary](#install-without-a-container), start from a folder of
test files or keep the history of a local bare repository. Pick one:

```sh
azforge serve --import azure:garden/web/guide --folder ./pages
azforge serve --import github:fern/guide --bare ./guide.git
```

Azforge reads the source once. Pushes go to its own copy. To keep that
copy, add `--data-dir ./azforge-data`. For several repositories or a
container, [use one TOML file](docs/clients.md#your-own-repositories).

## Sample repositories

Start without `--import` or `--config` to get these samples, each with
`main` and `preview` branches:

| Service | Repository | Built-in login |
| --- | --- | --- |
| GitHub | `octo/docs`, `octo/other` | App `azforge-app`, installation `42` |
| Azure Repos | `acme/site/docs` | `azforge-writer` or `azforge-reader` |
| Azure Repos | `acme/private/docs` | None, so you can test being refused |

## Test your own service

Most services need three things:

- **The right address.** Set `AZFORGE_GITHUB_PUBLIC_URL` and
  `AZFORGE_AZURE_PUBLIC_URL` so the clone URLs match what your service expects.
- **HTTPS**, if your service insists on it. Put a proxy with a test certificate
  in front; Azforge only speaks HTTP.
- **Real-looking sign-in.** Azforge can check signed GitHub App requests, or
  Azure tokens from a local issuer such as
  [Azguard](https://github.com/monk-eee/azguard), instead of the built-in logins.

[Connecting a client](docs/clients.md) has the settings, routes and examples.

## Keep your changes

Give the server its own empty directory and use the same one next time:

```sh
azforge serve --data-dir ./azforge-data
```

Don't point it at a Git repository you care about.
Azforge streams large pushes and clones. If you need to cap disk use,
set a quota on the directory.

## Install without a container

You need Git on your `PATH`. Download the archive for your machine from the
[0.1.0 release](https://github.com/monk-eee/azforge/releases/tag/v0.1.0),
unpack it and run `./azforge serve`. On Linux you need glibc 2.35 or later.

To check the download first, on Linux:

```sh
archive=azforge-0.1.0-x86_64-unknown-linux-gnu.tar.gz
gh release download v0.1.0 --repo monk-eee/azforge -p "$archive" -p SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify "$archive" --repo monk-eee/azforge
```

The Windows and macOS builds aren't code-signed. A company-managed Windows PC
may refuse to run `azforge.exe` with "Access is denied". Use the container there.

Or build it from a checkout with `cargo run --locked -- serve`.

## See it in a browser

[Azuniverse](https://github.com/monk-eee/azuniverse) has a Git explorer for the
repositories, commits, files and diffs. Set `AZUNIVERSE_ADMIN_URL` to your local
Azuniverse address before starting Azforge and it shows up there. It's optional.
If you're building your own viewer, see the [explorer API](docs/explorer.md).

## What it doesn't do

- Pull requests, issues, commit statuses or webhooks.
- `az devops` and `az repos`. Plain Git, `curl` and `gh api` work.
- Changing files through the API. Push with Git instead.
- SSH or Git LFS.

Azforge covers what a documentation build needs, not all of GitHub or Azure
DevOps. If your code passes here, still test it against the real thing.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md), and [SECURITY.md](SECURITY.md) if you've
found a vulnerability.

Licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), whichever you
prefer. Azforge is an independent project and isn't affiliated with GitHub or
Microsoft.
