use crate::Reply;
use axum::{
    body::{Body, Bytes},
    http::StatusCode as S,
    response::IntoResponse,
};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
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
    push: tokio::sync::Mutex<()>,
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

pub async fn seed(root: &Path) -> io::Result<Vec<Repo>> {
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
            push: tokio::sync::Mutex::new(()),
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
        inspect(&dir).await?;
        run(&dir, &["rev-parse", "--verify", "HEAD^{commit}"], &[]).await?;
        repos.push(repo);
    }
    Ok(repos)
}

// Count loose refs and file overhead too: many small pushes need not send packs.
async fn inspect(dir: &Path) -> io::Result<u64> {
    let mut pending = vec![dir.to_owned()];
    let mut used = 0u64;
    let mut count = 0;
    while let Some(path) = pending.pop() {
        let mut entries = fs::read_dir(path).await?;
        while let Some(entry) = entries.next_entry().await? {
            count += 1;
            if count > 16384 {
                return Err(io::Error::other("repository entry limit"));
            }
            let meta = fs::symlink_metadata(entry.path()).await?;
            if meta.is_dir() {
                pending.push(entry.path())
            } else if !meta.is_file() {
                return Err(io::Error::other("unsupported repository entry"));
            }
            used = used.saturating_add(meta.len().max(4096));
        }
    }
    Ok(used)
}

fn spawn(dir: &Path, args: &[&str]) -> io::Result<(Child, ChildStdin, ChildStdout)> {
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
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("git stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("git stdout"))?;
    Ok((child, stdin, stdout))
}

async fn run(dir: &Path, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
    let (mut child, mut stdin, stdout) = spawn(dir, args)?;
    let mut result = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        let ((), _, status) = tokio::try_join!(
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
            },
            child.wait()
        )?;
        if !status.success() {
            return Err(io::Error::other(format!("git {} failed", args[0])));
        }
        Ok(result)
    })
    .await?
}

// A clone may span many individually bounded pushes. Backpressure keeps only
// two chunks queued, and the operation retains its slot until Git exits.
async fn upload(
    dir: &Path,
    args: &[&str],
    input: Bytes,
    permit: OwnedSemaphorePermit,
) -> Result<Body, S> {
    let (mut child, mut stdin, mut stdout) =
        spawn(dir, args).map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let (tx, mut rx) = mpsc::channel::<Bytes>(2);
    let task = tokio::spawn(async move {
        let _slot = permit;
        let transfer = async {
            let (_, _, status) = tokio::try_join!(
                async {
                    stdin.write_all(&input).await?;
                    drop(stdin);
                    Ok(())
                },
                async {
                    let mut chunk = [0u8; 32 * 1024];
                    loop {
                        let n = stdout.read(&mut chunk).await?;
                        if n == 0 {
                            break;
                        }
                        tx.send(Bytes::copy_from_slice(&chunk[..n]))
                            .await
                            .map_err(|_| io::ErrorKind::BrokenPipe)?;
                    }
                    Ok(())
                },
                child.wait()
            )?;
            if !status.success() {
                return Err(io::Error::other("upload-pack failed"));
            }
            Ok(())
        };
        tokio::select! {
            ()=tx.closed()=>Err(io::ErrorKind::BrokenPipe.into()),
            result=tokio::time::timeout(Duration::from_secs(20),transfer)=>result?,
        }
    });
    let first = rx.recv().await.ok_or(S::BAD_REQUEST)?;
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
        let _guard = if write && !advertise {
            let guard = self.push.try_lock().map_err(|_| S::CONFLICT)?;
            let used = inspect(&self.dir)
                .await
                .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            if used.saturating_add(input.len() as u64) > 64 * 1024 * 1024 {
                return Err(S::INSUFFICIENT_STORAGE);
            }
            Some(guard)
        } else {
            None
        };
        output.extend(
            run(&self.dir, &args, &input)
                .await
                .map_err(|_| S::BAD_REQUEST)?,
        );
        Ok((headers, output).into_response())
    }
}
