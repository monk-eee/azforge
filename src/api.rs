use crate::blob::{self, Format};
use crate::{Forge, Reply, auth, browse, git::Repo, transport};
use axum::{
    Json,
    extract::{Query, Request},
    http::{Method, StatusCode as S},
    response::IntoResponse,
};
use serde_json::{Value, json};
use std::collections::HashMap;

pub type Params = HashMap<String, String>;
pub fn json_response(value: Value) -> Reply {
    Ok(Json(value).into_response())
}

/// Writes each row as soon as it is made, so that a long list isn't held once as
/// values and again as text.
pub fn json_rows(start: &str, rows: impl Iterator<Item = Value>, end: &str) -> Reply {
    let mut out = start.as_bytes().to_vec();
    for (i, row) in rows.enumerate() {
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, &row).map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    }
    out.extend_from_slice(end.as_bytes());
    Ok(([("content-type", "application/json")], out).into_response())
}

pub enum List {
    Refs,
    Items,
    Tree(String),
}

// Neither Azure Items/Trees nor GitHub matching references defines a cursor.
// Serialize only the next chunk; send Azure's count after the final row.
pub async fn whole_list(
    rows: impl futures_util::Stream<Item = std::io::Result<Value>> + Send + 'static,
    shape: List,
) -> Reply {
    use futures_util::{StreamExt, TryStreamExt, stream};
    let prefix = match &shape {
        List::Items => b"{\"value\":[".to_vec(),
        List::Refs => vec![b'['],
        List::Tree(sha) => format!("{{\"objectId\":\"{sha}\",\"treeEntries\":[").into_bytes(),
    };
    let count_items = matches!(shape, List::Items);
    let tree = matches!(shape, List::Tree(_));
    let chunks = stream::try_unfold(
        Some((Box::pin(rows), 0usize, prefix)),
        move |state| async move {
            let Some((mut rows, mut count, mut out)) = state else {
                return Ok::<_, std::io::Error>(None);
            };
            while let Some(row) = rows.try_next().await? {
                if count > 0 {
                    out.push(b',')
                }
                serde_json::to_writer(&mut out, &row)?;
                count += 1;
                if out.len() >= 32 * 1024 {
                    return Ok(Some((out, Some((rows, count, Vec::new())))));
                }
            }
            out.push(b']');
            if count_items {
                out.extend_from_slice(format!(",\"count\":{count}}}").as_bytes())
            } else if tree {
                out.push(b'}');
            }
            Ok(Some((out, None)))
        },
    );
    let mut chunks = Box::pin(chunks);
    let first = chunks
        .next()
        .await
        .ok_or(S::INTERNAL_SERVER_ERROR)?
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::FileTooLarge => crate::browse::TOO_LARGE,
            _ => S::INTERNAL_SERVER_ERROR,
        })?;
    Ok((
        [("content-type", "application/json")],
        axum::body::Body::from_stream(stream::once(async { Ok(first) }).chain(chunks)),
    )
        .into_response())
}

