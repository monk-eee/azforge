use crate::Reply;
use axum::{
    body::{Body, Bytes},
    http::StatusCode as S,
    response::IntoResponse,
};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, ChildStdout, Command},
    sync::{OwnedSemaphorePermit, mpsc},
};

pub const LIMIT: usize = 8 * 1024 * 1024;

pub struct Repo {
    pub id: &'static str,
    pub route: &'static str,
    pub name: &'static str,
    pub number: u32,
    pub project: Option<&'static str>,
    dir: PathBuf,
    store_lock: Arc<std::fs::File>,
    push: Arc<tokio::sync::Mutex<()>>,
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

fn lock_store(root: &Path) -> io::Result<std::fs::File> {
    use std::fs;
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::other("expected a dedicated data directory"));
    }
    let path = root.join(".azforge-lock");
    if let Err(e) = fs::File::create_new(&path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::other("invalid data lock"));
    }
    let file = fs::File::open(path)?;
    file.try_lock()?;
    Ok(file)
}

pub async fn seed(root: &Path) -> io::Result<Vec<Repo>> {
    let path = root.to_owned();
    let store_lock = Arc::new(tokio::task::spawn_blocking(move || lock_store(&path)).await??);
    let mut repos = Vec::new();
    for (id, route, name, number, project) in [
        ("gh-docs", "/octo/docs.git", "docs", 101, None),
        ("gh-other", "/octo/other.git", "other", 102, None),
        ("az-site", "/acme/site/_git/docs", "docs", 201, Some("site")),
        (
            "az-private",
            "/acme/private/_git/docs",
            "docs",
            202,
            Some("private"),
        ),
    ] {
        let dir = root.join(id);
        let repo = Repo {
            id,
            route,
            name,
            number,
            project,
            dir: dir.clone(),
            store_lock: store_lock.clone(),
            push: Arc::default(),
        };
        if !fs::try_exists(&dir).await? {
            let staging = tempfile::Builder::new().prefix(".seed-").tempdir_in(root)?;
            run(
                staging.path(),
                &["init", "--bare", "--initial-branch=main", "--template="],
                &[],
            )
            .await?;
            run(staging.path(), &["fast-import", "--quiet"], IMPORT).await?;
            fs::write(staging.path().join("azforge-fixture"), id).await?;
            fs::rename(staging.path(), &dir).await?;
        }
        let marker = dir.join("azforge-fixture");
        if !fs::symlink_metadata(&dir).await?.is_dir()
            || !fs::symlink_metadata(&marker).await?.is_file()
            || fs::metadata(&marker).await?.len() != id.len() as u64
            || fs::read(&marker).await? != id.as_bytes()
        {
            return Err(io::Error::other("not an Azforge fixture"));
        }
        inspect(&dir, true).await?;
        run(&dir, &["rev-parse", "--verify", "HEAD^{commit}"], &[]).await?;
        repos.push(repo);
    }
    Ok(repos)
}

// Count loose refs and file overhead too: many small pushes need not send packs.
async fn inspect(dir: &Path, recover: bool) -> io::Result<u64> {
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || inspect_files(&dir, recover)).await?
}

fn inspect_files(dir: &Path, recover: bool) -> io::Result<u64> {
    use std::fs;
    let mut pending = vec![dir.to_owned()];
    let mut used = 0u64;
    let mut locks = Vec::new();
    while let Some(path) = pending.pop() {
        if !fs::symlink_metadata(&path)?.is_dir() {
            return Err(io::Error::other("not a managed repository directory"));
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                pending.push(entry.path())
            } else if !meta.is_file() {
                return Err(io::Error::other("unsupported repository entry"));
            } else if recover && entry.path().extension().is_some_and(|ext| ext == "lock") {
                locks.push(entry.path());
                continue;
            }
            used = used.saturating_add(meta.len().max(4096));
        }
    }
    // Only after validating the whole tree, with the data lock and no live writer.
    for path in locks {
        fs::remove_file(path)?;
    }
    Ok(used)
}

