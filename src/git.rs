use crate::{
    Reply,
    transport::{IDLE, Input},
};
use axum::{
    body::{Body, Bytes},
    http::StatusCode as S,
    response::IntoResponse,
};
use azuniverse_runtime::exec;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command},
    sync::{OwnedSemaphorePermit, RwLock, mpsc},
};

#[cfg(windows)]
mod advertisement;

#[derive(Clone)]
pub struct Repo {
    definition: crate::catalog::Definition,
    dir: PathBuf,
    pub(crate) objects: Arc<Mutex<gix::ThreadSafeRepository>>,
    pub(crate) ref_files: Arc<RwLock<()>>,
    pub(crate) packed_refs: Arc<crate::objects::PackedRefs>,
    store_lock: Arc<StoreLock>,
    push: Arc<RwLock<()>>,
    transfers: Arc<RwLock<()>>,
    uploads: Arc<RwLock<()>>,
    abandoned: Arc<std::sync::atomic::AtomicBool>,
    indexing: Arc<tokio::sync::Mutex<()>>,
    background_stop: azuniverse_runtime::Shutdown,
    pub(crate) history: Arc<crate::browse::History>,
}

impl std::ops::Deref for Repo {
    type Target = crate::catalog::Definition;
    fn deref(&self) -> &Self::Target {
        &self.definition
    }
}

/// Reads a size the way Git's settings do, such as 500m.
pub fn size(text: &str) -> Result<u64, &'static str> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match text[digits.len()..].to_ascii_lowercase().as_str() {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        _ => return Err("unknown unit"),
    };
    let size = digits.parse::<u64>().ok().and_then(|n| n.checked_mul(unit));
    // Git counts in signed 64-bit numbers, and takes 0 for no limit.
    size.filter(|size| (1..=i64::MAX as u64).contains(size))
        .ok_or("size out of range")
}

const IMPORT: &[u8] = b"commit refs/heads/main
committer Fixture <fixture@example.invalid> 1700000000 +0000
data 10
Seed docs
M 100644 inline README.md
data 10
# Azforge
M 100644 inline docs/index.md
data 15
# Documentation

commit refs/heads/preview
committer Fixture <fixture@example.invalid> 1700000001 +0000
data 8
Preview
from refs/heads/main
M 100644 inline README.md
data 10
# Preview

done
";

// Git writers inherit `writers`, so they keep it after the server is killed.
// They never get `_server`: if that one is held, an Azforge is running.
struct StoreLock {
    writers: std::fs::File,
    _server: std::fs::File,
}

// A kill leaves Git finishing its current push or maintenance, usually for a
// few seconds.
const STORE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
// Long enough for a server that is already exiting to let go.
const SERVER_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

fn lock_store(root: &Path, limit: std::time::Duration) -> io::Result<StoreLock> {
    const HOLDER: &str =
        "Git finishing its work after Azforge was killed, or by a running Azforge 0.1.0";
    if !std::fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::other("expected a dedicated data directory"));
    }
    let server = lock_file(root, ".azforge-server-lock")?;
    if !lock_within(&server, SERVER_WAIT, || ())? {
        return Err(io::Error::other(
            "another Azforge is using it. Stop that one or choose a different directory",
        ));
    }
    let writers = lock_file(root, ".azforge-lock")?;
    let seconds = limit.as_secs();
    let waiting = || {
        crate::log::line(format!(
            "data directory {} is in use by {HOLDER}; waiting up to {seconds} seconds",
            root.display()
        ));
    };
    if !lock_within(&writers, limit, waiting)? {
        return Err(io::Error::other(format!(
            "still in use by {HOLDER}, after waiting {seconds} seconds. Stop that Azforge, or try again shortly"
        )));
    }
    Ok(StoreLock {
        writers,
        _server: server,
    })
}

fn lock_file(root: &Path, name: &str) -> io::Result<std::fs::File> {
    use std::fs;
    let path = root.join(name);
    if let Err(e) = fs::File::create_new(&path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::other("invalid data lock"));
    }
    fs::File::open(path)
}

