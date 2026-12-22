use std::{io, time::Duration};

use async_compression::tokio::bufread::GzipDecoder;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, StatusCode as S},
    middleware::Next,
    response::Response,
};
use azuniverse_runtime::{Shutdown, exec};
use futures_util::{StreamExt, TryStreamExt};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::{
    net::TcpListener,
    sync::watch,
    time::{Instant, timeout_at},
};
use tokio_util::io::StreamReader;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Publishing,
    Flushing,
}

#[derive(Clone)]
pub struct Publication(watch::Sender<Phase>);

#[derive(Clone)]
pub struct TlsName(pub Option<std::sync::Arc<str>>);

impl Publication {
    pub fn reset(&self) {
        self.0.send_replace(Phase::Idle);
    }
    pub fn start(&self) {
        self.0.send_replace(Phase::Publishing);
    }
    pub fn finish(&self) {
        self.0.send_replace(Phase::Flushing);
    }
}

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

pub async fn serve(
    listener: TcpListener,
    router: Router,
    stop: Shutdown,
    tls: Option<tokio_rustls::TlsAcceptor>,
) -> std::io::Result<()> {
    let (drain, open) = watch::channel(());
    loop {
        tokio::select! {
            () = stop.wait() => break,
            (stream, _) = accept(|| listener.accept()) => {
                if let Err(e) = stream.set_nodelay(true) {
                    eprintln!("TCP_NODELAY unavailable ({:?})", e.kind());
                }
                let router = router.clone();
                let tls = tls.clone();
                let stopping = stop.clone();
                let guard = open.clone();
                drop(exec::spawn_balanced(async move {
                    let _guard = guard;
                    if let Some(tls) = tls {
                        let handshake = tokio::time::timeout(Duration::from_secs(5), tls.accept(stream));
                        let result = tokio::select! {
                            () = stopping.wait() => return,
                            result = handshake => result,
                        };
                        if let Ok(Ok(stream)) = result {
                            let name = TlsName(stream.get_ref().1.server_name().map(Into::into));
                            connection(stream, router.layer(axum::Extension(name)), stopping).await;
                        }
                    } else {
                        connection(stream, router, stopping).await;
                    }
                }));
            }
        }
    }
    drop(listener);
    drop(open);
    drain.closed().await;
    Ok(())
}

async fn connection(
    stream: impl AsyncRead + tokio::io::AsyncWrite + Unpin,
    router: Router,
    stopping: Shutdown,
) {
    let (phase, mut state) = watch::channel(Phase::Idle);
    let service = TowerToHyperService::new(router.layer(axum::Extension(Publication(phase))));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .half_close(true)
        // Before headers finish, there is no request to drain on shutdown.
        .header_read_timeout(Duration::from_secs(5))
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    tokio::select! {
        _ = &mut connection => {},
        () = stopping.wait() => {
            if *state.borrow() != Phase::Idle {
                connection.as_mut().graceful_shutdown();
                tokio::select! {
                    _ = &mut connection => {},
                    () = async { let _ = state.wait_for(|phase| *phase != Phase::Publishing).await; } => {
                        // After Git exits only the response flush is
                        // outstanding. Don't wait for an idle peer.
                        let _ = tokio::time::timeout(Duration::from_secs(3), connection).await;
                    }
                }
            }
        }
    }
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

pub async fn bounded(body: Body, limit: usize) -> Result<Bytes, S> {
    let mut chunks = body.into_data_stream();
    let mut bytes = Vec::new();
    let end = Instant::now() + Duration::from_secs(120);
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
            deadline = Instant::now() + idle;
        }
    }
    Ok(Bytes::from(bytes))
}

pub struct Input {
    body: Body,
    gzip: bool,
    pub publication: Publication,
}

pub fn git_body(headers: &HeaderMap, body: Body, publication: Publication) -> Result<Input, S> {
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
        return Ok(Input {
            body,
            gzip: false,
            publication,
        });
    }
    if !encoding.eq_ignore_ascii_case("gzip") && !encoding.eq_ignore_ascii_case("x-gzip") {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    Ok(Input {
        body,
        gzip: true,
        publication,
    })
}

// Only idle peers time out; no total deadline applies to pack generation or transfer.
pub const IDLE: Duration = Duration::from_secs(300);