struct ProcessTree(Box<dyn ChildWrapper>);

impl ProcessTree {
    fn spawn(cmd: Command) -> io::Result<Self> {
        let mut command = CommandWrap::from(cmd);
        command.wrap(KillOnDrop);
        #[cfg(windows)]
        command.wrap(process_wrap::tokio::JobObject);
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        command.spawn().map(Self)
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

fn spawn(
    dir: &Path,
    args: &[&str],
    store_lock: Option<&std::fs::File>,
) -> io::Result<(ProcessTree, ChildStdin, ChildStdout)> {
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
            "gc.auto=0",
            "-c",
            "receive.autogc=false",
            "-c",
            "receive.denyDeleteCurrent=true",
            "-c",
            "receive.maxInputSize=8m",
            "-c",
            "receive.fsckObjects=true",
            "-c",
            "receive.unpackLimit=1",
            "-c",
            "pack.threads=1",
            "-c",
            "pack.windowMemory=8m",
        ])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // A Unix writer can outlive a killed server. Its unused stderr carries
    // a read-only duplicate of the flock so recovery can't race that writer.
    // On Windows the job object terminates the tree when the server exits.
    if cfg!(unix)
        && let Some(lock) = store_lock
    {
        cmd.stderr(Stdio::from(lock.try_clone()?));
    }
    let mut child = ProcessTree::spawn(cmd)?;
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
    run_locked(dir, args, input, None).await
}

async fn run_locked(
    dir: &Path,
    args: &[&str],
    input: &[u8],
    store_lock: Option<&std::fs::File>,
) -> io::Result<Vec<u8>> {
    let (mut child, mut stdin, stdout) = spawn(dir, args, store_lock)?;
    let mut result = Vec::new();
    let outcome = tokio::time::timeout(Duration::from_secs(20), async {
        let ((), _) = tokio::try_join!(
            async {
                stdin.write_all(input).await?;
                drop(stdin);
                Ok(())
            },
            async {
                let n = stdout
                    .take(LIMIT as u64 + 1)
                    .read_to_end(&mut result)
                    .await?;
                if n > LIMIT {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "Git output limit",
                    ));
                }
                Ok(n)
            }
        )?;
        let status = child.0.wait().await?;
        if !status.success() {
            return Err(io::Error::other(format!("git {} failed", args[0])));
        }
        Ok(result)
    })
    .await
    .map_err(io::Error::from)
    .and_then(std::convert::identity);
    if outcome.is_err() && store_lock.is_some() {
        if child.0.id().is_some() {
            child.0.start_kill()?;
        }
        child.0.wait().await?;
        inspect(dir, true).await?;
    }
    outcome
}

async fn pump(
    mut stdout: impl tokio::io::AsyncRead + Unpin,
    tx: &mpsc::Sender<Bytes>,
) -> io::Result<()> {
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(20), stdout.read(&mut chunk)).await??;
        if n == 0 {
            return Ok(());
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            tx.send(Bytes::copy_from_slice(&chunk[..n])),
        )
        .await?
        .map_err(|_| io::ErrorKind::BrokenPipe)?;
    }
}

// A clone may span many individually bounded pushes. Backpressure keeps only
// two chunks queued, and the operation retains its slot until Git exits.
async fn upload(
    dir: &Path,
    args: &[&str],
    input: Bytes,
    permit: OwnedSemaphorePermit,
) -> Result<Body, S> {
    let (mut child, mut stdin, stdout) =
        spawn(dir, args, None).map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let (tx, mut rx) = mpsc::channel::<Bytes>(2);
    let task = tokio::spawn(async move {
        let _slot = permit;
        let transfer = async {
            tokio::try_join!(
                async {
                    stdin.write_all(&input).await?;
                    drop(stdin);
                    Ok(())
                },
                pump(stdout, &tx)
            )?;
            let status = child.0.wait().await?;
            if !status.success() {
                return Err(io::Error::other("upload-pack failed"));
            }

            Ok(())
        };
        tokio::select! {
            ()=tx.closed()=>Err(io::ErrorKind::BrokenPipe.into()),
            result=tokio::time::timeout(Duration::from_secs(180),transfer)=>result?,
        }
    });
    let Some(first) = rx.recv().await else {
        // A flush-only negotiation probe succeeds without writing a pack.
        task.await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?
            .map_err(|_| S::BAD_REQUEST)?;
        return Ok(Body::empty());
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
                task.await.map_err(io::Error::other)??;
                Ok(None)
            }
        },
    );
    Ok(Body::from_stream(stream))
}

