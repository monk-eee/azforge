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
use futures_util::{Stream, TryStreamExt};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt},
    sync::{Mutex, OnceCell, Semaphore},
};

type Walk = Arc<OnceCell<(Arc<str>, usize)>>;
// Hold both the counts and the latest small pages for a 500-file build
// without increasing the old 2 MiB log-text budget per repository.
const CACHE_CELLS: usize = 1024;
const MAX_CACHED_LOG: usize = 2 * 1024 * 1024 / CACHE_CELLS;

/// The most commits that are held in memory at once. Only Azure's batch request
/// can ask for more, and those are sent as Git finds them.
pub const PAGE: u32 = 1000;
/// How much text such a page may have. 1,000 commits of Linux have under 2 MiB,
/// so this stops only enormous commit messages. While it is turned into JSON,
/// a page needs about twice its size.
pub const PAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Marks a page above that. Clients see 422, so that they don't just retry.
pub const TOO_LARGE: S = S::INSUFFICIENT_STORAGE;

pub(crate) struct History {
    walks: Mutex<HashMap<String, Walk>>,
    slots: Semaphore,
    plain: Semaphore,
    whole: Arc<Semaphore>,
    needs_graph: AtomicBool,
}

impl History {
    pub(crate) fn new(indexed: bool) -> Self {
        Self {
            walks: Mutex::default(),
            // An unfiltered page must not queue behind unrelated path searches.
            plain: Semaphore::new(4),
            // These wait for their clients to read, so keep them apart.
            whole: Arc::new(Semaphore::new(4)),
            // Native walks spend part of their lifetime starting Git and
            // waiting on pipes. Allow overlap without unbounded processes.
            slots: Semaphore::new((2 * *crate::CPUS).clamp(4, 16)),
            needs_graph: AtomicBool::new(!indexed),
        }
    }

    pub(crate) fn changed(&self) {
        self.needs_graph.store(true, Ordering::Release);
    }

    pub(crate) fn needs_graph(&self) -> bool {
        self.needs_graph.load(Ordering::Acquire)
    }

