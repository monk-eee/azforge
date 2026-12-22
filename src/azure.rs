use crate::{
    Forge, Reply,
    api::{self, Params, json_response},
    browse,
    git::Repo,
    identity,
};
use axum::{
    http::{HeaderMap, StatusCode as S, uri::Authority},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

pub fn route(path: &str) -> bool {
    matches!(
        path.split('/').find(|s| !s.is_empty()),
        Some("acme" | "defaultcollection" | "DefaultCollection")
    )
}

pub fn check_host(headers: &HeaderMap) -> Result<(), S> {
    let mut hosts = headers.get_all("host").iter();
    let authority = hosts
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<Authority>().ok())
        .ok_or(S::BAD_REQUEST)?;
    let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
    if hosts.next().is_some()
        || authority.as_str().contains('@')
        || (host.ends_with(".visualstudio.com") && host != "acme.visualstudio.com")
    {
        return Err(S::FORBIDDEN);
    }
    Ok(())
}

fn project(repo: &Repo) -> Value {
    json!({"id":format!("00000000-0000-4000-8000-{:012}",repo.number-200),"name":repo.project})
}
fn id(repo: &Repo) -> String {
    format!("00000000-0000-4000-8000-{:012}", repo.number)
}
fn metadata(app: &Forge, repo: &Repo) -> Value {
    json!({"id":id(repo),"name":repo.name,"project":project(repo),"defaultBranch":"refs/heads/main","remoteUrl":format!("{}{}",app.azure_public_url,repo.route)})
}
fn list(values: Vec<Value>) -> Reply {
    json_response(json!({"count":values.len(),"value":values}))
}

