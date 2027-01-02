# Azforge

Azforge runs GitHub and Azure Repos repositories on your machine. Clone a
sample, push a change, then read it through the same API your build uses.
You don't need a cloud account.

**Keep the port on loopback.** The sample logins are public. Use test files
and made-up identities, never private code or real credentials.

## Try it

The Docker image includes Git. You don't need to install anything else
to start the server:

```sh
docker run --rm --name azforge-demo -p 127.0.0.1:10070:10070 ghcr.io/monk-eee/azforge:0.1.7
```

To keep your repositories when the container goes away, give it a named volume.
Use environment variables for settings instead of replacing the command:

```sh
docker run --rm --name azforge -p 127.0.0.1:10070:10070 \
  -v azforge-data:/data -e AZFORGE_DATA_DIR=/data ghcr.io/monk-eee/azforge:0.1.7
```

Or unpack a [native download](https://github.com/monk-eee/azforge/releases/tag/v0.1.7).
Put `azforge` and Git on your `PATH`. The server needs:

- Git for Windows 2.48.1 or newer. Use a local NTFS drive for `--data-dir`.
  Git for Windows 2.56.1 refused to open repositories on a network drive
  that worked with 2.48.1.
- Git 2.34.1 or newer on Linux, with glibc 2.35 or newer.
- Git 2.39.5 or newer on macOS. Apple's command line tools include Git.

Or build it from [crates.io](https://crates.io/crates/azforge) with Rust 1.100 or newer.
It still needs Git, in the versions above:

```sh
cargo install azforge --locked
```

Or install the native build with [Homebrew](https://github.com/monk-eee/homebrew-tap)
on macOS or Linux. It still needs Git, in the versions above:

```sh
brew install monk-eee/tap/azforge
```

Check what you installed. CI runs these against the build and compares the output ([CONTRIBUTING](CONTRIBUTING.md#replaying-documented-commands)):

<!-- replay -->
```console
$ azforge --version
azforge [version]
```

<!-- replay -->
```console
$ azforge --help
Usage: azforge <COMMAND>

Commands:
  serve  Serve synthetic GitHub and Azure Repos fixtures
  help   Print this message or the help of the given subcommand(s)

Options:
...
```

Start the native server:

```sh
azforge serve
```

It prints its admin and Git addresses as one JSON line on stdout, and its
other messages, such as where it wrote the admin token, on stderr. The admin
API needs that token except for `/readyz` and `/healthz`:

<!-- replay -->
```console
$ azforge serve &
{"admin":"http://127.0.0.1:10071","git":"http://127.0.0.1:10070"}
$ curl -s http://127.0.0.1:10071/readyz
{"status":"ok"}
$ curl -s http://127.0.0.1:10071/healthz
{"status":"ok"}
```

In another terminal, start in an empty directory. These examples use a
POSIX shell. Clone the Azure sample and push a file:

```sh
git clone -c "http.extraHeader=Authorization: Bearer azforge-writer" \
  http://127.0.0.1:10070/acme/site/_git/docs demo
echo "Hello from Azforge" > demo/hello.txt
git -C demo add hello.txt
git -C demo -c user.name=Example -c user.email=example@example.invalid commit -m "Say hello"
git -C demo push
```

Read it back as a different user. The response includes `Hello from Azforge`.

```sh
curl -fsS -H "Authorization: Bearer azforge-reader" \
  "http://127.0.0.1:10070/acme/site/_apis/git/repositories/docs/items?path=/hello.txt&includeContent=true&api-version=7.0"
```

Stop the server with Ctrl+C. Changes disappear unless you start with
`--data-dir` and reuse that directory. Stop one server before starting another.

## Use your own repositories

With the native binary, take a snapshot of a folder. Include only test
files: ignored and untracked files count too.

```sh
mkdir pages
echo "My guide" > pages/README.md
azforge serve --import azure:garden/web/guide --folder pages
```

To keep Git history instead, make a bare copy of an existing repository.
Here, `demo` is the clone from above.

```sh
git clone --bare --no-local demo guide.git
azforge serve --import github:fern/guide --bare guide.git
```

For both at once, save this as `azforge.toml` beside `pages` and `guide.git`:

```toml
[[github]]
owner = "fern"
installation = 17
repositories = [{ name = "guide", bare = "guide.git" }]

[[azure]]
organization = "garden"
project = "web"
repositories = [{ name = "guide", folder = "pages" }]
```

```sh
azforge serve --config azforge.toml --data-dir ./azforge-data
```

Azforge imports each source once. Pushes change its copy, not your original.
Keep the data directory and you can restart without the source folders or
bare repositories, even if you need to retry another import.

The sample logins work on your own repositories too, and other programs on
your PC or container network can use them. Azforge reminds you when it starts.
Set `sample_logins = true` to accept that or `false` to
[use your own logins](docs/clients.md#sample-logins).

See [repository settings](docs/clients.md#your-own-repositories) and
[GitHub App tokens](docs/clients.md#github-reads). **Omitting `permissions`
when requesting a token gives the full installation grant**, including
write access on the samples.

## HTTPS

```sh
azforge serve --tls-generate --tls-self-signed --tls-export trust.pem --data-dir ./secure-data
```

Trust only `trust.pem` in your test client. Keep `secure-data` private.
See [HTTPS](docs/clients.md#https) for multiple host names or your own key.

## What else works?

See [client support](https://github.com/monk-eee/azforge/blob/v0.1.7/docs/compatibility.md),
[API limits](docs/clients.md#unsupported-in-017), the [Azuniverse explorer](docs/explorer.md)
and [FSTOP setup](https://github.com/monk-eee/azforge/blob/v0.1.7/fstop/README.md).
Use Git for writes. There's no SSH, Git LFS, pull requests or webhooks.
A full documentation service hasn't been proven against Azforge yet.

## The Azuniverse family

| Product | Azure service | Default ports | Role |
| --- | --- | --- | --- |
| **[Azuniverse](https://github.com/monk-eee/azuniverse)** | — | `10010` admin/UI, `10011` identity | Optional shared host and platform libraries: local CA, `TestClock` fan-out and the Workbench `/ui` |
| **[Azuifer](https://github.com/monk-eee/azuifer)** | Azure Storage | `10000`–`10004` data, `10005` admin | Emulates Blob, Queue, Table, Data Lake Storage Gen2 (DFS) and Azure Files |
| **[Azcipher](https://github.com/monk-eee/azcipher)** | Azure Key Vault | `10020` HTTPS, `10021` admin | Emulates secrets, keys and certificates over HTTPS |
| **[Azbus](https://github.com/monk-eee/azbus)** | Azure Service Bus | `10040` AMQP, `10041` HTTP, `10042` admin | Emulates queues, topics and subscriptions over AMQP 1.0, AtomPub and WebSockets |
| **[Azguard](https://github.com/monk-eee/azguard)** | Microsoft Entra ID | `10050` OIDC, `10051` admin | Issues OIDC, OAuth 2.0 and managed identity tokens that the other emulators validate |
| **[Azcrate](https://github.com/monk-eee/azcrate)** | Azure Container Registry | `10060` HTTPS, `10061` admin | Serves OCI Distribution v2 and the ACR `/acr/v1/*` APIs |
| **Azforge** *(this repo)* | GitHub and Azure Repos | `10070` Git and APIs, `10071` admin | Serves Git smart HTTP and the GitHub and Azure Repos REST APIs |
| **[Azredit](https://github.com/monk-eee/azredit)** | Azure Cache for Redis | `6380` TLS | A Redis 6.0.20 fork with Entra sign-in, shipped as the Linux container `ghcr.io/monk-eee/azredit` |

For each product's latest release and the Azuniverse versions it pins, see the [family table](https://github.com/monk-eee/azuniverse#the-az-family).

[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) ·
[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE)
