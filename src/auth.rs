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
#[derive(Default, Deserialize)]
#[serde(transparent)]
pub struct Tokens {
    grants: HashMap<String, Grant>,
    #[serde(skip)]
    dirty: bool,
}

fn identity(keys: &crate::app_jwt::Keys, id: u64) -> String {
    keys.get(&id).map_or_else(
        || "fixture".into(),
        |key| format!("{}:{}", key.issuer, key.fingerprint),
    )
}

pub async fn load(
    path: Option<&std::path::Path>,
    directory: &crate::directory::Directory,
    keys: &crate::app_jwt::Keys,
    now: i64,
) -> std::io::Result<Tokens> {
    let Some(path) = path else {
        return Ok(Tokens::default());
    };
    let store = path.to_owned();
    let current = azuniverse_runtime::exec::spawn_blocking(move || {
        for entry in std::fs::read_dir(
            store
                .parent()
                .ok_or_else(|| std::io::Error::other("invalid grant store path"))?,
        )? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".azforge-grants-tmp-")
                && entry.file_type()?.is_file()
                && std::fs::remove_file(entry.path()).is_err()
            {
                eprintln!("could not remove staged grant file");
            }
        }
        let pending = store.with_extension("next");
        match pending.symlink_metadata() {
            Ok(_) => Ok(pending),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(store),
            Err(e) => Err(e),
        }
    })
    .await
    .map_err(std::io::Error::other)??;
    let mut tokens: Tokens = match tokio::fs::symlink_metadata(&current).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Tokens::default()),
        Err(e) => return Err(e),
        Ok(meta) if meta.is_file() => {
            let path = current.clone();
            azuniverse_runtime::exec::spawn_blocking(move || {
                let input = std::io::BufReader::new(std::fs::File::open(path)?);
                serde_json::from_reader(input).map_err(std::io::Error::other)
            })
            .await
            .map_err(std::io::Error::other)??
        }
        _ => return Err(std::io::Error::other("invalid installation grant store")),
    };
    let before = tokens.grants.len();
    tokens.grants.retain(|_, grant| {
        grant.expires > now
            && directory
                .installations
                .get(&grant.installation)
                .is_some_and(|installed| {
                    grant.issuer == identity(keys, grant.installation)
                        && grant.repos.is_subset(&installed.numbers)
                        && allowed(&installed.permissions, &grant.permissions)
                })
    });
    if tokens.grants.len() != before || current != path {
        let path = path.to_owned();
        return azuniverse_runtime::exec::spawn_blocking(move || {
            if let Err(e) = save(&path, &mut tokens) {
                eprintln!("could not compact installation grant store: {e}");
            }
            Ok(tokens)
        })
        .await
        .map_err(std::io::Error::other)?;
    }
    Ok(tokens)
}

fn save(path: &std::path::Path, tokens: &mut Tokens) -> std::io::Result<()> {
    use std::io::Write;
    tokens.dirty = true;
    let mut tmp = tempfile::Builder::new()
        .prefix(".azforge-grants-tmp-")
        .tempfile_in(
            path.parent()
                .ok_or_else(|| std::io::Error::other("invalid grant store path"))?,
        )?;
    {
        let mut out = std::io::BufWriter::new(&mut tmp);
        serde_json::to_writer(&mut out, &tokens.grants)?;
        out.flush()?;
    }
    tmp.as_file().sync_all()?;
    // Commit to one known location first. If a reader prevents replacement,
    // restart always uses this newer snapshot, never the stale one.
    let pending = path.with_extension("next");
    tmp.persist(&pending)?;
    tokens.dirty = false;
    if let Err(e) = crate::git::publish_blocking(&pending, path) {
        eprintln!("installation grants committed to pending snapshot: {e}");
    }
    Ok(())
}

