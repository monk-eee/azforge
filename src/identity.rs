use axum::http::StatusCode as S;
use azuniverse_identity::{
    AllowedAlgorithms, JwtError, KeySet, MAX_JWKS_BYTES, Rejected, ValidationMode, Validator,
    ValidatorConfig,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, Url};
use std::{io, net::IpAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, sync::Mutex, time::Instant};

const RESOURCE: &str = "499b84ac-1321-427f-aa17-267ca6975798";
const RSA: AllowedAlgorithms = AllowedAlgorithms::rs256_only();

#[derive(clap::Args)]
pub struct Options {
    /// Exact local issuer identifier. Replaces the Azure fixture labels.
    #[arg(long,requires_all=["azure_jwks","azure_member"])]
    azure_issuer: Option<String>,
    /// Local URL of a synthetic RSA key set.
    #[arg(long, requires = "azure_issuer")]
    azure_jwks: Option<String>,
    /// Optional PEM trust anchors for HTTPS JWKS.
    #[arg(long, requires = "azure_issuer")]
    azure_ca_file: Option<PathBuf>,
    /// Additional accepted resource audience.
    #[arg(long, requires = "azure_issuer", value_delimiter = ',')]
    azure_audience: Vec<String>,
    /// Claim, ID, project and permission, e.g. appid:example:site:read (repeatable).
    #[arg(long,requires="azure_issuer",value_parser=member,value_delimiter=',')]
    azure_member: Vec<Member>,
}

#[derive(Clone)]
struct Member {
    claim: String,
    id: String,
    project: String,
    contribute: bool,
}

fn member(value: &str) -> Result<Member, &'static str> {
    let invalid = "expected appid|oid|sub:ID:org/project:read|contribute";
    let (claim, rest) = value.split_once(':').ok_or(invalid)?;
    let (rest, role) = rest.rsplit_once(':').ok_or(invalid)?;
    let (id, project) = rest.rsplit_once(':').ok_or(invalid)?;
    if !matches!(claim, "appid" | "oid" | "sub")
        || id.trim().is_empty()
        || project.trim().is_empty()
        || !matches!(role, "read" | "contribute")
    {
        return Err(invalid);
    }
    Ok(Member {
        claim: claim.into(),
        id: id.into(),
        project: project.into(),
        contribute: role == "contribute",
    })
}

pub struct Identity {
    validator: Validator,
    client: Client,
    url: Url,
    members: Vec<Member>,
    loaded: Mutex<Instant>,
    refresh: Mutex<Option<Instant>>,
    clock: Arc<dyn azuniverse_clock::Clock>,
    issuer: String,
}

impl Options {
    pub fn resolve(&mut self, dir: &crate::directory::Directory) -> io::Result<()> {
        for grant in &mut self.azure_member {
            grant.project = dir
                .projects
                .get(&grant.project.to_ascii_lowercase())
                .and_then(Clone::clone)
                .ok_or_else(|| {
                    io::Error::other(format!(
                        "unknown or ambiguous Azure project: {}",
                        grant.project.escape_default()
                    ))
                })?;
        }
        Ok(())
    }
    pub async fn load(
        self,
        clock: Arc<dyn azuniverse_clock::Clock>,
    ) -> io::Result<Option<Identity>> {
        let Some(issuer) = self.azure_issuer else {
            return Ok(None);
        };
        if issuer.trim().is_empty()
            || self.azure_audience.iter().any(|aud| aud.trim().is_empty())
            || self.azure_member.is_empty()
        {
            return Err(io::Error::other("invalid Azure identity configuration"));
        }
        let invalid = || {
            io::Error::other(
                "expected a local JWKS URL without credentials, query or fragment; HTTP requires loopback",
            )
        };
        let url = Url::parse(&self.azure_jwks.ok_or_else(invalid)?).map_err(|_| invalid())?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid());
        }
        let host = url.host_str().ok_or_else(invalid)?;
        let port = url.port_or_known_default().ok_or_else(invalid)?;
        let addrs = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.trim_matches(['[', ']']), port)),
        )
        .await??;
        let allowed = addrs
            .into_iter()
            .filter(|a| {
                let ip = a.ip().to_canonical();
                ip.is_loopback()
                    || (url.scheme() == "https"
                        && match ip {
                            IpAddr::V4(ip) => ip.is_private(),
                            IpAddr::V6(ip) => ip.is_unique_local(),
                        })
            })
            .collect::<Vec<_>>();
        if allowed.is_empty() {
            return Err(invalid());
        }
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .resolve_to_addrs(host, &allowed);
        if let Some(path) = self.azure_ca_file {
            let file = tokio::fs::File::open(path).await?;
            let mut pem = Vec::new();
            // A private test CA bundle is parsed in memory, unlike streamed Git traffic.
            if !file.metadata().await?.is_file()
                || url.scheme() != "https"
                || file.take(65537).read_to_end(&mut pem).await? > 65536
            {
                return Err(io::Error::other(
                    "expected an HTTPS JWKS and PEM CA file up to 64 KiB",
                ));
            }
            let roots = reqwest::Certificate::from_pem_bundle(&pem).map_err(io::Error::other)?;
            if roots.is_empty() {
                return Err(io::Error::other("empty private CA bundle"));
            }
            builder = builder.tls_built_in_root_certs(false);
            for root in roots {
                builder = builder.add_root_certificate(root)
            }
        }
        let client = builder.build().map_err(io::Error::other)?;
        let keys = fetch(&client, &url).await?;
        let mut audiences = self.azure_audience;
        audiences.push(RESOURCE.into());
        let config = ValidatorConfig {
            mode: ValidationMode::Jwks,
            issuers: vec![issuer.clone()],
            audiences,
            tolerance: Duration::ZERO,
            allowed_algorithms: RSA,
        };
        let validator = Validator::new(config, keys, clock.clone()).map_err(io::Error::other)?;
        Ok(Some(Identity {
            validator,
            client,
            url,
            clock,
            issuer,
            members: self.azure_member,
            loaded: Mutex::new(Instant::now()),
            refresh: Mutex::new(None),
        }))
    }
}

