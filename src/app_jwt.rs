use crate::Forge;
use axum::http::{HeaderMap, StatusCode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde::Deserialize;
use std::{io, path::Path};
use tokio::io::AsyncReadExt;
use x509_parser::{
    prelude::{FromDer, SubjectPublicKeyInfo, parse_x509_pem},
    public_key::PublicKey,
};

pub struct AppKey {
    pub issuer: String,
    pub fingerprint: String,
    key: UnparsedPublicKey<Vec<u8>>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    crit: Vec<String>,
    b64: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Issuer {
    Client(String),
    App(u64),
}

#[derive(Deserialize)]
struct Claims {
    iss: Issuer,
    iat: u64,
    exp: u64,
    nbf: Option<u64>,
}

impl AppKey {
    pub async fn load(path: &Path, issuer: String) -> io::Result<Self> {
        let invalid = || io::Error::other("expected one synthetic RSA public key and App issuer");
        if issuer.is_empty()
            || issuer.len() > 128
            || !issuer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid());
        }
        let mut pem = Vec::new();
        let file = tokio::fs::File::open(path).await?;
        if !file.metadata().await?.is_file() {
            return Err(invalid());
        }
        // A single RSA public key fits comfortably. Don't load arbitrary files into memory.
        file.take(8193).read_to_end(&mut pem).await?;
        if pem.len() > 8192 || !pem.starts_with(b"-----BEGIN PUBLIC KEY-----") {
            return Err(invalid());
        }
        let (rest, public) = parse_x509_pem(&pem).map_err(|_| invalid())?;
        let (extra, info) =
            SubjectPublicKeyInfo::from_der(&public.contents).map_err(|_| invalid())?;
        if public.label != "PUBLIC KEY"
            || !rest.trim_ascii().is_empty()
            || !extra.is_empty()
            || !matches!(info.parsed(), Ok(PublicKey::RSA(key)) if (2048..=8192).contains(&key.key_size()))
        {
            return Err(invalid());
        }
        let fingerprint = crate::pages::fingerprint(&info.subject_public_key.data);
        let key = UnparsedPublicKey::new(
            &RSA_PKCS1_2048_8192_SHA256,
            info.subject_public_key.data.into_owned(),
        );
        Ok(Self {
            issuer,
            key,
            fingerprint,
        })
    }

    fn verify(&self, token: &str, now: u64) -> Option<()> {
        // App JWTs only need the issuer and times; cap decoding before signature verification.
        if token.len() > 8192 {
            return None;
        }
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, payload) = signed.split_once('.')?;
        let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
        if header.alg != "RS256" || !header.crit.is_empty() || header.b64 == Some(false) {
            return None;
        }
        self.key
            .verify(signed.as_bytes(), &URL_SAFE_NO_PAD.decode(signature).ok()?)
            .ok()?;
        let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
        let issuer = match claims.iss {
            Issuer::Client(s) => s,
            Issuer::App(n) => n.to_string(),
        };
        // GitHub recommends backdating iat by one minute to absorb clock skew.
        (issuer == self.issuer
            && claims.iat <= now
            && claims.exp > now
            && claims.exp - now <= 600
            && claims.exp - claims.iat <= 660
            && claims.nbf.is_none_or(|start| start <= now))
        .then_some(())
    }
}

pub type Keys = std::collections::HashMap<u64, std::sync::Arc<AppKey>>;

pub async fn keys(defs: &[crate::catalog::Definition], global: Option<AppKey>) -> io::Result<Keys> {
    let mut keys = Keys::new();
    let per_owner = defs.iter().any(|r| r.app.is_some());
    if global.is_none() && !per_owner {
        return Ok(keys);
    }
    let global = global.map(std::sync::Arc::new);
    let mut issuers = std::collections::HashMap::new();
    let mut fingerprints = std::collections::HashMap::new();
    for def in defs {
        let Some(id) = def.installation else { continue };
        if keys.contains_key(&id) {
            continue;
        }
        let key = match (&global, &def.app) {
            (Some(key), None) => key.clone(),
            (None, Some((issuer, path))) => {
                let key = AppKey::load(path, issuer.clone()).await?;
                let digest = key.fingerprint.clone();
                if issuers
                    .insert(issuer.clone(), digest.clone())
                    .is_some_and(|v| v != digest)
                    || fingerprints
                        .insert(digest, issuer.clone())
                        .is_some_and(|v| v != *issuer)
                {
                    return Err(io::Error::other(
                        "App issuer and public key must identify one App",
                    ));
                }
                std::sync::Arc::new(key)
            }
            _ => {
                return Err(io::Error::other(
                    "configure keys for all installations or one global App, not both",
                ));
            }
        };
        keys.insert(id, key);
    }
    Ok(keys)
}

pub fn authorize(app: &Forge, headers: &HeaderMap, token: &str, id: u64) -> Result<(), StatusCode> {
    let allowed = match app.app_keys.get(&id) {
        None if !app.app_keys.is_empty() => return Err(StatusCode::NOT_FOUND),
        None => {
            token == "azforge-app"
                && app
                    .repos
                    .directory
                    .installations
                    .get(&id)
                    .is_none_or(|group| group.sample_logins)
        }
        Some(key) => {
            let bearer = headers
                .get("authorization")
                .and_then(|h| h.to_str().ok())
                .and_then(|v| v.split_once(' '))
                .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"));
            let now = app
                .clock
                .now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| StatusCode::UNAUTHORIZED)?
                .as_secs();
            bearer && key.verify(token, now).is_some()
        }
    };
    allowed.then_some(()).ok_or(StatusCode::UNAUTHORIZED)
}

pub fn app_id(app: &Forge, id: u64) -> u64 {
    app.app_keys
        .get(&id)
        .and_then(|k| k.issuer.parse().ok())
        .unwrap_or(1)
}
