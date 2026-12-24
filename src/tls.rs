use azuniverse_tls::{
    CA_BUNDLE_NAME, FileLoadPolicy, GenerateMode, LoadOptions, SELF_SIGNED_BUNDLE_NAME, Settings,
    TlsError, TlsOptions,
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        client::verify_server_name,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
        server::ParsedCertificate,
    },
};

// A new certificate waits here until its trust file is in place. If Azforge
// stops in between, the next start finds it and finishes.
pub(crate) const PENDING: &str = ".azforge-tls";
// Inside PENDING from just before the trust file is replaced. Clients may then
// have the new one, so going back to the old certificate isn't safe any more.
const REPLACED: &str = "trust-replaced";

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
    /// Additional names on the generated certificate (repeatable; one wildcard such as *.example.com covers many)
    #[arg(long, requires = "tls_generate", value_delimiter = ',')]
    tls_host: Vec<String>,
    /// Generate a directly trusted certificate instead of a local CA
    #[arg(long, requires = "tls_generate")]
    tls_self_signed: bool,
    /// Write only the public trust certificate to this PEM file
    #[arg(long, requires = "tls_generate")]
    tls_export: Option<PathBuf>,
    /// Make a new generated certificate and replace the exported trust file. Use it for one start
    #[arg(long, requires = "tls_generate")]
    tls_replace: bool,
}

pub struct Listener {
    pub acceptor: TlsAcceptor,
    pub public: Option<PathBuf>,
    /// The server's own certificate when it wasn't generated here
    pub supplied: Option<CertificateDer<'static>>,
}

impl Options {
    pub fn hosts(&self) -> &[String] {
        &self.tls_host
    }

    pub fn check_source(&self, input: &crate::import::Source) -> io::Result<()> {
        for path in self.tls_key.iter().chain(&self.tls_export) {
            input.check(path)?;
        }
        Ok(())
    }

    pub async fn prepare(self, root: PathBuf, now: SystemTime) -> io::Result<Option<Listener>> {
        let chain = self.tls_cert.clone();
        #[cfg(unix)]
        let key = self.tls_key.clone();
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
            let (leaf, ca) = (SELF_SIGNED_BUNDLE_NAME, CA_BUNDLE_NAME);
            let (mode, bundle, retired, name) = if self.tls_self_signed {
                (GenerateMode::SelfSignedLeaf, leaf, ca, "azforge-leaf.pem")
            } else {
                (GenerateMode::LocalCa, ca, leaf, "azforge-ca.pem")
            };
            let hosts = self.tls_host.iter().map(String::as_str).collect::<Vec<_>>();
            let public = self
                .tls_generate
                .then(|| self.tls_export.unwrap_or_else(|| root.join(name)));
            let pending = root.join(PENDING);
            let replaced = pending.join(REPLACED);
            // Made here first, so that a failure keeps a certificate that is
            // already waiting. Clients may trust that one.
            let fresh = pending.join("new");
            if let (true, Some(path)) = (self.tls_replace, &public) {
                // Find out that the trust file can't be replaced before making anything.
                check_replaceable(path)
                    .and_then(|()| tempfile::tempfile_in(export_dir(&root, path)?))
                    .map_err(crate::import::at(path))?;
                match fs::remove_dir_all(&fresh) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                    _ => fs::create_dir_all(&fresh)?,
                }
            }
            let replacing =
                public.is_some() && (self.tls_replace || pending.join(bundle).try_exists()?);
            let prepare = || {
                let prepared = settings
                    .build_with_options(
                        if self.tls_replace {
                            &fresh
                        } else if replacing {
                            &pending
                        } else {
                            &root
                        },
                        &hosts,
                        now,
                        mode,
                        // Mounted secrets and macOS's /tmp are links.
                        LoadOptions {
                            file_policy: FileLoadPolicy::AllowLinksAndParentComponents,
                            ..Default::default()
                        },
                    )
                    .map_err(|e| match e {
                        TlsError::InvalidTime
                        | TlsError::InvalidCa
                        | TlsError::InvalidCertificate
                            if public.is_some() =>
                        {
                            io::Error::other(format!("generated certificate: {e}; {REPLACE}"))
                        }
                        e => io::Error::other(e),
                    })?;
                #[cfg(unix)]
                if let Some(key) = &key {
                    use std::os::unix::fs::PermissionsExt;
                    if fs::metadata(key)?.permissions().mode() & 0o044 != 0 {
                        crate::log::line(format!(
                            "Warning: other users on this computer can read the HTTPS key {key:?}. \
                         Run chmod 600 on it."
                        ));
                    }
                }
                if let (Some(path), Some(pem)) = (&public, &prepared.ca_certificate_pem) {
                    if self.tls_self_signed {
                        check_names(pem, &hosts)?;
                    }
                    if self.tls_replace {
                        let waiting = pending.join(bundle);
                        fs::rename(fresh.join(bundle), &waiting)
                            .map_err(crate::import::at(&waiting))?;
                        // One of the other kind has been superseded as well.
                        discard(&pending.join(retired))?;
                    }
                    export_dir(&root, path)
                        .and_then(|dir| {
                            export(&dir, path, pem.as_bytes(), replacing.then_some(&replaced))
                        })
                        .map_err(crate::import::at(path))?;
                    if replacing {
                        // Clients now trust only the new certificate, so neither old
                        // private key is needed.
                        discard(&root.join(retired))?;
                        fs::rename(pending.join(bundle), root.join(bundle))
                            .map_err(crate::import::at(&root.join(bundle)))?;
                        #[cfg(unix)]
                        fs::File::open(&root)?.sync_all()?;
                        // An empty directory left behind is harmless.
                        let _ = fs::remove_dir_all(&pending);
                        crate::log::line(format!(
                            "Made a new HTTPS certificate. \
                         Running clients need the new trust file: {}",
                            path.display()
                        ));
                    }
                }
                Ok(prepared)
            };
            let mut prepared = prepare().map_err(|e: io::Error| match &public {
                Some(path) if pending.join(bundle).exists() => {
                    let next = if !replaced.try_exists().unwrap_or(true)
                        && unchanged(path, &root.join(bundle))
                    {
                        format!(
                            "Nothing has changed yet, so you can also delete {} to cancel",
                            pending.display()
                        )
                    } else {
                        format!("Keep {}: it holds the new certificate", pending.display())
                    };
                    io::Error::other(format!(
                        "the certificate replacement isn't finished: {e}. \
                         Fix this and start again. {next}"
                    ))
                }
                _ => e,
            })?;
            prepared.config.alpn_protocols = vec![b"http/1.1".to_vec()];
            let supplied = chain
                .map(CertificateDer::from_pem_file)
                .transpose()
                .map_err(io::Error::other)?;
            Ok(Some(Listener {
                acceptor: TlsAcceptor::from(Arc::new(prepared.config)),
                public,
                supplied,
            }))
        })
        .await
        .map_err(io::Error::other)?
    }
}