fn lock_within(
    file: &std::fs::File,
    limit: std::time::Duration,
    waiting: impl FnOnce(),
) -> io::Result<bool> {
    use std::{fs::TryLockError, time::Instant};
    let deadline = Instant::now() + limit;
    let mut waiting = Some(waiting);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return Ok(false),
            Err(TryLockError::WouldBlock) => {}
        }
        if let Some(waiting) = waiting.take() {
            waiting();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

// Share the cores between imports that run together. One thread each is as
// fast as one per core each when every core has an import, and Git's memory
// grows with its threads.
fn import_threads(cores: usize, imports: usize) -> usize {
    cores.div_ceil(imports.clamp(1, cores))
}

// Repositories imported on an earlier start need no cores now.
fn not_imported(root: &Path, ids: &[String]) -> usize {
    ids.iter()
        .filter(|id| !root.join(id).try_exists().unwrap_or(false))
        .count()
}

pub async fn seed(
    root: &Path,
    definitions: Vec<crate::catalog::Definition>,
    catalog: crate::catalog::Catalog,
    disposable: bool,
) -> io::Result<(crate::catalog::Catalog, bool)> {
    use futures_util::StreamExt;
    let path = root.to_owned();
    let ids = |wanted: fn(&crate::import::Source) -> bool| -> Vec<String> {
        definitions
            .iter()
            .filter(|d| d.source.as_ref().is_some_and(wanted))
            .map(|d| d.id.clone())
            .collect()
    };
    let every = ids(|_| true);
    let bare = ids(|source| matches!(source, crate::import::Source::Bare(_)));
    let all: Vec<_> = definitions.iter().map(|d| d.id.clone()).collect();
    let (closed, store_lock, new, imports) = exec::spawn_blocking(move || {
        // A new one is closed before anything is made in it.
        if !path.try_exists()? {
            azuniverse_runtime::prepare_data_dir(&path)?;
        }
        let lock = lock_store(&path, STORE_WAIT)?;
        // A disposable directory was closed when it was made.
        let closed = disposable || crate::private::close(&path, &all)?;
        // Clear away imports that never finished.
        crate::import::recover(&path)?;
        let new = not_imported(&path, &every);
        Ok::<_, io::Error>((closed, lock, new, not_imported(&path, &bare)))
    })
    .await
    .map_err(io::Error::other)??;
    let store_lock = Arc::new(store_lock);
    let threads = import_threads(*crate::CPUS, imports);
    // Finish independent imports even when another repository cannot publish.
    let mut rows = futures_util::stream::iter(definitions.into_iter().enumerate())
        .map(|(index, definition)| {
            let lock = store_lock.clone();
            async move {
                let route = definition.route.clone();
                let result = open(root, definition, lock, threads, closed)
                    .await
                    .map_err(|e| io::Error::other(format!("repository {route}: {e}")));
                (index, result)
            }
        })
        .buffer_unordered((*crate::CPUS).max(2))
        .collect::<Vec<_>>()
        .await;
    rows.sort_unstable_by_key(|(index, _)| *index);
    let repos = rows
        .into_iter()
        .map(|(_, row)| row)
        .collect::<io::Result<_>>()?;
    if new > 0 {
        let noun = if new == 1 {
            "repository"
        } else {
            "repositories"
        };
        crate::log::line(format!("Imported {new} {noun}"));
    }
    Ok((catalog.attach(repos), closed))
}

async fn open(
    root: &Path,
    mut definition: crate::catalog::Definition,
    store_lock: Arc<StoreLock>,
    threads: usize,
    closed: bool,
) -> io::Result<Repo> {
    let id = &definition.id;
    let dir = root.join(id);
    if !fs::try_exists(&dir).await? {
        let root = root.to_owned();
        let staging = exec::spawn_blocking(move || {
            let staging = tempfile::Builder::new().prefix(".seed-").tempdir_in(root)?;
            if !closed {
                // If this fails, the data directory has had a warning already.
                let _ = azuniverse_runtime::keep_private(staging.path());
            }
            Ok::<_, io::Error>(staging)
        })
        .await
        .map_err(io::Error::other)??;
        fs::write(staging.path().join("azforge-pending"), b"import-1").await?;
        run(
            staging.path(),
            &[
                "init",
                "--bare",
                &format!("--initial-branch={}", definition.default_branch),
                "--template=",
            ],
            &[],
        )
        .await?;
        if definition.sample {
            run(staging.path(), &["fast-import", "--quiet"], IMPORT).await?;
        }
        if let Some(crate::import::Source::Folder(path)) = &definition.source {
            let (mut git, mut input, output) = spawn(
                staging.path(),
                &[
                    "-c",
                    "core.bigFileThreshold=1m",
                    "fast-import",
                    "--quiet",
                    "--done",
                ],
                Some(&store_lock.writers),
                false,
            )
            .await?;
            drop(output);
            crate::import::folder(path, &definition.default_branch, &mut input)
                .await
                .map_err(crate::import::at(path))?;
            drop(input);
            if !git.0.wait().await?.success() {
                return Err(io::Error::other(format!(
                    "could not import folder {}",
                    path.display()
                )));
            }
        }
        if let Some(crate::import::Source::Bare(path)) = &definition.source {
            let branch = crate::bare::import(path, staging.path(), &store_lock.writers, threads)
                .await
                .map_err(crate::import::at(path))?;
            fs::write(
                staging.path().join("HEAD"),
                format!("ref: refs/heads/{branch}\n"),
            )
            .await?;
            // Pruning thousands of imported loose refs can take seconds on
            // Windows. Do it on the staged copy, before readers need the lock.
            #[cfg(windows)]
            run(staging.path(), &["pack-refs", "--all"], &[]).await?;
        }
        fs::write(staging.path().join("azforge-fixture"), id).await?;
        publish(staging.path(), &dir).await?;
        let _ = staging.keep();
        fs::remove_file(dir.join("azforge-pending")).await?;
    }
    let marker = dir.join("azforge-fixture");
    if !fs::symlink_metadata(&dir).await?.is_dir()
        || !fs::symlink_metadata(&marker).await?.is_file()
        || fs::metadata(&marker).await?.len() != id.len() as u64
        || fs::read(&marker).await? != id.as_bytes()
    {
        return Err(io::Error::other("not an Azforge fixture"));
    }
    let path = dir.clone();
    exec::spawn_blocking(move || crate::settings::check(&path))
        .await
        .map_err(io::Error::other)??;
    recover(&dir, true).await?;
    if definition.sample {
        run(&dir, &["rev-parse", "--verify", "HEAD^{commit}"], &[]).await?;
    } else if matches!(&definition.source, Some(crate::import::Source::Bare(_))) {
        definition.default_branch =
            crate::bare::branch(&fs::read_to_string(dir.join("HEAD")).await?)?.into();
    } else if fs::read_to_string(dir.join("HEAD")).await?.trim_end()
        != format!("ref: refs/heads/{}", definition.default_branch)
    {
        return Err(io::Error::other(format!(
            "default branch changed for {}",
            definition.route
        )));
    }
    let path = dir.clone();
    let (objects, indexed) = exec::spawn_blocking(move || {
        let indexed = has_path_index(&path);
        gix::ThreadSafeRepository::open_opts(path, crate::objects::options())
            .map(|objects| (objects, indexed))
    })
    .await
    .map_err(io::Error::other)?
    .map_err(io::Error::other)?;
    Ok(Repo {
        definition,
        dir,
        objects: Arc::new(Mutex::new(objects)),
        ref_files: Arc::default(),
        packed_refs: Arc::default(),
        store_lock,
        push: Arc::default(),
        transfers: Arc::default(),
        uploads: Arc::default(),
        abandoned: Arc::default(),
        indexing: Arc::default(),
        background_stop: azuniverse_runtime::Shutdown::new(),
        history: Arc::new(crate::browse::History::new(indexed)),
    })
}

async fn publish(staged: &Path, dir: &Path) -> io::Result<()> {
    let (staged, dir) = (staged.to_owned(), dir.to_owned());
    exec::spawn_blocking(move || publish_blocking(&staged, &dir))
        .await
        .map_err(io::Error::other)?
}

pub(crate) fn publish_blocking(staged: &Path, dir: &Path) -> io::Result<()> {
    retry_while_held(|| std::fs::rename(staged, dir))
}

/// On Windows, a virus scanner or indexer can hold a file open for a moment.
pub(crate) fn retry_while_held<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    #[cfg(windows)]
    for millis in [20, 40, 80, 160, 320, 400] {
        match attempt() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(millis));
            }
            result => return result,
        }
    }
    attempt()
}

