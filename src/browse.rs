use crate::pages;
use crate::{Reply, Shared, api::Params, git::Repo};
use axum::{
    extract::{Query, Request, State},
    http::{Method, StatusCode as S},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Mutex, OnceCell, Semaphore};

type Walk = Arc<OnceCell<(Arc<str>, usize)>>;

pub(crate) struct History {
    walks: Mutex<HashMap<String, Walk>>,
    slots: Semaphore,
    needs_graph: AtomicBool,
}

impl Default for History {
    fn default() -> Self {
        Self {
            walks: Mutex::default(),
            // Native walks spend part of their lifetime starting Git and
            // waiting on pipes. Allow overlap without unbounded processes.
            slots: Semaphore::new(
                (2 * std::thread::available_parallelism().map_or(2, usize::from)).clamp(4, 16),
            ),
            needs_graph: AtomicBool::new(true),
        }
    }
}

impl History {
    pub(crate) fn changed(&self) {
        self.needs_graph.store(true, Ordering::Release);
    }

    // Keep native Git semantics (including merge simplification), but share
    // one walk for concurrent readers of an immutable tip, path and page.
    async fn log(
        &self,
        repo: &Repo,
        args: &[&str],
        page: Option<u32>,
    ) -> Result<(Arc<str>, usize), S> {
        let key = pages::fingerprint(format!("{page:?}\0{}", args.join("\0")).as_bytes());
        let walk = {
            let mut walks = self.walks.lock().await;
            if walks.len() >= 128
                && !walks.contains_key(&key)
                && let Some(old) = walks
                    .iter()
                    .find(|(_, v)| Arc::strong_count(v) == 1)
                    .map(|(k, _)| k.clone())
            {
                walks.remove(&old);
            }
            if walks.len() < 128 {
                walks.entry(key.clone()).or_default().clone()
            } else {
                walks.get(&key).cloned().unwrap_or_default()
            }
        };
        let log = walk
            .get_or_try_init(|| async {
                let _slot = self
                    .slots
                    .acquire()
                    .await
                    .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
                let result = if let Some(size) = page {
                    collect_page(repo.stream(args).await?, size).await?
                } else {
                    (repo.text(args).await?.into(), 0)
                };
                if self.needs_graph.swap(false, Ordering::AcqRel) {
                    repo.index_paths().await;
                }
                Ok::<_, S>(result)
            })
            .await?;
        // Large pages are served in full but not retained between requests.
        if log.0.len() > 16 * 1024 {
            self.walks.lock().await.remove(&key);
        }
        Ok(log.clone())
    }
}

// Counting for rel="last" must traverse to the end. For path queries,
// retain only one page while counting records from that same Git walk.
async fn collect_page(body: axum::body::Body, size: u32) -> Result<(Arc<str>, usize), S> {
    use futures_util::StreamExt;
    let mut data = body.into_data_stream();
    let mut bytes = Vec::new();
    let limit = size as usize * FIELDS;
    let mut fields = 0;
    while let Some(chunk) = data.next().await {
        let chunk = chunk.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let mut end = if fields < limit { chunk.len() } else { 0 };
        for (i, b) in chunk.iter().enumerate() {
            if *b == 0 {
                fields += 1;
                if fields == limit {
                    end = i + 1;
                }
            }
        }
        bytes.extend_from_slice(&chunk[..end]);
    }
    if !fields.is_multiple_of(FIELDS) {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    let log = String::from_utf8(bytes).map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)?;
    Ok((log.into(), fields / FIELDS))
}

pub fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub async fn resolve(repo: &Repo, reference: &str) -> Result<String, S> {
    crate::objects::resolve(repo, reference, None).await
}

pub struct Commit {
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub date: String,
    pub tree: String,
    pub parents: Vec<String>,
    pub email: String,
    pub committer: Value,
    pub message: String,
}

