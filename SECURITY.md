# Security policy

Azforge is for isolated development and CI with synthetic repositories.
It is not a secure hosting service. Fixture identities are public. Anyone
with the admin token can read the synthetic repositories through the admin
listener. Keep `admin-token` and any file named by `AZFORGE_ADMIN_TOKEN_FILE`
private, and don't put the token in logs or images.
The optional App key verifies test signatures; it does not make Azforge
safe for production identities or confidential data.
Only configure a local synthetic issuer and public test CA for
[signed Azure requests](docs/clients.md#signed-azure-requests).
The JWKS endpoint controls which keys can sign all configured project
identities. Restrict its network and grant only the access needed.

Use an unprivileged process, current Git, an empty dedicated directory
and a disk quota. Import only dedicated synthetic folders or complete
local bare repositories, never a developer checkout. Keep both listeners on loopback unless the data port is inside
an isolated network. For [HTTPS](docs/clients.md#https), share only the
public trust certificate with test clients, never the data directory.
Never disable certificate verification or expose administration.

## Reporting

Report suspected vulnerabilities privately through the repository's
**Security** tab or contact the maintainers privately. Include the affected
version, OS, Git version and a minimal synthetic reproduction. Don't post
exploit details, private data, tokens or signing keys in public issues.
