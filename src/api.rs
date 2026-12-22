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
    let canonical = crate::azure::canonical_path(app, parts.uri.path(), &parts.headers)?;
    let path = canonical.as_ref();
    let git_request = crate::catalog::git_request(&app.repos, path)?;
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
        auth::authorize(app, repo, &token, write).await?;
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
        if app.tokens.lock().await.remove(&token).is_none() {
            return Err(S::UNAUTHORIZED);
        }
        return Ok(S::NO_CONTENT.into_response());
    }
    if method == Method::POST
        && let Some(id) = path
            .strip_prefix("/app/installations/")
            .and_then(|s| s.strip_suffix("/access_tokens"))
    {
        crate::app_jwt::authorize(app, &parts.headers, &token)?;
        // Token options are parsed as a single JSON object, not a Git stream.
        let bytes = transport::bounded(body, 16384).await?;
        crate::app_jwt::authorize(app, &parts.headers, &token)?;
        return auth::issue(app, id.parse().map_err(|_| S::NOT_FOUND)?, &bytes).await;
    }
    if method != Method::GET {
        return Err(S::METHOD_NOT_ALLOWED);
    }
    if path == "/rate_limit" {
        auth::installation(app, &token, None, false).await?;
        let rate = json!({"limit":5000,"remaining":5000,"used":0,"reset":app.clock.now_millis()/1000+3600});
        return json_response(json!({"rate":rate,"resources":{"core":rate,"graphql":rate}}));
    }
    if let Some(account) = path
        .strip_prefix("/orgs/")
        .or_else(|| path.strip_prefix("/users/"))
        .and_then(|p| p.strip_suffix("/installation"))
    {
        crate::app_jwt::authorize(app, &parts.headers, &token)?;
        return installation(app, account);
    }
    if let Some((owner, name, op)) = repository {
        let repo = app
            .repos
            .route(&format!("/{owner}/{name}"))
            .filter(|r| r.name == name && r.project.is_none())
            .ok_or(S::NOT_FOUND)?;
        if op == "installation" {
            crate::app_jwt::authorize(app, &parts.headers, &token)?;
            return installation(app, owner);
        }
        auth::authorize(app, repo, &token, false).await?;
        return github(app, repo, op, &q).await;
    }
    if crate::azure::route(path) {
        return crate::azure::read(app, path, &token, &q, &parts.headers).await;
    }
    Err(S::NOT_FOUND)
}

fn installation(app: &Forge, owner: &str) -> Reply {
    let id = app.repos.directory.owners.get(owner).ok_or(S::NOT_FOUND)?;
    json_response(
        json!({"id":id,"app_id":1,"account":{"login":owner},"permissions":{"contents":"write"}}),
    )
}

async fn github(app: &Forge, repo: &Repo, op: &str, q: &Params) -> Reply {
    let url = format!(
        "{}/repos/{}/{}/{op}",
        app.github_public_url, repo.owner, repo.name
    );
    let page = crate::pages::Github::new(q, 30)?;
    if op.is_empty() {
        return json_response(
            json!({"id":repo.number,"name":repo.name,"full_name":format!("{}/{}",repo.owner,repo.name),"default_branch":repo.default_branch,"clone_url":format!("{}{}",app.github_public_url,repo.route)}),
        );
    }
    if op == "commits" {
        if q.keys()
            .any(|key| !matches!(key.as_str(), "sha" | "per_page" | "page" | "path"))
        {
            return Err(S::BAD_REQUEST);
        }
        let sha = browse::resolve(
            repo,
            q.get("sha")
                .map_or(repo.default_branch.as_str(), String::as_str),
        )
        .await?;
        // Asking for a second match can double a cold path walk. Prove
        // whether the link is needed from the first match when possible.
        if page.size == 1
            && page.skip == 0
            && let Some(path) = q.get("path").filter(|p| !p.trim_matches('/').is_empty())
        {
            let commits = browse::history(repo, &sha, 1, 0, Some(path)).await?;
            let more = match commits.first() {
                Some(row) => {
                    crate::objects::earlier_change(repo, &row.sha, path.trim_matches('/')).await?
                }
                None => Some(false),
            };
            if let Some(more) = more {
                return page.reply(&url, q, Value::Array(github_commits(commits)), more);
            }
        }
        let mut commits =
            browse::history(repo, &sha, page.size + 1, page.skip, q.get("path")).await?;
        let more = commits.len() > page.size as usize;
        commits.truncate(page.size as usize);
        return page.reply(&url, q, Value::Array(github_commits(commits)), more);
    }
    if let Some(range) = op.strip_prefix("compare/") {
        return compare(repo, range, q, &url).await;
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
        let result =
            crate::objects::refs(repo, &name, page.skip as usize, page.size as usize).await?;
        let items = result
            .rows
            .into_iter()
            .map(|(name, sha)| json!({"ref":name,"object":{"type":"commit","sha":sha}}))
            .collect();
        return page.reply(&url, q, Value::Array(items), result.more);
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
            match browse::object(repo, &sha, path, "blob").await {
                Ok(id) => Some(id),
                Err(S::UNSUPPORTED_MEDIA_TYPE) => None,
                Err(error) => return Err(error),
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
        let sha = browse::resolve(repo, &reference).await?;
        return json_response(crate::objects::commit(repo, &sha).await?);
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
        let (items, more) = browse::tree(
            repo,
            &tree,
            "",
            q.contains_key("recursive"),
            page.skip as usize,
            page.size as usize,
        )
        .await?;
        return page.reply(
            &url,
            q,
            json!({"sha":tree,"tree":items,"truncated":more}),
            more,
        );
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
            branches.more,
        );
    }
    Err(S::NOT_FOUND)
}

fn github_commits(commits: Vec<browse::Commit>) -> Vec<Value> {
    commits
        .into_iter()
        .map(|c| {
            json!({"sha":c.sha,"commit":{
                "message":c.subject,"tree":{"sha":c.tree},
                "author":{"name":c.author,"date":c.date}
            }})
        })
        .collect()
}

async fn compare(repo: &Repo, range: &str, q: &Params, url: &str) -> Reply {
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
    let mut commits = github_commits(
        browse::history(
            repo,
            &format!("{base}..{head}"),
            count as u32,
            (remaining - count).try_into().map_err(|_| S::BAD_REQUEST)?,
            None,
        )
        .await?,
    );
    commits.reverse();
    let diff = repo
        .text(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--name-status",
            "-z",
            common.trim(),
            &head,
        ])
        .await?;
    let mut files = Vec::new();
    let mut fields = diff.split_terminator('\0');
    while let Some(change) = fields.next() {
        // Compare exposes the first 300 changed files on the first page only.
        if files.len() >= 300 || page.skip > 0 {
            break;
        }
        let filename = fields.next().ok_or(S::INTERNAL_SERVER_ERROR)?;
        let change = match change {
            "A" => "added",
            "D" => "removed",
            _ => "modified",
        };
        files.push(json!({"filename":filename,"status":change}));
    }
    page.reply(url,q,
        json!({"status":status,"ahead_by":ahead,"behind_by":behind,"total_commits":ahead,"commits":commits,"base_commit":{"sha":base},"merge_base_commit":{"sha":common.trim()},"files":files}),
        remaining>count)
}