pub async fn handle(app: &crate::Shared, req: Request) -> Reply {
    let publication = req
        .extensions()
        .get::<transport::Publication>()
        .inspect(|state| state.reset())
        .cloned();
    if req.method() == Method::GET && req.uri().path() == "/readyz" {
        return Ok(S::OK.into_response());
    }
    let (parts, body) = req.into_parts();
    let tls = parts.extensions.get::<transport::TlsName>();
    let host = match crate::hosts::admit(app, &parts) {
        Ok(host) => host,
        Err((status, message)) => return Ok(crate::problem(parts.uri.path(), status, message)),
    };
    let canonical = crate::azure::canonical_path(app, parts.uri.path(), &host)?;
    // Octokit.NET treats a custom API host as GitHub Enterprise. Keep the
    // alias strictly on repository REST routes, never on Git or Azure URLs.
    let (prefix, path) = match canonical.strip_prefix("/api/v3") {
        Some(rest) if rest.starts_with("/repos/") => ("/api/v3", rest),
        _ => ("", canonical.as_ref()),
    };
    let git_request = crate::catalog::git_request(&app.repos, path)?;
    if let Some(name) = tls {
        let azure = git_request.map_or_else(
            || crate::azure::route(path),
            |(repo, _)| repo.project.is_some(),
        );
        crate::hosts::check_provider(app, name, &host, azure)?;
    }
    let repository = path.strip_prefix("/repos/").and_then(|s| {
        let (owner, rest) = s.split_once('/')?;
        let (name, op) = rest.split_once('/').unwrap_or((rest, ""));
        Some((owner, name, op))
    });
    let installation_route = git_request.is_some_and(|(repo, _)| repo.project.is_none())
        || matches!(path, "/installation/token" | "/rate_limit")
        || repository.is_some_and(|(_, _, op)| op != "installation");
    let token = auth::credential(&parts.headers, installation_route)?;
    let Query(q) = Query::<Params>::try_from_uri(&parts.uri).map_err(|_| S::BAD_REQUEST)?;
    let method = parts.method;
    if let Some((repo, tail)) = git_request {
        let advertise = tail == "/info/refs" && method == Method::GET;
        let service = if advertise {
            q.get("service").ok_or(S::BAD_REQUEST)?.as_str()
        } else if method == Method::POST {
            tail.strip_prefix('/').ok_or(S::NOT_FOUND)?
        } else {
            return Err(S::NOT_FOUND);
        };
        let write = match service {
            "git-receive-pack" => true,
            "git-upload-pack" => false,
            _ => return Err(S::NOT_FOUND),
        };
        match auth::authorize(app, repo, &token, write).await {
            Err(S::NOT_FOUND) if repo.project.is_none() => {
                return Ok((S::FORBIDDEN, "Repository not found.\n").into_response());
            }
            Err(S::FORBIDDEN) if write && repo.project.is_none() => {
                return Ok(
                    (S::FORBIDDEN, "Write access to repository not granted.\n").into_response()
                );
            }
            result => result?,
        }
        if !advertise && !transport::is_git(&parts.headers, service) {
            return Err(S::UNSUPPORTED_MEDIA_TYPE);
        }
        let input = transport::git_body(
            &parts.headers,
            body,
            publication.ok_or(S::INTERNAL_SERVER_ERROR)?,
        )?;
        let v2 = !write
            && parts
                .headers
                .get("git-protocol")
                .is_some_and(|v| v == "version=2");
        return repo
            .rpc(write, advertise, v2, input, app.clone(), token)
            .await;
    }
    if method == Method::DELETE && path == "/installation/token" {
        auth::revoke(app, &token).await?;
        return Ok(S::NO_CONTENT.into_response());
    }
    if method == Method::POST
        && let Some(id) = path
            .strip_prefix("/app/installations/")
            .and_then(|s| s.strip_suffix("/access_tokens"))
    {
        let id = id.parse().map_err(|_| S::NOT_FOUND)?;
        crate::app_jwt::authorize(app, &parts.headers, &token, id)?;
        // Allow 500 JSON-escaped names plus permissions. Reject oversized
        // selectors as validation errors, not Git payload errors.
        let bytes = match transport::bounded(body, auth::REPOSITORY_LIMIT * 1024).await {
            Err(S::PAYLOAD_TOO_LARGE) => return auth::oversized_request(),
            result => result?,
        };
        crate::app_jwt::authorize(app, &parts.headers, &token, id)?;
        return auth::issue(app, id, &bytes).await;
    }
    if method == Method::OPTIONS && crate::azure::route(path) {
        return crate::azure::locations(app, path, &token).await;
    }
    if method == Method::POST
        && crate::azure::route(path)
        && path
            .rsplit('/')
            .next()
            .is_some_and(|p| p.eq_ignore_ascii_case("commitsbatch"))
    {
        return crate::azure::read(app, path, &token, &q, &parts.headers, Some(body)).await;
    }
    if method != Method::GET {
        return Err(S::METHOD_NOT_ALLOWED);
    }
    if path == "/rate_limit" {
        auth::installation(app, &token, None).await?;
        let rate = json!({"limit":5000,"remaining":5000,"used":0,"reset":app.clock.now_millis()/1000+3600});
        return json_response(json!({"rate":rate,"resources":{"core":rate,"graphql":rate}}));
    }
    if let Some(account) = path
        .strip_prefix("/orgs/")
        .or_else(|| path.strip_prefix("/users/"))
        .and_then(|p| p.strip_suffix("/installation"))
    {
        return installation(app, account, &parts.headers, &token);
    }
    if let Some((owner, name, op)) = repository {
        let repo = app
            .repos
            .route(&format!("/{owner}/{name}"))
            .filter(|r| r.name.eq_ignore_ascii_case(name) && r.project.is_none())
            .ok_or(S::NOT_FOUND)?;
        if op == "installation" {
            return installation(app, owner, &parts.headers, &token);
        }
        let access = auth::installation(app, &token, Some(repo.number)).await?;
        if op.is_empty() {
            let full_name = format!("{}/{}", repo.owner, repo.name);
            return json_response(
                json!({"id":repo.number,"name":repo.name,"full_name":full_name,
                "owner":{"login":repo.owner,"type":"Organization","html_url":format!("{}/{}",app.github_public_url,repo.owner)},
                "permissions":{"admin":false,"maintain":false,"push":access==Some(auth::Access::Write),"triage":false,"pull":access.is_some()},
                "private":true,"archived":false,"html_url":format!("{}/{full_name}",app.github_public_url),
                "default_branch":repo.default_branch,"clone_url":format!("{}{}",app.github_public_url,repo.route)}),
            );
        }
        if access.is_none() {
            return Err(S::FORBIDDEN);
        }
        return github(app, repo, op, &q, prefix).await;
    }
    if crate::azure::route(path) {
        return crate::azure::read(app, path, &token, &q, &parts.headers, None).await;
    }
    Err(S::NOT_FOUND)
}

