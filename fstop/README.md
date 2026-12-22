# Azforge provider handoff 0.1.0

This is a **source draft**, not a staged pack or a release. Retain `fstop/`
and its sibling `smokey/` together. Select `azforge` and one `suite-job/v1`
runner. Do not import a worker, renderer, application source, credentials or
preview. The consumer owns those. No host, cloud account or upstream is needed.

| Input | Contract |
| --- | --- |
| Service | Local `localhost/azforge:0.1.0`, built from the product Dockerfile and locked Rust sources. Start `serve` once per isolated run without a volume. |
| Synthetic seed | Built into startup, before readiness: `octo/docs` and `acme/site/docs` with `main`, `preview`, `README.md` and `docs/index.md`. No external seed job. |
| Endpoint | `azforge` = HTTP Git and REST at `127.0.0.1:10070` **inside** the isolated network namespace. No egress. Never publish admin `10071`; its loopback health check is internal to the image. |
| Startup | Pinned Smokey `0.1.1`, mount the retained suite read-only, select `local` and `quick-probe`. No lifecycle recursion. Both anonymous requests must fail with the expected JSON challenge. This does not prove authorized access. |

## Staging gates

1. Confirm source component fields, service driver and endpoint mapping with
   the target pack schema. The runner must share service loopback or have a
   private loopback mapping. Separate containers do **not** share `127.0.0.1`
   by default. For a private bridge, explicitly opt into `serve --bind 0.0.0.0`
   **only** inside that network. This changes only the data listener:
   advertised clone URLs still use `127.0.0.1` and the service's data port,
   and admin stays on loopback. Map that same data port on consumer loopback;
   a different published port will not match the advertised clone URLs.
   Never expose the listener on host wildcard interfaces. If mapping or
   outbound isolation is unavailable, stop rather than weakening isolation.
2. Stage reviewed Azforge and runner image digests for the chosen Linux
   architecture in `artifacts.lock.yaml` using real build provenance.
   Neither tag here is a digest; no lock or digest is asserted. Retain the
   suite beside the staged pack. Run `fstop pack validate` and `fstop pack
   check` against that selection before approval. Record digest and plan.
3. From the retained root, offline:

   ```sh
   smokey check smokey/suite.yaml
   smokey lint smokey/suite.yaml --deny-warnings
   smokey list --suite smokey/suite.yaml --profile fstop --json
   ```

   Require `smokey.list.v1` with both startup cases. For a manually started
   disposable fixture, `smokey run smokey/suite.yaml --profile local --shuffle`
   is independent of FSTOP. Only after staging and explicit operator approval,
   `smokey run smokey/suite.yaml --profile fstop --lifecycle --proof proof.json`
   uses the host lifecycle and requires a discovered loopback `azforge`
   endpoint. Neither profile needs secrets. There are no remote profiles.

No managed execution, telemetry, compatibility or native pack receipt is
implied. Pin the approved version and matching lock together. Roll back by
selecting the previous reviewed pair with a fresh disposable seed.
See [client evidence](../docs/compatibility.md).
