use crate::git::Repo;
use axum::http::StatusCode as S;
use azuniverse_runtime::exec;
use gix::refs::{file::loose::Reference, packed::Buffer};
use gix::{ObjectId, Repository, object::Kind};
use serde_json::Value;
use std::{
    io,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Marks an object that `options` keeps gix from reading. Clients see 422.
pub(crate) const NEEDS_MEMORY: S = S::NOT_EXTENDED;

/// An object can be stored as a change to a much larger one, which gix then
/// holds in memory too. This is far more than ordinary folders, commits and the
/// small files we read this way need, so it stops only what could use up the
/// server's memory. Git reads those files instead.
pub(crate) fn options() -> gix::open::Options {
    gix::open::Options::isolated().config_overrides(["gitoxide.objects.allocLimit=256m"])
}

/// Whether that limit stopped a read. If memory really ran out, it's a failure.
pub(crate) fn over_limit(error: &gix::Error) -> bool {
    use gix::error::{Class, ResourceExhaustionKind::AllocationLimit};
    error
        .classify()
        .has(Class::ResourceExhaustion(AllocationLimit))
}

#[test]
fn only_our_own_limit_counts_as_too_large() {
    let error = || gix::error::Message::new("too large");
    assert!(over_limit(&error().allocation_limit_error()));
    assert!(!over_limit(&error().allocation_failure_error()));
}

fn missing<T>(_: T) -> S {
    S::NOT_FOUND
}
fn failure(error: gix::Error) -> S {
    // Error messages can contain repository paths or object data.
    crate::log::line(format!(
        "Git repository read failed (io={:?}, corrupt={})",
        error
            .downcast_any_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        error.is_corrupted()
    ));
    S::INTERNAL_SERVER_ERROR
}

pub(crate) enum ReadError {
    Request(S),
    ObjectMissing,
    Git(gix::Error),
    Panic,
}

impl ReadError {
    fn needs_fresh_pack_list(&self) -> bool {
        match self {
            Self::ObjectMissing | Self::Panic => true,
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
        let shared = self.objects.clone();
        exec::spawn_blocking(move || {
            let current = || shared.lock().unwrap_or_else(PoisonError::into_inner);
            let db = current().to_thread_local();
            // When packs are replaced, gix 0.91 can panic, or lose sight of a
            // new pack for good (GitoxideLabs/gitoxide#3179). What it changes
            // before a panic belongs to `db`'s pack list, which is replaced.
            let mut result =
                panic::catch_unwind(AssertUnwindSafe(|| f(&db))).unwrap_or(Err(ReadError::Panic));
            // A repack can race gix's own pack refresh. It can report either
            // a missing object or a failed open (delete-pending on Windows).
            // Confirm misses against an independent ODB before returning 404.
            if result.as_ref().is_err_and(ReadError::needs_fresh_pack_list) {
                let fresh = options().open(db.git_dir()).map_err(failure)?;
                result = f(&fresh);
                if result.is_ok() {
                    *current() = fresh.into_sync();
                }
            }
            result.map_err(|error| match error {
                ReadError::ObjectMissing => S::NOT_FOUND,
                ReadError::Request(status) => status,
                ReadError::Git(e) if over_limit(&e) => NEEDS_MEMORY,
                ReadError::Git(e) => failure(e),
                ReadError::Panic => S::INTERNAL_SERVER_ERROR,
            })
        })
        .await
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?
    }
}

#[tokio::test]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
async fn a_panic_while_reading_is_answered_from_a_fresh_repository() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = tempfile::tempdir_in(".").unwrap();
    let definitions = crate::catalog::samples();
    let catalog = crate::catalog::Catalog::index(&definitions).unwrap();
    let (repos, _) = crate::git::seed(root.path(), definitions, catalog, true)
        .await
        .unwrap();
    let repo = repos.by_id("gh-docs").unwrap();
    let store = || repo.objects.lock().unwrap().objects.clone();
    let before = store();
    let tries = Arc::new(AtomicUsize::new(0));
    let count = tries.clone();
    let read = repo.read(move |db| {
        if count.fetch_add(1, Ordering::Relaxed) == 0 {
            panic!("as gix does when packs are replaced");
        }
        Ok(db.git_dir().exists())
    });
    assert_eq!(read.await, Ok(true));
    assert_eq!(tries.load(Ordering::Relaxed), 2);
    // Later reads don't use the one that lost track.
    let after = store();
    assert!(!Arc::ptr_eq(&before, &after));
    assert_eq!(repo.read(|db| Ok(db.git_dir().exists())).await, Ok(true));
    assert!(Arc::ptr_eq(&after, &store()));
}

fn id(hex: &str) -> Result<ObjectId, S> {
    ObjectId::from_hex(hex.as_bytes()).map_err(missing)
}

// What we remember about packed-refs instead of holding it open. On network
// drives Git can't replace a file that anyone has open.
#[derive(Clone, Copy, PartialEq)]
struct Stamp([u64; 5]);

impl Stamp {
    #[cfg(windows)]
    fn of(path: &Path) -> io::Result<Self> {
        let file = winapi_util::file::information(winapi_util::Handle::from_path(path)?)?;
        Ok(Self([
            file.volume_serial_number(),
            file.file_index(),
            file.file_size(),
            file.last_write_time().unwrap_or_default(),
            0,
        ]))
    }

    #[cfg(unix)]
    fn of(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let file = path.metadata()?;
        let nanos = |secs: i64, part: i64| {
            secs.wrapping_mul(1_000_000_000)
                .wrapping_add(part)
                .cast_unsigned()
        };
        Ok(Self([
            file.dev(),
            file.ino(),
            file.size(),
            nanos(file.mtime(), file.mtime_nsec()),
            nanos(file.ctime(), file.ctime_nsec()),
        ]))
    }
}

struct Packed {
    stamp: Stamp,
    seen: Instant,
    settled: bool,
    buffer: Arc<Buffer>,
}

#[derive(Default)]
pub(crate) struct PackedRefs(Mutex<Option<Packed>>);

// FAT keeps modification times to two seconds, the coarsest we expect.
const TICK: Duration = Duration::from_secs(2);

fn changed() -> gix::Error {
    gix::Error::from_error(io::Error::new(
        io::ErrorKind::Interrupted,
        "reference changed during lookup",
    ))
}

impl PackedRefs {
    fn stable_walk<T>(
        &self,
        db: &Repository,
        walk: impl Fn(Option<&Buffer>) -> gix::Result<T>,
    ) -> Result<T, ReadError> {
        #[cfg(windows)]
        let pauses = walk_pauses(db);
        #[cfg(not(windows))]
        let pauses = [0; 3].into_iter();
        retry_with_pauses(pauses, || {
            let before = self.current(db)?;
            let result = walk(before.as_deref())?;
            // Loose files may have been packed and pruned during the walk.
            // Discard the entire result, including any cursor hash.
            let after = self.current(db)?;
            if before.as_deref().map(<_ as AsRef<[u8]>>::as_ref)
                != after.as_deref().map(<_ as AsRef<[u8]>>::as_ref)
            {
                return Err(changed());
            }
            Ok(result)
        })
    }

    // File IDs can be reused, and some drives don't have stable ones, so two
    // files written within one timestamp tick can share a stamp. Read the file
    // each time until its stamp has outlived a tick; any later file then differs.
    fn current(&self, db: &Repository) -> gix::Result<Option<Arc<Buffer>>> {
        let stamp = match Stamp::of(&db.refs.packed_refs_path()) {
            Ok(stamp) => stamp,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(gix::Error::from_error(e)),
        };
        let seen = match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(p) if p.stamp == stamp && p.settled => return Ok(Some(p.buffer.clone())),
            Some(p) if p.stamp == stamp => p.seen,
            _ => Instant::now(),
        };
        let settled = seen.elapsed() > TICK;
        // gix copies the file on Windows and maps larger ones elsewhere.
        let buffer = Arc::new(db.refs.open_packed_buffer()?.ok_or_else(changed)?);
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Packed {
            stamp,
            seen,
            settled,
            buffer: buffer.clone(),
        });
        Ok(Some(buffer))
    }
}

