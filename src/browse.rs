use crate::pages;
use crate::{
    Reply, Shared,
    api::{Filters, Params},
    git::Repo,
};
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
// Hold both the counts and the latest small pages for a 500-file build
// without increasing the old 2 MiB log-text budget per repository.
const CACHE_CELLS: usize = 1024;
const MAX_CACHED_LOG: usize = 2 * 1024 * 1024 / CACHE_CELLS;

pub(crate) struct History {
    walks: Mutex<HashMap<String, Walk>>,
    slots: Semaphore,
    plain: Semaphore,
    needs_graph: AtomicBool,
}

impl Default for History {
    fn default() -> Self {
        Self {
            walks: Mutex::default(),
            // An unfiltered page must not queue behind unrelated path searches.
            plain: Semaphore::new(4),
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

    // Counts use the same budget; never retain client-supplied keys verbatim.
    async fn cell(&self, key: &str) -> Walk {
        let mut walks = self.walks.lock().await;
        if walks.len() >= CACHE_CELLS
            && !walks.contains_key(key)
            && let Some(old) = walks
                .iter()
                .find(|(_, v)| Arc::strong_count(v) == 1)
                .map(|(k, _)| k.clone())
        {
            walks.remove(&old);
        }
        if walks.len() < CACHE_CELLS {
            walks.entry(key.to_owned()).or_default().clone()
        } else {
            walks.get(key).cloned().unwrap_or_default()
        }
    }

    async fn log(
        &self,
        repo: &Repo,
        args: &[&str],
        query: Option<&Selection<'_>>,
    ) -> Result<(Arc<str>, usize), S> {
        let input = args.join("\0");
        let key = pages::fingerprint(format!("{query:?}\0{input}").as_bytes());
        let walk = self.cell(&key).await;
        let log = walk
            .get_or_try_init(|| async {
                let result = if let Some(query) = query {
                    self.select(repo, args, &input, query).await?
                } else {
                    let slots = if args.last() == Some(&"--") {
                        &self.plain
                    } else {
                        &self.slots
                    };
                    let _slot = slots
                        .acquire()
                        .await
                        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
                    (String::from_utf8_lossy(&repo.bytes(args).await?).into(), 0)
                };
                if self.needs_graph.swap(false, Ordering::AcqRel) {
                    repo.index_paths().await;
                }
                Ok::<_, S>(result)
            })
            .await?;
        // Large pages are served in full but not retained between requests.
        if log.0.len() > MAX_CACHED_LOG {
            self.walks.lock().await.remove(&key);
        }
        Ok(log.clone())
    }

    async fn select(
        &self,
        repo: &Repo,
        args: &[&str],
        input: &str,
        query: &Selection<'_>,
    ) -> Result<(Arc<str>, usize), S> {
        let mut total = None;
        if query.github {
            // Different pages share one count. No detached producer: dropping
            // the initializing request drops the stream and releases the cell.
            let key = pages::fingerprint(format!("total\0{:?}\0{input}", query.filters).as_bytes());
            let cell = self.cell(&key).await;
            let mut page = None;
            let (_, count) = cell
                .get_or_try_init(|| async {
                    let _slot = self
                        .slots
                        .acquire()
                        .await
                        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
                    let (log, count) = collect_page(repo.stream(args).await?, query, true).await?;
                    page = Some(log);
                    Ok::<_, S>((Arc::from(""), count))
                })
                .await?;
            if let Some(log) = page {
                return Ok((log, *count));
            }
            if query.skip as usize >= *count {
                return Ok((Arc::from(""), *count));
            }
            total = Some(*count);
        }
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let (log, _) = collect_page(repo.stream(args).await?, query, false).await?;
        Ok((log, total.unwrap_or_default()))
    }
}

#[derive(Debug)]
struct Selection<'a> {
    filters: &'a Filters,
    skip: u32,
    size: u32,
    github: bool,
}

impl Selection<'_> {
    fn matches(&self, record: &[u8]) -> Result<bool, S> {
        if self.filters == &Filters::default() {
            return Ok(true);
        }
        let mut fields = record.split(|b| *b == 0);
        let err = S::INTERNAL_SERVER_ERROR;
        let timestamp = std::str::from_utf8(fields.next().ok_or(err)?)
            .map_err(|_| err)?
            .parse::<i64>()
            .map_err(|_| err)?;
        if self.filters.since.is_some_and(|t| timestamp < t)
            || self.filters.until.is_some_and(|t| timestamp > t)
        {
            return Ok(false);
        }
        let Some(author) = &self.filters.author else {
            return Ok(true);
        };
        let name = fields.nth(2).ok_or(err)?;
        let email = String::from_utf8_lossy(fields.nth(3).ok_or(err)?).to_ascii_lowercase();
        if author.contains('@') {
            return Ok(&email == author);
        }
        let login = email.split_once('@').map(|(local, domain)| {
            if domain == "users.noreply.github.com"
                && let Some((id, user)) = local.split_once('+')
                && !id.is_empty()
                && id.bytes().all(|c| c.is_ascii_digit())
            {
                return user;
            }
            local
        });
        Ok(login == Some(author.as_str())
            || (!self.github && name.eq_ignore_ascii_case(author.as_bytes())))
    }
}

