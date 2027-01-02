//! Upload-pack can successfully list a loose ref at zero when its file is
//! deleted between Git's directory scan and its read. On Windows it can also
//! omit a delete-pending ref. Hold each listing until it's complete and never
//! release a wrong one, because a client fetches what it lists and prunes
//! what it doesn't.
use super::{Body, Repo, S, spawn};
use std::{io, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::timeout,
};
use tokio_util::io::ReaderStream;

// Hold a listing this large in memory; spill anything longer to a file.
const HELD: usize = 256 * 1024;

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
    checked_with(repo, args, request, prefix, None).await
}

/// `between`, if given, runs after Git's listing and before a walk that would
/// run alongside it, as when a ref is created in that window.
async fn checked_with(
    repo: &Repo,
    args: &[&str],
    request: Vec<u8>,
    prefix: Vec<u8>,
    #[cfg_attr(not(windows), allow(unused_variables))] between: Option<&(dyn Fn() + Sync)>,
) -> Result<Body, S> {
    #[cfg(windows)]
    let filters = prefixes(&request)?;
    // Keep our own pack-refs out of the walks and Git's listing between them.
    #[cfg(windows)]
    let _guard = repo.ref_files.read().await;
    let (request, prefix) = (&request, &prefix);
    #[cfg(windows)]
    let filters = &filters;
    // On Windows, `read_first` walks the refs before Git runs instead of while
    // it runs. Elsewhere Git lists every ref it finds, if only at zero.
    #[cfg_attr(not(windows), allow(unused_variables))]
    let attempt = move |read_first: bool| async move {
        #[cfg(windows)]
        let walk = || {
            let selection = filters.clone();
            crate::objects::advertised_names(repo, move |name| {
                (name == b"HEAD" || tracked(name)) && matches(&selection, name)
            })
        };
        #[cfg(windows)]
        let before = if read_first {
            Some(walk().await.map_err(|_| S::SERVICE_UNAVAILABLE)?)
        } else {
            None
        };
        #[cfg(windows)]
        let mut seen = std::collections::HashSet::new();
        #[cfg(windows)]
        let listed = |name: &[u8]| {
            seen.insert(name.to_vec());
        };
        #[cfg(not(windows))]
        let listed = |_: &[u8]| {};
        let v2 = !request.is_empty();
        let (mut child, mut stdin, stdout) = spawn(&repo.dir, args, None, v2)
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let output = async {
            tokio::try_join!(
                async {
                    stdin.write_all(request).await?;
                    drop(stdin);
                    Ok(())
                },
                inspect(stdout, prefix.clone(), listed)
            )
        };
        #[cfg(windows)]
        let during = async {
            match before {
                Some(_) => Ok(None),
                None => walk().await.map(Some),
            }
        };
        #[cfg(windows)]
        let (output, during) = match between {
            Some(between) => {
                let output = output.await;
                between();
                (output, during.await)
            }
            None => tokio::join!(output, during),
        };
        #[cfg(not(windows))]
        let output = output.await;
        let ((), listing) = output.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let status = child.0.wait().await.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        if !status.success() {
            return Err(S::BAD_REQUEST);
        }
        // Only names present both before and after Git ran are mandatory. A
        // walk during the run sees each of them too. New names are harmless;
        // a complete answer needs no second walk.
        #[cfg(windows)]
        {
            let during = during.map_err(|_| S::SERVICE_UNAVAILABLE)?;
            let mut missing = before.or(during).unwrap_or_default();
            missing.retain(|name| !seen.contains(name));
            if listing.is_some() && !missing.is_empty() {
                let still_missing =
                    crate::objects::advertised_names(repo, move |name| missing.contains(name))
                        .await
                        .map_err(|_| S::SERVICE_UNAVAILABLE)?;
                if !still_missing.is_empty() {
                    return Ok(None);
                }
            }
        }
        Ok(listing)
    };
    // A branch created while Git and the walk both run can look missing, so
    // after a failed concurrent attempt walk first, as the retry always does.
    #[cfg(windows)]
    if let Some(body) = attempt(false).await? {
        return Ok(body);
    }
    if let Some(body) = attempt(true).await? {
        return Ok(body);
    }
    // Retry only a successful but inconsistent advertisement, never a fetch
    // or a push. The second process opens a fresh packed-refs snapshot.
    timeout(Duration::from_secs(2), attempt(true))
        .await
        .map_err(|_| S::SERVICE_UNAVAILABLE)??
        .ok_or(S::SERVICE_UNAVAILABLE)
}
/// Reads Git's whole listing, passing each ref name to `listed`. Returns None
/// if a ref is at zero or a line isn't a ref.
async fn inspect(
    mut stdout: impl AsyncRead + Unpin,
    mut bytes: Vec<u8>,
    mut listed: impl FnMut(&[u8]),
) -> io::Result<Option<Body>> {
    let mut file = None;
    let mut valid = true;
    // Complete packets end here; the rest of `bytes` awaits more output.
    let mut scan = bytes.len();
    loop {
        let mut end = false;
        while let Some(header) = bytes.get(scan..scan + 4) {
            let len = length(header).ok_or(io::ErrorKind::InvalidData)?;
            if len == 0 {
                scan += 4;
                end = true;
                break;
            }
            if len < 4 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let Some(packet) = bytes.get(scan + 4..scan + len) else {
                break;
            };
            if packet.get(40) == Some(&b' ') {
                let name = packet[41..]
                    .split(|b| matches!(b, b' ' | b'\n' | 0))
                    .next()
                    .unwrap_or_default();
                if packet[..40] == [b'0'; 40] {
                    // Protocol v0 uses this pseudo-ref to advertise
                    // capabilities when no refs exist. It isn't a branch.
                    valid &= name == b"capabilities^{}";
                } else {
                    listed(name);
                }
            } else if !packet.starts_with(b"unborn HEAD ") {
                valid = false;
            }
            scan += len;
        }
        if end {
            // Git stops after the flush, as the original listing did.
            bytes.truncate(scan);
            break;
        }
        if scan >= HELD {
            if valid {
                if file.is_none() {
                    file = Some(File::from_std(
                        azuniverse_runtime::exec::spawn_blocking(tempfile::tempfile)
                            .await
                            .map_err(io::Error::other)??,
                    ));
                }
                if let Some(file) = &mut file {
                    file.write_all(&bytes[..scan]).await?;
                }
            }
            bytes.drain(..scan);
            scan = 0;
        }
        bytes.reserve(64 * 1024);
        if stdout.read_buf(&mut bytes).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    if !valid {
        return Ok(None);
    }
    let body = if let Some(mut file) = file {
        file.write_all(&bytes).await?;
        file.rewind().await?;
        // Each read of a file is a trip to a blocking thread, so make few.
        Body::from_stream(ReaderStream::with_capacity(file, HELD))
    } else {
        Body::from(bytes)
    };
    Ok(Some(body))
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn packet(line: &str) -> String {
        format!("{:04x}{line}", line.len() + 4)
    }

    #[tokio::test]
    async fn zero_is_only_valid_for_the_empty_repository_marker() -> io::Result<()> {
        for (name, valid) in [("refs/heads/gone", false), ("capabilities^{}", true)] {
            let listing = packet(&format!("{} {name}\0multi_ack\n", "0".repeat(40))) + "0000";
            let body = inspect(listing.as_bytes(), Vec::new(), |_| {}).await?;
            assert_eq!(body.is_some(), valid, "{name}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_long_listing_is_held_whole_and_every_name_seen()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = "1".repeat(40);
        let mut listing = String::new();
        let mut expected = Vec::new();
        // Packets straddle both the 64 KiB reads and the point of spilling.
        for i in 0..20_000 {
            let name = format!("refs/heads/branch-{i:05}");
            listing += &packet(&format!("{id} {name}\n"));
            expected.push(name.into_bytes());
        }
        listing += "0000";
        let mut seen = Vec::new();
        let prefix = b"001e# service=git-upload-pack\n0000".to_vec();
        let body = inspect(
            (listing.clone() + "trailing").as_bytes(),
            prefix.clone(),
            |name| seen.push(name.to_vec()),
        )
        .await?
        .ok_or("listing rejected")?;
        assert!(listing.len() > 4 * HELD);
        let sent = to_bytes(body, usize::MAX).await?;
        assert_eq!(sent, [prefix, listing.into_bytes()].concat());
        assert_eq!(seen, expected);
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn a_branch_created_during_the_listing_is_read_first_not_refused() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir_in(".").unwrap();
        let definitions = crate::catalog::samples();
        let catalog = crate::catalog::Catalog::index(&definitions).unwrap();
        let (repos, _) = crate::git::seed(root.path(), definitions, catalog, true)
            .await
            .unwrap();
        let repo = repos.by_id("gh-docs").unwrap();
        let head = std::fs::read_to_string(repo.dir.join("HEAD")).unwrap();
        let branch = head.trim().strip_prefix("ref: ").unwrap();
        let id = super::super::run(&repo.dir, &["rev-parse", branch], &[])
            .await
            .unwrap();
        let id = String::from_utf8(id).unwrap();
        let created = repo.dir.join("refs/heads/created-during-listing");
        let calls = AtomicUsize::new(0);
        // Git has listed the refs; the walk that runs alongside it hasn't.
        let between = || {
            if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                std::fs::write(&created, format!("{}\n", id.trim())).unwrap();
            }
        };
        let args = ["upload-pack", "--stateless-rpc", "--advertise-refs", "."];
        let body = checked_with(repo, &args, Vec::new(), Vec::new(), Some(&between))
            .await
            .unwrap();
        let sent = to_bytes(body, usize::MAX).await.unwrap();
        // The first, concurrent list lacked the new branch and was refused;
        // the read-first attempt that followed listed it.
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let expected = format!("{} refs/heads/created-during-listing\n", id.trim());
        assert!(
            sent.windows(expected.len())
                .any(|w| w == expected.as_bytes()),
            "{}",
            String::from_utf8_lossy(&sent)
        );
    }
}