// Git removes a branch's folder too once it is empty, and until that is done
// Windows may refuse to open it. Skip what can't be read: at worst the count
// stops falling, and the walk gives up as it would without counting.
#[cfg(windows)]
fn loose_count(mut dirs: Vec<PathBuf>) -> usize {
    let mut remaining = 0;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.map_while(Result::ok) {
            let path = entry.path();
            match entry.metadata() {
                Ok(meta) if !crate::import::plain(&meta) => {}
                Ok(meta) if meta.is_dir() => dirs.push(path),
                Ok(_) if path.extension().is_none_or(|ext| ext != "lock") => remaining += 1,
                _ => {}
            }
        }
    }
    remaining
}

// How long one walk may wait for Git outside Azforge to finish packing. While
// clients fetched, packing 10,000 loose refs took up to 8 seconds on a hosted
// Windows disk, so this leaves about twice that for a slower one. Without an
// end, branches that come and go could keep a reader waiting for ever.
#[cfg(windows)]
const PACKING_WAIT: Duration = Duration::from_secs(15);

// Git removes the packed loose files one at a time. After the fixed pauses,
// wait on only while fewer are left; never use the count to check a listing.
#[cfg(windows)]
fn walk_pauses(db: &Repository) -> impl Iterator<Item = u64> {
    const PAUSE: u64 = 800;
    let start = Instant::now();
    let mut previous = usize::MAX;
    [1, 10, 50, 100, 200, 400]
        .into_iter()
        .chain(std::iter::from_fn(move || {
            let remaining = loose_count(vec![db.git_dir().join("refs")]);
            if remaining >= previous
                || start.elapsed() + Duration::from_millis(PAUSE) > PACKING_WAIT
            {
                return None;
            }
            previous = remaining;
            Some(PAUSE)
        }))
}

