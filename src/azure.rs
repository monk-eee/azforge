use crate::blob::{self, Format};
use crate::{
    Forge, Reply,
    api::{Params, json_response},
    browse,
    git::Repo,
    identity,
};
use axum::http::{HeaderMap, StatusCode as S, uri::Authority};
use serde_json::{Value, json};

pub fn route(path: &str) -> bool {
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    if matches!(parts.next(), Some("repos" | "users" | "orgs" | "app")) {
        return false;
    }
    parts.next() == Some("_apis") || matches!(parts.next(), Some("_apis" | "_git"))
}

pub fn host(headers: &HeaderMap) -> Result<String, S> {
    let mut hosts = headers.get_all("host").iter();
    let authority = hosts
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<Authority>().ok())
        .ok_or(S::BAD_REQUEST)?;
    let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
    if hosts.next().is_some() || authority.as_str().contains('@') {
        return Err(S::FORBIDDEN);
    }
    Ok(host)
}

pub fn canonical_path<'a>(
    app: &Forge,
    path: &'a str,
    host: &str,
) -> Result<std::borrow::Cow<'a, str>, S> {
    if !route(path) {
        return Ok(path.into());
    }
    let (first, tail) = path
        .trim_start_matches('/')
        .split_once('/')
        .ok_or(S::NOT_FOUND)?;
    let directory = &app.repos.directory;
    let legacy = host
        .strip_suffix(".visualstudio.com")
        .map(|org| directory.host_org(org).ok_or(S::FORBIDDEN))
        .transpose()?;
    if first.eq_ignore_ascii_case("defaultcollection") {
        let org = legacy
            .or_else(|| directory.only_org())
            .ok_or(S::FORBIDDEN)?;
        return Ok(format!("/{org}/{tail}").into());
    }
    if legacy.is_some_and(|org| !org.eq_ignore_ascii_case(first)) {
        return Err(S::FORBIDDEN);
    }
    Ok(path.into())
}

fn project(repo: &Repo) -> Value {
    json!({"id":repo.project_id,"name":repo.project})
}
fn metadata(app: &Forge, repo: &Repo) -> Value {
    json!({"id":repo.azure_id(),"name":repo.name,"project":project(repo),"defaultBranch":format!("refs/heads/{}",repo.default_branch),"remoteUrl":format!("{}{}",app.azure_public_url,repo.route)})
}
fn list(values: Vec<Value>) -> Reply {
    json_response(json!({"count":values.len(),"value":values}))
}

// Resource IDs are the stable operation identifiers used by Azure DevOps Git clients.
pub async fn locations(app: &Forge, path: &str, token: &str) -> Reply {
    let org = path
        .strip_prefix('/')
        .and_then(|p| p.strip_suffix("/_apis/git"))
        .filter(|s| !s.contains('/'))
        .ok_or(S::METHOD_NOT_ALLOWED)?;
    let access = identity::access(app, token).await?;
    app.repos
        .directory
        .azure(app.repos.rows(), org, None, None, &access)?;
    let resources = [
        (
            "5bf884f5-3e07-42e9-afb8-1b872267bf16",
            "changes",
            "commits/{commitId}/changes",
            1,
        ),
        (
            "c2570c3b-5b3f-41b8-98bf-5407bfde8d58",
            "commits",
            "commits/{commitId}",
            2,
        ),
        (
            "6400dfb2-0bcb-462b-b992-5a57f8f1416c",
            "commitsbatch",
            "commitsbatch",
            2,
        ),
        (
            "615588d5-c0c7-4b88-88f8-e625306446e8",
            "diffs",
            "diffs/commits",
            1,
        ),
        ("fb93c0db-47ed-4a31-8c20-47552878fb44", "items", "items", 1),
    ];
    list(resources.into_iter().map(|(id, name, suffix, version)| json!({
        "id":id, "area":"git", "resourceName":name, "resourceVersion":version,
        "minVersion":"7.1", "maxVersion":"7.1", "releasedVersion":"7.1",
        "routeTemplate":format!("{{project}}/_apis/git/repositories/{{repositoryId}}/{suffix}")
    })).collect())
}