    pub(crate) fn take_needs_graph(&self) -> bool {
        self.needs_graph.swap(false, Ordering::AcqRel)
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
                    (
                        String::from_utf8_lossy(&repo.page(args, &[]).await?).into(),
                        0,
                    )
                };
                // Normally idle: this retries an index that failed to build.
                if self.needs_graph() {
                    repo.index_paths();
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

/// Reads commits in `LOG_FORMAT` one at a time.
struct Records(Pin<Box<dyn AsyncBufRead + Send>>);

impl Records {
    fn new(body: axum::body::Body) -> Self {
        let stream = body.into_data_stream().map_err(io::Error::other);
        Self(Box::pin(tokio_util::io::StreamReader::new(stream)))
    }

    /// Returns false at the end.
    async fn next(&mut self, record: &mut Vec<u8>) -> io::Result<bool> {
        record.clear();
        for i in 0..FIELDS {
            let room = PAGE_BYTES - record.len() as u64;
            let read = (&mut self.0).take(room).read_until(0, record).await?;
            if record.last() != Some(&0) || read == 0 {
                return if record.len() as u64 == PAGE_BYTES {
                    Err(io::ErrorKind::FileTooLarge.into())
                } else if i == 0 && read == 0 {
                    Ok(false)
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                };
            }
        }
        Ok(true)
    }
}

fn failure(error: io::Error) -> S {
    match error.kind() {
        io::ErrorKind::FileTooLarge => TOO_LARGE,
        _ => S::INTERNAL_SERVER_ERROR,
    }
}

// Git 2.34 has no --since-as-filter. Plain --since prunes older tips,
// missing newer ancestors. Filter before paging, retaining only this page.
async fn collect_page(
    body: axum::body::Body,
    query: &Selection<'_>,
    count: bool,
) -> Result<(Arc<str>, usize), S> {
    let mut records = Records::new(body);
    let mut record = Vec::new();
    let mut page = String::new();
    let mut matches = 0;
    let end = query.skip as usize + query.size as usize;
    while (count || matches < end) && records.next(&mut record).await.map_err(failure)? {
        if query.matches(&record)? {
            if (query.skip as usize..end).contains(&matches) {
                if (page.len() + record.len()) as u64 > PAGE_BYTES {
                    return Err(TOO_LARGE);
                }
                page.push_str(&String::from_utf8_lossy(&record));
            }
            matches += 1;
        }
    }
    Ok((page.into(), matches))
}

/// Commits as Git finds them, for requests above `PAGE`. Without a filter, Git
/// itself has already skipped and counted.
async fn whole(
    repo: &Repo,
    args: &[&str],
    input: Vec<u8>,
    filter: Option<(Filters, u32, u32)>,
) -> Result<impl Stream<Item = io::Result<Commit>> + Send + use<>, S> {
    let slot = repo.history.whole.clone().acquire_owned().await;
    let slot = slot.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let records = Records::new(repo.stream_from(args, input, Some(slot)).await?);
    Ok(futures_util::stream::try_unfold(
        (records, 0, filter),
        |(mut records, mut matches, filter)| async move {
            let mut record = Vec::new();
            loop {
                if let Some((_, skip, size)) = &filter
                    && matches >= *skip as usize + *size as usize
                {
                    return Ok(None);
                }
                if !records.next(&mut record).await? {
                    return Ok(None);
                }
                if let Some((filters, skip, size)) = &filter {
                    let query = Selection {
                        filters,
                        skip: *skip,
                        size: *size,
                        github: false,
                    };
                    let invalid = |_| io::Error::other("invalid commit");
                    if !query.matches(&record).map_err(invalid)? {
                        continue;
                    }
                    matches += 1;
                    if matches <= *skip as usize {
                        continue;
                    }
                }
                let commit = parse_log(&String::from_utf8_lossy(&record))
                    .ok()
                    .and_then(|mut rows| rows.pop())
                    .ok_or_else(|| io::Error::other("invalid commit"))?;
                return Ok(Some((commit, (records, matches, filter))));
            }
        },
    ))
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
    /// `url` is the repository's address.
    pub fn azure(&self, url: &str) -> Value {
        json!({"commitId":self.sha,"comment":self.message,"treeId":self.tree,
            "remoteUrl":format!("{url}/commit/{}",self.sha),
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

const BY_ID: [&str; 5] = ["log", "--no-walk=unsorted", "--stdin", "-z", LOG_FORMAT];

pub async fn by_ids(repo: &Repo, ids: &[String]) -> Result<Vec<Commit>, S> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let slot = repo.history.slots.acquire().await;
    let _slot = slot.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let log = repo.page(&BY_ID, ids.join("\n").as_bytes()).await?;
    let rows = parse_log(&String::from_utf8_lossy(&log))?;
    if !rows
        .iter()
        .map(|c| c.sha.as_str())
        .eq(ids.iter().map(String::as_str))
    {
        return Err(S::NOT_FOUND);
    }
    Ok(rows)
}

pub async fn whole_by_ids(
    repo: &Repo,
    ids: Vec<String>,
) -> Result<impl Stream<Item = io::Result<Commit>> + Send + use<>, S> {
    let input = ids.join("\n").into_bytes();
    // Once the reply has started, a missing commit can't become a 404.
    crate::objects::all_commits(repo, ids).await?;
    whole(repo, &BY_ID, input, None).await
}

pub async fn filtered(
    repo: &Repo,
    sha: &str,
    max: u32,
    skip: u32,
    path: Option<&String>,
    filters: &Filters,
) -> Result<Vec<Commit>, S> {
    let args = walk(sha, max, skip, path, filters)?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let query = (filters != &Filters::default()).then_some(Selection {
        filters,
        skip,
        size: max,
        github: false,
    });
    let log = repo.history.log(repo, &args, query.as_ref()).await?.0;
    parse_log(&log)
}

pub async fn whole_walk(
    repo: &Repo,
    sha: &str,
    max: u32,
    skip: u32,
    path: Option<&String>,
    filters: &Filters,
) -> Result<impl Stream<Item = io::Result<Commit>> + Send + use<>, S> {
    let args = walk(sha, max, skip, path, filters)?;
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let filter = (filters != &Filters::default()).then(|| (filters.clone(), skip, max));
    whole(repo, &args, Vec::new(), filter).await
}

// Filters apply after Git, so then it must not skip or count.
fn walk(
    sha: &str,
    max: u32,
    skip: u32,
    path: Option<&String>,
    filters: &Filters,
) -> Result<Vec<String>, S> {
    if skip > i32::MAX as u32 {
        return Err(S::BAD_REQUEST);
    }
    let mut args = ["--literal-pathspecs", "log", "-z", LOG_FORMAT]
        .map(String::from)
        .to_vec();
    if filters == &Filters::default() {
        args.push(format!("--max-count={max}"));
        args.push(format!("--skip={skip}"));
    }
    args.extend([sha.to_owned(), "--".to_owned()]);
    if let Some(path) = path.map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        check_path(path)?;
        args.push(path.to_owned());
    }
    Ok(args)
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
        } else if r.has_sample_logins() {
            json!(["Read", "Contribute"])
        } else {
            json!(["No access"])
        };
    } else {
        repo["provider"] = json!("github");
        repo["owner"] = json!(r.owner);
        repo["permissions"] = if !app.app_keys.is_empty() {
            json!([])
        } else if !r.has_sample_logins() {
            json!(["No access"])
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

pub async fn admin(app: State<Shared>, req: Request) -> Reply {
    explorer(app, req).await.map_err(|status| match status {
        TOO_LARGE | crate::objects::NEEDS_MEMORY => S::UNPROCESSABLE_ENTITY,
        status => status,
    })
}

async fn explorer(State(app): State<Shared>, req: Request) -> Reply {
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
