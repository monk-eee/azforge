use crate::{
    Reply,
    api::{Params, json_response},
    azure,
    browse::{self, Commit},
    git::Repo,
};
use axum::{body::Body, http::StatusCode as S, response::IntoResponse};
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::io::{AsyncBufReadExt, Split};
use tokio_util::io::StreamReader;

async fn field<R: AsyncBufReadExt + Unpin>(fields: &mut Split<R>) -> Result<Option<String>, S> {
    Ok(fields
        .next_segment()
        .await
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

fn number(q: &Params, key: &str, default: u32) -> Result<u32, S> {
    q.get(key).map_or(Ok(default), |v| {
        v.parse::<u32>()
            .ok()
            .filter(|n| *n <= i32::MAX as u32)
            .ok_or(S::BAD_REQUEST)
    })
}

pub async fn one(repo: &Repo, id: &str) -> Result<Commit, S> {
    let sha = browse::resolve(repo, id).await?;
    browse::history(repo, &sha, 1, 0, None)
        .await?
        .pop()
        .ok_or(S::NOT_FOUND)
}

pub struct Changes {
    pub rows: Vec<Value>,
    pub total: usize,
}

pub async fn files(
    repo: &Repo,
    base: Option<&str>,
    target: &str,
    skip: u32,
    top: u32,
) -> Result<Changes, S> {
    let mut changes = Changes {
        rows: Vec::new(),
        total: 0,
    };
    let mut rows = raw(repo, base, target, false).await?;
    while let Some((_, row)) = rows.try_next().await? {
        if changes.total >= skip as usize && changes.rows.len() < top as usize {
            changes.rows.push(row);
        }
        changes.total += 1;
    }
    Ok(changes)
}

// NUL framing preserves tabs, line breaks and non-ASCII filenames. Compare
// merges to the first parent, and root commits to the empty tree.
async fn raw(
    repo: &Repo,
    base: Option<&str>,
    target: &str,
    azure: bool,
) -> Result<impl futures_util::Stream<Item = Result<(&'static str, Value), S>> + Unpin + use<>, S> {
    let mut args = vec![
        "diff-tree",
        "--no-commit-id",
        "--no-abbrev",
        "--raw",
        "-z",
        "--root",
        "-r",
        "-M",
    ];
    if azure {
        args.push("-t");
    }
    if let Some(from) = base {
        args.push(from);
    }
    args.push(target);
    let stream = repo
        .stream(&args)
        .await?
        .into_data_stream()
        .map_err(std::io::Error::other);
    let fields = StreamReader::new(stream).split(0);
    Ok(Box::pin(stream::try_unfold(
        (fields, target.to_owned(), None),
        move |(mut fields, target, pending)| async move {
            if let Some(source) = pending {
                return Ok(Some((source, (fields, target, None))));
            }
            let Some(header) = field(&mut fields).await? else {
                return Ok(None);
            };
            let err = S::INTERNAL_SERVER_ERROR;
            let parts = header
                .trim_start_matches(':')
                .split_ascii_whitespace()
                .collect::<Vec<_>>();
            let [old, new, before, after, code] = parts.as_slice() else {
                return Err(err);
            };
            let first = field(&mut fields).await?.ok_or(err)?;
            let (mut name, status, kind) = match code.as_bytes().first() {
                Some(b'A') => ("Add", "added", "add"),
                Some(b'D') => ("Delete", "removed", "delete"),
                Some(b'R') => ("Rename", "renamed", "rename"),
                _ => ("Edit", "modified", "edit"),
            };
            let file = if kind == "rename" {
                field(&mut fields).await?.ok_or(err)?
            } else {
                first.clone()
            };
            let (mode, id) = if kind == "delete" {
                (old, before)
            } else {
                (new, after)
            };
            let mut pending = None;
            let mut row = if azure {
                let object = |mode: &str| match mode {
                    "040000" => "tree",
                    "160000" => "commit",
                    _ => "blob",
                };
                let item = |path: &str, mode: &str, deleted: bool| {
                    let mut item = json!({"path":format!("/{path}"),"gitObjectType":object(mode),"commitId":target});
                    if !deleted {
                        item["objectId"] = json!(id)
                    }
                    if object(mode) == "tree" {
                        item["isFolder"] = true.into()
                    }
                    if kind != "add" {
                        item["originalObjectId"] = json!(before)
                    }
                    item
                };
                if kind == "rename" {
                    // Azure pages and counts the source deletion independently.
                    pending = Some((
                        "Delete, SourceRename",
                        json!({"changeType":"delete, sourceRename","item":item(&first,old,true)}),
                    ));
                }
                let change = if kind == "rename" && before != after {
                    name = "Edit, Rename";
                    "edit, rename"
                } else {
                    kind
                };
                json!({"changeType":change,"item":item(&file,mode,kind=="delete")})
            } else {
                json!({"filename":file,"status":status,"sha":id})
            };
            if kind == "rename" {
                if azure {
                    row["sourceServerItem"] = format!("/{first}").into();
                } else {
                    row["previous_filename"] = first.into();
                }
            }
            Ok(Some(((name, row), (fields, target, pending))))
        },
    )))
}

pub async fn commit(app: &crate::Forge, repo: &Repo, id: &str, q: &Params) -> Reply {
    let count = number(q, "changeCount", 0)?;
    let c = one(repo, id).await?;
    let result = c.azure(&azure::repository_url(app, repo));
    if count == 0 {
        return json_response(result);
    }
    azure_changes(
        repo,
        c.parents.first().map(String::as_str),
        &c.sha,
        result,
        0,
        count,
    )
    .await
}

pub async fn commit_changes(repo: &Repo, id: &str, q: &Params) -> Reply {
    let skip = number(q, "skip", 0)?;
    let top = number(q, "top", 100)?;
    let c = one(repo, id).await?;
    azure_changes(
        repo,
        c.parents.first().map(String::as_str),
        &c.sha,
        json!({}),
        skip,
        top,
    )
    .await
}

// Emit counts after the array so one walk suffices. A stalled reader holds
// one chunk plus the current record, not a JSON tree and a serialized copy.
async fn azure_changes(
    repo: &Repo,
    base: Option<&str>,
    target: &str,
    metadata: Value,
    skip: u32,
    top: u32,
) -> Reply {
    let rows = raw(repo, base, target, true).await?;
    let diff = metadata.get("baseCommit").is_some();
    let mut prefix = metadata.to_string();
    prefix.pop();
    if prefix.len() > 1 {
        prefix.push(',')
    }
    prefix.push_str("\"changes\":[");
    let chunks = stream::try_unfold(
        Some((
            rows,
            BTreeMap::<&str, usize>::new(),
            0usize,
            prefix.into_bytes(),
        )),
        move |state| async move {
            let range = skip as usize..skip as usize + top as usize;
            let Some((mut rows, mut counts, mut n, mut out)) = state else {
                return Ok::<_, std::io::Error>(None);
            };
            while let Some((kind, row)) = rows
                .try_next()
                .await
                .map_err(|_| std::io::Error::other("Git diff unavailable"))?
            {
                *counts.entry(kind).or_default() += 1;
                if range.contains(&n) {
                    if n > range.start {
                        out.push(b',')
                    }
                    serde_json::to_writer(&mut out, &row)?;
                }
                n += 1;
                if out.len() >= 32 * 1024 {
                    return Ok(Some((out, Some((rows, counts, n, Vec::new())))));
                }
            }
            out.extend_from_slice(b"],\"changeCounts\":");
            serde_json::to_writer(&mut out, &counts)?;
            if diff && n <= range.end {
                out.extend_from_slice(b",\"allChangesIncluded\":true");
            }
            out.push(b'}');
            Ok(Some((out, None)))
        },
    );
    let mut chunks = Box::pin(chunks);
    let first = chunks
        .next()
        .await
        .ok_or(S::INTERNAL_SERVER_ERROR)?
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    Ok((
        [("content-type", "application/json")],
        Body::from_stream(stream::once(async { Ok(first) }).chain(chunks)),
    )
        .into_response())
}

pub async fn diff(repo: &Repo, q: &Params) -> Reply {
    let mut tips = Vec::new();
    for key in ["baseVersion", "targetVersion"] {
        let value = q.get(key).unwrap_or(&repo.default_branch);
        let version = azure::resolve(
            repo,
            value,
            q.get(&format!("{key}Type")).map(String::as_str),
        )
        .await?;
        let suffix = match q
            .get(&format!("{key}Options"))
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("previous" | "firstparent" | "2") => "^1",
            Some("none" | "0") | None => "",
            _ => return Err(S::BAD_REQUEST),
        };
        tips.push(if suffix.is_empty() {
            version
        } else {
            repo.text(&["rev-parse", "--verify", &format!("{version}{suffix}")])
                .await?
                .trim()
                .into()
        });
    }
    let (base, target) = (&tips[0], &tips[1]);
    let common = repo.text(&["merge-base", base, target]).await?;
    let common = common.trim();
    let use_common = match q
        .get("diffCommonCommit")
        .map(|v| v.to_ascii_lowercase())
        .as_deref()
    {
        Some("true") | None => true,
        Some("false") => false,
        _ => return Err(S::BAD_REQUEST),
    };
    let counts = repo
        .text(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base}...{target}"),
        ])
        .await?;
    let mut counts = counts.split_ascii_whitespace();
    let mut next = || {
        counts
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or(S::INTERNAL_SERVER_ERROR)
    };
    let (behind, ahead) = (next()?, next()?);
    let skip = number(q, "$skip", 0)?;
    azure_changes(repo,Some(if use_common {common}else{base}),target,
        json!({"baseCommit":base,"targetCommit":target,"commonCommit":common,"behindCount":behind,"aheadCount":ahead}),
        skip,number(q,"$top",100)?).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Batch {
    ids: Option<Vec<String>>,
    item_version: Option<Version>,
    compare_version: Option<Version>,
    item_path: Option<String>,
    author: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
    #[serde(rename = "$top", alias = "top")]
    top: Option<u32>,
    #[serde(rename = "$skip", alias = "skip")]
    skip: Option<u32>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Version {
    version: String,
    version_type: Option<Value>,
    version_options: Option<Value>,
}
impl Version {
    async fn resolve(&self, repo: &Repo) -> Result<String, S> {
        let kind = match &self.version_type {
            None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(n) => Some(match n.as_u64() {
                Some(0) => "branch",
                Some(1) => "tag",
                Some(2) => "commit",
                _ => return Err(S::BAD_REQUEST),
            }),
        };
        if self
            .version_options
            .as_ref()
            .is_some_and(|v| v != 0 && v != "none")
        {
            return Err(S::BAD_REQUEST);
        }
        azure::resolve(repo, &self.version, kind).await
    }
}
pub async fn batch(app: &crate::Forge, repo: &Repo, q: &Params, b: Batch) -> Reply {
    let top = number(
        q,
        "$top",
        b.top.unwrap_or(if b.ids.is_some() { 50_000 } else { 50 }),
    )?;
    let skip = number(q, "$skip", b.skip.unwrap_or(0))?;
    if top > 50_000 || skip > 3_000_000 {
        return Err(S::BAD_REQUEST);
    }
    let filters = crate::api::history_filters(
        b.author.as_deref(),
        b.from_date.as_deref(),
        b.to_date.as_deref(),
    )?;
    let commits = if let Some(ids) = b.ids {
        if b.item_version.is_some()
            || b.compare_version.is_some()
            || b.item_path.is_some()
            || filters != crate::api::Filters::default()
            || ids.iter().any(|id| !browse::is_sha(id))
        {
            return Err(S::BAD_REQUEST);
        }
        let mut seen = std::collections::HashSet::new();
        let ids = ids
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| seen.insert(s.clone()))
            .skip(skip as usize)
            .take(top as usize)
            .collect::<Vec<_>>();
        if ids.len() > browse::PAGE as usize {
            return whole(app, repo, browse::whole_by_ids(repo, ids).await?).await;
        }
        browse::by_ids(repo, &ids).await?
    } else {
        let mut sha = match b.item_version {
            Some(v) => v.resolve(repo).await?,
            None if b.compare_version.is_some() => return Err(S::BAD_REQUEST),
            None => browse::resolve(repo, &repo.default_branch).await?,
        };
        if let Some(other) = b.compare_version {
            // Azure walks from compareVersion and excludes itemVersion.
            sha = format!("{sha}..{}", other.resolve(repo).await?);
        }
        let path = b.item_path.as_ref();
        if top > browse::PAGE {
            let rows = browse::whole_walk(repo, &sha, top, skip, path, &filters).await?;
            return whole(app, repo, rows).await;
        }
        browse::filtered(repo, &sha, top, skip, path, &filters).await?
    };
    let url = azure::repository_url(app, repo);
    azure::list(commits.iter().map(|c| c.azure(&url)).collect())
}

async fn whole(
    app: &crate::Forge,
    repo: &Repo,
    commits: impl Stream<Item = std::io::Result<Commit>> + Send + 'static,
) -> Reply {
    let url = azure::repository_url(app, repo);
    let rows = commits.map_ok(move |c| c.azure(&url));
    crate::api::whole_list(rows, crate::api::List::Items).await
}