fn installation(app: &Forge, owner: &str, headers: &axum::http::HeaderMap, token: &str) -> Reply {
    let id = app
        .repos
        .directory
        .owners
        .get(&owner.to_ascii_lowercase())
        .ok_or(S::NOT_FOUND)?;
    crate::app_jwt::authorize(app, headers, token, *id)?;
    let group = app
        .repos
        .directory
        .installations
        .get(id)
        .ok_or(S::NOT_FOUND)?;
    json_response(
        json!({"id":id,"app_id":crate::app_jwt::app_id(app,*id),"account":{"login":group.owner},"permissions":group.permissions}),
    )
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filters {
    pub author: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

pub fn history_filters(
    author: Option<&str>,
    since: Option<&str>,
    until: Option<&str>,
) -> Result<Filters, S> {
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};
    if author.is_some_and(|a| a.is_empty() || a.contains(['\r', '\n', '\0', '<', '>'])) {
        return Err(S::BAD_REQUEST);
    }
    let parse = |value: &str| {
        let instant = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| S::BAD_REQUEST)?;
        if !(1970..=2099).contains(&instant.year()) {
            return Err(S::BAD_REQUEST);
        }
        Ok(instant)
    };
    Ok(Filters {
        author: author.map(str::to_ascii_lowercase),
        since: since
            .map(parse)
            .transpose()?
            .map(|t| t.unix_timestamp() + i64::from(t.nanosecond() != 0)),
        until: until.map(parse).transpose()?.map(|t| t.unix_timestamp()),
    })
}

