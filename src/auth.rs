use crate::{Forge, Reply, git::Repo};
use axum::{
    Json,
    http::{HeaderMap, StatusCode as S},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Serialize, Deserialize, Clone)]
pub struct Grant {
    repos: std::collections::HashSet<u64>,
    permissions: Permissions,
    installation: u64,
    issuer: String,
    expires: i64,
}
pub type Tokens = HashMap<String, Grant>;

fn identity(keys: &crate::app_jwt::Keys, id: u64) -> &str {
    keys.get(&id).map_or("fixture", |key| &key.fingerprint)
}

pub async fn load(
    path: Option<&std::path::Path>,
    directory: &crate::directory::Directory,
    keys: &crate::app_jwt::Keys,
) -> std::io::Result<Tokens> {
    let Some(path) = path else {
        return Ok(Tokens::new());
    };
    let mut tokens: Tokens = match tokio::fs::symlink_metadata(path).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Tokens::new()),
        Err(e) => return Err(e),
        Ok(meta) if meta.is_file() => serde_json::from_slice(&tokio::fs::read(path).await?)?,
        _ => return Err(std::io::Error::other("invalid installation grant store")),
    };
    tokens.retain(|_, grant| {
        directory
            .installations
            .get(&grant.installation)
            .is_some_and(|installed| {
                grant.issuer == identity(keys, grant.installation)
                    && grant.repos.is_subset(&installed.numbers)
                    && allowed(&installed.permissions, &grant.permissions)
            })
    });
    Ok(tokens)
}

// Keep the lock through replacement even if the requesting client leaves.
// The file contains SHA-256 fingerprints, never bearer values.
async fn update(app: &Forge, key: String, grant: Option<Grant>) -> Result<(), S> {
    let mut tokens = app.tokens.clone().lock_owned().await;
    let now = OffsetDateTime::from(app.clock.now()).unix_timestamp();
    tokens.retain(|_, g| g.expires > now);
    let mut next = tokens.clone();
    if let Some(grant) = grant {
        next.insert(key, grant);
    } else if next.remove(&key).is_none() {
        return Err(S::UNAUTHORIZED);
    }
    if let Some(path) = app.token_file.clone() {
        azuniverse_runtime::exec::spawn_blocking(move || {
            let mut tmp =
                tempfile::NamedTempFile::new_in(path.parent().ok_or(S::INTERNAL_SERVER_ERROR)?)
                    .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            serde_json::to_writer(&mut tmp, &next).map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            tmp.as_file()
                .sync_all()
                .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            tmp.persist(path).map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            *tokens = next;
            Ok(())
        })
        .await
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?
    } else {
        *tokens = next;
        Ok(())
    }
}

pub async fn revoke(app: &Forge, token: &str) -> Result<(), S> {
    update(app, crate::pages::fingerprint(token.as_bytes()), None).await
}

pub fn credential(headers: &HeaderMap, installation_route: bool) -> Result<String, S> {
    let (scheme, value) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .ok_or(S::UNAUTHORIZED)?;
    if scheme.eq_ignore_ascii_case("bearer")
        || (installation_route && scheme.eq_ignore_ascii_case("token"))
    {
        return Ok(value.to_owned());
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let raw = STANDARD.decode(value).map_err(|_| S::UNAUTHORIZED)?;
        return std::str::from_utf8(&raw)
            .ok()
            .and_then(|s| s.split_once(':'))
            .map(|(_, token)| token.to_owned())
            .ok_or(S::UNAUTHORIZED);
    }
    Err(S::UNAUTHORIZED)
}

pub async fn authorize(app: &Forge, repo: &Repo, token: &str, write: bool) -> Result<(), S> {
    if repo.project.is_some() {
        return crate::identity::access(app, token)
            .await?
            .allows(repo, write)
            .then_some(())
            .ok_or(S::FORBIDDEN);
    }
    let access = installation(app, token, Some(repo.number)).await?;
    if access.is_none() || write && access != Some(Access::Write) {
        return Err(S::FORBIDDEN);
    }
    Ok(())
}

pub async fn installation(
    app: &Forge,
    token: &str,
    repo: Option<u64>,
) -> Result<Option<Access>, S> {
    let tokens = app.tokens.lock().await;
    let grant = tokens
        .get(&crate::pages::fingerprint(token.as_bytes()))
        .ok_or(S::UNAUTHORIZED)?;
    if grant.expires <= OffsetDateTime::from(app.clock.now()).unix_timestamp() {
        return Err(S::UNAUTHORIZED);
    }
    if repo.is_some_and(|n| !grant.repos.contains(&n)) {
        return Err(S::FORBIDDEN);
    }
    Ok(grant.permissions.get("contents").copied())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(default, deserialize_with = "present")]
    repositories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    repository_ids: Option<Vec<Id>>,
    #[serde(default, deserialize_with = "present")]
    permissions: Option<Permissions>,
}
// Missing selectors mean all installed repositories. Explicit null must not.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Number(u64),
    Text(String),
}
pub type Permissions = std::collections::BTreeMap<String, Access>;
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
}

pub fn defaults() -> Permissions {
    [
        "contents",
        "metadata",
        "pull_requests",
        "statuses",
        "workflows",
        "issues",
    ]
    .into_iter()
    .map(|name| {
        (
            name.into(),
            if name == "metadata" {
                Access::Read
            } else {
                Access::Write
            },
        )
    })
    .collect()
}