pub fn covers(cert: &CertificateDer<'_>, host: &str) -> io::Result<()> {
    let cert = ParsedCertificate::try_from(cert).map_err(io::Error::other)?;
    let name = ServerName::try_from(host).map_err(io::Error::other)?;
    verify_server_name(&cert, &name).map_err(io::Error::other)
}

const REPLACE: &str = "start once with --tls-replace to make a new certificate and trust file. \
    Repositories and tokens are kept";

// A persistent self-signed identity keeps its original SANs on restart.
fn check_names(pem: &str, hosts: &[&str]) -> io::Result<()> {
    let cert = CertificateDer::from_pem_slice(pem.as_bytes()).map_err(io::Error::other)?;
    for host in hosts {
        // A wildcard isn't a server name, so ask about a name it stands for.
        covers(&cert, &host.replace('*', "wildcard")).map_err(|_| {
            io::Error::other(format!(
                "self-signed certificate does not cover {host}; {REPLACE}"
            ))
        })?;
    }
    Ok(())
}

fn discard(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(crate::import::at(path)(e)),
        _ => Ok(()),
    }
}

fn export_dir(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    if parent != root && parent.starts_with(root) {
        return Err(io::Error::other(
            "do not export trust into a managed repository",
        ));
    }
    Ok(parent)
}

// An earlier export holds one public certificate and nothing else. This can't
// tell it from another single certificate, but keeps keys, CA collections and
// other files safe.
fn check_replaceable(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        meta => meta?,
    };
    if meta.is_file() && crate::import::plain(&meta) && meta.len() < 64 * 1024 {
        let bytes = fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        if text.starts_with("-----BEGIN CERTIFICATE-----")
            && text.trim_end().ends_with("-----END CERTIFICATE-----")
            && text.matches("-----BEGIN ").count() == 1
        {
            return Ok(());
        }
    }
    Err(io::Error::other(
        "--tls-replace only replaces a trust file that holds one certificate; choose another --tls-export path",
    ))
}

// Whether the trust file still goes with the active certificate. Without that,
// dropping a pending replacement can't leave a pair that works together.
fn unchanged(trust: &Path, bundle: &Path) -> bool {
    match (fs::read(trust), fs::read_to_string(bundle)) {
        (Err(e), _) => e.kind() == io::ErrorKind::NotFound,
        (Ok(trust), Ok(bundle)) => bundle
            .find("-----BEGIN CERTIFICATE-----")
            .is_some_and(|start| bundle.as_bytes()[start..] == trust),
        _ => false,
    }
}

// Publish atomically. Overwrite an existing file only with a `marker`, which is
// saved first so that a later start knows.
fn export(dir: &Path, path: &Path, pem: &[u8], marker: Option<&PathBuf>) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(pem)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    if let Some(marker) = marker {
        check_replaceable(path)?;
        file.as_file().sync_all()?;
        let first = !marker.try_exists()?;
        fs::File::create(marker)?.sync_all()?;
        // Not every storage can sync a directory.
        #[cfg(unix)]
        if let Some(pending) = marker.parent() {
            let _ = fs::File::open(pending).and_then(|d| d.sync_all());
        }
        if let Err(e) = file.persist(path) {
            if first {
                let _ = fs::remove_file(marker);
            }
            return Err(e.error);
        }
        #[cfg(unix)]
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
        return only_readable(path, pem);
    }
    // Close it first, or it looks as if another program had it open.
    match file.persist_noclobber(path).map(drop) {
        Ok(()) => only_readable(path, pem),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            if meta.is_file()
                && crate::import::plain(&meta)
                && meta.len() == pem.len() as u64
                && fs::read(path)? == pem
            {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "TLS export already exists with different contents; {REPLACE}"
                )))
            }
        }
        Err(e) => Err(e.error),
    }
}

// Clients trust whatever is in this file, so nobody else may change it. On Unix
// its mode says so already.
fn only_readable(path: &Path, pem: &[u8]) -> io::Result<()> {
    if cfg!(windows) {
        azuniverse_runtime::write_public_file(path, pem)?;
    }
    Ok(())
}