impl Commit {
    pub fn author_json(&self) -> Value {
        json!({"name":self.author,"email":self.email,"date":self.date})
    }
    pub fn azure(&self) -> Value {
        json!({"commitId":self.sha,"comment":self.message,"treeId":self.tree,
            "parents":self.parents,"author":self.author_json(),"committer":self.committer})
    }
}

pub async fn history(
    repo: &Repo,
    sha: &str,
    max: u32,
    skip: u32,
    path: Option<&String>,
) -> Result<Vec<Commit>, S> {
    filtered(repo, sha, max, skip, path, &[]).await
}

pub async fn github_page(
    repo: &Repo,
    sha: &str,
    page: &pages::Github,
    path: Option<&String>,
    filters: &[String],
) -> Result<(Vec<Commit>, usize), S> {
    if page.skip > i32::MAX as u32 {
        return Err(S::BAD_REQUEST);
    }
    if let Some(path) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        check_path(path)?;
        let offset = format!("--skip={}", page.skip);
        let mut args = vec!["--literal-pathspecs", "log", &offset, "-z", LOG_FORMAT];
        args.extend(filters.iter().map(String::as_str));
        args.extend([sha, "--", path]);
        let (log, count) = repo.history.log(repo, &args, Some(page.size)).await?;
        return Ok((parse_log(&log)?, page.skip as usize + count));
    }
    let rows = filtered(repo, sha, page.size, page.skip, None, filters).await?;
    if rows.len() < page.size as usize {
        let count = page.skip as usize + rows.len();
        return Ok((rows, count));
    }
    let mut args = vec!["rev-list", "--count"];
    args.extend(filters.iter().map(String::as_str));
    args.extend([sha, "--"]);
    let count = repo
        .history
        .log(repo, &args, None)
        .await?
        .0
        .trim()
        .parse()
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    Ok((rows, count))
}

const FIELDS: usize = 11;
const LOG_FORMAT: &str =
    "--format=%H%x00%s%x00%an%x00%aI%x00%T%x00%P%x00%ae%x00%cn%x00%ce%x00%cI%x00%B";

pub async fn by_ids(repo: &Repo, ids: &[String]) -> Result<Vec<Commit>, S> {
    let rows = parse_log(&repo.log_ids(ids, LOG_FORMAT).await?)?;
    if !rows
        .iter()
        .map(|c| c.sha.as_str())
        .eq(ids.iter().map(String::as_str))
    {
        return Err(S::NOT_FOUND);
    }
    Ok(rows)
}

pub async fn filtered(
    repo: &Repo,
    sha: &str,
    max: u32,
    skip: u32,
    path: Option<&String>,
    filters: &[String],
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
        LOG_FORMAT,
    ];
    args.extend(filters.iter().map(String::as_str));
    args.extend([sha, "--"]);
    let log = if let Some(path) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        check_path(path)?;
        args.push(path);
        repo.history.log(repo, &args, None).await?.0
    } else {
        repo.text(&args).await?.into()
    };
    parse_log(&log)
}

