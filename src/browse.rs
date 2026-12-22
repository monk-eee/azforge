use crate::pages;
use crate::{
    Reply, Shared,
    api::{Params, json_response},
    git::Repo,
};
use axum::{
    extract::{Query, Request, State},
    http::{Method, StatusCode as S},
};
use serde_json::{Value, json};

pub fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub async fn resolve(repo: &Repo, reference: &str) -> Result<String, S> {
    crate::objects::resolve(repo, reference, None).await
}

pub use crate::objects::refs;

pub struct Commit {
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub date: String,
    pub tree: String,
}

pub async fn history(
    repo: &Repo,
    sha: &str,
    max: u32,
    skip: u32,
    path: Option<&String>,
) -> Result<Vec<Commit>, S> {
    if skip > i32::MAX as u32 {
        return Err(S::BAD_REQUEST);
    }
    let count = format!("--max-count={max}");
    let offset = format!("--skip={skip}");
    let mut args = vec![
        "--literal-pathspecs",
        "log",
        &count,
        &offset,
        "-z",
        "--format=%H%x00%s%x00%an%x00%aI%x00%T",
        sha,
        "--",
    ];
    if let Some(path) = path {
        let path = path.trim_matches('/');
        if !path.is_empty() {
            check_path(path)?;
            args.push(path);
        }
    }
    let log = repo.text(&args).await?;
    let fields = log.split_terminator('\0').collect::<Vec<_>>();
    Ok(fields
        .as_chunks::<5>()
        .0
        .iter()
        .map(|c| Commit {
            sha: c[0].into(),
            subject: c[1].into(),
            author: c[2].into(),
            date: c[3].into(),
            tree: c[4].into(),
        })
        .collect())
}

fn check_path(path: &str) -> Result<(), S> {
    if path.contains(['\\', '\0']) || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(S::BAD_REQUEST);
    }
    Ok(())
}

pub async fn object(repo: &Repo, sha: &str, path: &str, kind: &'static str) -> Result<String, S> {
    check_path(path)?;
    crate::objects::object(repo, sha, path, kind).await
}

pub async fn tree(repo: &Repo, sha: &str, path: &str, recursive: bool) -> Result<Vec<Value>, S> {
    let root = if path.is_empty() {
        sha.into()
    } else {
        object(repo, sha, path, "tree").await?
    };
    crate::objects::tree(repo, &root, path, recursive).await
}

fn summary(r: &Repo, app: &crate::Forge) -> Value {
    let mut repo = json!({
        "id":r.id, "name":r.name, "defaultBranch":"main",
        "cloneUrl":format!("{}{}",app.git,r.route)
    });
    if let Some(project) = r.project {
        repo["provider"] = json!("azure");
        repo["project"] = json!(project);
        repo["organization"] = json!("acme");
        repo["permissions"] = if app.identity.is_some() {
            json!([])
        } else if project == "site" {
            json!(["Read", "Contribute"])
        } else {
            json!(["No access"])
        };
    } else {
        repo["provider"] = json!("github");
        repo["owner"] = json!("octo");
        repo["permissions"] = if app.app_key.is_some() {
            json!([])
        } else {
            json!(["Contents: read", "Contents: write"])
        };
    }
    repo
}

pub async fn admin(State(app): State<Shared>, req: Request) -> Reply {
    if req.method() != Method::GET {
        return Err(S::METHOD_NOT_ALLOWED);
    }
    let path = req.uri().path();
    if path == "/explorer/repos" {
        let repos: Vec<_> = app.repos.iter().map(|r| summary(r, &app)).collect();
        return json_response(json!({"repos":repos}));
    }
    let (id, op) = path
        .strip_prefix("/explorer/repos/")
        .and_then(|s| s.split_once('/'))
        .ok_or(S::NOT_FOUND)?;
    let repo = app.repos.iter().find(|r| r.id == id).ok_or(S::NOT_FOUND)?;
    let Query(params) = Query::<Params>::try_from_uri(req.uri()).map_err(|_| S::BAD_REQUEST)?;
    if op == "refs" {
        let (branches, tags) = refs(repo).await?;
        let snapshot = pages::fingerprint(
            &serde_json::to_vec(&(id, &branches, &tags)).map_err(|_| S::INTERNAL_SERVER_ERROR)?,
        );
        let start = pages::cursor(&params, "cursor", &snapshot)?;
        let end = start.saturating_add(100);
        let total = branches.len() + tags.len();
        let range = |len| start.min(len)..end.min(len);
        let tag_range = start.saturating_sub(branches.len()).min(tags.len())
            ..end.saturating_sub(branches.len()).min(tags.len());
        return pages::explorer(
            json!({"branches":branches[range(branches.len())],"tags":tags[tag_range]}),
            &snapshot,
            (end < total).then_some(end),
        );
    }
    let sha = params
        .get("sha")
        .filter(|s| is_sha(s))
        .ok_or(S::BAD_REQUEST)?;
    let sha = resolve(repo, sha).await?;
    let path = params.get("path").map_or("", String::as_str);
    let snapshot = pages::fingerprint(format!("{id}:{sha}:{op}:{path}").as_bytes());
    let start = pages::cursor(&params, "cursor", &snapshot)?;
    match op {
        "commits" => {
            let mut rows = history(
                repo,
                &sha,
                51,
                start.try_into().map_err(|_| S::BAD_REQUEST)?,
                None,
            )
            .await?;
            let next = (rows.len() > 50).then_some(start + 50);
            rows.truncate(50);
            let rows: Vec<_> = rows
                .into_iter()
                .map(|c| json!({"sha":c.sha,"subject":c.subject,"author":c.author,"date":c.date}))
                .collect();
            pages::explorer(json!({"commits":rows}), &snapshot, next)
        }
        "tree" => {
            let rows = tree(repo, &sha, path, false).await?;
            let end = start.saturating_add(100).min(rows.len());
            pages::explorer(
                json!({"entries":rows[start.min(end)..end]}),
                &snapshot,
                (end < rows.len()).then_some(end),
            )
        }
        "file" => {
            let id = object(repo, &sha, path, "blob").await?;
            let (_, body) = crate::blob::open(repo, &id).await?;
            pages::text(body, &snapshot, start, "text").await
        }
        "diff" => {
            let diff = repo
                .stream(&[
                    "show",
                    "--format=",
                    "--first-parent",
                    "--diff-merges=first-parent",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--root",
                    &sha,
                ])
                .await?;
            pages::text(diff, &snapshot, start, "diff").await
        }
        _ => Err(S::NOT_FOUND),
    }
}
