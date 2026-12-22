use crate::git::Repo;
use axum::http::StatusCode as S;
use azuniverse_runtime::exec;
use gix::{ObjectId, Repository, object::Kind};
use serde_json::{Value, json};

fn missing<T>(_: T) -> S {
    S::NOT_FOUND
}
fn failure(error: gix::Error) -> S {
    // Error messages can contain repository paths or object data.
    eprintln!(
        "Git repository read failed (io={:?}, corrupt={})",
        error
            .downcast_any_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        error.is_corrupted()
    );
    S::INTERNAL_SERVER_ERROR
}

pub(crate) enum ReadError {
    Request(S),
    ObjectMissing,
    Git(gix::Error),
}

impl ReadError {
    fn needs_fresh_pack_list(&self) -> bool {
        match self {
            Self::ObjectMissing => true,
            Self::Git(e) => {
                e.is_not_found()
                    || e.downcast_any_ref::<std::io::Error>().is_some_and(|err| {
                        err.kind() == std::io::ErrorKind::NotFound
                            || cfg!(windows) && err.kind() == std::io::ErrorKind::PermissionDenied
                    })
            }
            Self::Request(_) => false,
        }
    }
}

impl From<S> for ReadError {
    fn from(status: S) -> Self {
        Self::Request(status)
    }
}
impl From<gix::Error> for ReadError {
    fn from(error: gix::Error) -> Self {
        Self::Git(error)
    }
}

impl Repo {
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        f: impl Fn(&Repository) -> Result<T, ReadError> + Send + 'static,
    ) -> Result<T, S> {
        let repo = self.objects.clone();
        exec::spawn_blocking(move || {
            let db = repo.to_thread_local();
            let mut result = f(&db);
            // A repack can race gix's own pack refresh. It can report either
            // a missing object or a failed open (delete-pending on Windows).
            // Confirm misses against an independent ODB before returning 404.
            if result.as_ref().is_err_and(ReadError::needs_fresh_pack_list) {
                let fresh = gix::open::Options::isolated()
                    .open(db.git_dir())
                    .map_err(failure)?;
                result = f(&fresh);
            }
            result.map_err(|error| match error {
                ReadError::ObjectMissing => S::NOT_FOUND,
                ReadError::Request(status) => status,
                ReadError::Git(e) => failure(e),
            })
        })
        .await
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?
    }
}

fn id(hex: &str) -> Result<ObjectId, S> {
    ObjectId::from_hex(hex.as_bytes()).map_err(missing)
}

