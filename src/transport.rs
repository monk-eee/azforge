use std::{
    collections::VecDeque,
    io::Read,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::git::LIMIT;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, StatusCode as S},
    middleware::Next,
    response::Response,
};
use azuniverse_runtime::Shutdown;
use flate2::bufread::GzDecoder;
use futures_util::StreamExt;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    net::TcpListener,
    task::{AbortHandle, JoinSet},
    time::{Instant, timeout_at},
};

pub async fn local_admin(req: Request, next: Next) -> Result<Response, S> {
    let mut hosts = req.headers().get_all("host").iter();
    let host = hosts
        .next()
        .and_then(|h| h.to_str().ok())
        .ok_or(S::FORBIDDEN)?;
    let authority = host
        .parse::<axum::http::uri::Authority>()
        .map_err(|_| S::FORBIDDEN)?;
    if hosts.next().is_some()
        || host.contains('@')
        || !(authority.host().eq_ignore_ascii_case("localhost")
            || matches!(authority.host(), "127.0.0.1" | "[::1]"))
    {
        return Err(S::FORBIDDEN);
    }
    Ok(next.run(req).await)
}

async fn accept<T, F: Future<Output = std::io::Result<T>>>(mut next: impl FnMut() -> F) -> T {
    loop {
        match next().await {
            Ok(connection) => return connection,
            Err(e) => {
                eprintln!("listener accept failed ({:?}); retrying", e.kind());
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

pub async fn serve(listener: TcpListener, router: Router, stop: Shutdown) -> std::io::Result<()> {
    let mut jobs = JoinSet::new();
    let mut pending: VecDeque<(Arc<AtomicBool>, AbortHandle)> = VecDeque::new();
    loop {
        tokio::select! {
            () = stop.wait() => break,
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
            (stream, _) = accept(|| listener.accept()) => {
                pending.retain(|(claimed, job)| !job.is_finished() && !claimed.load(Ordering::Relaxed));
                if jobs.len() >= 128 {
                    // Reclaim only connections that have not submitted a
                    // request. A slow header cannot starve the ready probe.
                    let Some((claimed, job)) = pending.pop_front() else { continue };
                    if claimed.swap(true, Ordering::Relaxed) { continue }
                    job.abort();
                    jobs.join_next().await;
                }
                let claimed = Arc::new(AtomicBool::new(false));
                let mark = claimed.clone();
                let admission = axum::middleware::from_fn(move |req: Request, next: Next| {
                    mark.store(true, Ordering::Relaxed);
                    next.run(req)
                });
                let service = TowerToHyperService::new(router.clone().layer(admission));
                let stopping = stop.clone();
                // Reserve the last connections for one request at a time so
                // idle keep-alives can't fill every slot.
                let keep_alive = jobs.len() < 96;
                let job = jobs.spawn(async move {
                    let connection = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .keep_alive(keep_alive)
                        .half_close(true)
                        .header_read_timeout(Duration::from_secs(5))
                        .serve_connection(TokioIo::new(stream), service);
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = &mut connection => {},
                        () = stopping.wait() => {
                            connection.as_mut().graceful_shutdown();
                            let _ = connection.await;
                        }
                    }
                });
                pending.push_back((claimed, job));
            }
        }
    }
    drop(listener);
    if tokio::time::timeout(Duration::from_secs(3), async {
        while jobs.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        jobs.shutdown().await;
    }
    Ok(())
}

pub fn public_origin(raw: &str) -> Result<String, &'static str> {
    let invalid = "expected an HTTP(S) origin without credentials, path, query or fragment";
    let (scheme, rest) = raw.split_once("://").ok_or(invalid)?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#'])
        || authority.ends_with(':')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid);
    }
    let url = reqwest::Url::parse(raw).map_err(|_| invalid)?;
    if url.host().is_none() || url.port() == Some(0) {
        return Err(invalid);
    }
    Ok(url.origin().ascii_serialization())
}

// Five seconds to start, then at least 32 KiB/s on average.
pub fn progress_deadline(start: Instant, bytes: usize) -> Instant {
    start + Duration::from_secs(5) + Duration::from_micros(bytes as u64 * 1_000_000 / 32768)
}

pub async fn bounded(body: Body, limit: usize) -> Result<Bytes, S> {
    let mut chunks = body.into_data_stream();
    let mut bytes = Vec::new();
    let start = Instant::now();
    let end = start + Duration::from_secs(120);
    let idle = Duration::from_secs(5);
    let mut deadline = Instant::now() + idle;
    while let Some(chunk) = timeout_at(deadline.min(end), chunks.next())
        .await
        .map_err(|_| S::REQUEST_TIMEOUT)?
    {
        let chunk = chunk.map_err(|_| S::BAD_REQUEST)?;
        if chunk.len() > limit - bytes.len() {
            return Err(S::PAYLOAD_TOO_LARGE);
        }
        if !chunk.is_empty() {
            bytes.extend_from_slice(&chunk);
            deadline = (Instant::now() + idle).min(progress_deadline(start, bytes.len()));
        }
    }
    Ok(Bytes::from(bytes))
}

pub async fn git_body(headers: &HeaderMap, body: Body) -> Result<Bytes, S> {
    let mut encodings = headers.get_all("content-encoding").iter();
    let encoding = encodings
        .next()
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)?
        .unwrap_or("identity");
    if encodings.next().is_some() {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    if encoding.eq_ignore_ascii_case("identity") {
        return bounded(body, LIMIT).await;
    }
    if !encoding.eq_ignore_ascii_case("gzip") && !encoding.eq_ignore_ascii_case("x-gzip") {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = bounded(body, LIMIT).await?;
    tokio::task::spawn_blocking(move || {
        let mut decoded = Vec::new();
        let mut decoder = GzDecoder::new(bytes.as_ref());
        decoder
            .by_ref()
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| S::BAD_REQUEST)?;
        if decoded.len() > LIMIT {
            return Err(S::PAYLOAD_TOO_LARGE);
        }
        if !decoder.into_inner().is_empty() {
            return Err(S::BAD_REQUEST);
        }
        Ok(decoded.into())
    })
    .await
    .map_err(|_| S::INTERNAL_SERVER_ERROR)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[tokio::test(start_paused = true)]
    async fn transient_accept_failure_backs_off_then_recovers() {
        let start = Instant::now();
        let mut failure = Some(io::Error::from(io::ErrorKind::ConnectionAborted));
        let accepted = accept(|| std::future::ready(failure.take().map_or(Ok("ready"), Err))).await;
        assert_eq!(accepted, "ready");
        assert!(start.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn trickle_cannot_extend_a_body_read_indefinitely() {
        let slow = Body::from_stream(futures_util::stream::iter(0..4).then(|_| async {
            tokio::time::sleep(Duration::from_secs(4)).await;
            Ok::<_, io::Error>(Bytes::from_static(b"x"))
        }));
        assert_eq!(bounded(slow, 8).await, Err(S::REQUEST_TIMEOUT));
    }

    #[tokio::test(start_paused = true)]
    async fn body_read_tracks_progress_and_still_has_an_overall_deadline() {
        let slow = |chunks| {
            Body::from_stream(futures_util::stream::iter(0..chunks).then(|_| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok::<_, io::Error>(Bytes::from(vec![0; 128 * 1024]))
            }))
        };
        assert_eq!(
            bounded(slow(3), LIMIT).await.map(|v| v.len()),
            Ok(3 * 128 * 1024)
        );
        assert_eq!(bounded(slow(48), LIMIT).await, Err(S::REQUEST_TIMEOUT));
    }
}