fn retry<T>(read: impl Fn() -> gix::Result<T>) -> Result<T, ReadError> {
    retry_with_pauses([1, 10, 50].into_iter(), read)
}

fn retry_with_pauses<T>(
    mut pauses: impl Iterator<Item = u64>,
    read: impl Fn() -> gix::Result<T>,
) -> Result<T, ReadError> {
    loop {
        let error = match read() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        match error.downcast_any_ref::<io::Error>().map(io::Error::kind) {
            Some(io::ErrorKind::NotFound | io::ErrorKind::Interrupted) => {}
            Some(io::ErrorKind::PermissionDenied) if cfg!(windows) => {}
            _ => return Err(error.into()),
        }
        let Some(pause) = pauses.next() else {
            break;
        };
        if cfg!(windows) {
            std::thread::sleep(Duration::from_millis(pause));
        }
    }
    crate::log::line("Git references kept changing during a read");
    Err(S::SERVICE_UNAVAILABLE.into())
}

// Git publishes packed-refs before pruning loose files, so a loose value is
// current and packed-refs opened after a loose miss is at least as new.
fn exact_ref(
    db: &Repository,
    exact: &str,
    packed: &PackedRefs,
    canonicalize: impl FnOnce(&Path) -> io::Result<PathBuf>,
) -> gix::Result<Option<ObjectId>> {
    #[cfg(windows)]
    if exact.contains(['<', '>', '|', '"'])
        || exact.split('/').any(|part| {
            gix::validate::path::component_is_windows_device(part.into())
                || part.encode_utf16().count() > 255
        })
    {
        return packed_ref(db, packed, exact);
    }
    let path = db.git_dir().join(exact);
    match std::fs::read(&path) {
        Ok(content) => {
            let stored = canonicalize(&path).map_err(gix::Error::from_error)?;
            if stored.ends_with(exact) {
                let name = exact.try_into().map_err(gix::Error::from_error)?;
                let found = Reference::try_from_path(name, &content, db.object_hash())?;
                return Ok(found.target.try_id().map(ToOwned::to_owned));
            }
            // Filesystems can open a ref under another spelling (case, Unicode
            // form, a trailing dot). That ref isn't ours, but any other path is
            // a file Git replaced: Windows moves those under $Extend\$Deleted.
            let root = db
                .git_dir()
                .canonicalize()
                .map_err(gix::Error::from_error)?;
            let other = stored.strip_prefix(root).map_err(|_| changed())?;
            let other = other.to_string_lossy().replace('\\', "/");
            if !other.starts_with("refs/")
                || <&gix::refs::FullNameRef>::try_from(other.as_str()).is_err()
            {
                return Err(changed());
            }
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
                    | io::ErrorKind::IsADirectory
                    | io::ErrorKind::InvalidFilename
            ) || cfg!(windows)
                && (matches!(e.raw_os_error(), Some(87 | 123 | 206)) || path.is_dir()) => {}
        Err(e) => return Err(gix::Error::from_error(e)),
    }
    packed_ref(db, packed, exact)
}