impl Repo {
    pub async fn drain_push(&self) {
        drop(self.push.lock().await);
    }

    pub async fn bytes(&self, args: &[&str]) -> Result<Vec<u8>, S> {
        run(&self.dir, args, &[]).await.map_err(|e| match e.kind() {
            io::ErrorKind::FileTooLarge => S::PAYLOAD_TOO_LARGE,
            io::ErrorKind::TimedOut => S::GATEWAY_TIMEOUT,
            _ => S::NOT_FOUND,
        })
    }
    pub async fn text(&self, args: &[&str]) -> Result<String, S> {
        String::from_utf8(self.bytes(args).await?).map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)
    }
    pub async fn rpc(
        &self,
        write: bool,
        advertise: bool,
        input: Bytes,
        permit: OwnedSemaphorePermit,
    ) -> Reply {
        let op = if write { "receive-pack" } else { "upload-pack" };
        let mut args = vec![op, "--stateless-rpc"];
        let mut output = Vec::new();
        let kind = if advertise {
            args.push("--advertise-refs");
            let line = format!("# service=git-{op}\n");
            output.extend(format!("{:04x}{line}0000", line.len() + 4).as_bytes());
            "advertisement"
        } else {
            "result"
        };
        args.push(".");
        let headers = [
            ("content-type", format!("application/x-git-{op}-{kind}")),
            ("cache-control", "no-store".into()),
        ];
        if !write && !advertise {
            return Ok((headers, upload(&self.dir, &args, input, permit).await?).into_response());
        }
        if write && !advertise {
            let guard =
                tokio::time::timeout(Duration::from_secs(1), self.push.clone().lock_owned())
                    .await
                    .map_err(|_| S::CONFLICT)?;
            // A disconnected client must not cancel Git halfway through a ref update.
            let dir = self.dir.clone();
            let store_lock = self.store_lock.clone();
            let output = tokio::spawn(async move {
                let (_writer, _slot) = (guard, permit);
                let used = inspect(&dir, false)
                    .await
                    .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
                if used.saturating_add(input.len() as u64) > 64 * 1024 * 1024 {
                    return Err(S::INSUFFICIENT_STORAGE);
                }
                run_locked(&dir, &args, &input, Some(&store_lock))
                    .await
                    .map_err(|_| S::BAD_REQUEST)
            })
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)??;
            return Ok((headers, output).into_response());
        }
        output.extend(
            run(&self.dir, &args, &input)
                .await
                .map_err(|_| S::BAD_REQUEST)?,
        );
        Ok((headers, output).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{sleep, timeout};

    #[tokio::test(start_paused = true)]
    async fn slow_reader_keeps_streaming_but_a_full_channel_times_out() -> io::Result<()> {
        let bytes = vec![42; 32 * 1024 * 10];
        let (tx, mut rx) = mpsc::channel(1);
        let (output, received) = tokio::join!(
            async {
                let result = pump(bytes.as_slice(), &tx).await;
                drop(tx);
                result
            },
            async {
                let mut total = 0;
                while let Some(chunk) = rx.recv().await {
                    sleep(Duration::from_secs(3)).await;
                    total += chunk.len();
                }
                total
            }
        );
        output?;
        assert_eq!(received, bytes.len());
        let (tx, _rx) = mpsc::channel(1);
        assert!(
            matches!(pump(bytes.as_slice(),&tx).await,Err(e) if e.kind()==io::ErrorKind::TimedOut)
        );
        Ok(())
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
        let tree = ProcessTree::spawn(cmd)?;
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