// Git publishes packed-refs before pruning loose files. A removed directory
// entry can disappear silently, or the walk can hit ENOENT after listing it.
// Discard the whole result on either transition, including any cursor hash.
fn ref_snapshot<T>(db: &Repository, scan: impl Fn() -> gix::Result<T>) -> Result<T, ReadError> {
    let packed = || db.refs.cached_packed_buffer();
    let mut before = packed()?;
    for _ in 0..4 {
        let page = scan();
        let after = packed()?;
        let changed = match (&before, &after) {
            (Some(a), Some(b)) => !std::sync::Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        match page {
            Err(e)
                if after.is_some()
                    && e.downcast_any_ref::<std::io::Error>()
                        .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
            {
                db.refs.force_refresh_packed_buffer()?;
                before = packed()?;
            }
            Ok(_) if changed => before = after,
            result => return result.map_err(ReadError::Git),
        }
    }
    eprintln!("Git reference snapshot unstable during maintenance");
    Err(S::SERVICE_UNAVAILABLE.into())
}

fn exact_ref(db: &Repository, exact: &str) -> gix::Result<Option<ObjectId>> {
    #[cfg(windows)]
    if exact.contains(['<', '>', '|', '"'])
        || exact.split('/').any(|part| {
            gix::validate::path::component_is_windows_device(part.into())
                || part.encode_utf16().count() > 255
        })
    {
        return packed_ref(db, exact);
    }
    // A filesystem lookup may return a differently cased loose ref. gix
    // reports the spelling it was asked for, not the spelling on disk.
    match db.refs.try_find_loose(exact) {
        Ok(Some(r)) if r.name.as_bstr() == exact => {
            let path = r.name.to_path()?;
            let stored = db
                .git_dir()
                .join(path)
                .canonicalize()
                .map_err(gix::Error::from_error)?;
            if stored.ends_with(path) {
                return Ok(r.target.try_id().map(ToOwned::to_owned));
            }
        }
        Err(e)
            if !e.downcast_any_ref::<std::io::Error>().is_some_and(|io| {
                io.kind() == std::io::ErrorKind::InvalidFilename
                    || cfg!(windows) && matches!(io.raw_os_error(), Some(87 | 123 | 206))
            }) =>
        {
            return Err(e);
        }
        _ => {}
    }
    packed_ref(db, exact)
}

// Packed names need not be representable as files on this machine.
fn packed_ref(db: &Repository, exact: &str) -> gix::Result<Option<ObjectId>> {
    let Some(packed) = db.refs.cached_packed_buffer()? else {
        return Ok(None);
    };
    Ok(packed
        .try_find(exact)?
        .filter(|r| r.name.as_bstr() == exact)
        .map(|r| r.target()))
}

pub async fn resolve(
    repo: &Repo,
    name: &str,
    namespace: Option<&'static str>,
) -> Result<String, S> {
    let name = name.to_owned();
    repo.read(move |db| {
        let oid = if namespace.is_none() && crate::browse::is_sha(&name) {
            id(&name)?
        } else {
            if name.contains(['\\', '\0']) {
                return Err(S::NOT_FOUND.into());
            }
            ref_snapshot(db, || {
                for k in ["heads", "tags"]
                    .into_iter()
                    .filter(|k| namespace.is_none_or(|ns| ns == *k))
                {
                    let exact = format!("refs/{k}/{name}");
                    if <&gix::refs::FullNameRef>::try_from(exact.as_str()).is_err() {
                        continue;
                    }
                    if let Some(id) = exact_ref(db, &exact)? {
                        return Ok(Some(id));
                    }
                }
                Ok(None)
            })?
            .ok_or(S::NOT_FOUND)?
        };
        let header = db.try_find_header(oid)?.ok_or(ReadError::ObjectMissing)?;
        match header.kind() {
            Kind::Commit => Ok(oid.to_string()),
            Kind::Tag => {
                let target = db.find_object(oid)?.peel_tags_to_end()?;
                if target.kind != Kind::Commit {
                    return Err(S::NOT_FOUND.into());
                }
                Ok(target.id.to_string())
            }
            _ => Err(S::NOT_FOUND.into()),
        }
    })
    .await
}

pub struct RefPage {
    pub rows: Vec<(String, String)>,
    pub snapshot: String,
    pub more: bool,
    pub total: usize,
}

pub async fn refs(repo: &Repo, prefix: &str, start: usize, take: usize) -> Result<RefPage, S> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use ring::digest::{Context, SHA256};
    let prefix = format!("refs/{prefix}");
    let id = repo.id.clone();
    let guard = repo.ref_files.clone().read_owned().await;
    repo.read(move |db| {
        let _guard = &guard;
        ref_snapshot(db, || {
            let mut rows = Vec::new();
            let mut index = 0;
            let mut hash = Context::new(&SHA256);
            hash.update(id.as_bytes());
            hash.update(prefix.as_bytes());
            let platform = db.references()?;
            for row in platform.all()? {
                let mut row = row?;
                let name = row.name().as_bstr().to_string();
                let tag = name.starts_with("refs/tags/");
                if !name.starts_with(&prefix) || !(tag || name.starts_with("refs/heads/")) {
                    continue;
                }
                let oid = match row.try_id() {
                    Some(id) => id.detach(),
                    None => row.peel_to_id()?.detach(),
                };
                hash.update(name.as_bytes());
                hash.update(oid.as_slice());
                if index >= start && rows.len() < take {
                    let sha = if tag { row.peel_to_id()?.detach() } else { oid };
                    rows.push((name, sha.to_string()));
                }
                index += 1;
            }
            Ok(RefPage {
                rows,
                snapshot: URL_SAFE_NO_PAD.encode(hash.finish().as_ref()),
                more: index > start.saturating_add(take),
                total: index,
            })
        })
    })
    .await
}

