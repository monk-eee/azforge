use crate::{
    Reply,
    api::{Params, json_response},
    azure,
    browse::{self, Commit},
    git::Repo,
};
use axum::http::StatusCode as S;
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::io::{AsyncBufReadExt, Split};
use tokio_util::io::StreamReader;

async fn field<R: AsyncBufReadExt + Unpin>(fields: &mut Split<R>) -> Result<Option<String>, S> {
    fields
        .next_segment()
        .await
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?
        .map(String::from_utf8)
        .transpose()
        .map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)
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
    counts: BTreeMap<&'static str, usize>,
}

// NUL framing preserves tabs, line breaks and non-ASCII filenames. Compare
// merges to the first parent, and root commits to the empty tree.
pub async fn files(
    repo: &Repo,
    base: Option<&str>,
    target: &str,
    azure: bool,
    skip: u32,
    top: u32,
) -> Result<Changes, S> {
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
    let mut fields = StreamReader::new(stream).split(0);
    let mut changes = Changes {
        rows: Vec::new(),
        total: 0,
        counts: BTreeMap::new(),
    };
    while let Some(header) = field(&mut fields).await? {
        let err = S::INTERNAL_SERVER_ERROR;
        let parts = header
            .trim_start_matches(':')
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        let [old, new, before, after, code] = parts.as_slice() else {
            return Err(err);
        };
        let first = field(&mut fields).await?.ok_or(err)?;
        let (name, status, kind) = match code.as_bytes().first() {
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
        *changes.counts.entry(name).or_default() += 1;
        changes.total += 1;
        if changes.total <= skip as usize || changes.rows.len() >= top as usize {
            continue;
        }
        let (mode, id) = if kind == "delete" {
            (old, before)
        } else {
            (new, after)
        };
        let mut row = if azure {
            let object = match *mode {
                "040000" => "tree",
                "160000" => "commit",
                _ => "blob",
            };
            let mut item = json!({"path":format!("/{file}"),"objectId":id,"gitObjectType":object,"commitId":target});
            if object == "tree" {
                item["isFolder"] = true.into();
            }
            if kind != "add" {
                item["originalObjectId"] = json!(before);
            }
            json!({"changeType":kind,"item":item})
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
        changes.rows.push(row);
    }
    Ok(changes)
}

pub async fn commit(repo: &Repo, id: &str, q: &Params) -> Reply {
    let count = number(q, "changeCount", 0)?;
    let c = one(repo, id).await?;
    let mut result = c.azure();
    if count > 0 {
        add_changes(repo, &c, &mut result, 0, count).await?;
    }
    json_response(result)
}

pub async fn commit_changes(repo: &Repo, id: &str, q: &Params) -> Reply {
    let skip = number(q, "skip", 0)?;
    let top = number(q, "top", 100)?;
    let mut result = json!({});
    add_changes(repo, &one(repo, id).await?, &mut result, skip, top).await?;
    json_response(result)
}

async fn add_changes(
    repo: &Repo,
    c: &Commit,
    result: &mut Value,
    skip: u32,
    top: u32,
) -> Result<(), S> {
    let changes = files(
        repo,
        c.parents.first().map(String::as_str),
        &c.sha,
        true,
        skip,
        top,
    )
    .await?;
    result["changes"] = changes.rows.into();
    result["changeCounts"] = json!(changes.counts);
    Ok(())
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
        Some("true") => true,
        Some("false") | None => false,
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
    let changes = files(
        repo,
        Some(if use_common { common } else { base }),
        target,
        true,
        skip,
        number(q, "$top", 100)?,
    )
    .await?;
    json_response(
        json!({"baseCommit":base,"targetCommit":target,"commonCommit":common,"behindCount":behind,
        "aheadCount":ahead,"changeCounts":changes.counts,"changes":changes.rows,
        "allChangesIncluded":changes.rows.len()+skip as usize>=changes.total}),
    )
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
pub async fn batch(repo: &Repo, q: &Params, b: Batch) -> Reply {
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
            || !filters.is_empty()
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
        browse::filtered(repo, &sha, top, skip, b.item_path.as_ref(), &filters).await?
    };
    let rows = commits.iter().map(Commit::azure).collect::<Vec<_>>();
    json_response(json!({"count":rows.len(),"value":rows}))
}
