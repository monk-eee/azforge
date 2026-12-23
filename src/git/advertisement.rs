//! A loose ref deleted during upload-pack can be listed at zero. On Windows
//! packing can also hide a ref, so check for missing names there too.
use super::{Body, Repo, S, spawn};
use std::{collections::HashSet, io, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader},
    time::timeout,
};
use tokio_util::io::ReaderStream;

fn length(header: &[u8]) -> Option<usize> {
    usize::from_str_radix(std::str::from_utf8(header).ok()?, 16).ok()
}

// Git applies ref-prefix to raw names, not path components. Reduce overlapping
// prefixes so even a long request needs just one binary search per name.
#[cfg(windows)]
fn prefixes(mut request: &[u8]) -> Result<Vec<Vec<u8>>, S> {
    let mut filters = Vec::new();
    while !request.is_empty() {
        let len = request.get(..4).and_then(length).ok_or(S::BAD_REQUEST)?;
        let (packet, tail) = request.split_at_checked(len.max(4)).ok_or(S::BAD_REQUEST)?;
        if let Some(prefix) = packet[4..].strip_prefix(b"ref-prefix ") {
            filters.push(prefix.strip_suffix(b"\n").unwrap_or(prefix).to_vec());
        }
        request = tail;
    }
    // Git drops the filter at 65,536 prefixes (ls-refs.c).
    if filters.is_empty() || filters.len() >= 65536 {
        return Ok(vec![Vec::new()]);
    }
    filters.sort_unstable();
    filters.dedup_by(|next, prev| next.starts_with(prev));
    Ok(filters)
}

#[cfg(windows)]
fn matches(filters: &[Vec<u8>], name: &[u8]) -> bool {
    let end = filters.partition_point(|p| p.as_slice() <= name);
    end > 0 && name.starts_with(&filters[end - 1])
}

#[cfg(windows)]
fn tracked(name: &[u8]) -> bool {
    name.starts_with(b"refs/heads/") || name.starts_with(b"refs/tags/")
}

pub(super) async fn checked(
    repo: &Repo,
    args: &[&str],
    request: Vec<u8>,
    prefix: Vec<u8>,
) -> Result<Body, S> {
    #[cfg(windows)]
    let filters = prefixes(&request)?;
    // Keep our own pack-refs out of both walks and Git's listing between them.
    #[cfg(windows)]
    let _guard = repo.ref_files.read().await;
    let attempt = || async {
        #[cfg(windows)]
        let mut missing = {
            let selection = filters.clone();
            crate::objects::advertised_names(repo, move |name| {
                (name == b"HEAD" || tracked(name)) && matches(&selection, name)
            })
            .await
            .map_err(|_| S::SERVICE_UNAVAILABLE)?
        };
        #[cfg(not(windows))]
        let mut missing = HashSet::new();
        let v2 = !request.is_empty();
        let (mut child, mut stdin, stdout) = spawn(&repo.dir, args, None, v2)
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let ((), listing) = tokio::try_join!(
            async {
                stdin.write_all(&request).await?;
                drop(stdin);
                Ok(())
            },
            inspect(stdout, prefix.clone(), &mut missing)
        )
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let status = child.0.wait().await.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        if !status.success() {
            return Err(S::BAD_REQUEST);
        }
        // Only names present both before and after Git ran are mandatory.
        // New names are harmless; a complete answer needs no second walk.
        #[cfg(windows)]
        if listing.is_some() && !missing.is_empty() {
            let still_missing =
                crate::objects::advertised_names(repo, move |name| missing.contains(name))
                    .await
                    .map_err(|_| S::SERVICE_UNAVAILABLE)?;
            if !still_missing.is_empty() {
                return Ok(None);
            }
        }
        Ok(listing)
    };
    if let Some(body) = attempt().await? {
        return Ok(body);
    }
    // Retry only a successful but inconsistent advertisement, never a fetch
    // or a push. The second process opens a fresh packed-refs snapshot.
    timeout(Duration::from_secs(2), attempt())
        .await
        .map_err(|_| S::SERVICE_UNAVAILABLE)??
        .ok_or(S::SERVICE_UNAVAILABLE)
}

async fn inspect(
    stdout: impl tokio::io::AsyncRead + Unpin,
    mut bytes: Vec<u8>,
    missing: &mut HashSet<Vec<u8>>,
) -> io::Result<Option<Body>> {
    let mut input = BufReader::with_capacity(65536, stdout);
    let mut file = None;
    let mut valid = true;
    loop {
        let mut header = [0; 4];
        input.read_exact(&mut header).await?;
        bytes.extend_from_slice(&header);
        let len = length(&header).ok_or(io::ErrorKind::InvalidData)?;
        if len == 0 {
            break;
        }
        let start = bytes.len();
        bytes.resize(
            start + len.checked_sub(4).ok_or(io::ErrorKind::InvalidData)?,
            0,
        );
        input.read_exact(&mut bytes[start..]).await?;
        let packet = &bytes[start..];
        if packet.get(40) == Some(&b' ') {
            let name = packet[41..]
                .split(|b| matches!(b, b' ' | b'\n' | 0))
                .next()
                .unwrap_or_default();
            if packet[..40] == [b'0'; 40] {
                // Protocol v0 uses this pseudo-ref to advertise capabilities
                // when no refs exist. It isn't the ID of a real branch.
                valid &= name == b"capabilities^{}";
            } else {
                missing.remove(name);
            }
        } else if !packet.starts_with(b"unborn HEAD ") {
            valid = false;
        }
        if bytes.len() >= 256 * 1024 {
            if file.is_none() {
                file = Some(File::from_std(
                    azuniverse_runtime::exec::spawn_blocking(tempfile::tempfile)
                        .await
                        .map_err(io::Error::other)??,
                ));
            }
            if let Some(file) = &mut file {
                file.write_all(&bytes).await?;
                bytes.clear();
            }
        }
    }
    if !valid {
        return Ok(None);
    }
    let body = if let Some(mut file) = file {
        file.write_all(&bytes).await?;
        file.rewind().await?;
        Body::from_stream(ReaderStream::new(file))
    } else {
        Body::from(bytes)
    };
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn zero_is_only_valid_for_the_empty_repository_marker() -> io::Result<()> {
        for (name, valid) in [("refs/heads/gone", false), ("capabilities^{}", true)] {
            let line = format!("{} {name}\0multi_ack\n", "0".repeat(40));
            let packet = format!("{:04x}{line}0000", line.len() + 4);
            let body = inspect(packet.as_bytes(), Vec::new(), &mut HashSet::new()).await?;
            assert_eq!(body.is_some(), valid, "{name}");
        }
        Ok(())
    }
}