// Packed names need not be representable as files on this machine.
fn packed_ref(db: &Repository, packed: &PackedRefs, exact: &str) -> gix::Result<Option<ObjectId>> {
    let Some(packed) = packed.current(db)? else {
        return Ok(None);
    };
    Ok(packed
        .try_find(exact)?
        .filter(|r| r.name.as_bstr() == exact)
        .map(|r| r.target()))
}

#[cfg(windows)]
#[test]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
fn a_large_walk_extends_its_backoff_only_while_files_disappear() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = tempfile::tempdir_in(".").unwrap();
    let db = gix::init_bare(temp.path()).unwrap();
    let path = temp.path().join("refs/heads/topic");
    std::fs::create_dir_all(&path).unwrap();
    let team = temp.path().join("refs/heads/team-1");
    std::fs::create_dir_all(&team).unwrap();
    std::fs::write(team.join("first"), "1".repeat(40)).unwrap();
    std::fs::write(path.join("second"), "2".repeat(40)).unwrap();
    // Windows refuses to open this one, as it may while Git removes a folder.
    let closed = temp.path().join("refs/heads/closed");
    std::fs::create_dir_all(&closed).unwrap();
    let _held = std::fs::File::options()
        .read(true)
        .share_mode(0)
        .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS opens a folder.
        .open(&closed)
        .unwrap();
    assert!(std::fs::read_dir(&closed).is_err());
    let mut retries = walk_pauses(&db);
    assert!(retries.nth(6).is_some());
    std::fs::remove_dir_all(&team).unwrap();
    assert_eq!(loose_count(vec![path, team]), 1);
    assert!(retries.next().is_some());
    assert!(retries.next().is_none());
}