// Git 2.34 has no --since-as-filter. Plain --since prunes older tips,
// missing newer ancestors. Filter before paging, retaining only this page.
async fn collect_page(
    body: axum::body::Body,
    query: &Selection<'_>,
    count: bool,
) -> Result<(Arc<str>, usize), S> {
    use futures_util::TryStreamExt;
    use tokio::io::AsyncBufReadExt;
    let mut stream =
        tokio_util::io::StreamReader::new(body.into_data_stream().map_err(std::io::Error::other));
    let mut record = Vec::new();
    let mut page = String::new();
    let mut matches = 0;
    let end = query.skip as usize + query.size as usize;
    while count || matches < end {
        record.clear();
        for i in 0..FIELDS {
            if stream
                .read_until(0, &mut record)
                .await
                .map_err(|_| S::INTERNAL_SERVER_ERROR)?
                == 0
            {
                if i == 0 {
                    return Ok((page.into(), matches));
                }
                return Err(S::INTERNAL_SERVER_ERROR);
            }
        }
        if query.matches(&record)? {
            if (query.skip as usize..end).contains(&matches) {
                page.push_str(&String::from_utf8_lossy(&record));
            }
            matches += 1;
        }
    }
    Ok((page.into(), matches))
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
    pub fn azure(&self, app: &crate::Forge, repo: &Repo) -> Value {
        json!({"commitId":self.sha,"comment":self.message,"treeId":self.tree,
            "remoteUrl":format!("{}{}/commit/{}",app.azure_public_url,repo.route,self.sha),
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
    filtered(repo, sha, max, skip, path, &Filters::default()).await
}

pub async fn single_path_page(
    repo: &Repo,
    sha: &str,
    skip: u32,
    path: &String,
    filters: &Filters,
) -> Result<(Vec<Commit>, bool), S> {
    if skip == 0 && filters == &Filters::default() {
        let commits = history(repo, sha, 1, 0, Some(path)).await?;
        let more = match commits.first() {
            Some(row) => {
                crate::objects::earlier_change(repo, &row.sha, path.trim_matches('/')).await?
            }
            None => Some(false),
        };
        if let Some(more) = more {
            return Ok((commits, more));
        }
    }
    let mut commits = filtered(repo, sha, 2, skip, Some(path), filters).await?;
    let more = commits.len() > 1;
    commits.truncate(1);
    Ok((commits, more))
}

pub async fn github_page(
    repo: &Repo,
    sha: &str,
    page: &pages::Github,
    path: Option<&String>,
    filters: &Filters,
) -> Result<(Vec<Commit>, usize), S> {
    if page.skip > i32::MAX as u32 {
        return Err(S::BAD_REQUEST);
    }
    let mut args = vec!["--literal-pathspecs", "log", "-z", LOG_FORMAT, sha, "--"];
    if let Some(path) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        check_path(path)?;
        args.push(path);
    } else if filters == &Filters::default() {
        let rows = filtered(repo, sha, page.size, page.skip, None, filters).await?;
        if rows.len() < page.size as usize {
            let total = page.skip as usize + rows.len();
            return Ok((rows, total));
        }
        let count = repo
            .history
            .log(repo, &["rev-list", "--count", sha, "--"], None)
            .await?
            .0
            .trim()
            .parse()
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        return Ok((rows, count));
    }
    let (log, count) = repo
        .history
        .log(
            repo,
            &args,
            Some(&Selection {
                filters,
                skip: page.skip,
                size: page.size,
                github: true,
            }),
        )
        .await?;
    Ok((parse_log(&log)?, count))
}

const FIELDS: usize = 12;
const LOG_FORMAT: &str =
    "--format=%ct%x00%H%x00%s%x00%an%x00%aI%x00%T%x00%P%x00%ae%x00%cn%x00%ce%x00%cI%x00%B";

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
    filters: &Filters,
) -> Result<Vec<Commit>, S> {
    if skip > i32::MAX as u32 {
        return Err(S::BAD_REQUEST);
    }
    let count = format!("--max-count={max}");
    let offset = format!("--skip={skip}");
    let query = (filters != &Filters::default()).then_some(Selection {
        filters,
        skip,
        size: max,
        github: false,
    });
    let mut args = vec!["--literal-pathspecs", "log", "-z", LOG_FORMAT];
    if query.is_none() {
        args.extend([count.as_str(), offset.as_str()])
    }
    args.extend([sha, "--"]);
    if let Some(path) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        check_path(path)?;
        args.push(path);
    }
    let log = repo.history.log(repo, &args, query.as_ref()).await?.0;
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
        .map(|fields| {
            let c = &fields[1..];
            Commit {
                sha: c[0].into(),
                subject: c[1].into(),
                author: c[2].into(),
                date: c[3].into(),
                tree: c[4].into(),
                parents: c[5].split_ascii_whitespace().map(String::from).collect(),
                email: c[6].into(),
                committer: json!({"name":c[7],"email":c[8],"date":c[9]}),
                message: c[10].trim_end().into(),
            }
        })
        .collect())
}

fn check_path(path: &str) -> Result<(), S> {
    if path.contains(['\\', '\0']) || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(S::BAD_REQUEST);
    }
    Ok(())
}

pub async fn entry(repo: &Repo, sha: &str, path: &str) -> Result<(String, &'static str), S> {
    check_path(path)?;
    crate::objects::entry(repo, sha, path).await
}

pub async fn object(repo: &Repo, sha: &str, path: &str, kind: &'static str) -> Result<String, S> {
    let (id, actual) = entry(repo, sha, path).await?;
    (actual == kind)
        .then_some(id)
        .ok_or(S::UNSUPPORTED_MEDIA_TYPE)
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