#[cfg(all(windows, test))]
#[tokio::test]
#[allow(clippy::unwrap_used, reason = "test fixture")]
async fn publish_waits_for_a_brief_handle_but_not_a_permanent_one() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;
    let root = tempfile::tempdir_in(".").unwrap();
    let staged = root.path().join("staging");
    let path = staged.join("HEAD");
    let target = root.path().join("published");
    fs::create_dir(&staged).await.unwrap();
    fs::write(&path, b"fixture").await.unwrap();
    let handle = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let (result, ()) = tokio::join!(publish(&staged, &target), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(handle);
    });
    result.unwrap();
    let _held = std::fs::File::options()
        .read(true)
        .share_mode(1)
        .open(target.join("HEAD"))
        .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(5), publish(&target, &staged))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(5 | 32 | 33)));
}

// Git writes one index with one thread, so each takes about one core.
// Leave the rest to requests when many repositories need an index.
static INDEX_CORES: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new((*crate::CPUS / 2).max(1)));

// Git's own maintenance can write a commit graph without paths, and later
// split writes never add them, so finding a graph isn't enough.
fn has_path_index(dir: &Path) -> bool {
    use std::io::Read;
    let info = dir.join("objects/info");
    let has_paths = |graph: &Path| {
        // The file starts with a short table naming its sections.
        let mut head = Vec::new();
        std::fs::File::open(graph)
            .and_then(|file| file.take(256).read_to_end(&mut head))
            .is_ok()
            && head.windows(4).any(|name| name == b"BIDX")
    };
    let layers = info.join("commit-graphs");
    has_paths(&info.join("commit-graph"))
        || std::fs::read_to_string(layers.join("commit-graph-chain")).is_ok_and(|chain| {
            chain
                .lines()
                .all(|id| has_paths(&layers.join(format!("graph-{id}.graph"))))
        })
}

async fn recover(dir: &Path, startup: bool) -> io::Result<()> {
    let dir = dir.to_owned();
    exec::spawn_blocking(move || inspect_files(&dir, startup))
        .await
        .map_err(io::Error::other)?
}

fn quarantine(name: &std::ffi::OsStr) -> bool {
    ["incoming-", "tmp_objdir-incoming-"]
        .iter()
        .any(|prefix| name.to_string_lossy().starts_with(prefix))
}

fn inspect_files(dir: &Path, startup: bool) -> io::Result<()> {
    use std::fs;
    let mut pending = vec![dir.to_owned()];
    let mut locks = Vec::new();
    let mut leftovers = Vec::new();
    let mut incoming = Vec::new();
    let objects = dir.join("objects");
    while let Some(path) = pending.pop() {
        if !fs::symlink_metadata(&path)?.is_dir() {
            return Err(io::Error::other("not a managed repository directory"));
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            // Other clients can still be uploading into their quarantines.
            if !startup
                && entry.path().parent() == Some(dir)
                && entry.file_name() != "refs"
                && entry.file_name() != "packed-refs.lock"
            {
                continue;
            }
            let meta = fs::symlink_metadata(entry.path())?;
            // Git names its unfinished packs, indexes, graphs and objects this
            // way and leaves them behind when it is killed.
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let unfinished = startup
                && entry.path().starts_with(&objects)
                && (name.starts_with("tmp_")
                    || name.starts_with(".tmp-")
                    || name.starts_with("packs_")
                        && entry.path().parent() == Some(objects.join("info").as_path()));
            if meta.is_dir() {
                if entry.path().parent() == Some(objects.as_path())
                    && (unfinished || quarantine(&entry.file_name()))
                {
                    incoming.push(entry.path());
                } else {
                    pending.push(entry.path());
                }
            } else if !meta.is_file() {
                return Err(io::Error::other("unsupported repository entry"));
            } else if entry.path().extension().is_some_and(|ext| ext == "lock") {
                locks.push(entry.path());
            } else if unfinished {
                leftovers.push(entry.path());
            }
        }
    }
    // Ref updates are excluded. Only startup owns the entire object store.
    for path in locks {
        fs::remove_file(&path).map_err(|e| {
            io::Error::other(format!(
                "cannot remove {}, which stops Git from working: {e}. Close the program that has it open, such as a virus scanner or a backup, and try again",
                path.display()
            ))
        })?;
    }
    // These only take up space, so a virus scanner that has one open is no
    // reason not to start.
    let files = leftovers.iter().map(|path| (path, fs::remove_file(path)));
    let folders = incoming.iter().map(|path| (path, fs::remove_dir_all(path)));
    for (path, result) in files.chain(folders) {
        if let Err(e) = result {
            crate::log::line(format!(
                "could not remove {}, left by an interrupted Git ({e}); trying again at the next start",
                path.display()
            ));
        }
    }
    Ok(())
}

