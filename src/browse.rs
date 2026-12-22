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
    let rev = if is_sha(reference) {
        reference.to_string()
    } else {
        let (branches, tags) = refs(repo).await?;
        branches
            .iter()
            .chain(&tags)
            .find(|r| r["name"] == reference)
            .and_then(|r| r["sha"].as_str())
            .ok_or(S::NOT_FOUND)?
            .to_owned()
    };
    commit_id(repo, &rev).await
}

pub async fn refs(repo: &Repo) -> Result<(Vec<Value>, Vec<Value>), S> {
    let mut branches = Vec::new();
    let mut tags = Vec::new();
    let output = repo
        .text(&[
            "for-each-ref",
            "--count=1025",
            "--format=%(refname) %(objectname) %(*objectname)",
            "refs/heads",
            "refs/tags",
        ])
        .await?;
    for line in output.lines() {
        if branches.len() + tags.len() >= 1024 {
            return Err(S::PAYLOAD_TOO_LARGE);
        }
        let (name, ids) = line.split_once(' ').ok_or(S::UNPROCESSABLE_ENTITY)?;
        let (sha, peeled) = ids.split_once(' ').ok_or(S::UNPROCESSABLE_ENTITY)?;
        if let Some(name) = name.strip_prefix("refs/heads/") {
            branches.push(json!({"name":name,"sha":sha}));
        } else if let Some(name) = name.strip_prefix("refs/tags/") {
            tags.push(json!({"name":name,"sha":if peeled.is_empty(){sha}else{peeled}}));
        }
    }
    Ok((branches, tags))
}

async fn commit_id(repo: &Repo, sha: &str) -> Result<String, S> {
    Ok(repo
        .text(&["rev-parse", "--verify", &format!("{sha}^{{commit}}")])
        .await?
        .trim()
        .to_owned())
}

pub async fn commits(repo: &Repo, sha: &str) -> Result<Vec<Value>, S> {
    Ok(history(repo, sha, 50, 0, None)
        .await?
        .into_iter()
        .map(|c| json!({"sha":c.sha,"subject":c.subject,"author":c.author,"date":c.date}))
        .collect())
}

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
    if path.len() > 1024
        || path.contains(['\\', '\0'])
        || path.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(S::BAD_REQUEST);
    }
    Ok(())
}

pub async fn object(repo: &Repo, sha: &str, path: &str, kind: &str) -> Result<String, S> {
    check_path(path)?;
    let rev = format!("{sha}:{path}");
    let id = repo
        .text(&["rev-parse", "--verify", "--end-of-options", &rev])
        .await?;
    if repo.text(&["cat-file", "-t", id.trim()]).await?.trim() != kind {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    Ok(id.trim().into())
}

pub async fn tree(repo: &Repo, sha: &str, path: &str, recursive: bool) -> Result<Vec<Value>, S> {
    let root = if path.is_empty() {
        sha.into()
    } else {
        object(repo, sha, path, "tree").await?
    };
    let listing = if recursive {
        repo.text(&["ls-tree", "-rtz", &root]).await?
    } else {
        repo.text(&["ls-tree", "-z", &root]).await?
    };
    let mut items = Vec::new();
    for entry in listing.split_terminator('\0') {
        let (metadata, name) = entry.split_once('\t').ok_or(S::UNPROCESSABLE_ENTITY)?;
        let mut fields = metadata.split(' ');
        let mode = fields.next();
        let kind = fields.next().ok_or(S::UNPROCESSABLE_ENTITY)?;
        if !matches!(kind, "tree" | "blob") {
            return Err(S::UNSUPPORTED_MEDIA_TYPE);
        }
        let full = if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}/{name}")
        };
        items.push(json!({"path":full,"name":name,"kind":if kind=="tree"{"dir"}else{"file"},"type":kind,"mode":mode,"sha":fields.next()}));
        if items.len() > 4096 {
            return Err(S::PAYLOAD_TOO_LARGE);
        }
    }
    Ok(items)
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
    let _slot = app
        .slots
        .try_acquire()
        .map_err(|_| S::SERVICE_UNAVAILABLE)?;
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
        return json_response(json!({"branches":branches,"tags":tags}));
    }
    let sha = params
        .get("sha")
        .filter(|s| is_sha(s))
        .ok_or(S::BAD_REQUEST)?;
    let sha = resolve(repo, sha).await?;
    let path = params.get("path").map_or("", String::as_str);
    match op {
        "commits" => json_response(json!({"commits":commits(repo,&sha).await?})),
        "tree" => json_response(json!({"entries":tree(repo,&sha,path,false).await?})),
        "file" => {
            let id = object(repo, &sha, path, "blob").await?;
            let text = repo.text(&["cat-file", "blob", &id]).await?;
            if text.contains('\0') {
                return Err(S::UNSUPPORTED_MEDIA_TYPE);
            }
            if text.len() > 256 * 1024 {
                return Err(S::PAYLOAD_TOO_LARGE);
            }
            json_response(json!({"text":text}))
        }
        "diff" => {
            let diff = repo
                .text(&[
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
            if diff.len() > 256 * 1024 {
                return Err(S::PAYLOAD_TOO_LARGE);
            }
            json_response(json!({"diff":diff}))
        }
        _ => Err(S::NOT_FOUND),
    }
}
