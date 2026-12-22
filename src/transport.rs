use std::{io::Read, time::Duration};

use crate::git::LIMIT;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode as S},
    middleware::Next,
    response::Response,
};
use azuniverse_runtime::Shutdown;
use flate2::read::MultiGzDecoder;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{net::TcpListener, task::JoinSet};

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

pub async fn serve(listener: TcpListener, router: Router, stop: Shutdown) -> std::io::Result<()> {
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            () = stop.wait() => break,
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
            incoming = listener.accept(), if jobs.len() < 128 => {
                let (stream, _) = incoming?;
                let service = TowerToHyperService::new(router.clone());
                let stopping = stop.clone();
                jobs.spawn(async move {
                    let connection = http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(5))
                        .serve_connection(TokioIo::new(stream),service);
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = &mut connection => {},
                        () = stopping.wait() => {
                            connection.as_mut().graceful_shutdown();
                            let _ = connection.await;
                        }
                    }
                });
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

pub async fn bounded(body: Body, limit: usize) -> Result<axum::body::Bytes, S> {
    tokio::time::timeout(Duration::from_secs(5), to_bytes(body, limit))
        .await
        .map_err(|_| S::REQUEST_TIMEOUT)?
        .map_err(|_| S::PAYLOAD_TOO_LARGE)
}

pub async fn git_body(headers: &HeaderMap, body: Body) -> Result<axum::body::Bytes, S> {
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
        MultiGzDecoder::new(bytes.as_ref())
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| S::BAD_REQUEST)?;
        if decoded.len() > LIMIT {
            return Err(S::PAYLOAD_TOO_LARGE);
        }
        Ok(decoded.into())
    })
    .await
    .map_err(|_| S::INTERNAL_SERVER_ERROR)?
}