// Read before the workers start, so it's what the whole process may use.
#[cfg(target_os = "linux")]
pub(crate) static CORES: std::sync::LazyLock<io::Result<rustix::thread::CpuSet>> =
    std::sync::LazyLock::new(|| rustix::thread::sched_getaffinity(None).map_err(Into::into));

pub(crate) struct ProcessTree(pub(crate) Box<dyn ChildWrapper>);

impl ProcessTree {
    pub(crate) async fn spawn(cmd: Command) -> io::Result<Self> {
        let start = move || {
            let mut command = CommandWrap::from(cmd);
            command.wrap(KillOnDrop);
            #[cfg(windows)]
            command.wrap(process_wrap::tokio::JobObject);
            #[cfg(unix)]
            command.wrap(process_wrap::tokio::ProcessGroup::leader());
            command.spawn().map(Self)
        };
        // A start is quick on Linux, so don't make it wait behind slow
        // repository reads on the blocking threads. But async workers are
        // pinned to one core each and a child keeps its parent's pin, which
        // would hold all of Git's threads to that core. Lift it meanwhile.
        #[cfg(target_os = "linux")]
        {
            use rustix::thread::{sched_getaffinity, sched_setaffinity};
            let (Ok(all), Ok(pin)) = (&*CORES, sched_getaffinity(None)) else {
                return start();
            };
            let _ = sched_setaffinity(None, all);
            let tree = start();
            let _ = sched_setaffinity(None, &pin);
            tree
        }
        // Elsewhere children don't inherit a pin, but starting one on Windows
        // is slow enough to hold up every other request on the worker.
        #[cfg(not(target_os = "linux"))]
        {
            exec::spawn_blocking(start)
                .await
                .map_err(io::Error::other)?
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        // Tokio's kill-on-drop alone only covers the direct child, not
        // Git for Windows' launcher or a running pack helper.
        if self.0.id().is_some() {
            let _ = self.0.start_kill();
        }
    }
}

pub(crate) fn git_command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "gc.autoDetach=false",
            "-c",
            "maintenance.autoDetach=false",
            "-c",
            "maintenance.pack-refs.enabled=false",
            "-c",
            "gc.packRefs=false",
            "-c",
            "receive.autogc=false",
            // Repack prunes empty loose-object directories, including ones
            // receive-pack has just created to migrate quarantined objects.
            // Keep incoming objects packed and protected by Git's .keep.
            "-c",
            "receive.unpackLimit=1",
            "-c",
            "receive.denyDeleteCurrent=true",
            "-c",
            "receive.denyCurrentBranch=refuse",
            "-c",
            "receive.fsckObjects=true",
            // Each of Git's threads compares a file with ten others, all in
            // memory. With large text files that took 2 GB and three times as
            // long, for a pack of the same size. Don't lower
            // core.bigFileThreshold as well: it stops Git from storing or
            // sending just the changes to such files.
            "-c",
            "pack.windowMemory=64m",
        ]);
    cmd
}

async fn spawn(
    dir: &Path,
    args: &[&str],
    store_lock: Option<&std::fs::File>,
    v2: bool,
) -> io::Result<(ProcessTree, ChildStdin, ChildStdout)> {
    let mut cmd = git_command(dir);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if v2 {
        cmd.env("GIT_PROTOCOL", "version=2");
    }
    // A Unix writer can outlive a killed server. Its unused stderr carries
    // a read-only duplicate of the flock so recovery can't race that writer.
    // On Windows the job object terminates the tree when the server exits.
    if cfg!(unix)
        && let Some(lock) = store_lock
    {
        cmd.stderr(Stdio::from(lock.try_clone()?));
    }
    let mut child = ProcessTree::spawn(cmd).await?;
    let stdin = child
        .0
        .stdin()
        .take()
        .ok_or_else(|| io::Error::other("git stdin"))?;
    let stdout = child
        .0
        .stdout()
        .take()
        .ok_or_else(|| io::Error::other("git stdout"))?;
    Ok((child, stdin, stdout))
}

async fn run(dir: &Path, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
    run_up_to(u64::MAX, dir, args, input).await
}

/// Fails with `FileTooLarge` instead of holding more than `limit` bytes.
async fn run_up_to(limit: u64, dir: &Path, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
    let (mut child, mut stdin, stdout) = spawn(dir, args, None, false).await?;
    let mut stdout = stdout.take(limit.saturating_add(1));
    let mut result = Vec::new();
    tokio::try_join!(
        async {
            stdin.write_all(input).await?;
            drop(stdin);
            Ok(())
        },
        async {
            let read = stdout.read_to_end(&mut result).await?;
            if read as u64 > limit {
                return Err(io::Error::from(io::ErrorKind::FileTooLarge));
            }
            Ok(())
        }
    )?;
    let status = child.0.wait().await?;
    if !status.success() {
        return Err(io::Error::other(format!("git {} failed", args[0])));
    }
    Ok(result)
}

