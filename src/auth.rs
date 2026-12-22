use crate::{Forge, Reply, git::Repo};
use axum::{
    Json,
    http::{HeaderMap, StatusCode as S},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

pub struct Grant {
    repos: std::collections::HashSet<u64>,
    write: bool,
    expires: OffsetDateTime,
}
pub type Tokens = HashMap<String, Grant>;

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
    installation(app, token, Some(repo.number), write).await
}

pub async fn installation(
    app: &Forge,
    token: &str,
    repo: Option<u64>,
    write: bool,
) -> Result<(), S> {
    let tokens = app.tokens.lock().await;
    let grant = tokens.get(token).ok_or(S::UNAUTHORIZED)?;
    if grant.expires <= OffsetDateTime::from(app.clock.now()) {
        return Err(S::UNAUTHORIZED);
    }
    if repo.is_some_and(|n| !grant.repos.contains(&n)) || write && !grant.write {
        return Err(S::FORBIDDEN);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(default, deserialize_with = "present")]
    repositories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    repository_ids: Option<Vec<Id>>,
    #[serde(default)]
    permissions: Permissions,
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
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Permissions {
    contents: Access,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "lowercase")]
enum Access {
    #[default]
    Read,
    Write,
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
            .map(|name| installed.names.get(name).copied().ok_or(S::FORBIDDEN))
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
    let write = matches!(req.permissions.contents, Access::Write);
    let mut tokens = app.tokens.lock().await;
    let now = OffsetDateTime::from(app.clock.now());
    tokens.retain(|_, g| g.expires > now);
    // Each live grant occupies memory until expiry or revocation. Keep the
    // grant table bounded without evicting another client's valid token.
    if tokens.len() >= 1024 {
        return Err(S::TOO_MANY_REQUESTS);
    }
    let token = uuid::Uuid::new_v4().to_string();
    let expires = (now + Duration::seconds(app.ttl.into()))
        .replace_nanosecond(0)
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let expires_at = expires
        .format(&Rfc3339)
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    tokens.insert(
        token.clone(),
        Grant {
            repos,
            write,
            expires,
        },
    );
    let grant = json!({
        "token":token, "expires_at":expires_at,
        "permissions":{"contents":if write{"write"}else{"read"}}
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
            app_key: None,
            clock: clock.clone(),
            ttl: 1,
            git: "http://127.0.0.1".into(),
            github_public_url: "http://127.0.0.1".into(),
            azure_public_url: "http://127.0.0.1".into(),
            repos: crate::git::seed(
                root.path(),
                crate::catalog::samples(),
                crate::directory::Directory::index(&crate::catalog::samples()).unwrap(),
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
