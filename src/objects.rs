use crate::git::Repo;
use axum::http::StatusCode as S;
use azuniverse_runtime::exec;
use gix::refs::packed::Buffer;
use gix::{ObjectId, Repository, object::Kind};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
};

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

// Git replaces packed-refs atomically. Successive files may have identical
// timestamps, so gix's mtime-only cache cannot distinguish all generations.
struct Generation {
    file: same_file::Handle,
    buffer: Buffer,
}

#[derive(Default)]
pub(crate) struct PackedRefs(Mutex<Option<Arc<Generation>>>);

fn packed_file(db: &Repository) -> gix::Result<Option<same_file::Handle>> {
    match same_file::Handle::from_path(db.refs.packed_refs_path()) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(gix::Error::from_error(e)),
    }
}

fn changed() -> gix::Error {
    gix::Error::from_error(io::Error::new(
        io::ErrorKind::Interrupted,
        "reference changed during lookup",
    ))
}

impl PackedRefs {
    fn current(&self, db: &Repository) -> gix::Result<Option<Arc<Generation>>> {
        let mut cache = self
            .0
            .lock()
            .map_err(|_| gix::Error::from_error(io::Error::other("packed ref cache poisoned")))?;
        let Some(file) = packed_file(db)? else {
            *cache = None;
            return Ok(None);
        };
        if cache.as_ref().is_none_or(|g| g.file != file) {
            let buffer = db.refs.open_packed_buffer()?.ok_or_else(changed)?;
            *cache = Some(Arc::new(Generation { file, buffer }));
        }
        Ok(cache.clone())
    }
}

// Git publishes packed-refs before pruning loose files. Discard the whole
// scan (including its cursor hash) if either source moved during the read.
fn ref_snapshot<T>(
    db: &Repository,
    cache: &PackedRefs,
    scan: impl Fn(Option<&Buffer>) -> gix::Result<T>,
) -> Result<T, ReadError> {
    for _ in 0..4 {
        let page = cache.current(db).and_then(|before| {
            let result = scan(before.as_ref().map(|g| &g.buffer))?;
            if before.as_ref().map(|g| &g.file) != packed_file(db)?.as_ref() {
                return Err(changed());
            }
            Ok(result)
        });
        match page {
            Err(e)
                if e.downcast_any_ref::<io::Error>().is_some_and(|err| {
                    matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::Interrupted
                    ) || cfg!(windows) && err.kind() == io::ErrorKind::PermissionDenied
                }) =>
            {
                continue;
            }
            result => return result.map_err(ReadError::Git),
        }
    }
    eprintln!("Git reference snapshot unstable during maintenance");
    Err(S::SERVICE_UNAVAILABLE.into())
}