pub fn validate(p: &mut Permissions) -> Result<(), S> {
    p.entry("metadata".into()).or_insert(Access::Read);
    for (name, access) in p {
        match name.as_str() {
            "metadata" if *access == Access::Read => (),
            "workflows" if *access == Access::Write => (),
            "contents" | "pull_requests" | "statuses" | "issues" | "checks" | "actions"
            | "deployments" | "packages" | "discussions" | "administration" | "environments"
            | "pages" | "repository_hooks" | "secrets" | "security_events" | "members"
            | "organization_hooks" | "variables" | "dependabot_secrets" | "dependabot_alerts"
            | "codespaces" | "merge_queues" => (),
            _ => return Err(S::UNPROCESSABLE_ENTITY),
        }
    }
    Ok(())
}

fn allowed(installed: &Permissions, requested: &Permissions) -> bool {
    requested
        .iter()
        .all(|(name, level)| installed.get(name).is_some_and(|max| max >= level))
}

pub async fn issue(app: &Forge, installation: u64, body: &[u8]) -> Reply {
    let body = match body.trim_ascii() {
        b"" | b"null" => b"{}".as_slice(),
        other => other,
    };
    let req: Request = serde_json::from_slice(body).map_err(|_| S::UNPROCESSABLE_ENTITY)?;
    let installed = app
        .repos
        .directory
        .installations
        .get(&installation)
        .ok_or(S::NOT_FOUND)?;
    let repos = match (req.repositories, req.repository_ids) {
        (None, None) => installed.numbers.clone(),
        (Some(names), None) if !names.is_empty() => names
            .iter()
            .map(|name| {
                installed
                    .names
                    .get(&name.to_ascii_lowercase())
                    .copied()
                    .ok_or(S::FORBIDDEN)
            })
            .collect::<Result<_, _>>()?,
        (None, Some(ids)) if !ids.is_empty() => ids
            .into_iter()
            .map(|id| {
                let n = match id {
                    Id::Number(n) => n,
                    Id::Text(s) if s.bytes().all(|b| b.is_ascii_digit()) => {
                        s.parse().map_err(|_| S::UNPROCESSABLE_ENTITY)?
                    }
                    _ => return Err(S::UNPROCESSABLE_ENTITY),
                };
                installed
                    .numbers
                    .contains(&n)
                    .then_some(n)
                    .ok_or(S::FORBIDDEN)
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(S::UNPROCESSABLE_ENTITY),
    };
    let mut permissions = req
        .permissions
        .unwrap_or_else(|| installed.permissions.clone());
    validate(&mut permissions)?;
    if !allowed(&installed.permissions, &permissions) {
        return Err(S::UNPROCESSABLE_ENTITY);
    }
    let now = OffsetDateTime::from(app.clock.now());
    let token = uuid::Uuid::new_v4().to_string();
    let expires = (now + Duration::seconds(app.ttl.into()))
        .replace_nanosecond(0)
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let expires_at = expires
        .format(&Rfc3339)
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    update(
        app,
        crate::pages::fingerprint(token.as_bytes()),
        Some(Grant {
            repos,
            installation,
            issuer: identity(&app.app_keys, installation).into(),
            permissions: permissions.clone(),
            expires: expires.unix_timestamp(),
        }),
    )
    .await?;
    let grant = json!({
        "token":token, "expires_at":expires_at,
        "permissions":permissions
    });
    Ok((S::CREATED, [("cache-control", "no-store")], Json(grant)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        extract::Request,
    };
    use azuniverse_clock::TestClock;
    use std::sync::Arc;

    #[tokio::test]
    #[allow(
        clippy::unwrap_used,
        reason = "Fixture setup failures should fail this test"
    )]
    async fn cached_token_expires_at_exact_boundary() {
        let root = tempfile::tempdir_in(".").unwrap();
        let clock = Arc::new(TestClock::frozen(std::time::UNIX_EPOCH));
        let app = Arc::new(Forge {
            stop: azuniverse_runtime::Shutdown::new(),
            identity: None,
            app_keys: Default::default(),
            token_file: None,
            clock: clock.clone(),
            ttl: 1,
            git: "http://127.0.0.1".into(),
            github_public_url: "http://127.0.0.1".into(),
            github_api_public_url: "http://127.0.0.1".into(),
            azure_public_url: "http://127.0.0.1".into(),
            repos: crate::git::seed(
                root.path(),
                crate::catalog::samples(),
                crate::catalog::Catalog::index(&crate::catalog::samples()).unwrap(),
            )
            .await
            .unwrap(),
            tokens: Default::default(),
        });
        let grant = issue(&app, 42, br#"{"repositories":["docs"]}"#)
            .await
            .unwrap();
        let bytes = to_bytes(grant.into_body(), 1024).await.unwrap();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let request = |path: &str| {
            Request::builder()
                .uri(path)
                .header(
                    "authorization",
                    format!("Bearer {}", data["token"].as_str().unwrap()),
                )
                .body(Body::empty())
                .unwrap()
        };
        clock.advance(std::time::Duration::from_millis(999));
        assert!(
            crate::api::handle(&app, request("/repos/octo/docs"))
                .await
                .is_ok()
        );
        clock.advance(std::time::Duration::from_millis(1));
        for path in [
            "/repos/octo/docs",
            "/octo/docs.git/info/refs?service=git-upload-pack",
        ] {
            assert_eq!(
                crate::api::handle(&app, request(path)).await.unwrap_err(),
                S::UNAUTHORIZED
            );
        }
    }
}
