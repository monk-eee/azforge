//! Read refs into the new, isolated repository. Only the packing process can
//! see the input object database. Never run Git inside the source.
use crate::{
    git::{ProcessTree, git_command},
    import::{at, plain},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn inspect(path: &Path) -> io::Result<fs::Metadata> {
    let m = fs::symlink_metadata(path).map_err(at(path))?;
    if !plain(&m) {
        return Err(at(path)(io::Error::other(
            "bare input contains a link or special file",
        )));
    }
    Ok(m)
}

fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    if !inspect(from)?.is_file() {
        return Err(at(from)(io::Error::other("expected a regular ref file")));
    }
    io::copy(
        &mut fs::File::open(from).map_err(at(from))?,
        &mut fs::File::create_new(to).map_err(at(from))?,
    )
    .map_err(at(from))?;
    Ok(())
}

pub fn branch(head: &str) -> io::Result<&str> {
    let name = head
        .trim_end()
        .strip_prefix("ref: refs/heads/")
        .ok_or_else(|| io::Error::other("source HEAD must name a branch"))?;
    crate::config::branch(name)?;
    Ok(name)
}

fn prepare(input: &Path, target: &Path) -> io::Result<(PathBuf, String)> {
    let objects = input.join("objects");
    for dir in [input, &objects, &input.join("refs")] {
        if !inspect(dir)?.is_dir() {
            return Err(at(dir)(io::Error::other(
                "expected a bare repository directory",
            )));
        }
    }
    for name in [".git", "commondir", "index"] {
        let path = input.join(name);
        if path.try_exists().map_err(at(&path))? {
            return Err(at(&path)(io::Error::other(
                "expected a self-contained bare repository, not a working tree",
            )));
        }
    }
    if input
        .join("shallow")
        .try_exists()
        .map_err(at(Path::new("shallow")))?
    {
        return Err(io::Error::other(
            "shallow repository: supply the complete history",
        ));
    }
    // Git must not follow alternate object stores or fetch missing objects.
    let mut dirs = vec![objects.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(at(&dir))? {
            let path = entry.map_err(at(&dir))?.path();
            let m = inspect(&path)?;
            if m.is_dir() {
                dirs.push(path);
            } else if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("promisor"))
                || path.file_name().is_some_and(|s| {
                    s.eq_ignore_ascii_case("alternates")
                        || s.eq_ignore_ascii_case("http-alternates")
                })
            {
                return Err(at(&path)(io::Error::other(
                    "partial or shared object store: supply a complete bare repository",
                )));
            }
        }
    }
    let head = input.join("HEAD");
    if !inspect(&head)?.is_file() {
        return Err(io::Error::other("missing source HEAD"));
    }
    let text = fs::read_to_string(&head).map_err(at(&head))?;
    let branch = branch(&text).map_err(at(&head))?;
    let packed = input.join("packed-refs");
    if packed.try_exists().map_err(at(&packed))? {
        copy_file(&packed, &target.join("packed-refs"))?;
    }
    let mut refs = vec![PathBuf::from("refs")];
    while let Some(dir) = refs.pop() {
        for entry in fs::read_dir(input.join(&dir)).map_err(at(&dir))? {
            let entry = entry.map_err(at(&dir))?;
            let rel = dir.join(entry.file_name());
            let output = target.join(&rel);
            if inspect(&entry.path())?.is_dir() {
                fs::create_dir_all(output).map_err(at(&rel))?;
                refs.push(rel);
            } else {
                if rel.extension().is_some_and(|s| s == "lock") {
                    return Err(at(&rel)(io::Error::other("source refs are being updated")));
                }
                copy_file(&entry.path(), &output)?;
            }
        }
    }
    // Git for Windows cannot resolve verbatim (\\?\) object paths.
    Ok((std::path::absolute(objects)?, branch.into()))
}

pub async fn import(input: &Path, target: &Path, lock: &fs::File) -> io::Result<String> {
    let source = input.to_owned();
    let dest = target.to_owned();
    let (objects, branch) =
        azuniverse_runtime::exec::spawn_blocking(move || prepare(&source, &dest))
            .await
            .map_err(io::Error::other)??;
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let threads = format!("--threads={threads}");
    let mut pack = git_command(target);
    pack.env("GIT_OBJECT_DIRECTORY", objects)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.bigFileThreshold=1m",
            "pack-objects",
            "--all",
            "--stdout",
            "--delta-base-offset",
            "--window-memory=16m",
            &threads,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut index = git_command(target);
    index
        .args([
            "-c",
            "core.bigFileThreshold=1m",
            "index-pack",
            "--stdin",
            &threads,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if cfg!(unix) {
        index.stderr(Stdio::from(lock.try_clone()?));
        pack.stderr(Stdio::from(lock.try_clone()?));
    }
    let mut pack = ProcessTree::spawn(pack)?;
    let mut index = ProcessTree::spawn(index)?;
    let mut source = pack
        .0
        .stdout()
        .take()
        .ok_or_else(|| io::Error::other("missing pack output"))?;
    let mut dest = index
        .0
        .stdin()
        .take()
        .ok_or_else(|| io::Error::other("missing index input"))?;
    let mut buf = vec![0; 128 * 1024];
    let mut total = 0u64;
    let mut last = std::time::Instant::now();
    loop {
        let n = source.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        dest.write_all(&buf[..n]).await?;
        total += n as u64;
        if last.elapsed().as_secs() >= 1 {
            eprintln!("Import: {total} packed bytes");
            last = std::time::Instant::now();
        }
    }
    drop(dest);
    let (packed, indexed) = tokio::try_join!(pack.0.wait(), index.0.wait())?;
    if !packed.success() || !indexed.success() {
        return Err(io::Error::other("Git failed to import local objects"));
    }
    eprintln!("Imported {total} packed bytes");
    Ok(branch)
}