async fn github(app: &Forge, repo: &Repo, op: &str, q: &Params, prefix: &str) -> Reply {
    let url = format!(
        "{}{prefix}/repos/{}/{}/{op}",
        app.github_api_public_url, repo.owner, repo.name
    );
    let page = crate::pages::Github::new(q, if op.starts_with("commits/") { 300 } else { 30 })?;
    if op == "commits" {
        if q.keys().any(|key| {
            !matches!(
                key.as_str(),
                "sha" | "per_page" | "page" | "path" | "author" | "since" | "until"
            )
        }) {
            return Err(S::BAD_REQUEST);
        }
        let sha = browse::resolve(
            repo,
            q.get("sha")
                .map_or(repo.default_branch.as_str(), String::as_str),
        )
        .await?;
        let param = |name: &str| q.get(name).map(String::as_str);
        let filters = history_filters(param("author"), param("since"), param("until"))?;
        let path = q.get("path");
        let (commits, total) = browse::github_page(repo, &sha, &page, path, &filters).await?;
        let rows = commits.into_iter().map(|c| github_commit(app, repo, &c));
        return page.links(&url, q, json_rows("[", rows, "]")?, total);
    }
    if let Some(range) = op.strip_prefix("compare/") {
        return compare(app, repo, range, q, &url).await;
    }
    if let Some(sha) = op
        .strip_prefix("git/blobs/")
        .filter(|sha| browse::is_sha(sha))
    {
        return blob::reply(repo, sha, Format::Base64(json!({"sha":sha}))).await;
    }
    if let Some(raw) = op
        .strip_prefix("git/ref/")
        .or_else(|| op.strip_prefix("git/refs/"))
        .or_else(|| op.strip_prefix("git/matching-refs/"))
    {
        let name = percent_encoding::percent_decode_str(raw)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        if op.starts_with("git/ref/") {
            let (kind, short) = name.split_once('/').ok_or(S::NOT_FOUND)?;
            let namespace = match kind {
                "heads" => "heads",
                "tags" => "tags",
                _ => return Err(S::NOT_FOUND),
            };
            let sha = crate::objects::resolve(repo, short, Some(namespace)).await?;
            return json_response(
                json!({"ref":format!("refs/{name}"),"object":{"type":"commit","sha":sha}}),
            );
        }
        let result = crate::objects::refs(repo, &name, 0, usize::MAX).await?;
        let items = result
            .rows
            .into_iter()
            .map(|(name, sha)| json!({"ref":name,"object":{"type":"commit","sha":sha}}));
        return whole_list(futures_util::stream::iter(items.map(Ok)), List::Refs).await;
    }
    if let Some(path) = op
        .strip_prefix("contents/")
        .or_else(|| (op == "contents").then_some(""))
    {
        let sha = browse::resolve(
            repo,
            q.get("ref")
                .map_or(repo.default_branch.as_str(), String::as_str),
        )
        .await?;
        let path = percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        let path = path.trim_end_matches('/');
        let object = if path.is_empty() {
            None
        } else {
            match browse::entry(repo, &sha, path).await? {
                (id, "commit") => {
                    return json_response(
                        json!({"type":"submodule","path":path,"name":path.rsplit('/').next(),"sha":id,"size":0,"download_url":null}),
                    );
                }
                (_, "tree") => None,
                (id, _) => Some(id),
            }
        };
        let Some(object) = object else {
            // The contents API returns up to 1,000 children per directory.
            let page = crate::pages::Github::new(q, 1000)?;
            let (entries, more) = browse::tree(
                repo,
                &sha,
                path,
                false,
                page.skip as usize,
                page.size as usize,
            )
            .await?;
            return page.reply(&url,q,Value::Array(entries.iter().map(|e|json!({"type":e["kind"],"path":e["path"],"name":e["name"],"sha":e["sha"]})).collect()),more);
        };
        return blob::reply(
            repo,
            &object,
            Format::Base64(
                json!({"sha":object,"type":"file","path":path,"name":path.rsplit('/').next()}),
            ),
        )
        .await;
    }
    if let Some(reference) = op.strip_prefix("commits/") {
        let reference = percent_encoding::percent_decode_str(reference)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        let commit = crate::changes::one(repo, &reference).await?;
        let files = crate::changes::files(
            repo,
            commit.parents.first().map(String::as_str),
            &commit.sha,
            page.skip,
            page.size,
        )
        .await?;
        let mut result = github_commit(app, repo, &commit);
        result["files"] = files.rows.into();
        return page.reply(&url, q, result, files.total);
    }
    if let Some(reference) = op.strip_prefix("git/trees/") {
        let reference = percent_encoding::percent_decode_str(reference)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        let tree = if browse::is_sha(&reference) {
            reference.into_owned()
        } else {
            browse::resolve(repo, &reference).await?
        };
        let page = crate::pages::Github::new(q, 100_000)?;
        let start = format!("{{\"sha\":\"{tree}\",\"tree\":[").into_bytes();
        let (mut body, total) = crate::objects::tree_json(
            repo,
            &tree,
            q.contains_key("recursive"),
            page.skip as usize,
            page.size as usize,
            start,
        )
        .await?;
        body.extend_from_slice(format!("],\"truncated\":{}}}", page.more(total)).as_bytes());
        let response = ([("content-type", "application/json")], body).into_response();
        return page.links(&url, q, response, total);
    }
    if op == "branches" {
        let branches =
            crate::objects::refs(repo, "heads/", page.skip as usize, page.size as usize).await?;
        return page.reply(
            &url,
            q,
            Value::Array(
                branches.rows
                    .into_iter()
                    .map(|(name,sha)| json!({"name":name.trim_start_matches("refs/heads/"),"commit":{"sha":sha}}))
                    .collect(),
            ),
            branches.total,
        );
    }
    Err(S::NOT_FOUND)
}