// The platform HTTP client uses system roots only. Keep custom CA trust scoped
// to this one pinned destination; validation always belongs to the platform.
async fn fetch(client: &Client, url: &Url) -> io::Result<KeySet> {
    let failure = || io::Error::other("could not load local Azure JWKS");
    let mut response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|_| failure())?;
    if !response.status().is_success() {
        return Err(failure());
    }
    let mut bytes = Vec::new();
    // The validator parses a complete key set. Enforce its size before buffering.
    while let Some(chunk) = response.chunk().await.map_err(|_| failure())? {
        if chunk.len() > MAX_JWKS_BYTES - bytes.len() {
            return Err(failure());
        }
        bytes.extend_from_slice(&chunk);
    }
    KeySet::from_jwks_with_algorithms(&bytes, RSA).map_err(io::Error::other)
}

#[derive(serde::Deserialize)]
struct ExtraClaims {
    sub: Option<String>,
    iss: String,
    exp: f64,
}

impl Identity {
    async fn permissions(&self, token: &str) -> Result<Vec<(&str, bool)>, S> {
        // Only requests needing new keys wait for the issuer's response.
        let expired = self.loaded.lock().await.elapsed() >= Duration::from_secs(300);
        let mut validated = self.validator.validate(token);
        if expired || matches!(validated, Err(Rejected::Jwt(JwtError::UnknownKey))) {
            let mut attempted = self.refresh.lock().await;
            if attempted.is_none_or(|at| at.elapsed() >= Duration::from_secs(5)) {
                *attempted = Some(Instant::now());
                if let Ok(keys) = fetch(&self.client, &self.url).await {
                    self.validator.replace_keys(keys);
                    *self.loaded.lock().await = Instant::now();
                }
            }
            validated = self.validator.validate(token);
        }
        if self.loaded.lock().await.elapsed() >= Duration::from_secs(300) {
            return Err(S::SERVICE_UNAVAILABLE);
        }
        let principal = validated.map_err(|_| S::UNAUTHORIZED)?;
        // Principal omits sub and normalizes issuer slashes. Read only the
        // already verified payload for exact issuer, expiry and subject.
        let bytes = URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1).ok_or(S::UNAUTHORIZED)?)
            .map_err(|_| S::UNAUTHORIZED)?;
        let extra: ExtraClaims = serde_json::from_slice(&bytes).map_err(|_| S::UNAUTHORIZED)?;
        if extra.iss != self.issuer || extra.exp <= self.clock.now_millis() as f64 / 1000.0 {
            return Err(S::UNAUTHORIZED);
        }
        Ok(self
            .members
            .iter()
            .filter(|m| {
                let claim = match m.claim.as_str() {
                    "appid" => principal.appid.as_deref(),
                    "oid" => principal.oid.as_deref(),
                    _ => extra.sub.as_deref(),
                };
                claim == Some(m.id.as_str())
            })
            .map(|m| (m.project.as_str(), m.contribute))
            .collect())
    }
}

pub struct Access<'a>(Vec<(&'a str, bool)>);
impl Access<'_> {
    pub fn allows(&self, repo: &crate::git::Repo, write: bool) -> bool {
        self.0.iter().any(|(p, w)| {
            (if p.is_empty() {
                repo.has_sample_logins()
            } else {
                *p == repo.scope
            }) && (!write || *w)
        })
    }
}

pub async fn access<'a>(app: &'a crate::Forge, token: &str) -> Result<Access<'a>, S> {
    let grants = match &app.identity {
        Some(identity) => identity.permissions(token).await?,
        None => match token {
            "azforge-reader" => vec![("", false)],
            "azforge-writer" => vec![("", true)],
            _ => return Err(S::UNAUTHORIZED),
        },
    };
    if grants.is_empty() {
        return Err(S::FORBIDDEN);
    }
    Ok(Access(grants))
}