impl Input {
    pub async fn prefix(self, stdin: &mut tokio::process::ChildStdin) -> Result<Vec<u8>, S> {
        let reader = StreamReader::new(self.body.into_data_stream().map_err(io::Error::other));
        let tail = if self.gzip {
            let mut decoded = GzipDecoder::new(reader);
            let tail = forward_prefix(&mut decoded, stdin).await?;
            if read(&mut decoded.into_inner(), &mut [0]).await? != 0 {
                return Err(S::BAD_REQUEST);
            }
            tail
        } else {
            forward_prefix(reader, stdin).await?
        };
        Ok(tail)
    }
}

async fn read(input: &mut (impl AsyncRead + Unpin), buf: &mut [u8]) -> Result<usize, S> {
    tokio::time::timeout(IDLE, input.read(buf))
        .await
        .map_err(|_| S::REQUEST_TIMEOUT)?
        .map_err(|_| S::BAD_REQUEST)
}

async fn forward_prefix(
    mut input: impl AsyncRead + Unpin,
    stdin: &mut tokio::process::ChildStdin,
) -> Result<Vec<u8>, S> {
    // Continue reading the socket while Git drains its pipe. Both futures
    // are scoped to the upload, including cancellation on shutdown.
    const PIPE: usize = 64 * 1024;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let receive = async move {
        let mut held = Vec::new();
        loop {
            let mut chunk = Vec::with_capacity(PIPE);
            while chunk.len() < PIPE {
                let n = tokio::time::timeout(IDLE, input.read_buf(&mut chunk))
                    .await
                    .map_err(|_| S::REQUEST_TIMEOUT)?
                    .map_err(|_| S::BAD_REQUEST)?;
                if n == 0 {
                    // Keep the checksum or delete-only flush out of Git
                    // until framing, gzip CRC and authorization all pass.
                    if held.is_empty() {
                        return Ok(chunk);
                    }
                    held.extend_from_slice(&chunk);
                    return Ok(held);
                }
            }
            if !held.is_empty() {
                tx.send(held).await.map_err(|_| S::BAD_REQUEST)?;
            }
            held = chunk;
        }
    };
    let forward = async {
        while let Some(chunk) = rx.recv().await {
            stdin.write_all(&chunk).await.map_err(|_| S::BAD_REQUEST)?;
        }
        Ok::<_, S>(())
    };
    let (tail, ()) = tokio::try_join!(receive, forward)?;
    Ok(tail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "A failed connection or worker must fail this test"
    )]
    fn connections_run_on_distinct_arty_workers() {
        use azuniverse_runtime::{BootOptions, boot};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let workers = boot::block_on_with(&BootOptions::new("forge-test"), |_| async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = Router::new().route(
                "/",
                axum::routing::get(|| async { std::thread::current().name().unwrap().to_owned() }),
            );
            let stop = Shutdown::new();
            let server = exec::spawn(serve(listener, router, stop.clone(), None));
            let mut workers = std::collections::HashSet::new();
            for _ in 0..4 {
                let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
                sock.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                let mut response = String::new();
                sock.read_to_string(&mut response).await.unwrap();
                workers.insert(response.split_once("\r\n\r\n").unwrap().1.to_owned());
            }
            stop.trigger();
            server.await.unwrap().unwrap();
            workers
        })
        .unwrap();
        assert!(workers.iter().all(|w| w.starts_with("forge-test-async-")));
        if std::thread::available_parallelism().unwrap().get() > 1 {
            assert!(workers.len() > 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transient_accept_failure_backs_off_then_recovers() {
        let start = Instant::now();
        let mut failure = Some(io::Error::from(io::ErrorKind::ConnectionAborted));
        let accepted = accept(|| std::future::ready(failure.take().map_or(Ok("ready"), Err))).await;
        assert_eq!(accepted, "ready");
        assert!(start.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn body_read_tracks_progress_and_still_has_an_overall_deadline() {
        let slow = |chunks| {
            Body::from_stream(futures_util::stream::iter(0..chunks).then(|_| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok::<_, io::Error>(Bytes::from_static(b"x"))
            }))
        };
        assert_eq!(bounded(slow(3), 8).await, Ok(Bytes::from_static(b"xxx")));
        assert_eq!(bounded(slow(48), 64).await, Err(S::REQUEST_TIMEOUT));
    }
}