pub async fn read(
    app: &Forge,
    path: &str,
    token: &str,
    q: &Params,
    headers: &HeaderMap,
    body: Option<axum::body::Body>,
) -> Reply {
    // Only the REST collection accepts empty segments; Git was routed exactly.
    let mut pieces = path.split('/').filter(|s| !s.is_empty());
    let org = pieces.next().ok_or(S::NOT_FOUND)?;
    let segments: Vec<_> = pieces.collect();
    let (scope, resource) = match segments.as_slice() {
        ["_apis", rest @ ..] => (None, rest),
        [p, "_apis", rest @ ..] => (Some(*p), rest),
        _ => return Err(S::NOT_FOUND),
    };
    let version = q.get("api-version").map(String::as_str).or_else(|| {
        headers
            .get("accept")?
            .to_str()
            .ok()?
            .split(',')
            .find_map(|entry| {
                let mut fields = entry.split(';');
                if !fields
                    .next()?
                    .trim()
                    .eq_ignore_ascii_case("application/json")
                {
                    return None;
                }
                fields.find_map(|s| s.trim().strip_prefix("api-version="))
            })
    });
    if !matches!(
        version,
        Some("1.0-preview.1" | "2.0-preview" | "4.1" | "6.0" | "7.0" | "7.1")
    ) {
        return Err(S::BAD_REQUEST);
    }
    let access = identity::access(app, token).await?;
    let key = match resource {
        ["git", "repositories", k, ..] => Some(*k),
        _ => None,
    };
    let visible = app
        .repos
        .directory
        .azure(app.repos.rows(), org, scope, key, &access)?;
    let rest = match resource {
        ["projects"] if scope.is_none() => {
            let mut seen = std::collections::HashSet::new();
            return list(
                visible
                    .into_iter()
                    .filter(|r| seen.insert(&r.project_id))
                    .map(project)
                    .collect(),
            );
        }
        ["git", "repositories"] => {
            return list(visible.into_iter().map(|r| metadata(app, r)).collect());
        }
        ["git", "repositories", _, rest @ ..] => rest,
        _ => return Err(S::NOT_FOUND),
    };
    let mut matches = visible.into_iter();
    let repo = matches.next().ok_or(S::NOT_FOUND)?;
    if matches.next().is_some() {
        return Err(S::CONFLICT);
    }
    if let Some(body) = body {
        if !matches!(rest,[op] if op.eq_ignore_ascii_case("commitsbatch")) {
            return Err(S::METHOD_NOT_ALLOWED);
        }
        let bytes = crate::transport::bounded(body, 50_000 * 64).await?;
        let batch = serde_json::from_slice(&bytes).map_err(|_| S::BAD_REQUEST)?;
        crate::auth::authorize(app, repo, token, false).await?;
        return crate::changes::batch(app, repo, q, batch).await;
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
    match rest {
        [] => json_response(metadata(app, repo)),
        ["commits", id] if browse::is_sha(id) => crate::changes::commit(app, repo, id, q).await,
        ["commits", id, "changes"] if browse::is_sha(id) => {
            crate::changes::commit_changes(repo, id, q).await
        }
        ["diffs", "commits"] => crate::changes::diff(repo, q).await,
        ["refs", suffix @ ..] => {
            if q.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "api-version" | "filter" | "$top" | "continuationToken"
                )
            }) || (!suffix.is_empty() && q.contains_key("filter"))
            {
                return Err(S::BAD_REQUEST);
            }
            let raw = suffix.join("/");
            let prefix = percent_encoding::percent_decode_str(&raw)
                .decode_utf8()
                .map_err(|_| S::BAD_REQUEST)?;
            let top = q
                .get("$top")
                .map_or("1000", String::as_str)
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=1000).contains(n))
                .ok_or(S::BAD_REQUEST)?;
            let (page, next) = crate::pages::ref_page(
                repo,
                q.get("filter").map_or(prefix.as_ref(), String::as_str),
                q,
                "continuationToken",
                top,
            )
            .await?;
            let mut response = list(
                page.rows
                    .into_iter()
                    .map(|(name, sha)| json!({"name":name,"objectId":sha}))
                    .collect(),
            )?;
            if page.more {
                let fingerprint = page.snapshot;
                response.headers_mut().insert(
                    "x-ms-continuationtoken",
                    format!("{fingerprint}.{next}")
                        .parse()
                        .map_err(|_| S::INTERNAL_SERVER_ERROR)?,
                );
            }
            Ok(response)
        }
        ["items"] => {
            let sha = revision(repo, q).await?;
            let path = q
                .get("path")
                .or(q.get("scopepath"))
                .or(q.get("scopePath"))
                .map_or("", String::as_str)
                .trim_matches('/');
            let (object, kind) = if path.is_empty() {
                let tree = repo
                    .text(&["rev-parse", "--verify", &format!("{sha}^{{tree}}")])
                    .await?;
                (tree.trim().to_owned(), "tree")
            } else {
                browse::entry(repo, &sha, path).await?
            };
            let mut item = json!({"objectId":object,"commitId":sha,"gitObjectType":kind,"path":format!("/{path}")});
            if kind == "tree" {
                item["isFolder"] = true.into();
                if q.contains_key("path") {
                    return json_response(item);
                }
                let mut entries = vec![item];
                let level = q.get("recursionLevel").map(|v| v.to_ascii_lowercase());
                let recursive = match level.as_deref() {
                    None | Some("none" | "0") => return list(entries),
                    Some("onelevel" | "1") => false,
                    Some("full" | "120") => true,
                    _ => return Err(S::BAD_REQUEST),
                };
                let snapshot =
                    crate::pages::fingerprint(format!("items:{sha}:{path}:{recursive}").as_bytes());
                let start = crate::pages::cursor(q, "continuationToken", &snapshot)?;
                if start != 0 {
                    entries.clear();
                }
                let (rows, total) = browse::tree(repo, &sha, path, recursive, start, 1000).await?;
                let next = start.saturating_add(rows.len());
                for row in rows {
                    let mut child = json!({"path":format!("/{}",row["path"].as_str().ok_or(S::INTERNAL_SERVER_ERROR)?),"commitId":sha,"gitObjectType":row["type"],"objectId":row["sha"]});
                    if row["type"] == "tree" {
                        child["isFolder"] = true.into();
                    }
                    entries.push(child);
                }
                let mut response = list(entries)?;
                if next < total {
                    response.headers_mut().insert(
                        "x-ms-continuationtoken",
                        format!("{snapshot}.{next}")
                            .parse()
                            .map_err(|_| S::INTERNAL_SERVER_ERROR)?,
                    );
                }
                return Ok(response);
            }
            if kind == "commit" {
                return if q.contains_key("path") {
                    json_response(item)
                } else {
                    list(vec![item])
                };
            }
            let format = if json_requested {
                Format::Text(item)
            } else {
                Format::Raw
            };
            blob::reply(repo, &object, format).await
        }
        ["blobs", sha] if browse::is_sha(sha) => {
            let format = if json_requested {
                Format::Base64(json!({"objectId":sha}))
            } else {
                Format::Raw
            };
            blob::reply(repo, sha, format).await
        }
        ["trees", sha] if browse::is_sha(sha) => {
            let tree = repo
                .text(&["rev-parse", "--verify", &format!("{sha}^{{tree}}")])
                .await?;
            let recursive = q.get("recursive").is_some_and(|v| v == "true");
            let snapshot = crate::pages::fingerprint(format!("{tree}:{recursive}").as_bytes());
            let start = crate::pages::cursor(q, "continuationToken", &snapshot)?;
            let top = q
                .get("$top")
                .map_or("1000", String::as_str)
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=1000).contains(n))
                .ok_or(S::BAD_REQUEST)?;
            let (rows, total) = browse::tree(repo, tree.trim(), "", recursive, start, top).await?;
            let entries: Vec<_> = rows
                .into_iter()
                .map(|v| {
                    json!({"relativePath":v["path"],"objectId":v["sha"],
                        "gitObjectType":v["type"],"mode":v["mode"]})
                })
                .collect();
            let mut response =
                json_response(json!({"objectId":tree.trim(),"treeEntries":entries}))?;
            if total > start.saturating_add(top) {
                response.headers_mut().insert(
                    "x-ms-continuationtoken",
                    format!("{snapshot}.{}", start + top)
                        .parse()
                        .map_err(|_| S::INTERNAL_SERVER_ERROR)?,
                );
            }
            Ok(response)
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
                        | "author"
                        | "fromDate"
                        | "toDate"
                        | "searchCriteria.author"
                        | "searchCriteria.fromDate"
                        | "searchCriteria.toDate"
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
            let filters = crate::api::history_filters(
                filter("author")?.map(String::as_str),
                filter("fromDate")?.map(String::as_str),
                filter("toDate")?.map(String::as_str),
            )?;
            let commits =
                browse::filtered(repo, &sha, top, skip, filter("itemPath")?, &filters).await?;
            list(commits.iter().map(|c| c.azure(app, repo)).collect())
        }
        _ => Err(S::NOT_FOUND),
    }
}

async fn revision(repo: &Repo, q: &Params) -> Result<String, S> {
    let version = q
        .get("versionDescriptor.version")
        .or(q.get("version"))
        .or(q.get("searchCriteria.itemVersion.version"))
        .map_or(repo.default_branch.as_str(), String::as_str);
    let kind = q
        .get("versionDescriptor.versionType")
        .or(q.get("versionType"))
        .or(q.get("searchCriteria.itemVersion.versionType"))
        .map(|s| s.to_ascii_lowercase());
    resolve(repo, version, kind.as_deref()).await
}

pub async fn resolve(repo: &Repo, version: &str, kind: Option<&str>) -> Result<String, S> {
    match kind.map(str::to_ascii_lowercase).as_deref() {
        Some("branch" | "0") => crate::objects::resolve(repo, version, Some("heads")).await,
        Some("tag" | "1") => crate::objects::resolve(repo, version, Some("tags")).await,
        None => browse::resolve(repo, version).await,
        Some("commit" | "2") if browse::is_sha(version) => browse::resolve(repo, version).await,
        _ => Err(S::BAD_REQUEST),
    }
}
