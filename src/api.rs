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
    let installation_route = path.starts_with("/octo/")
        || path == "/installation/token"
        || path
            .strip_prefix("/repos/octo/")
            .is_some_and(|rest| !matches!(rest.split_once('/'), Some((_, "installation"))));
    let token = auth::credential(&parts.headers, installation_route)?;
    let permit = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.slots.clone().acquire_owned(),
    )
    .await
    .map_err(|_| S::SERVICE_UNAVAILABLE)?
    .map_err(|_| S::SERVICE_UNAVAILABLE)?;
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
            let bytes = transport::git_body(&parts.headers, body).await?;
            auth::authorize(app, repo, &token, write).await?;
            return repo.rpc(write, advertise, bytes, permit).await;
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
        let bytes = transport::bounded(body, 16384).await?;
        crate::app_jwt::authorize(app, &parts.headers, &token)?;
        return auth::issue(app, &bytes).await;
    }
    if method != Method::GET {
        return Err(S::METHOD_NOT_ALLOWED);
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
            return json_response(json!({"id":42,"app_id":1,"permissions":{"contents":"write"}}));
        }
        auth::authorize(app, repo, &token, false).await?;
        return github(app, repo, op, &q).await;
    }
    azure(app, path, &token, &q).await
}

async fn github(app: &Forge, repo: &Repo, op: &str, q: &Params) -> Reply {
    if op.is_empty() {
        return json_response(
            json!({"id":repo.number,"name":repo.name,"full_name":format!("octo/{}",repo.name),"default_branch":"main","clone_url":format!("{}{}",app.public_url,repo.route)}),
        );
    }
    if let Some(path) = op.strip_prefix("contents/") {
        let sha = browse::resolve(repo, q.get("ref").map_or("main", String::as_str)).await?;
        let path = percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| S::BAD_REQUEST)?;
        let object = browse::object(repo, &sha, &path, "blob").await?;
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

async fn azure(app: &Forge, path: &str, token: &str, q: &Params) -> Reply {
    if !matches!(
        q.get("api-version").map(String::as_str),
        Some("7.0" | "7.1")
    ) {
        return Err(S::BAD_REQUEST);
    }
    let project = json!({"name":"site","id":"00000000-0000-4000-8000-000000000001"});
    if matches!(
        path,
        "/acme/_apis/projects" | "/defaultcollection/_apis/projects"
    ) {
        auth::azure(token, "site", false)?;
        return json_response(json!({"value":[project],"count":1}));
    }
    let (name, rest) = path
        .strip_prefix("/acme/")
        .and_then(|s| s.split_once("/_apis/git/repositories"))
        .ok_or(S::NOT_FOUND)?;
    auth::azure(token, name, false)?;
    let repo = app
        .repos
        .iter()
        .find(|r| r.project == Some(name))
        .ok_or(S::NOT_FOUND)?;
    let id = "00000000-0000-4000-8000-000000000201";
    let item = json!({"id":id,"name":"docs","project":project,"defaultBranch":"refs/heads/main","remoteUrl":format!("{}{}",app.public_url,repo.route)});
    if rest.is_empty() {
        return json_response(json!({"count":1,"value":[item]}));
    }
    let rest = rest.strip_prefix('/').ok_or(S::NOT_FOUND)?;
    let (key, op) = rest.split_once('/').unwrap_or((rest, ""));
    if key != "docs" && key != id {
        return Err(S::NOT_FOUND);
    }
    if op.is_empty() {
        return json_response(item);
    }
    if op == "refs" {
        return azure_refs(repo, q).await;
    }
    let sha = browse::resolve(
        repo,
        q.get("versionDescriptor.version")
            .or(q.get("searchCriteria.itemVersion.version"))
            .map_or("main", String::as_str),
    )
    .await?;
    match op {
        "commits" => {
            let commits = browse::commits(repo, &sha).await?;
            let values: Vec<_> = commits
                .iter()
                .map(|c| json!({"commitId":c["sha"],"comment":c["subject"]}))
                .collect();
            json_response(json!({"count":values.len(),"value":values}))
        }
        "items" => {
            let path = q.get("path").ok_or(S::BAD_REQUEST)?.trim_start_matches('/');
            let object = browse::object(repo, &sha, path, "blob").await?;
            let content = repo.text(&["cat-file", "blob", &object]).await?;
            json_response(
                json!({"objectId":object,"commitId":sha,"path":format!("/{path}"),"content":content}),
            )
        }
        _ => Err(S::NOT_FOUND),
    }
}

async fn azure_refs(repo: &Repo, q: &Params) -> Reply {
    if q.keys()
        .any(|key| !matches!(key.as_str(), "api-version" | "filter"))
    {
        return Err(S::BAD_REQUEST);
    }
    let prefix = q.get("filter").map_or("", String::as_str);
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
    json_response(json!({"count":values.len(),"value":values}))
}