// Older versions replace and delete files in a way Windows refuses while
// gix has a pack mapped, so they can't repack.
#[cfg(windows)]
const OLDEST: [u32; 3] = [2, 48, 1];

#[cfg(windows)]
fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.strip_prefix("git version ")?.split('.').map(|part| {
        let end = part.find(|c: char| !c.is_ascii_digit());
        part[..end.unwrap_or(part.len())].parse().ok()
    });
    Some([
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ])
}

#[cfg(windows)]
pub async fn require_supported() -> io::Result<()> {
    let [major, minor, patch] = OLDEST;
    let needed = format!("Azforge needs Git for Windows {major}.{minor}.{patch} or newer");
    let here = Path::new(".");
    let output = run(here, &["version"], &[]).await.map_err(|e| {
        io::Error::other(if e.kind() == io::ErrorKind::NotFound {
            format!("{needed}, but there is no git.exe on PATH")
        } else {
            format!("{needed}, but asking Git for its version failed: {e}")
        })
    })?;
    let text = String::from_utf8_lossy(&output);
    let text = text.trim();
    let Some(found) = version(text) else {
        return Err(io::Error::other(format!(
            "{needed}, but the version it reported can't be read: {text:?}"
        )));
    };
    if found >= OLDEST {
        return Ok(());
    }
    let place = run(here, &["--exec-path"], &[]).await.unwrap_or_default();
    Err(io::Error::other(format!(
        "{needed}, but found {text} ({}). Older versions can't tidy up a repository while Azforge has it open",
        String::from_utf8_lossy(&place).trim()
    )))
}

#[cfg(all(windows, test))]
#[test]
fn git_versions_compare_as_numbers() {
    let supported = |text: &str| version(&format!("git version {text}")).map(|v| v >= OLDEST);
    for text in [
        "2.48.1",
        "2.48.1.windows.1",
        "2.48.1.vfs.0.0",
        "2.49.0-rc1",
        "2.100.0",
        "3.0",
    ] {
        assert_eq!(supported(text), Some(true), "{text}");
    }
    for text in [
        "2.5.0",
        "2.47.1.windows.1",
        "2.48.0",
        "2.48.0.windows.1",
        "1.99.9",
    ] {
        assert_eq!(supported(text), Some(false), "{text}");
    }
    for text in ["", "two", "2", "2.", "99999999999.1"] {
        assert_eq!(supported(text), None, "{text}");
    }
    assert_eq!(version("2.48.1"), None);
}

async fn pump(
    mut stdout: impl tokio::io::AsyncRead + Unpin,
    tx: &mpsc::Sender<Bytes>,
    writer: bool,
) -> io::Result<()> {
    loop {
        let mut chunk = Vec::with_capacity(64 * 1024);
        let n = stdout.read_buf(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        if writer && tx.is_closed() {
            continue;
        }
        let sent = tokio::time::timeout(IDLE, tx.send(Bytes::from(chunk))).await?;
        if !writer && sent.is_err() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
    }
}

async fn response_body(
    mut rx: mpsc::Receiver<Bytes>,
    task: exec::JoinHandle<Result<(), S>>,
    mut prefix: Vec<u8>,
) -> Result<Body, S> {
    let Some(first) = rx.recv().await else {
        // A flush-only negotiation probe succeeds without writing a pack.
        task.await.map_err(|_| S::INTERNAL_SERVER_ERROR)??;
        return Ok(Body::from(prefix));
    };
    let first = if prefix.is_empty() {
        first
    } else {
        prefix.extend_from_slice(&first);
        Bytes::from(prefix)
    };
    let stream = futures_util::stream::try_unfold(
        (Some(first), rx, task),
        |(first, mut rx, task)| async move {
            let next = match first {
                Some(data) => Some(data),
                None => rx.recv().await,
            };
            if let Some(data) = next {
                Ok::<_, io::Error>(Some((data, (None, rx, task))))
            } else {
                task.await
                    .map_err(io::Error::other)?
                    .map_err(|_| io::Error::other("Git transfer failed"))?;
                Ok(None)
            }
        },
    );
    Ok(Body::from_stream(stream))
}

// A queued writer blocks later readers. Listings normally take well under a
// second, so after three one has stalled: let new ones in and leave packing to
// the next push.
#[cfg(windows)]
async fn packing_turn(lock: &RwLock<()>) -> Option<tokio::sync::RwLockWriteGuard<'_, ()>> {
    tokio::time::timeout(std::time::Duration::from_secs(3), lock.write())
        .await
        .ok()
}