fn exact_ref(
    db: &Repository,
    exact: &str,
    packed: Option<&Buffer>,
    canonicalize: impl FnOnce(&Path) -> io::Result<std::path::PathBuf>,
) -> gix::Result<Option<ObjectId>> {
    #[cfg(windows)]
    if exact.contains(['<', '>', '|', '"'])
        || exact.split('/').any(|part| {
            gix::validate::path::component_is_windows_device(part.into())
                || part.encode_utf16().count() > 255
        })
    {
        return packed_ref(packed, exact);
    }
    // A filesystem lookup may return a differently cased loose ref. gix
    // reports the spelling it was asked for, not the spelling on disk.
    match db.refs.try_find_loose(exact) {
        Ok(Some(r)) if r.name.as_bstr() == exact => {
            let path = r.name.to_path()?;
            let stored = canonicalize(&db.git_dir().join(path)).map_err(gix::Error::from_error)?;
            if stored.ends_with(path) {
                return Ok(r.target.try_id().map(ToOwned::to_owned));
            }
            // On Windows a replaced file can canonicalize under $Extend\$Deleted.
            // Only a real case-only twin permits consulting the packed value.
            let root = db
                .git_dir()
                .canonicalize()
                .map_err(gix::Error::from_error)?;
            let relative = stored.strip_prefix(root).map_err(|_| changed())?;
            if relative.to_string_lossy().replace('\\', "/").to_lowercase() != exact.to_lowercase()
            {
                return Err(changed());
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
        #[cfg(windows)]
        Ok(_) => {
            // gix treats permission denied (including delete-pending files)
            // as a loose miss on Windows. Don't hide a live file in that case.
            match db.git_dir().join(exact).metadata() {
                Ok(meta) if meta.is_file() => return Err(changed()),
                Err(e)
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::NotADirectory
                            | io::ErrorKind::InvalidFilename
                    ) =>
                {
                    return Err(gix::Error::from_error(e));
                }
                _ => {}
            }
        }
        _ => {}
    }
    packed_ref(packed, exact)
}

// Packed names need not be representable as files on this machine.
fn packed_ref(packed: Option<&Buffer>, exact: &str) -> gix::Result<Option<ObjectId>> {
    let Some(packed) = packed else {
        return Ok(None);
    };
    Ok(packed
        .try_find(exact)?
        .filter(|r| r.name.as_bstr() == exact)
        .map(|r| r.target()))
}

#[test]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
fn superseded_loose_path_retries_instead_of_returning_an_older_pack() {
    use std::{cell::Cell, fs};
    let temp = tempfile::tempdir_in(".").unwrap();
    let root = temp.path();
    let db = gix::init_bare(root).unwrap();
    let name = "refs/heads/main";
    let old = "1".repeat(40);
    let current = "2".repeat(40);
    let next = "3".repeat(40);
    fs::write(root.join("packed-refs"), format!("{old} {name}\n")).unwrap();
    fs::write(root.join(name), format!("{current}\n")).unwrap();
    let cache = PackedRefs::default();
    let first = Cell::new(true);
    let result = ref_snapshot(&db, &cache, |packed| {
        exact_ref(&db, name, packed, |path| {
            if first.replace(false) {
                let removed = root.join("$Deleted");
                fs::rename(path, &removed)?;
                fs::write(path, format!("{next}\n"))?;
                removed.canonicalize()
            } else {
                path.canonicalize()
            }
        })
    });
    assert_eq!(result.ok().flatten().unwrap().to_string(), next);
    let unstable = ref_snapshot(&db, &cache, |packed| {
        exact_ref(&db, name, packed, |_| root.join("$Deleted").canonicalize())
    });
    assert!(matches!(
        unstable,
        Err(ReadError::Request(S::SERVICE_UNAVAILABLE))
    ));
}

pub async fn resolve(
    repo: &Repo,
    name: &str,
    namespace: Option<&'static str>,
) -> Result<String, S> {
    let name = name.to_owned();
    let cache = repo.packed_refs.clone();
    repo.read(move |db| {
        let oid = if namespace.is_none() && crate::browse::is_sha(&name) {
            id(&name)?
        } else {
            if name.contains(['\\', '\0']) {
                return Err(S::NOT_FOUND.into());
            }
            ref_snapshot(db, &cache, |packed| {
                for k in ["heads", "tags"]
                    .into_iter()
                    .filter(|k| namespace.is_none_or(|ns| ns == *k))
                {
                    let exact = format!("refs/{k}/{name}");
                    if <&gix::refs::FullNameRef>::try_from(exact.as_str()).is_err() {
                        continue;
                    }
                    if let Some(id) = exact_ref(db, &exact, packed, Path::canonicalize)? {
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
    let cache = repo.packed_refs.clone();
    let guard = repo.ref_files.clone().read_owned().await;
    repo.read(move |db| {
        let _guard = &guard;
        ref_snapshot(db, &cache, |packed| {
            use gix::prelude::ReferenceExt;
            let mut rows = Vec::new();
            let mut index = 0;
            let mut hash = Context::new(&SHA256);
            hash.update(id.as_bytes());
            hash.update(prefix.as_bytes());
            for row in db
                .refs
                .iter_packed(packed)
                .map_err(gix::Error::from_error)?
            {
                let mut row = row?.attach(db);
                let name = row.name().as_bstr().to_string();
                let tag = name.starts_with("refs/tags/");
                if !name.starts_with(&prefix) || !(tag || name.starts_with("refs/heads/")) {
                    continue;
                }
                let oid = match row.try_id() {
                    Some(id) => id.detach(),
                    None => row.peel_to_id_packed(packed)?.detach(),
                };
                hash.update(name.as_bytes());
                hash.update(oid.as_slice());
                if index >= start && rows.len() < take {
                    let sha = if tag {
                        row.peel_to_id_packed(packed)?.detach()
                    } else {
                        oid
                    };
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
