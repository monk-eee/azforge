# Use Azforge with FSTOP

If the built-in logins are enough, use [the pack](pack.yaml) as it is.
To test Azure tokens from [Azguard](https://github.com/monk-eee/azguard),
follow these steps in your own pack.

## Bring your own repositories

Put the TOML file and synthetic inputs in the image, not in `configEnv`
or the exported pack. Set `AZFORGE_IMAGE` to the provider image pinned
by digest. From the checkout:

```sh
docker build --build-arg AZFORGE_IMAGE="$AZFORGE_IMAGE" \
  -t azforge:garden examples/garden
python3 scripts/image-smoke.py azforge:garden --platform linux/amd64 --garden image
```

The [Dockerfile](../examples/garden/Dockerfile) sets `AZFORGE_CONFIG`.
The check clones `garden/web/guide`, checks the imported README, pushes
branches and clones again. It doesn't start FSTOP.

Pin the **derived** digest as `azforge-image` when staging your pack.
Change the [Smokey](../smokey/suite.yaml) request paths in your copy to
`/repos/fern/guide/installation` and `/garden/_apis/projects?api-version=7.0`.
Keep the `401` checks. If you also use the signed login example below,
put the URLs in the same image and replace `site` with `garden/web`
in both grants.

## 1. Build your own image

Put the settings in a derived image because FSTOP's `configEnv` accepts
short names, not URLs, file paths or permission lists.

Start with this Dockerfile. Replace `<published digest>` with the Azforge
image digest. The example uses a test tenant with a writer and a reader
for the `site` project. Use the IDs from your Azguard test directory.

```dockerfile
FROM ghcr.io/monk-eee/azforge@sha256:<published digest>
ENV AZFORGE_PORT=443 \
    AZFORGE_DATA_DIR=/data \
    AZFORGE_TLS_GENERATE=true \
    AZFORGE_TLS_SELF_SIGNED=true \
    AZFORGE_TLS_HOST=github.com,api.github.com,dev.azure.com,acme.visualstudio.com \
    AZFORGE_TLS_EXPORT=/public/azforge.pem \
    AZFORGE_GITHUB_PUBLIC_URL=https://github.com \
    AZFORGE_GITHUB_API_PUBLIC_URL=https://api.github.com \
    AZFORGE_AZURE_PUBLIC_URL=https://dev.azure.com \
    AZFORGE_AZURE_ISSUER=https://identity:10050/00000000-0000-4000-8000-000000000012/v2.0 \
    AZFORGE_AZURE_JWKS=https://identity:10050/00000000-0000-4000-8000-000000000012/discovery/v2.0/keys \
    AZFORGE_AZURE_CA_FILE=/trust/ca.pem \
    AZFORGE_AZURE_MEMBER=appid:00000000-0000-4000-8000-000000000021:site:contribute,oid:00000000-0000-4000-8000-000000000022:site:read
```

Build and publish this image, then pin **its** digest as `azforge-image`
in your pack. Keep the default startup command and non-root user.
Use these addresses only on an isolated network. Point private DNS at
Azforge and allow the non-root service to listen on 443 inside the
container (in Docker, `--sysctl net.ipv4.ip_unprivileged_port_start=0`).
Mount a separate writable directory at `/public` for UID 65534. Trust only
`azforge.pem` in clients, not the private data directory. Mount a private
writable volume at `/data` so [direct trust](../docs/clients.md#https) survives
restarts. The issuer's CA in `/trust` is separate.

The stock pack uses HTTP. This HTTPS variant needs a provider that supports
the shared mount, HTTPS readiness on 443 and client trust; update the output and
smoke profile accordingly. Admin health stays on HTTP loopback.

## 2. Connect Azforge to Azguard

This example calls the Azguard component `identity`. It provides an output
named `identity` with the contract `identity-v1`. Match the names and
contract in your pack.

Add this to your copy of [components/azforge.yaml](components/azforge.yaml):

```yaml
requires:
  identity: {contract: identity-v1}
```

Connect the two components in `pack.yaml`:

```yaml
wiring:
  - {consumer: azforge, requires: identity, provider: identity}
```

## 3. Share the certificate

Mount the public CA certificate that signed Azguard's HTTPS certificate
at `/trust/ca.pem`. Make the volume read-only for Azforge and the file
readable by UID 65534. Don't share the private key.

## 4. Start Azguard first

Wait until Azguard is healthy, the CA file is in place and the URL in
`AZFORGE_AZURE_JWKS` returns signing keys over HTTPS. Then start Azforge.
If the file or keys are missing, Azforge exits with code 1. It doesn't
retry. Once Azguard is ready, restart Azforge.

## 5. Check the pack

From the parent of your exported `fstop` and `smokey` directories, run:

```sh
fstop pack check fstop --json
```

Check the generated Compose file too. Azforge should wait for `identity`
to be healthy. The default HTTP check doesn't verify the signing keys or
mount the certificate for you.

The two containers have been tested together in Podman. The pack has
passed FSTOP's offline checks, but hasn't run in a live FSTOP environment yet.

## Troubleshooting

- **Undeclared file:** Export only `pack.yaml`, `components` and `cases`
  from this directory. Leave out this README and keep the [Smokey suite](../smokey/suite.yaml)
  beside `fstop`, not inside it.
- **Unsatisfied input:** Check that `azforge.identity` is wired to an output
  with the same contract.
- **Unknown pack scenario:** `startup-smoke` is a component. Run the startup
  checks with Smokey, not FSTOP's scenario validator.