// Reads check expiry against the clock, independently of housekeeping.
pub async fn reap(app: &Forge, stop: azuniverse_runtime::Shutdown) -> std::io::Result<()> {
    let interval = std::time::Duration::from_secs(app.ttl.min(60).into());
    loop {
        tokio::select! {
            ()=stop.wait()=>return Ok(()),
            ()=tokio::time::sleep(interval)=>{}
        }
        let mut tokens = app.tokens.clone().lock_owned().await;
        let now = OffsetDateTime::from(app.clock.now()).unix_timestamp();
        if !tokens.dirty && !tokens.grants.values().any(|g| g.expires <= now) {
            continue;
        }
        let path = app.token_file.clone();
        let result = azuniverse_runtime::exec::spawn_blocking(move || {
            tokens.grants.retain(|_, g| g.expires > now);
            if let Some(path) = path {
                save(&path, &mut tokens)?
            }
            Ok::<_, std::io::Error>(())
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            eprintln!("failed to persist installation grants; will retry");
        }
    }
}

// Keep the lock through replacement even if the requesting client leaves.
// The file contains SHA-256 fingerprints, never bearer values.
async fn update(app: &Forge, key: String, grant: Option<Grant>) -> Result<(), S> {
    let mut tokens = app.tokens.clone().lock_owned().await;
    let now = OffsetDateTime::from(app.clock.now()).unix_timestamp();
    let path = app.token_file.clone();
    let update = move || {
        if grant.is_none() && !tokens.grants.get(&key).is_some_and(|g| g.expires > now) {
            return Err(S::UNAUTHORIZED);
        }
        tokens.grants.retain(|_, g| g.expires > now);
        let issuing = grant.is_some();
        if let Some(grant) = grant {
            tokens.grants.insert(key.clone(), grant);
        } else {
            tokens.grants.remove(&key).ok_or(S::UNAUTHORIZED)?;
        }
        if let Some(path) = path
            && save(&path, &mut tokens).is_err()
        {
            if issuing {
                tokens.grants.remove(&key);
            } else {
                eprintln!(
                    "grant revoked in memory only; persistence failed, restart may restore it"
                );
            }
            return Err(S::INTERNAL_SERVER_ERROR);
        }
        Ok(())
    };
    if app.token_file.is_some() {
        azuniverse_runtime::exec::spawn_blocking(update)
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?
    } else {
        update()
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
    let access = installation(app, token, Some(repo.number))
        .await?
        .ok_or(S::NOT_FOUND)?;
    if write && access != Access::Write {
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
        .grants
        .get(&crate::pages::fingerprint(token.as_bytes()))
        .ok_or(S::UNAUTHORIZED)?;
    if grant.expires <= OffsetDateTime::from(app.clock.now()).unix_timestamp() {
        return Err(S::UNAUTHORIZED);
    }
    if repo.is_some_and(|n| !grant.repos.contains(&n)) {
        return Err(S::NOT_FOUND);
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
    Admin,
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
        // GitHub's app-permissions schema has several exceptional levels.
        let valid = match name.as_str() {
            "organization_copilot_requests" | "organization_events" | "organization_plan" => {
                *access == Access::Read
            }
            "workflows" | "profile" => *access == Access::Write,
            "repository_projects"
            | "organization_custom_properties"
            | "organization_external_properties_for_repos"
            | "organization_projects"
            | "enterprise_custom_properties_for_organizations" => true,
            "contents"
            | "metadata"
            | "pull_requests"
            | "statuses"
            | "issues"
            | "checks"
            | "actions"
            | "deployments"
            | "packages"
            | "discussions"
            | "administration"
            | "environments"
            | "pages"
            | "repository_hooks"
            | "secrets"
            | "security_events"
            | "members"
            | "organization_hooks"
            | "dependabot_secrets"
            | "codespaces"
            | "merge_queues"
            | "artifact_metadata"
            | "attestations"
            | "code_quality"
            | "repository_custom_properties"
            | "secret_scanning_alerts"
            | "single_file"
            | "vulnerability_alerts"
            | "custom_properties_for_organizations"
            | "organization_administration"
            | "organization_custom_roles"
            | "organization_custom_org_roles"
            | "organization_copilot_seat_management"
            | "organization_copilot_agent_settings"
            | "organization_announcement_banners"
            | "organization_personal_access_tokens"
            | "organization_personal_access_token_requests"
            | "organization_packages"
            | "organization_secrets"
            | "organization_self_hosted_runners"
            | "organization_user_blocking"
            | "email_addresses"
            | "followers"
            | "git_ssh_keys"
            | "gpg_keys"
            | "interaction_limits"
            | "starring" => *access != Access::Admin,
            _ => false,
        };
        if !valid {
            return Err(S::UNPROCESSABLE_ENTITY);
        }
    }
    Ok(())
}

fn allowed(installed: &Permissions, requested: &Permissions) -> bool {
    requested
        .iter()
        .all(|(name, level)| installed.get(name).is_some_and(|max| max >= level))
}

pub const REPOSITORY_LIMIT: usize = 500;

pub fn oversized_request() -> Reply {
    Ok((S::UNPROCESSABLE_ENTITY,Json(json!({"message":"Token request too large. Select at most 500 repositories.","status":"422"}))).into_response())
}

pub async fn issue(app: &Forge, installation: u64, body: &[u8]) -> Reply {
    let body = match body.trim_ascii() {
        b"" | b"null" => b"{}".as_slice(),
        other => other,
    };
    let req: Request = serde_json::from_slice(body).map_err(|_| S::UNPROCESSABLE_ENTITY)?;
    if req
        .repositories
        .as_ref()
        .is_some_and(|r| r.len() > REPOSITORY_LIMIT)
        || req
            .repository_ids
            .as_ref()
            .is_some_and(|r| r.len() > REPOSITORY_LIMIT)
    {
        return oversized_request();
    }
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
            issuer: identity(&app.app_keys, installation),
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
