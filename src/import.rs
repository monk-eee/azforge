use std::{
    io,
    path::{Component, Path, PathBuf},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt},
};

#[derive(Clone)]
pub enum Source {
    Folder(PathBuf),
    Bare(PathBuf),
}

pub fn relative(parent: &Path, value: &str) -> io::Result<PathBuf> {
    if value.is_empty()
        || value.contains(['\\', ':'])
        || value
            .split('/')
            .any(|v| v.is_empty() || matches!(v, "." | ".."))
        || Path::new(value)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::other(
            "use a relative source path inside the configuration directory",
        ));
    }
    Ok(parent.join(value))
}

pub(crate) fn plain(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir() || meta.is_file()
}

// Resolve existing parents even when the data directory is about to be created.
fn location(path: &Path) -> io::Result<PathBuf> {
    let mut full = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            Component::Prefix(_) => {
                full.push(component);
                continue;
            }
            Component::ParentDir => {
                full.pop();
                continue;
            }

            _ => full.push(component),
        }
        match std::fs::symlink_metadata(&full) {
            Ok(_) => full = full.canonicalize()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(full)
}

pub(crate) fn at(path: &Path) -> impl FnOnce(io::Error) -> io::Error + '_ {
    move |e| {
        let path = path.to_string_lossy().replace(char::is_control, "?");
        io::Error::new(e.kind(), format!("{path}: {e}"))
    }
}

// A process killed during an import cannot run TempDir's destructor. Only
// remove staging directories this importer marked, under the data lock.
pub fn recover(root: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(".seed-")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let marker = entry.path().join("azforge-pending");
        if marker.try_exists()?
            && std::fs::symlink_metadata(&marker)?.is_file()
            && std::fs::metadata(&marker)?.len() == 8
            && std::fs::read(&marker)? == b"import-1"
        {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

impl Source {
    pub fn check(&self, root: &Path) -> io::Result<()> {
        let (Self::Folder(path) | Self::Bare(path)) = self;
        let normalized: PathBuf = path.components().collect();
        if let Ok(meta) = std::fs::symlink_metadata(&normalized)
            && !plain(&meta)
        {
            return Err(at(path)(io::Error::other(
                "expected a plain import directory, not a link or special file",
            )));
        }
        let input = location(path).map_err(at(path))?;
        let store = location(root).map_err(at(root))?;
        if store.starts_with(&input) || input.starts_with(&store) {
            return Err(io::Error::other(format!(
                "source {} and data directory must not overlap",
                path.display()
            )));
        }
        Ok(())
    }
}

pub async fn folder(
    root: &Path,
    branch: &str,
    out: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    let meta = fs::symlink_metadata(root).await?;
    if !plain(&meta) || !meta.is_dir() {
        return Err(io::Error::other("expected a plain folder"));
    }
    out.write_all(format!("commit refs/heads/{branch}\ncommitter Fixture <fixture@example.invalid> 1700000000 +0000\ndata 6\nImport\n").as_bytes()).await?;
    let mut stack = vec![(PathBuf::from("."), fs::read_dir(root).await?)];
    let mut count = 0u64;
    let mut total = 0u64;
    let mut last = std::time::Instant::now();
    while let Some((parent, dir)) = stack.last_mut() {
        let Some(entry) = dir.next_entry().await.map_err(at(parent))? else {
            stack.pop();
            continue;
        };
        let path = entry.path();
        if entry.file_name().eq_ignore_ascii_case(".git") {
            continue;
        }
        let rel = path.strip_prefix(root).map_err(io::Error::other)?;
        let meta = fs::symlink_metadata(&path).await.map_err(at(rel))?;
        if !plain(&meta) {
            return Err(at(rel)(io::Error::other(
                "expected regular files without links",
            )));
        }
        if meta.is_dir() {
            stack.push((rel.to_owned(), fs::read_dir(&path).await.map_err(at(rel))?));
            continue;
        }
        async {
            let mut quoted = String::new();
            for part in rel.iter() {
                if !quoted.is_empty() {
                    quoted.push('/');
                }
                let part = part
                    .to_str()
                    .ok_or_else(|| io::Error::other("expected UTF-8 names"))?;
                if part.chars().any(char::is_control) {
                    return Err(io::Error::other("invalid file name"));
                }
                quoted.push_str(&part.replace('\\', "\\\\").replace('"', "\\\""));
            }
            let mut file = fs::File::open(&path).await?;
            let size = file.metadata().await?.len();
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o100 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            let mode = if executable { "100755" } else { "100644" };
            out.write_all(format!("M {mode} inline \"{quoted}\"\ndata {size}\n").as_bytes())
                .await?;
            let mut remaining = size;
            while remaining > 0 {
                let n = tokio::io::copy(&mut (&mut file).take(remaining.min(8 * 1024 * 1024)), out)
                    .await?;
                if n == 0 {
                    return Err(io::Error::other("source file changed during import"));
                }
                total += n;
                remaining -= n;
                if last.elapsed().as_secs() >= 1 {
                    eprintln!("Import: {count} files, {total} bytes");
                    last = std::time::Instant::now();
                }
            }
            if file.read(&mut [0]).await? != 0 {
                return Err(io::Error::other("source file changed during import"));
            }
            out.write_all(b"\n").await
        }
        .await
        .map_err(at(rel))?;
        count += 1;
    }
    eprintln!("Imported {count} files, {total} bytes");
    out.write_all(b"\ndone\n").await
}