#[cfg(windows)]
#[test]
fn a_ref_awaiting_deletion_is_not_reported_as_unstable() {
    let start = Instant::now();
    let result = retry(|| {
        if start.elapsed() < Duration::from_millis(5) {
            return Err(gix::Error::from_error(io::Error::from_raw_os_error(5)));
        }
        Ok(())
    });
    assert!(result.is_ok());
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
    let result = retry(|| {
        exact_ref(&db, name, &cache, |path| {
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
    let unstable = retry(|| exact_ref(&db, name, &cache, |_| root.join("$Deleted").canonicalize()));
    assert!(matches!(
        unstable,
        Err(ReadError::Request(S::SERVICE_UNAVAILABLE))
    ));
}

#[test]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
fn packed_refs_are_reread_until_their_stamp_can_be_trusted() {
    use std::fs;
    let temp = tempfile::tempdir_in(".").unwrap();
    let db = gix::init_bare(temp.path()).unwrap();
    let name = "refs/heads/main";
    let path = temp.path().join("packed-refs");
    let write = |path: &Path, digit: &str, time: Option<std::time::SystemTime>| {
        fs::write(path, format!("{} {name}\n", digit.repeat(40))).unwrap();
        if let Some(time) = time {
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        }
    };
    let cache = PackedRefs::default();
    let read = || {
        let id = packed_ref(&db, &cache, name).unwrap().unwrap();
        id.to_string()[..1].to_owned()
    };
    write(&path, "1", None);
    let time = path.metadata().unwrap().modified().ok();
    assert_eq!(read(), "1");
    // The same file ID, size and time: how two different files look on a drive
    // that reuses IDs and has coarse timestamps.
    write(&path, "2", time);
    assert_eq!(read(), "2");
    // An unchanged file ends up cached.
    let start = Instant::now();
    loop {
        let first = cache.current(&db).unwrap().unwrap();
        if Arc::ptr_eq(&first, &cache.current(&db).unwrap().unwrap()) {
            break;
        }
        assert!(start.elapsed() < TICK * 10);
        std::thread::sleep(Duration::from_millis(20));
    }
    // A replacement is noticed even with the same size and time.
    let next = temp.path().join("packed-refs.new");
    write(&next, "3", time);
    fs::rename(&next, &path).unwrap();
    assert_eq!(read(), "3");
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
            retry(|| {
                for k in ["heads", "tags"]
                    .into_iter()
                    .filter(|k| namespace.is_none_or(|ns| ns == *k))
                {
                    let exact = format!("refs/{k}/{name}");
                    if <&gix::refs::FullNameRef>::try_from(exact.as_str()).is_err() {
                        continue;
                    }
                    if let Some(id) = exact_ref(db, &exact, &cache, Path::canonicalize)? {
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

#[cfg(windows)]
pub(crate) async fn advertised_names(
    repo: &Repo,
    include: impl Fn(&[u8]) -> bool + Send + 'static,
) -> Result<std::collections::HashSet<Vec<u8>>, S> {
    use gix::prelude::ReferenceExt;
    let cache = repo.packed_refs.clone();
    let default = format!("refs/heads/{}", repo.default_branch);
    repo.read(move |db| {
        cache.stable_walk(db, |packed| {
            let mut names = std::collections::HashSet::new();
            for row in db
                .refs
                .iter_packed(packed)
                .map_err(gix::Error::from_error)?
            {
                let mut row = row?.attach(db);
                let name = row.name().as_bstr();
                let head = name == default.as_bytes() && include(b"HEAD");
                let listed = include(name);
                if !head && !listed {
                    continue;
                }
                let original = name.to_vec();
                // Git omits dangling symrefs. A read error is not a dangling ref.
                if row.try_id().is_none()
                    && let Err(error) = row.follow_to_object_packed(packed)
                {
                    if error.is_not_found() {
                        continue;
                    }
                    return Err(error);
                }
                if listed {
                    names.insert(original);
                }
                if head {
                    names.insert(b"HEAD".to_vec());
                }
            }
            Ok(names)
        })
    })
    .await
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
        cache.stable_walk(db, |packed| {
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

/// Fails with 404 unless every one of them is a commit.
pub async fn all_commits(repo: &Repo, ids: Vec<String>) -> Result<(), S> {
    let ids = ids
        .iter()
        .map(|hex| id(hex))
        .collect::<Result<Vec<_>, _>>()?;
    repo.read(move |db| {
        for oid in &ids {
            let header = db.try_find_header(*oid)?.ok_or(ReadError::ObjectMissing)?;
            if header.kind() != Kind::Commit {
                return Err(S::NOT_FOUND.into());
            }
        }
        Ok(())
    })
    .await
}

#[derive(serde::Serialize)]
struct Entry<'a> {
    kind: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    lossy: bool,
    mode: &'a str,
    name: &'a str,
    path: &'a str,
    sha: String,
    r#type: &'a str,
}

/// A directory being read, and how far.
#[derive(Clone)]
struct Level {
    prefix: Arc<str>,
    lossy: bool,
    data: Arc<Vec<u8>>,
    read: usize,
}

/// Takes an object's data to keep. If it was stored as a delta, gix returns a
/// buffer with more than twice the room of the largest object it was made from,
/// so a small one could hold on to a lot of memory.
pub(crate) fn keep(object: impl Into<gix::ObjectDetached>) -> Vec<u8> {
    let mut data = object.into().data;
    data.shrink_to_fit();
    data
}

/// Directories that a listing has read. Many can be identical, and reading each
/// of them from disk again is slow, most of all outside a pack.
#[derive(Default)]
struct Seen {
    trees: gix::hashtable::HashMap<ObjectId, Arc<Vec<u8>>>,
    bytes: usize,
}

impl Seen {
    // Room for a few thousand small directories. More would slow down a listing
    // in which every directory is different. When it is full, start again.
    const LIMIT: usize = 256 * 1024;

    fn read(&mut self, db: &Repository, oid: ObjectId) -> Result<Arc<Vec<u8>>, ReadError> {
        if let Some(data) = self.trees.get(&oid) {
            return Ok(data.clone());
        }
        let tree = db
            .try_find_object(oid)?
            .ok_or(ReadError::ObjectMissing)?
            .peel_to_tree()?;
        let data = Arc::new(keep(tree));
        let cost = data.capacity() + size_of::<(ObjectId, Vec<u8>)>();
        if cost <= Self::LIMIT {
            if self.bytes + cost > Self::LIMIT {
                *self = Self::default();
            }
            self.bytes += cost;
            self.trees.insert(oid, data.clone());
        }
        Ok(data)
    }
}

#[test]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
fn kept_objects_do_not_hold_the_memory_of_what_they_were_made_from() {
    use std::{io::Write, process};
    let temp = tempfile::tempdir_in(".").unwrap();
    let git = |args: &[&str], input: &str| {
        let mut child = process::Command::new("git")
            .current_dir(temp.path())
            .args(args)
            .stdin(process::Stdio::piped())
            .stdout(process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet", "--bare", "."], "");
    // The small ones are the start of the large ones, so Git stores a delta. It
    // wouldn't if they were more than 32 times smaller.
    let lines = |count: usize| -> String {
        let lines = (0..count).map(|i| format!("{:x}\n", i * i * 7919));
        lines.collect()
    };
    let blob = |count| git(&["hash-object", "-w", "--stdin"], &lines(count));
    let (large_blob, small_blob) = (blob(60_000), blob(3_000));
    let tree = |count: usize| {
        let rows = (0..count).map(|i| format!("100644 blob {small_blob}\t{i:06}\n"));
        git(&["mktree"], &rows.collect::<String>())
    };
    let (large_tree, small_tree) = (tree(18_000), tree(600));
    let ids = format!("{large_blob} a\n{small_blob} a\n{large_tree} b\n{small_tree} b\n");
    git(&["pack-objects", "--quiet", "objects/pack/pack"], &ids);
    git(&["prune-packed", "--quiet"], "");
    for small in [&small_blob, &small_tree] {
        let base = git(&["cat-file", "--batch-check=%(deltabase)"], small);
        assert!(!base.starts_with("0000"), "not a delta");
    }

    let db = gix::open(temp.path()).unwrap();
    let (blob, tree) = (id(&small_blob).unwrap(), id(&small_tree).unwrap());
    let excess = |data: &Vec<u8>| data.capacity() - data.len();
    assert!(excess(&db.find_object(tree).unwrap().detach().data) > 1_000_000);
    assert!(excess(&keep(db.find_object(blob).unwrap())) < 1024);
    let mut seen = Seen::default();
    for _ in 0..2 {
        assert!(excess(&seen.read(&db, tree).ok().unwrap()) < 1024);
    }
    let held: usize = seen.trees.values().map(|data| data.capacity()).sum();
    assert!(seen.trees.len() == 1 && held <= seen.bytes && seen.bytes < 32 * 1024);
}

/// Lists entries in Git's order, which GitHub also uses: what a directory
/// contains comes straight after it. It remembers only the directories it is
/// inside, so a copy stays small however many entries are left.
#[derive(Clone)]
struct Walk {
    base: String,
    recursive: bool,
    skip: usize,
    take: usize,
    total: usize,
    taken: usize,
    enter: Option<(Arc<str>, ObjectId, bool)>,
    levels: Vec<Level>,
    seen: Arc<Mutex<Seen>>,
}

impl Walk {
    fn new(root: ObjectId, base: &str, recursive: bool, skip: usize, take: usize) -> Self {
        Self {
            base: base.to_owned(),
            recursive,
            skip,
            take,
            total: 0,
            taken: 0,
            enter: Some(("".into(), root, false)),
            levels: Vec::new(),
            seen: Arc::default(),
        }
    }

    /// Visits one entry. Returns false when none are left.
    fn step(
        &mut self,
        db: &Repository,
        mut row: impl FnMut(&Entry<'_>) -> serde_json::Result<()>,
    ) -> Result<bool, ReadError> {
        if let Some((prefix, oid, lossy)) = self.enter.take() {
            let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            let data = seen.read(db, oid)?;
            self.levels.push(Level {
                prefix,
                lossy,
                data,
                read: 0,
            });
        }
        let Some(level) = self.levels.last_mut() else {
            return Ok(false);
        };
        let rest = &level.data[level.read..];
        let mut entries = gix::objs::TreeRefIter::from_bytes(rest, db.object_hash());
        let Some(entry) = entries.next() else {
            self.levels.pop();
            return Ok(true);
        };
        let entry = entry?;
        level.read += rest.len() - entries.remaining_bytes().len();
        self.total += 1;
        let wanted = self.total > self.skip && self.taken < self.take;
        if !self.recursive && !wanted {
            return Ok(true);
        }
        let mode = entry.mode;
        let filename = String::from_utf8_lossy(entry.filename);
        let lossy = level.lossy || matches!(filename, std::borrow::Cow::Owned(_));
        let name = format!("{}{filename}", level.prefix);
        if self.recursive && mode.is_tree() {
            self.enter = Some((format!("{name}/").into(), entry.oid.to_owned(), lossy));
        }
        if !wanted {
            return Ok(true);
        }
        let (kind, object) = if mode.is_tree() {
            ("dir", "tree")
        } else if mode.is_commit() {
            ("submodule", "commit")
        } else {
            ("file", "blob")
        };
        let full = (!self.base.is_empty()).then(|| format!("{}/{name}", self.base));
        row(&Entry {
            kind,
            lossy,
            mode: &format!("{:0>6}", mode.as_bytes(&mut [0; 6]).to_string()),
            name: &name,
            path: full.as_deref().unwrap_or(&name),
            sha: entry.oid.to_string(),
            r#type: object,
        })
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        self.taken += 1;
        Ok(true)
    }
}

pub async fn tree(
    repo: &Repo,
    root: &str,
    path: &str,
    recursive: bool,
    skip: usize,
    take: usize,
) -> Result<(Vec<Value>, usize), S> {
    let start = Walk::new(id(root)?, path, recursive, skip, take);
    repo.read(move |db| {
        let mut walk = start.clone();
        let mut items = Vec::new();
        while walk.step(db, |entry| {
            items.push(serde_json::to_value(entry)?);
            Ok(())
        })? {}
        Ok((items, walk.total))
    })
    .await
}

// Long enough that a turn costs far more than starting it.
const TURN: Duration = Duration::from_millis(2);

/// The same rows as JSON text, separated by commas. Async workers would hold
/// up every other request while they turn thousands of rows into text, so do
/// that here too. Take turns, because one blocking thread can be all there is.
pub async fn tree_json(
    repo: &Repo,
    root: &str,
    recursive: bool,
    skip: usize,
    take: usize,
    mut body: Vec<u8>,
) -> Result<(Vec<u8>, usize), S> {
    let mut walk = Walk::new(id(root)?, "", recursive, skip, take);
    loop {
        let start = walk;
        let (next, rows, more) = repo
            .read(move |db| {
                // A failed attempt is repeated from here, without its rows.
                let (mut walk, mut rows) = (start.clone(), Vec::new());
                let begun = Instant::now();
                // Always get somewhere, however slow the machine is.
                let more = loop {
                    let first = walk.taken == 0;
                    let more = walk.step(db, |entry| {
                        if !first {
                            rows.push(b',');
                        }
                        serde_json::to_writer(&mut rows, entry)
                    })?;
                    if !more || begun.elapsed() >= TURN {
                        break more;
                    }
                };
                Ok((walk, rows, more))
            })
            .await?;
        body.extend_from_slice(&rows);
        if !more {
            return Ok((body, next.total));
        }
        walk = next;
    }
}
