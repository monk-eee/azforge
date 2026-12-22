use azuniverse_tls::{GenerateMode, SelectionPolicy, Settings, TlsOptions};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use tokio_rustls::TlsAcceptor;

pub fn check_host(
    app: &crate::Forge,
    name: &crate::transport::TlsName,
    host: &str,
    azure: bool,
) -> Result<(), axum::http::StatusCode> {
    let matches_origin = |url: &str| {
        url.split_once("://")
            .and_then(|(_, address)| address.parse::<axum::http::uri::Authority>().ok())
            .is_some_and(|s| s.host().trim_end_matches('.').eq_ignore_ascii_case(host))
    };
    let wrong_provider = match host {
        "github.com" | "api.github.com" => azure,
        "dev.azure.com" => !azure,
        _ if host.ends_with(".visualstudio.com") => !azure,
        _ => {
            let gh = matches_origin(&app.github_public_url)
                || matches_origin(&app.github_api_public_url);
            let az = matches_origin(&app.azure_public_url);
            gh != az && az != azure
        }
    };
    if wrong_provider
        || name
            .0
            .as_deref()
            .is_some_and(|s| !s.trim_end_matches('.').eq_ignore_ascii_case(host))
    {
        return Err(axum::http::StatusCode::MISDIRECTED_REQUEST);
    }
    Ok(())
}

#[derive(clap::Args)]
#[group(id = "tls")]
pub struct Options {
    /// PEM server certificate chain for the Git and REST listener
    #[arg(long, requires = "tls_key", conflicts_with = "tls_generate")]
    tls_cert: Option<PathBuf>,
    /// PEM private key for the server certificate
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<PathBuf>,
    /// Generate a local development certificate for HTTPS
    #[arg(long)]
    tls_generate: bool,
    /// Additional names on the generated certificate (repeatable)
    #[arg(long, requires = "tls_generate", value_delimiter = ',')]
    tls_host: Vec<String>,
    /// Generate a directly trusted certificate instead of a local CA
    #[arg(long, requires = "tls_generate")]
    tls_self_signed: bool,
    /// Write only the public trust certificate to this PEM file
    #[arg(long, requires = "tls_generate")]
    tls_export: Option<PathBuf>,
}

pub struct Listener {
    pub acceptor: TlsAcceptor,
    pub public: Option<PathBuf>,
}

impl Options {
    pub fn check_sources(&self, definitions: &[crate::catalog::Definition]) -> io::Result<()> {
        for path in self.tls_key.iter().chain(&self.tls_export) {
            for input in definitions.iter().filter_map(|d| d.source.as_ref()) {
                input.check(path)?;
            }
        }
        Ok(())
    }

    pub async fn prepare(self, root: PathBuf, now: SystemTime) -> io::Result<Option<Listener>> {
        let Some(settings) = Settings::resolve(
            TlsOptions {
                cert: self.tls_cert,
                key: self.tls_key,
                generate: Some(self.tls_generate),
                ..Default::default()
            },
            TlsOptions::default(),
        )
        .map_err(io::Error::other)?
        else {
            return Ok(None);
        };
        azuniverse_runtime::exec::spawn_blocking(move || {
            let root = root.canonicalize()?;
            let (mode, name) = if self.tls_self_signed {
                (GenerateMode::SelfSignedLeaf, "azforge-leaf.pem")
            } else {
                (GenerateMode::LocalCa, "azforge-ca.pem")
            };
            let hosts = self.tls_host.iter().map(String::as_str).collect::<Vec<_>>();
            let mut prepared = settings
                .build_with(&root, &hosts, now, mode, SelectionPolicy::StrictSingle)
                .map_err(io::Error::other)?;
            let public = if let Some(pem) = prepared.ca_certificate_pem {
                let path = self.tls_export.unwrap_or_else(|| root.join(name));
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."))
                    .canonicalize()?;
                if parent != root && parent.starts_with(&root) {
                    return Err(io::Error::other(
                        "do not export trust into a managed repository",
                    ));
                }
                if self.tls_self_signed {
                    check_names(&pem, &hosts)?;
                }
                export(&parent, &path, pem.as_bytes())?;
                Some(path)
            } else {
                None
            };
            prepared.config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Ok(Some(Listener {
                acceptor: TlsAcceptor::from(Arc::new(prepared.config)),
                public,
            }))
        })
        .await
        .map_err(io::Error::other)?
    }
}

// A persistent self-signed identity keeps its original SANs on restart.
fn check_names(pem: &str, hosts: &[&str]) -> io::Result<()> {
    use tokio_rustls::rustls::{
        client::verify_server_name,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
        server::ParsedCertificate,
    };
    let der = CertificateDer::from_pem_slice(pem.as_bytes()).map_err(io::Error::other)?;
    let cert = ParsedCertificate::try_from(&der).map_err(io::Error::other)?;
    for host in hosts {
        let name = ServerName::try_from(*host).map_err(io::Error::other)?;
        verify_server_name(&cert, &name).map_err(|_| {
            io::Error::other(
                "self-signed certificate does not cover the requested host; use a fresh data directory",
            )
        })?;
    }
    Ok(())
}

// Publish atomically without replacing an input file, key or existing trust anchor.
fn export(dir: &Path, path: &Path, pem: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(pem)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    match file.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            if meta.is_file()
                && crate::import::plain(&meta)
                && meta.len() == pem.len() as u64
                && fs::read(path)? == pem
            {
                Ok(())
            } else {
                Err(io::Error::other(
                    "TLS export already exists with different contents",
                ))
            }
        }
        Err(e) => Err(e.error),
    }
}