fn github_commit(app: &Forge, repo: &Repo, c: &browse::Commit) -> Value {
    let html = format!(
        "{}/{}/{}/commit",
        app.github_public_url, repo.owner, repo.name
    );
    let api = format!(
        "{}/repos/{}/{}/commits",
        app.github_api_public_url, repo.owner, repo.name
    );
    let parents = c
        .parents
        .iter()
        .map(|p| json!({"sha":p,"url":format!("{api}/{p}"),"html_url":format!("{html}/{p}")}))
        .collect::<Vec<_>>();
    json!({"sha":c.sha,"html_url":format!("{html}/{}",c.sha),"url":format!("{api}/{}",c.sha),
        "parents":parents,"commit":{"message":c.message,"tree":{"sha":c.tree},"author":c.author_json(),"committer":c.committer}})
}

async fn compare(app: &Forge, repo: &Repo, range: &str, q: &Params, url: &str) -> Reply {
    let range = percent_encoding::percent_decode_str(range)
        .decode_utf8()
        .map_err(|_| S::BAD_REQUEST)?;
    let (base, head) = range.split_once("...").ok_or(S::BAD_REQUEST)?;
    let base = browse::resolve(repo, base).await?;
    let head = browse::resolve(repo, head).await?;
    let common = repo.text(&["merge-base", &base, &head]).await?;
    let counts = repo
        .text(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base}...{head}"),
        ])
        .await?;
    let mut counts = counts.split_ascii_whitespace();
    let mut next = || {
        counts
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or(S::INTERNAL_SERVER_ERROR)
    };
    let (behind, ahead) = (next()?, next()?);
    let status = match (behind, ahead) {
        (0, 0) => "identical",
        (0, _) => "ahead",
        (_, 0) => "behind",
        _ => "diverged",
    };
    // Following the default Link must skip all 250 commits on the first page.
    let page = crate::pages::Github::new(q, 250)?;
    let remaining = ahead.saturating_sub(page.skip as usize);
    let count = remaining.min(page.size as usize);
    let commits = browse::history(
        repo,
        &format!("{base}..{head}"),
        count as u32,
        (remaining - count).try_into().map_err(|_| S::BAD_REQUEST)?,
        None,
    )
    .await?;
    let mut commits = commits
        .into_iter()
        .map(|c| github_commit(app, repo, &c))
        .collect::<Vec<_>>();
    commits.reverse();
    // Compare exposes the first 300 changed files on the first page only.
    let files = if page.skip == 0 {
        crate::changes::files(repo, Some(common.trim()), &head, 0, 300)
            .await?
            .rows
    } else {
        Vec::new()
    };
    page.reply(url,q,
        json!({"html_url":format!("{}/{}/{}/compare/{range}",app.github_public_url,repo.owner,repo.name),"status":status,"ahead_by":ahead,"behind_by":behind,"total_commits":ahead,"commits":commits,"base_commit":{"sha":base},"merge_base_commit":{"sha":common.trim()},"files":files}),
        ahead)
}
