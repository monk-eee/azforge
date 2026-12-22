use crate::{Forge, Reply, auth, browse, git::Repo, transport};
use axum::{
    Json,
    extract::{Query, Request},
    http::{Method, StatusCode as S},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::HashMap;

pub type Params = HashMap<String, String>;
pub fn json_response(value: Value) -> Reply {
    Ok(Json(value).into_response())
}

pub async fn handle(app: &Forge, req: Request) -> Reply {
    if req.method() == Method::GET && req.uri().path() == "/readyz" {
        return Ok(S::OK.into_response());
    }
    let (parts, body) = req.into_parts();
    let path = parts.uri.path();
    if crate::azure::route(path) {
        crate::azure::check_host(&parts.headers)?;
    }
    let installation_route = path.starts_with("/octo/")
        || matches!(path, "/installation/token" | "/rate_limit")
        || path
            .strip_prefix("/repos/octo/")
            .is_some_and(|rest| !matches!(rest.split_once('/'), Some((_, "installation"))));
    let token = auth::credential(&parts.headers, installation_route)?;
    let slot = || async {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.slots.clone().acquire_owned(),
        )
        .await
        .map_err(|_| S::SERVICE_UNAVAILABLE)?
        .map_err(|_| S::SERVICE_UNAVAILABLE)
    };
    let Query(q) = Query::<Params>::try_from_uri(&parts.uri).map_err(|_| S::BAD_REQUEST)?;
    let method = parts.method;
    for repo in &app.repos {
        let tail = path.strip_prefix(repo.route).or_else(|| {
            repo.route
                .strip_suffix(".git")
                .and_then(|short| path.strip_prefix(short))
        });
        if let Some(tail) = tail {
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
            let buffer = app
                .uploads
                .try_acquire()
                .map_err(|_| S::SERVICE_UNAVAILABLE)?;
            let bytes = transport::git_body(&parts.headers, body).await?;
            let download = if !write && !advertise {
                Some(
                    app.downloads
                        .clone()
                        .try_acquire_owned()
                        .map_err(|_| S::SERVICE_UNAVAILABLE)?,
                )
            } else {
                None
            };
            let permit = slot().await?;
            drop(buffer);
            auth::authorize(app, repo, &token, write).await?;
            return repo.rpc(write, advertise, bytes, (permit, download)).await;
        }
    }
    if method == Method::DELETE && path == "/installation/token" {
        if app.tokens.lock().await.remove(&token).is_none() {
            return Err(S::UNAUTHORIZED);
        }
        return Ok(S::NO_CONTENT.into_response());
    }
    if method == Method::POST && path == "/app/installations/42/access_tokens" {
        crate::app_jwt::authorize(app, &parts.headers, &token)?;
        let _buffer = app
            .uploads
            .try_acquire()
            .map_err(|_| S::SERVICE_UNAVAILABLE)?;
        let bytes = transport::bounded(body, 16384).await?;
        crate::app_jwt::authorize(app, &parts.headers, &token)?;
        return auth::issue(app, &bytes).await;
    }
    if method != Method::GET {
        return Err(S::METHOD_NOT_ALLOWED);
    }
    let _slot = slot().await?;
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
        if account != "octo" {
            return Err(S::NOT_FOUND);
        }
        return installation();
    }
    if let Some(rest) = path.strip_prefix("/repos/octo/") {
        let (name, op) = rest.split_once('/').unwrap_or((rest, ""));
        let repo = app
            .repos
            .iter()
            .find(|r| r.project.is_none() && r.name == name)
            .ok_or(S::NOT_FOUND)?;
        if op == "installation" {
            crate::app_jwt::authorize(app, &parts.headers, &token)?;
            return installation();
        }
        auth::authorize(app, repo, &token, false).await?;
        return github(app, repo, op, &q).await;
    }
    if crate::azure::route(path) {
        return crate::azure::read(app, path, &token, &q, &parts.headers).await;
    }
    Err(S::NOT_FOUND)
}

fn installation() -> Reply {
    json_response(
        json!({"id":42,"app_id":1,"account":{"login":"octo"},"permissions":{"contents":"write"}}),
    )
}

