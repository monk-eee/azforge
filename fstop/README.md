# Azforge provider 0.1.0

Azforge starts its own disposable synthetic Git stores. FSTOP owns the
environment. The [sibling Smokey suite](../smokey/suite.yaml) owns the
startup assertions. A consumer owns its build, renderer and preview.
There are no external seed jobs, credentials, remote profiles or application
inputs. Select `azforge-image` and `smokey-image` together.

The release `prebuilt` target defaults to `serve --bind 0.0.0.0` **inside the
container**. FSTOP's container adapter doesn't accept a command override.
Use an internal network and publish only `-p 127.0.0.1:10070:10070` when a
host client needs access. Never use host networking. The standalone binary
and `source` image default to loopback. The data port serves an empty
`GET /readyz`; the private `/health` probe and admin port 10071 remain on
container loopback. Never publish admin.

## Consumer configuration limits

`config-env/v1` accepts short literal identifiers on a pack-native service
with a locked image. For example, in a consumer's **exported** copy, change
the pack's `requires` list and append `configEnv` at component level, **not**
under `runtime`:

```yaml
# pack.yaml
requires: [http-cases/v1, suite-job/v1, config-env/v1]
```

```yaml
# components/azforge.yaml
configEnv:
  AZFORGE_IN_MEMORY: "true"
```

`fstop pack check "$OUTPUT/source/fstop" --json` passed with this switch
(source digest `21a7af468f1f8695a8b9511a76f2561d793c7bfbc1e9e2cac96b2141430f3fcd`).
This checks the source, **not** a locked plan or runtime injection. The tested
CLI SHA-256 was `1a4961cf4a2b9f63b68f85135476153a90901cc921650b75485da408c47068bd`.
An older CLI without `config-env/v1` rejected `configEnv`.

**The signed Azure and split-origin setup cannot be expressed by this
adapter.** With `config-env/v1`, individual checks rejected URL values for
`AZFORGE_GITHUB_PUBLIC_URL`, `AZFORGE_AZURE_PUBLIC_URL`, `AZFORGE_AZURE_ISSUER`
and `AZFORGE_AZURE_JWKS`, a path for `AZFORGE_AZURE_CA_FILE`, and even a
single colon-delimited `AZFORGE_AZURE_MEMBER` grant. The diagnostic was
`configEnv values must be short literal identifiers, not credentials, paths, URLs or substitutions.`
Neither `env` nor `environment` is a component or runtime field. The
`container` adapter offers `artifact`, `readiness`, `namespaceInput` and
`fixtureKey`, not command overrides or arbitrary environment injection.
Keep the provider pack on its default fixture. The [stock image proof](../docs/compatibility.md#signed-azure-and-one-stock-image)
uses direct Podman configuration, not an FSTOP deployment.

## Offline handoff

Export the declared files and sibling suite together. The installed FSTOP
CLI rejects undeclared pack entries, including this README. Use an empty
output directory outside the checkout, not the working `fstop/` directory:

```sh
mkdir -p "$OUTPUT/source"
git archive HEAD fstop/pack.yaml fstop/components fstop/cases smokey |
  tar -xf - -C "$OUTPUT/source"
fstop pack check "$OUTPUT/source/fstop" --json
smokey check smokey/suite.yaml
smokey lint smokey/suite.yaml --deny-warnings
smokey list --suite smokey/suite.yaml --profile fstop --json
```

For an offline Linux amd64 plan, set the image variables to immutable
`repository@sha256:...` references from actual image inspection and the
revision variables to the corresponding full commit IDs. Use a fresh
destination. Staging does not publish anything.

```sh
fstop pack stage "$OUTPUT/source/fstop" --out "$OUTPUT/staged/fstop" \
  --image "azforge-image=$AZFORGE_IMAGE" --platform azforge-image=linux/amd64 \
  --repo azforge-image=https://github.com/monk-eee/azforge --rev "azforge-image=$AZFORGE_REV" \
  --image "smokey-image=$SMOKEY_IMAGE" --platform smokey-image=linux/amd64 \
  --repo smokey-image=https://github.com/monk-eee/smokey --rev "smokey-image=$SMOKEY_REV" --json
cp -R "$OUTPUT/source/smokey" "$OUTPUT/staged/"
fstop pack check "$OUTPUT/staged/fstop" --json
fstop pack compose "$OUTPUT/staged/fstop" fstop-lde-azforge-preview
```

The local Linux image and Smokey 0.1.1 manifest passed offline stage, locked
check and Compose generation. The plan uses an internal network, loopback
port publication and a curl readiness check. Do not commit the local lock.
For `0800195`, the local amd64 image manifest was
`sha256:5b899184476cf54fc194dd472cbb0377ebb272c17013b89afabc3cab81de7390`;
the corresponding staged pack digest was
`1bffd58ebcf5f8a326901c976f5561c8d621ef30eeb7a08c674f1aa89c1e16cf`.
These identify the test inputs, not a published image or approved pack.
Wait for a published Azforge GHCR manifest and verified provenance before
generating a portable lock. The explicit `--from-local` route reported
`program not found`; the successful stage used explicit inspected manifests.

`smokey run smokey/suite.yaml --profile local --shuffle` checks readiness and
both anonymous JSON challenges against an already running fixture. The
`fstop` profile is for operator-managed lifecycle discovery, not for the
in-container suite job. The FSTOP `pack validate` command selects a named
FSTOP scenario, not a Smokey case. `startup-smoke` is a component; selecting
it returned `Unknown pack scenario`. No managed execution or approval is
claimed. See [client evidence](../docs/compatibility.md).