pub async fn entry(repo: &Repo, sha: &str, path: &str) -> Result<(String, &'static str), S> {
    let oid = id(sha)?;
    let path = path.to_owned();
    repo.read(move |db| {
        let tree = db.find_object(oid)?.peel_to_tree()?;
        let entry = tree.lookup_entry_by_path(&path)?.ok_or(S::NOT_FOUND)?;
        let mode = entry.mode();
        Ok((
            entry.id().to_string(),
            if mode.is_commit() {
                "commit"
            } else if mode.is_tree() {
                "tree"
            } else {
                "blob"
            },
        ))
    })
    .await
}

// For a complete history, a file in the sole parent's tree must have
// been introduced earlier. Missing paths can mean a re-add, and merges
// need Git's history simplification; neither lets us infer a last page.
pub async fn earlier_change(repo: &Repo, sha: &str, path: &str) -> Result<Option<bool>, S> {
    let oid = id(sha)?;
    let path = path.to_owned();
    repo.read(move |db| {
        let commit = db.find_object(oid)?.peel_to_commit()?;
        let mut parents = commit.parent_ids();
        let Some(parent) = parents.next() else {
            return Ok(Some(false));
        };
        if parents.next().is_some() {
            return Ok(None);
        }
        let tree = parent.object()?.peel_to_tree()?;
        let entry = tree.lookup_entry_by_path(&path)?;
        Ok(entry.filter(|e| !e.mode().is_tree()).map(|_| true))
    })
    .await
}

pub async fn tree(
    repo: &Repo,
    root: &str,
    path: &str,
    recursive: bool,
    skip: usize,
    take: usize,
) -> Result<(Vec<Value>, usize), S> {
    let oid = id(root)?;
    let path = path.to_owned();
    repo.read(move |db|{
        let mut total=0;
        let mut items=Vec::new();
        let mut pending=vec![(String::new(),oid,false)];
        while let Some((prefix,oid,parent_lossy))=pending.pop() {
            let tree=db.try_find_object(oid)?.ok_or(ReadError::ObjectMissing)?.peel_to_tree()?;
            let mut children=Vec::new();
            for entry in tree.iter(){
                let entry=entry?;
                total+=1;
                if !recursive && (total<=skip || items.len()==take){continue;}
                let mode=entry.mode();
                let filename=String::from_utf8_lossy(entry.filename());
                let lossy=parent_lossy || matches!(filename,std::borrow::Cow::Owned(_));
                let name=format!("{prefix}{filename}");
                let full=if path.is_empty(){name.clone()}else{format!("{path}/{name}")};
                let dir=mode.is_tree();
                if recursive && dir {children.push((format!("{name}/"),entry.object_id(),lossy));}
                if total<=skip || items.len()==take{continue;}
                let (kind,object)=if dir {("dir","tree")}else if mode.is_commit(){("submodule","commit")}else{("file","blob")};
                let mode=format!("{:0>6}",mode.as_bytes(&mut [0;6]).to_string());
                let mut item=json!({"path":full,"name":name,"kind":kind,"type":object,"mode":mode,"sha":entry.id().to_string()});
                if lossy{item["lossy"]=true.into();}
                items.push(item);
            }
            pending.extend(children.into_iter().rev());
        }
        Ok((items,total))
    }).await
}