fn parse_log(log: &str) -> Result<Vec<Commit>, S> {
    let fields = log.split_terminator('\0').collect::<Vec<_>>();
    if !fields.len().is_multiple_of(FIELDS) {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    Ok(fields
        .as_chunks::<FIELDS>()
        .0
        .iter()
        .map(|c| Commit {
            sha: c[0].into(),
            subject: c[1].into(),
            author: c[2].into(),
            date: c[3].into(),
            tree: c[4].into(),
            parents: c[5].split_ascii_whitespace().map(String::from).collect(),
            email: c[6].into(),
            committer: json!({"name":c[7],"email":c[8],"date":c[9]}),
            message: c[10].trim_end().into(),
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

pub async fn tree(
    repo: &Repo,
    sha: &str,
    path: &str,
    recursive: bool,
    skip: usize,
    size: usize,
) -> Result<(Vec<Value>, usize), S> {
    let root = if path.is_empty() {
        sha.into()
    } else {
        object(repo, sha, path, "tree").await?
    };
    crate::objects::tree(repo, &root, path, recursive, skip, size).await
}

fn summary(r: &Repo, app: &crate::Forge) -> Value {
    let mut repo = json!({
        "id":r.id, "name":r.name, "defaultBranch":r.default_branch,
        "cloneUrl":format!("{}{}",app.git,r.route)
    });
    if let Some(project) = r.project.as_deref() {
        repo["provider"] = json!("azure");
        repo["project"] = json!(project);
        repo["organization"] = json!(r.owner);
        repo["permissions"] = if app.identity.is_some() {
            json!([])
        } else if r.sample_logins {
            json!(["Read", "Contribute"])
        } else {
            json!(["No access"])
        };
    } else {
        repo["provider"] = json!("github");
        repo["owner"] = json!(r.owner);
        repo["permissions"] = if !app.app_keys.is_empty() {
            json!([])
        } else if r.permissions.get("contents") == Some(&crate::auth::Access::Read) {
            json!(["Contents: read"])
        } else if !r.permissions.contains_key("contents") {
            json!(["No access"])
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
    let Query(params) = Query::<Params>::try_from_uri(req.uri()).map_err(|_| S::BAD_REQUEST)?;
    if path == "/explorer/repos" {
        let query = params
            .get("q")
            .map(|q| q.to_ascii_lowercase())
            .unwrap_or_default();
        let snapshot = pages::fingerprint(format!("{}:{query}", app.repos.snapshot).as_bytes());
        let start = pages::cursor(&params, "cursor", &snapshot)?;
        let rows = app.repos.rows();
        let mut matches = rows
            .get(start..)
            .ok_or(S::BAD_REQUEST)?
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                query.is_empty()
                    || format!(
                        "{}/{}",
                        if r.project.is_some() {
                            &r.scope
                        } else {
                            &r.owner
                        },
                        r.name
                    )
                    .to_ascii_lowercase()
                    .contains(&query)
            });
        let repos: Vec<_> = matches
            .by_ref()
            .take(100)
            .map(|(_, r)| summary(r, &app))
            .collect();
        return pages::explorer(
            json!({"repos":repos}),
            &snapshot,
            matches.next().map(|(offset, _)| start + offset),
        );
    }
    let (id, op) = path
        .strip_prefix("/explorer/repos/")
        .and_then(|s| s.split_once('/'))
        .ok_or(S::NOT_FOUND)?;
    let repo = app.repos.by_id(id).ok_or(S::NOT_FOUND)?;
    if op == "refs" {
        let (mut branches, mut tags) = (Vec::new(), Vec::new());
        let exact = match (params.get("branch"), params.get("tag")) {
            (Some(name), None) => Some((name, "heads", &mut branches)),
            (None, Some(name)) => Some((name, "tags", &mut tags)),
            (None, None) => None,
            _ => return Err(S::BAD_REQUEST),
        };
        if let Some((name, namespace, rows)) = exact {
            if name.is_empty() || params.contains_key("cursor") {
                return Err(S::BAD_REQUEST);
            }
            match crate::objects::resolve(repo, name, Some(namespace)).await {
                Ok(sha) => rows.push(json!({"name":name,"sha":sha})),
                Err(S::NOT_FOUND) => {}
                Err(status) => return Err(status),
            }
            return crate::api::json_response(json!({"branches":branches,"tags":tags}));
        }
        let (page, end) = pages::ref_page(repo, "", &params, "cursor", 100).await?;
        for (name, sha) in page.rows {
            if let Some(name) = name.strip_prefix("refs/heads/") {
                branches.push(json!({"name":name,"sha":sha}));
            } else if let Some(name) = name.strip_prefix("refs/tags/") {
                tags.push(json!({"name":name,"sha":sha}));
            }
        }
        return pages::explorer(
            json!({"branches":branches,"tags":tags}),
            &page.snapshot,
            page.more.then_some(end),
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
            let (rows, total) = tree(repo, &sha, path, false, start, 100).await?;
            pages::explorer(
                json!({"entries":rows}),
                &snapshot,
                (total > start.saturating_add(100)).then(|| start + 100),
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