async fn github(app: &Forge, repo: &Repo, op: &str, q: &Params) -> Reply {
    if op.is_empty() {
        return json_response(
            json!({"id":repo.number,"name":repo.name,"full_name":format!("octo/{}",repo.name),"default_branch":"main","clone_url":format!("{}{}",app.github_public_url,repo.route)}),
        );
    }
    if op == "commits" {
        if q.keys()
            .any(|key| !matches!(key.as_str(), "sha" | "per_page" | "page" | "path"))
        {
            return Err(S::BAD_REQUEST);
        }
        let per = q
            .get("per_page")
            .map_or("30", String::as_str)
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or(S::BAD_REQUEST)?;
        let skip = q
            .get("page")
            .map_or("1", String::as_str)
            .parse::<u32>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| n.checked_mul(per))
            .ok_or(S::BAD_REQUEST)?;
        let sha = browse::resolve(repo, q.get("sha").map_or("main", String::as_str)).await?;
        let commits = browse::history(repo, &sha, per, skip, q.get("path")).await?;
        return json_response(Value::Array(github_commits(commits)));
    }
    if let Some(range) = op.strip_prefix("compare/") {
        return compare(repo, range).await;
    }
    if let Some(sha) = op
        .strip_prefix("git/blobs/")
        .filter(|sha| browse::is_sha(sha))
    {
        let bytes = repo.bytes(&["cat-file", "blob", sha]).await?;
        return json_response(
            json!({"sha":sha,"content":STANDARD.encode(&bytes),"size":bytes.len(),"encoding":"base64"}),
        );
    }
    if let Some(raw) = op
        .strip_prefix("git/ref/")
        .or_else(|| op.strip_prefix("git/refs/"))
    {
        let name = percent_encoding::percent_decode_str(raw)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        let single = op.starts_with("git/ref/");
        let values: Vec<_> = refs(repo, &name)
            .await?
            .into_iter()
            .filter(|r| !single || r["name"] == format!("refs/{name}"))
            .map(|r| json!({"ref":r["name"],"object":{"type":"commit","sha":r["objectId"]}}))
            .collect();
        return if single {
            json_response(values.into_iter().next().ok_or(S::NOT_FOUND)?)
        } else {
            json_response(Value::Array(values))
        };
    }
    if let Some(path) = op
        .strip_prefix("contents/")
        .or_else(|| (op == "contents").then_some(""))
    {
        let sha = browse::resolve(repo, q.get("ref").map_or("main", String::as_str)).await?;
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
            let entries = browse::tree(repo, &sha, path, false).await?;
            return json_response(Value::Array(entries.iter().map(|e|json!({"type":e["kind"],"path":e["path"],"name":e["name"],"sha":e["sha"]})).collect()));
        };
        let content = repo.bytes(&["cat-file", "blob", &object]).await?;
        return json_response(
            json!({"sha":object,"type":"file","path":path,"name":path.rsplit('/').next(),"encoding":"base64","size":content.len(),"content":STANDARD.encode(content)}),
        );
    }
    if let Some(reference) = op.strip_prefix("commits/") {
        let reference = percent_encoding::percent_decode_str(reference)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        let sha = browse::resolve(repo, &reference).await?;
        let message = repo.text(&["log", "-1", "--format=%B", &sha]).await?;
        let tree = repo
            .text(&["rev-parse", &format!("{sha}^{{tree}}")])
            .await?;
        return json_response(
            json!({"sha":sha,"commit":{"message":message.trim_end(),"tree":{"sha":tree.trim()}}}),
        );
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
        let items = browse::tree(repo, &tree, "", q.contains_key("recursive")).await?;
        return json_response(json!({"sha":tree,"tree":items,"truncated":false}));
    }
    if op == "branches" {
        let (branches, _) = browse::refs(repo).await?;
        return json_response(Value::Array(
            branches
                .iter()
                .map(|b| json!({"name":b["name"],"commit":{"sha":b["sha"]}}))
                .collect(),
        ));
    }
    Err(S::NOT_FOUND)
}

pub async fn refs(repo: &Repo, prefix: &str) -> Result<Vec<Value>, S> {
    let (branches, tags) = browse::refs(repo).await?;
    let mut values = Vec::new();
    for (kind, items) in [("heads", branches), ("tags", tags)] {
        for item in items {
            let name = format!(
                "{kind}/{}",
                item["name"].as_str().ok_or(S::INTERNAL_SERVER_ERROR)?
            );
            if name.starts_with(prefix) {
                values.push(json!({"name":format!("refs/{name}"),"objectId":item["sha"]}))
            }
        }
    }
    Ok(values)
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

async fn compare(repo: &Repo, range: &str) -> Reply {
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
    let mut commits =
        github_commits(browse::history(repo, &format!("{base}..{head}"), 250, 0, None).await?);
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
        if files.len() >= 300 {
            return Err(S::PAYLOAD_TOO_LARGE);
        }
        let filename = fields.next().ok_or(S::INTERNAL_SERVER_ERROR)?;
        let change = match change {
            "A" => "added",
            "D" => "removed",
            _ => "modified",
        };
        files.push(json!({"filename":filename,"status":change}));
    }
    json_response(
        json!({"status":status,"ahead_by":ahead,"behind_by":behind,"total_commits":ahead,"commits":commits,"base_commit":{"sha":base},"merge_base_commit":{"sha":common.trim()},"files":files}),
    )
}