impl Repo {
    async fn clean_abandoned(&self) -> io::Result<()> {
        use std::sync::atomic::Ordering;
        if !self.abandoned.load(Ordering::Acquire) {
            return Ok(());
        }
        // Git generates quarantine names. If another receive-pack is live
        // we cannot infer ownership; let the last writer clean up instead.
        let Ok(guard) = self.uploads.clone().try_write_owned() else {
            return Ok(());
        };
        let objects = self.dir.join("objects");
        let abandoned = self.abandoned.clone();
        exec::spawn_blocking(move || {
            let _guard = guard;
            for entry in std::fs::read_dir(objects)? {
                let entry = entry?;
                if quarantine(&entry.file_name()) && entry.file_type()?.is_dir() {
                    std::fs::remove_dir_all(entry.path())?;
                }
            }
            abandoned.store(false, Ordering::Release);
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn maintenance(&self, args: &[&str]) -> io::Result<()> {
        let (mut child, stdin, mut stdout) =
            spawn(&self.dir, args, Some(&self.store_lock.writers), false).await?;
        drop(stdin);
        let status = tokio::select! {
            () = self.background_stop.wait() => {
                let _ = child.0.start_kill();
                child.0.wait().await?;
                return Ok(());
            },
            status = async {
                tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
                child.0.wait().await
            } => status?,
        };
        if !status.success() {
            return Err(io::Error::other("Git maintenance failed"));
        }
        Ok(())
    }

    fn maintain_when_idle(&self) {
        self.history.changed();
        let Ok(exclusive) = self.push.clone().try_write_owned() else {
            // The last concurrent writer will schedule maintenance.
            return;
        };
        // Let new pushes proceed while Git checks its own loose object and
        // pack thresholds. The shared guard keeps recovery and shutdown out.
        let guard = tokio::sync::OwnedRwLockWriteGuard::downgrade(exclusive);
        let repo = self.clone();
        drop(exec::spawn(async move {
            let result = async {
                // A ref walk opens packed-refs before the loose files. Don't
                // let pack-refs remove a loose file halfway through that walk.
                // Normal pushes, blob reads and object repacking stay concurrent.
                // Queue behind existing Windows listings, rather than skipping
                // packing indefinitely while new fetches keep arriving.
                #[cfg(windows)]
                let turn = tokio::select! {
                    () = repo.background_stop.wait() => return Ok(()),
                    guard = packing_turn(&repo.ref_files) => guard,
                };
                #[cfg(not(windows))]
                let turn = repo.ref_files.try_write().ok();
                if let Some(_exclusive) = turn {
                    repo.maintenance(&["maintenance", "run", "--auto", "--task=pack-refs"])
                        .await?;
                }
                // This can write a commit graph too. Two writers at once make
                // one of them fail.
                let _turn = repo.indexing.lock().await;
                repo.maintenance(&["maintenance", "run", "--auto"]).await
            }
            .await;
            if result.is_err() {
                crate::log::line(format!("Git maintenance failed for {}", repo.id));
            }
            // A push that couldn't schedule its own index did so because of
            // this guard. Release it first, so that push is seen here.
            drop(guard);
            repo.index_paths();
        }));
    }

    // Index which files each commit changed, so path searches skip the rest.
    // Commit-graph writes never edit refs. They mustn't delay ref-lock
    // recovery or queue later pushes behind a long history scan.
    pub(crate) fn index_paths(&self) {
        let repo = self.clone();
        drop(exec::spawn(async move {
            let _guard = repo.transfers.clone().read_owned().await;
            while repo.history.needs_graph() {
                let _core = tokio::select! {
                    biased;
                    () = repo.background_stop.wait() => return,
                    core = INDEX_CORES.acquire() => core,
                };
                // Whoever holds the turn looks again after releasing it, so a
                // push that arrives meanwhile isn't missed.
                let Ok(_turn) = repo.indexing.try_lock() else {
                    return;
                };
                if repo.history.take_needs_graph() && repo.write_index().await.is_err() {
                    repo.history.changed();
                    crate::log::line(format!("Git path indexing failed for {}", repo.id));
                    return;
                }
            }
        }));
    }

    async fn write_index(&self) -> io::Result<()> {
        let dir = self.dir.clone();
        let indexed = exec::spawn_blocking(move || has_path_index(&dir))
            .await
            .map_err(io::Error::other)?;
        let mut args = vec!["commit-graph", "write", "--reachable", "--changed-paths"];
        // A split write only adds new commits. A whole one also repairs a
        // graph that has no paths.
        if indexed {
            args.push("--split");
        }
        self.maintenance(&args).await
    }

    pub async fn stream(&self, args: &[&str]) -> Result<Body, S> {
        self.stream_from(args, Vec::new(), None).await
    }

    /// Gives `slot` back when Git ends. A client that stops reading keeps the
    /// reply open for longer, but Git is stopped after `IDLE`.
    pub async fn stream_from(
        &self,
        args: &[&str],
        input: Vec<u8>,
        slot: Option<OwnedSemaphorePermit>,
    ) -> Result<Body, S> {
        let (mut child, mut stdin, stdout) = spawn(&self.dir, args, None, false)
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let (tx, rx) = mpsc::channel(1);
        let transfer = async move {
            let _slot = slot;
            let io = async {
                tokio::try_join!(
                    async {
                        stdin.write_all(&input).await?;
                        drop(stdin);
                        Ok(())
                    },
                    pump(stdout, &tx, false)
                )
            };
            tokio::select! {
                () = tx.closed()=>return Err(S::BAD_REQUEST),
                res = io=>res.map_err(|_| S::INTERNAL_SERVER_ERROR)?,
            };
            child
                .0
                .wait()
                .await
                .map_err(|_| S::INTERNAL_SERVER_ERROR)?
                .success()
                .then_some(())
                .ok_or(S::NOT_FOUND)
        };
        let task = exec::spawn(async move {
            let result = crate::log::GUARD.run(transfer).await;
            result.unwrap_or(Err(S::INTERNAL_SERVER_ERROR))
        });
        response_body(rx, task, Vec::new()).await
    }
    pub fn stop_background(&self) {
        self.background_stop.trigger();
    }

    pub async fn drain_push(&self) {
        self.stop_background();
        drop(self.transfers.write().await);
        drop(self.push.write().await);
    }

    pub async fn bytes(&self, args: &[&str]) -> Result<Vec<u8>, S> {
        run(&self.dir, args, &[]).await.map_err(|_| S::NOT_FOUND)
    }
    pub async fn text(&self, args: &[&str]) -> Result<String, S> {
        String::from_utf8(self.bytes(args).await?).map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)
    }
    /// A page of commit history, which is held in memory.
    pub async fn page(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>, S> {
        run_up_to(crate::browse::PAGE_BYTES, &self.dir, args, input)
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::FileTooLarge => crate::browse::TOO_LARGE,
                _ => S::NOT_FOUND,
            })
    }

    pub async fn rpc(
        &self,
        write: bool,
        advertise: bool,
        v2: bool,
        input: Input,
        app: crate::Shared,
        token: String,
    ) -> Reply {
        let op = if write { "receive-pack" } else { "upload-pack" };
        let mut args = vec![op, "--stateless-rpc"];
        let mut output = Vec::new();
        let kind = if advertise {
            args.push("--advertise-refs");
            if !v2 {
                let line = format!("# service=git-{op}\n");
                output.extend(format!("{:04x}{line}0000", line.len() + 4).as_bytes());
            }
            "advertisement"
        } else {
            "result"
        };
        args.push(".");
        let headers = [
            ("content-type", format!("application/x-git-{op}-{kind}")),
            ("cache-control", "no-store".into()),
        ];
        let writer = write && !advertise;
        #[cfg(windows)]
        let mut input = input;
        #[cfg(windows)]
        if !write && advertise != v2 {
            let request = if advertise {
                Some(Vec::new())
            } else {
                tokio::time::timeout(IDLE, input.take_listing())
                    .await
                    .map_err(|_| S::REQUEST_TIMEOUT)??
            };
            if let Some(request) = request {
                crate::auth::authorize(&app, self, &token, false).await?;
                let body = advertisement::checked(self, &args, request, output).await?;
                return Ok((headers, body).into_response());
            }
        }
        // This guard tracks detached tasks only for shutdown, never recovery.
        let transfer = self.transfers.clone().read_owned().await;
        let upload = if writer {
            Some(self.uploads.clone().read_owned().await)
        } else {
            None
        };
        let repo = self.clone();
        // Allow the pipe to run ahead while Hyper flushes a socket write.
        let (tx, rx) = mpsc::channel(4);
        let task = exec::spawn(async move {
            let _transfer = transfer;
            let limit = app
                .max_push_size
                .map(|size| format!("receive.maxInputSize={size}"));
            let mut args = args;
            if writer && let Some(limit) = &limit {
                args.splice(0..0, ["-c", limit]);
            }
            // Start Git here so the guards above outlive it even if the
            // request goes away first.
            let start = spawn(
                &repo.dir,
                &args,
                writer.then_some(&repo.store_lock.writers),
                v2,
            );
            let (mut child, stdin, stdout) = crate::log::GUARD
                .run(start)
                .await
                .map_err(|_| S::INTERNAL_SERVER_ERROR)?
                .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            let mut guard = None;
            let mut stdout = stdout;
            let input_publish = input.publication.clone();
            let io = async {
                tokio::try_join!(
                    async {
                        let mut stdin = stdin;
                        let prepare = async {
                            let tail = input.prefix(&mut stdin).await?;
                            crate::auth::authorize(&app, &repo, &token, write).await?;
                            if writer {
                                // Without the end of the pack, Git changes nothing.
                                if tail.is_none() {
                                    return Ok(None);
                                }
                                guard = Some(repo.push.read().await);
                                input_publish.start();
                                if app.stop.is_triggered() {
                                    return Err(S::SERVICE_UNAVAILABLE);
                                }
                            }
                            Ok::<_, S>(tail)
                        };
                        let tail = tokio::select! {
                            biased;
                            () = app.stop.wait() => return Err(S::SERVICE_UNAVAILABLE),
                            tail = prepare => tail?,
                        };
                        // If Git has stopped reading, its own answer says why.
                        let _ = stdin.write_all(&tail.unwrap_or_default()).await;
                        Ok(())
                    },
                    async {
                        pump(&mut stdout, &tx, writer)
                            .await
                            .map_err(|_| S::BAD_REQUEST)
                    }
                )?;
                Ok(())
            };
            // After a panic, clean up as after any other failure.
            let io = async {
                let result = crate::log::GUARD.run(io).await;
                result.unwrap_or(Err(S::INTERNAL_SERVER_ERROR))
            };
            let result = tokio::select! {
                () = tx.closed(), if !writer => Err(S::BAD_REQUEST),
                r = io => r,
            };
            if result.is_err() && child.0.id().is_some() {
                // Dropping the forwarding future closed stdin. Drain the
                // diagnostic result so receive-pack can remove its own
                // quarantine on EOF rather than dying on a closed pipe.
                let exited = if writer {
                    tokio::select! {
                        () = app.stop.wait() => false,
                        waited = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                            tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
                            child.0.wait().await
                        }) => matches!(waited, Ok(Ok(_))),
                    }
                } else {
                    false
                };
                if !exited {
                    let _ = child.0.start_kill();
                    if writer {
                        repo.abandoned
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }
            let status = child.0.wait().await.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            if guard.is_some() {
                input_publish.finish();
            }
            drop(upload);
            if writer {
                repo.clean_abandoned()
                    .await
                    .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            }
            let publishing = guard.is_some();
            drop(guard);
            if publishing && !status.success() {
                let _exclusive = repo.push.write().await;
                recover(&repo.dir, false)
                    .await
                    .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            } else if publishing {
                repo.maintain_when_idle();
            }
            result?;
            status.success().then_some(()).ok_or(S::BAD_REQUEST)
        });
        Ok((headers, response_body(rx, task, output).await?).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn a_stalled_listing_does_not_block_later_readers_behind_packing() {
        let lock = RwLock::new(());
        let _stalled = lock.read().await;
        let start = tokio::time::Instant::now();
        let (turn, _later) = tokio::join!(biased; packing_turn(&lock), lock.read());
        assert!(turn.is_none());
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }

    #[test]
    fn a_store_that_stays_locked_says_what_may_hold_it() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let held = std::fs::File::create(dir.path().join(".azforge-lock"))?;
        held.try_lock()?;
        let error = lock_store(dir.path(), Duration::ZERO)
            .err()
            .ok_or_else(|| io::Error::other("took a held lock"))?;
        assert!(
            error
                .to_string()
                .contains("still in use by Git finishing its work")
        );
        drop(held);
        lock_store(dir.path(), Duration::ZERO).map(drop)
    }

    #[tokio::test(start_paused = true)]
    async fn slow_reader_keeps_streaming_but_a_full_channel_times_out() -> io::Result<()> {
        let bytes = vec![42; 32 * 1024 * 10];
        let (tx, mut rx) = mpsc::channel(1);
        let (output, received) = tokio::join!(
            async {
                let result = pump(bytes.as_slice(), &tx, false).await;
                drop(tx);
                result
            },
            async {
                let mut total = 0;
                while let Some(chunk) = rx.recv().await {
                    sleep(IDLE / 2).await;
                    total += chunk.len();
                }
                total
            }
        );
        output?;
        assert_eq!(received, bytes.len());
        let (tx, _rx) = mpsc::channel(1);
        assert!(
            matches!(pump(bytes.as_slice(),&tx,false).await,Err(e) if e.kind()==io::ErrorKind::TimedOut)
        );
        Ok(())
    }

    #[test]
    fn imports_share_the_cores_between_them() {
        let threads = [(16, 0), (16, 1), (16, 3), (16, 16), (16, 40), (1, 5)]
            .map(|(cores, imports)| import_threads(cores, imports));
        assert_eq!(threads, [16, 16, 6, 1, 1, 1]);
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "test fixture")]
    fn only_repositories_still_to_import_share_the_cores() {
        let root = tempfile::tempdir_in(".").unwrap();
        let ids = ["a", "b", "c"].map(str::to_owned);
        assert_eq!(not_imported(root.path(), &ids), 3);
        for id in &ids[..2] {
            std::fs::create_dir(root.path().join(id)).unwrap();
        }
        assert_eq!(not_imported(root.path(), &ids), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "A failed worker or child must fail this test"
    )]
    fn git_can_use_every_core_when_started_from_a_pinned_worker() {
        use azuniverse_runtime::{BootOptions, boot};
        let cores = |status: &str| {
            let list = status.lines().find(|l| l.starts_with("Cpus_allowed_list:"));
            list.unwrap().to_owned()
        };
        std::sync::LazyLock::force(&CORES);
        let before = cores(&std::fs::read_to_string("/proc/thread-self/status").unwrap());
        let child = boot::block_on_with(&BootOptions::new("forge-test"), |_| async {
            let own = || cores(&std::fs::read_to_string("/proc/thread-self/status").unwrap());
            let pin = own();
            let mut cmd = Command::new("cat");
            cmd.arg("/proc/self/status").stdout(Stdio::piped());
            let mut tree = ProcessTree::spawn(cmd).await.unwrap();
            assert_eq!(own(), pin);
            let mut status = String::new();
            let mut out = tree.0.stdout().take().unwrap();
            out.read_to_string(&mut status).await.unwrap();
            tree.0.wait().await.unwrap();
            status
        })
        .unwrap();
        assert_eq!(cores(&child), before);
    }

    #[tokio::test]
    async fn cancellation_closes_grandchild_socket() -> io::Result<()> {
        use tokio::net::{TcpListener, TcpStream};
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args([
            "--exact",
            "git::tests::cancellation_closes_grandchild_socket",
        ])
        .stdout(Stdio::null());
        if let Ok(port) = std::env::var("AZFORGE_TEST_CHILD_PORT") {
            if std::env::var_os("AZFORGE_TEST_GRANDCHILD").is_some() {
                let port = port.parse::<u16>().map_err(io::Error::other)?;
                let mut socket = TcpStream::connect(("127.0.0.1", port)).await?;
                let _ = timeout(Duration::from_secs(30), socket.read_u8()).await;
            } else {
                cmd.env("AZFORGE_TEST_GRANDCHILD", "1").status().await?;
            }
            return Ok(());
        }
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        cmd.env(
            "AZFORGE_TEST_CHILD_PORT",
            listener.local_addr()?.port().to_string(),
        );
        let tree = ProcessTree::spawn(cmd).await?;
        let (mut socket, _) = timeout(Duration::from_secs(10), listener.accept()).await??;
        drop(tree);
        let result = timeout(Duration::from_secs(5), socket.read(&mut [0])).await?;
        assert!(
            matches!(result, Ok(0))
                || matches!(result,Err(ref e) if matches!(e.kind(),io::ErrorKind::ConnectionReset|io::ErrorKind::ConnectionAborted))
        );
        Ok(())
    }
}