pub async fn read(app: &Forge, path: &str, token: &str, q: &Params, headers: &HeaderMap) -> Reply {
    // Only the REST collection accepts empty segments; Git was routed exactly.
    let segments: Vec<_> = path.split('/').filter(|s| !s.is_empty()).skip(1).collect();
    let (scope, resource) = match segments.as_slice() {
        ["_apis", rest @ ..] => (None, rest),
        [p, "_apis", rest @ ..] => (Some(*p), rest),
        _ => return Err(S::NOT_FOUND),
    };
    if !matches!(
        q.get("api-version").map(String::as_str),
        Some("1.0-preview.1" | "2.0-preview" | "4.1" | "6.0" | "7.0" | "7.1")
    ) {
        return Err(S::BAD_REQUEST);
    }
    let access = identity::access(app, token).await?;
    let visible: Vec<_> = app
        .repos
        .iter()
        .filter(|repo| {
            repo.project.is_some_and(|name| {
                access.allows(name, false)
                    && scope.is_none_or(|s| s == name || project(repo)["id"] == s)
            })
        })
        .collect();
    if visible.is_empty() {
        return Err(S::FORBIDDEN);
    }
    let parts = match resource {
        ["projects"] if scope.is_none() => return list(visible.into_iter().map(project).collect()),
        ["git", "repositories"] => {
            return list(visible.into_iter().map(|r| metadata(app, r)).collect());
        }
        ["git", "repositories", key, rest @ ..] => (*key, rest),
        _ => return Err(S::NOT_FOUND),
    };
    let mut matches = visible
        .into_iter()
        .filter(|r| parts.0 == r.name || parts.0 == id(r));
    let repo = matches.next().ok_or(S::NOT_FOUND)?;
    if matches.next().is_some() {
        return Err(S::CONFLICT);
    }
    let json_requested = q
        .get("$format")
        .is_some_and(|v| v.eq_ignore_ascii_case("json"))
        || q.get("includeContent")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || headers
            .get("accept")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| {
                s.split(',').any(|v| {
                    v.split(';')
                        .next()
                        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
                })
            });
    match parts.1 {
        [] => json_response(metadata(app, repo)),
        ["refs", suffix @ ..] => {
            if q.keys()
                .any(|key| !matches!(key.as_str(), "api-version" | "filter"))
                || (!suffix.is_empty() && q.contains_key("filter"))
            {
                return Err(S::BAD_REQUEST);
            }
            let raw = suffix.join("/");
            let prefix = percent_encoding::percent_decode_str(&raw)
                .decode_utf8()
                .map_err(|_| S::BAD_REQUEST)?;
            list(
                api::refs(
                    repo,
                    q.get("filter").map_or(prefix.as_ref(), String::as_str),
                )
                .await?,
            )
        }
        ["items"] => {
            let sha = revision(repo, q).await?;
            let path = q
                .get("path")
                .or(q.get("scopepath"))
                .or(q.get("scopePath"))
                .ok_or(S::BAD_REQUEST)?
                .trim_start_matches('/');
            let object = browse::object(repo, &sha, path, "blob").await?;
            let bytes = repo.bytes(&["cat-file", "blob", &object]).await?;
            if !json_requested {
                return Ok(bytes.into_response());
            }
            let content = String::from_utf8(bytes).map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)?;
            json_response(
                json!({"objectId":object,"commitId":sha,"gitObjectType":"blob","path":format!("/{path}"),"content":content}),
            )
        }
        ["blobs", sha] if browse::is_sha(sha) => {
            let bytes = repo.bytes(&["cat-file", "blob", sha]).await?;
            if !json_requested {
                return Ok(bytes.into_response());
            }
            json_response(
                json!({"objectId":sha,"size":bytes.len(),"content":STANDARD.encode(bytes),"encoding":"base64"}),
            )
        }
        ["trees", sha] if browse::is_sha(sha) => {
            let tree = repo
                .text(&["rev-parse", "--verify", &format!("{sha}^{{tree}}")])
                .await?;
            let recursive = q.get("recursive").is_some_and(|v| v == "true");
            let entries: Vec<_> = browse::tree(repo, tree.trim(), "", recursive)
                .await?
                .into_iter()
                .map(|v| {
                    json!({"relativePath":v["path"],"objectId":v["sha"],
                        "gitObjectType":v["type"],"mode":v["mode"]})
                })
                .collect();
            json_response(json!({"objectId":tree.trim(),"treeEntries":entries}))
        }
        ["commits"] => {
            if q.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "api-version"
                        | "version"
                        | "versionType"
                        | "versionDescriptor.version"
                        | "versionDescriptor.versionType"
                        | "searchCriteria.itemVersion.version"
                        | "searchCriteria.itemVersion.versionType"
                        | "$top"
                        | "$skip"
                        | "itemPath"
                        | "searchCriteria.$top"
                        | "searchCriteria.$skip"
                        | "searchCriteria.itemPath"
                )
            }) {
                return Err(S::BAD_REQUEST);
            }
            let filter = |key: &str| match (q.get(key), q.get(&format!("searchCriteria.{key}"))) {
                (Some(_), Some(_)) => Err(S::BAD_REQUEST),
                (a, b) => Ok(a.or(b)),
            };
            let top = filter("$top")?
                .map_or("50", String::as_str)
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=1000).contains(n))
                .ok_or(S::BAD_REQUEST)?;
            let skip = filter("$skip")?
                .map_or("0", String::as_str)
                .parse::<u32>()
                .map_err(|_| S::BAD_REQUEST)?;
            let sha = revision(repo, q).await?;
            let commits = browse::history(repo, &sha, top, skip, filter("itemPath")?).await?;
            list(
                commits
                    .iter()
                    .map(|c| json!({"commitId":c.sha,"comment":c.subject,"treeId":c.tree}))
                    .collect(),
            )
        }
        _ => Err(S::NOT_FOUND),
    }
}

async fn revision(repo: &Repo, q: &Params) -> Result<String, S> {
    let version = q
        .get("versionDescriptor.version")
        .or(q.get("version"))
        .or(q.get("searchCriteria.itemVersion.version"))
        .map_or("main", String::as_str);
    let kind = q
        .get("versionDescriptor.versionType")
        .or(q.get("versionType"))
        .or(q.get("searchCriteria.itemVersion.versionType"))
        .map(|s| s.to_ascii_lowercase());
    match kind.as_deref() {
        Some("branch" | "tag") => {
            let (branches, tags) = browse::refs(repo).await?;
            let refs = if kind.as_deref() == Some("branch") {
                branches
            } else {
                tags
            };
            let sha = refs
                .iter()
                .find(|r| r["name"] == version)
                .and_then(|r| r["sha"].as_str())
                .ok_or(S::NOT_FOUND)?;
            browse::resolve(repo, sha).await
        }
        None => browse::resolve(repo, version).await,
        Some("commit") if browse::is_sha(version) => browse::resolve(repo, version).await,
        _ => Err(S::BAD_REQUEST),
    }
}
