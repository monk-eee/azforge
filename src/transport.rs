use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_compression::tokio::bufread::GzipDecoder;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, StatusCode as S},
    middleware::Next,
    response::{IntoResponse, Response},
};
use azuniverse_runtime::{Shutdown, TlsConnection, TlsListener, exec};
use futures_util::{StreamExt, TryStreamExt};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf};
use tokio::{
    net::TcpListener,
    sync::watch,
    time::{Instant, timeout_at},
};
use tokio_util::io::StreamReader;

type TlsReader = BufReader<ReadHalf<TlsConnection>>;

// Hyper deliberately stops polling for EOF with half_close enabled. Keep
// that behaviour for Git but let history reads observe a disconnected peer.
#[derive(Clone)]
enum Peer {
    Tcp(Arc<tokio::net::tcp::OwnedReadHalf>),
    Tls(Arc<Mutex<TlsReader>>),
}

impl Peer {
    async fn peek(&self) -> io::Result<usize> {
        match self {
            Self::Tcp(read) => read.as_ref().as_ref().peek(&mut [0]).await,
            // A TCP peek cannot distinguish close_notify from more HTTP.
            // Poll above TLS without consuming the byte buffered for Hyper.
            Self::Tls(read) => {
                std::future::poll_fn(|cx| {
                    let mut read = read
                        .lock()
                        .map_err(|_| io::Error::other("TLS reader poisoned"))?;
                    Pin::new(&mut *read).poll_fill_buf(cx).map_ok(<[u8]>::len)
                })
                .await
            }
        }
    }

    async fn closed(&self) {
        while let Ok(1..) = self.peek().await {
            // Let Hyper drain the body of a commitsBatch request. A pipelined
            // request belongs to Hyper as well, never consume its first byte.
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Answers a request that panicked. Without this, its connection would close.
async fn survive(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let result = crate::log::GUARD.run(next.run(req)).await;
    result.unwrap_or_else(|_| crate::problem(&path, S::INTERNAL_SERVER_ERROR, None))
}

async fn history(req: Request, next: Next) -> Response {
    let history = req
        .uri()
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .is_some_and(|op| op == "commits" || op.eq_ignore_ascii_case("commitsBatch"));
    if history && let Some(peer) = req.extensions().get::<Peer>().cloned() {
        tokio::select! {
            result=next.run(req)=>result,
            ()=peer.closed()=>S::REQUEST_TIMEOUT.into_response(),
        }
    } else {
        next.run(req).await
    }
}

impl AsyncRead for Peer {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let stream = match self.into_ref().get_ref() {
            Self::Tcp(read) => read.as_ref().as_ref(),
            Self::Tls(read) => {
                let mut read = read
                    .lock()
                    .map_err(|_| io::Error::other("TLS reader poisoned"))?;
                return Pin::new(&mut *read).poll_read(cx, buf);
            }
        };
        loop {
            std::task::ready!(stream.poll_read_ready(cx))?;
            match stream.try_read_buf(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return std::task::Poll::Ready(result.map(|_| ())),
            }
        }
    }
}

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

async fn accept<T, F: Future<Output = std::io::Result<T>>>(mut next: impl FnMut() -> F) -> T {
    loop {
        match next().await {
            Ok(connection) => return connection,
            Err(e) => {
                crate::log::line(format!("listener accept failed ({:?}); retrying", e.kind()));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

enum Listener {
    Plain(TcpListener),
    Tls(TlsListener),
}

enum Incoming {
    Plain(tokio::net::TcpStream),
    Tls(Box<TlsConnection>),
}

impl Listener {
    async fn next(&mut self) -> Incoming {
        match self {
            Self::Plain(listener) => {
                let (stream, _) = accept(|| listener.accept()).await;
                if let Err(e) = stream.set_nodelay(true) {
                    crate::log::line(format!("TCP_NODELAY unavailable ({:?})", e.kind()));
                }
                Incoming::Plain(stream)
            }
            Self::Tls(listener) => Incoming::Tls(Box::new(listener.next().await.0)),
        }
    }
}

pub async fn serve(
    listener: TcpListener,
    router: Router,
    stop: Shutdown,
    tls: Option<tokio_rustls::TlsAcceptor>,
) -> std::io::Result<()> {
    let router = router
        .layer(axum::middleware::from_fn(history))
        .layer(axum::middleware::from_fn(survive));
    let (drain, open) = watch::channel(());
    let mut listener = match tls {
        Some(tls) => Listener::Tls(TlsListener::new(listener, tls)),
        None => Listener::Plain(listener),
    };
    loop {
        tokio::select! {
            () = stop.wait() => break,
            incoming = listener.next() => {
                let router = router.clone();
                let stopping = stop.clone();
                let guard = open.clone();
                drop(exec::spawn_balanced(async move {
                    let _guard = guard;
                    let connection = async move { match incoming {
                        Incoming::Plain(stream) => {
                            let (read, write) = stream.into_split();
                            connection(Peer::Tcp(Arc::new(read)), write, router, stopping).await;
                        }
                        Incoming::Tls(stream) => {
                            let name = TlsName(stream.get_ref().get_ref().1.server_name().map(Into::into));
                            let (read, write) = tokio::io::split(*stream);
                            let peer = Peer::Tls(Arc::new(Mutex::new(BufReader::with_capacity(1, read))));
                            connection(peer, write, router.layer(axum::Extension(name)), stopping).await;
                        }
                    } };
                    // A panic is already in the log, and the connection is closed.
                    let _ = crate::log::GUARD.run(connection).await;
                }));
            }
        }
    }
    // This also ends the handshakes that are still waiting.
    drop(listener);
    drop(open);
    drain.closed().await;
    Ok(())
}

async fn connection(
    peer: Peer,
    write: impl tokio::io::AsyncWrite + Unpin,
    router: Router,
    stopping: Shutdown,
) {
    let stream = tokio::io::join(peer.clone(), write);
    let router = router.layer(axum::Extension(peer));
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

/// Git's own HTTP server also insists on this, and web forms can't send it.
pub fn is_git(headers: &HeaderMap, service: &str) -> bool {
    headers
        .get("content-type")
        .and_then(|kind| kind.to_str().ok()?.strip_prefix("application/x-git-"))
        .is_some_and(|kind| kind.strip_suffix("-request") == service.strip_prefix("git-"))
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
    // Inspect just the first v2 command packet. Fetches keep their original
    // byte stream, including gzip framing, and never enter the replay path.
    #[cfg(windows)]
    pub async fn take_listing(&mut self) -> Result<Option<Vec<u8>>, S> {
        // The request stays in memory for a second attempt. This has room for
        // about 20,000 branch names. Git stops filtering at 65,536.
        const LIMIT: usize = 1024 * 1024;
        async fn listing(mut input: impl AsyncRead + Unpin) -> Result<Option<Vec<u8>>, S> {
            let mut bytes = Vec::new();
            (&mut input)
                .take(19)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| S::BAD_REQUEST)?;
            if !matches!(&bytes[..], b"0014command=ls-refs" | b"0013command=ls-refs") {
                return Ok(None);
            }
            input
                .take((LIMIT + 1 - bytes.len()) as u64)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| S::BAD_REQUEST)?;
            if bytes.len() > LIMIT {
                return Err(S::PAYLOAD_TOO_LARGE);
            }
            Ok(Some(bytes))
        }
        let mut chunks = std::mem::take(&mut self.body).into_data_stream();
        let mut saved = Vec::new();
        let mut size = 0;
        let reader = StreamReader::new(chunks.by_ref().map(|chunk| {
            let chunk = chunk.map_err(io::Error::other)?;
            size += chunk.len();
            if size > LIMIT * 2 {
                return Err(io::Error::other("Git request prefix too large"));
            }
            saved.push(Ok::<_, axum::Error>(chunk.clone()));
            Ok(chunk)
        }));
        let request = if self.gzip {
            let mut decoder = GzipDecoder::new(reader);
            let result = listing(&mut decoder).await?;
            if result.is_some() && read(&mut decoder.into_inner(), &mut [0]).await? != 0 {
                return Err(S::BAD_REQUEST);
            }
            result
        } else {
            listing(reader).await?
        };
        if request.is_none() {
            self.body = Body::from_stream(futures_util::stream::iter(saved).chain(chunks));
        }
        Ok(request)
    }

    /// Returns the end of the body, or None if Git stopped reading before it.
    pub async fn prefix(
        self,
        stdin: &mut tokio::process::ChildStdin,
    ) -> Result<Option<Vec<u8>>, S> {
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
) -> Result<Option<Vec<u8>>, S> {
    // Git can publish refs as soon as the pack checksum or delete-only flush
    // arrives. Withhold the final pipe buffer until HTTP framing and gzip
    // CRC are valid, so even a small receive-pack goes to Git in one write.
    const PIPE: usize = 32 * 1024;
    let mut current = vec![0; PIPE];
    let mut held = Vec::new();
    let mut filled = 0;
    loop {
        let n = read(&mut input, &mut current[filled..]).await?;
        if n == 0 {
            current.truncate(filled);
            if held.is_empty() {
                return Ok(Some(current));
            }
            held.extend_from_slice(&current);
            return Ok(Some(held));
        }
        filled += n;
        if filled == PIPE {
            if held.is_empty() {
                held.resize(PIPE, 0);
            } else if stdin.write_all(&held).await.is_err() {
                // Git has refused, for example because the pack is too large.
                // Many clients read the reason only once everything is sent,
                // and closing the connection before that would lose it.
                while read(&mut input, &mut current).await? > 0 {}
                return Ok(None);
            }
            // Keep the checksum back without shifting 32 KiB for each
            // fragmented HTTP read. Only full buffers cross the pipe.
            std::mem::swap(&mut current, &mut held);
            filled = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "TLS and process failures fail the fixture"
    )]
    fn tls_close_notify_stops_git_before_the_first_history_row() {
        use azuniverse_runtime::{BootOptions, boot};
        use std::process::Stdio;
        let repo = tempfile::tempdir_in(".").unwrap();
        boot::block_on_with(&BootOptions::new("tls-history"), move |_| async move {
            let mut init = crate::git::git_command(repo.path());
            assert!(
                init.args(["init", "--bare", "-q"])
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
            let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let mut roots = rustls::RootCertStore::empty();
            roots.add(cert.cert.der().clone()).unwrap();
            #[allow(deprecated, reason = "Match the server's ring-only provider")]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let client = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
            let tls = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert.cert.der().clone()],
                    rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der())
                        .into(),
                )
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Shutdown::new();
            let (enter, mut entered) = tokio::sync::mpsc::channel(1);
            let path = repo.path().to_owned();
            let router = Router::new().route(
                "/commits",
                axum::routing::get(move || async move {
                    let mut cmd = crate::git::git_command(&path);
                    cmd.args(["log", "--stdin"])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped());
                    let mut git = crate::git::ProcessTree::spawn(cmd).await.unwrap();
                    let pipes = (
                        git.0.stdin().take().unwrap(),
                        git.0.stdout().take().unwrap(),
                    );
                    enter.send(pipes).await.unwrap();
                    git.0.wait().await.unwrap();
                }),
            );
            let server = exec::spawn(serve(
                listener,
                router,
                stop.clone(),
                Some(Arc::new(tls).into()),
            ));
            let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
            let mut socket = tokio_rustls::TlsConnector::from(Arc::new(client))
                .connect("localhost".try_into().unwrap(), tcp)
                .await
                .unwrap();
            socket
                .write_all(b"GET /commits HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            let (input, mut output) = tokio::time::timeout(Duration::from_secs(5), entered.recv())
                .await
                .unwrap()
                .unwrap();
            socket.get_mut().1.send_close_notify();
            socket.flush().await.unwrap();
            // Keep TCP and Git stdin open. EOF on stdout must come from Git exiting.
            let result = tokio::time::timeout(Duration::from_secs(5), output.read_u8()).await;
            drop(input);
            stop.trigger();
            server.await.unwrap().unwrap();
            assert_eq!(
                result.unwrap().unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof
            );
        })
        .unwrap();
    }

    #[test]
    #[allow(
        clippy::unwrap_used,
        reason = "Failed socket operations fail this regression"
    )]
    fn disconnect_drops_a_pending_history_request_before_any_output() {
        use azuniverse_runtime::{BootOptions, boot};
        boot::block_on_with(&BootOptions::new("history-test"), |_| async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Shutdown::new();
            let (enter, mut entered) = tokio::sync::mpsc::channel(1);
            let router = Router::new().route(
                "/commits",
                axum::routing::get(move || async move {
                    let (held, closed) = tokio::sync::oneshot::channel::<()>();
                    enter.send(closed).await.unwrap();
                    std::future::pending::<()>().await;
                    drop(held);
                }),
            );
            let server = exec::spawn(serve(listener, router, stop.clone(), None));
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            socket
                .write_all(b"GET /commits HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            let dropped = entered.recv().await.unwrap();
            drop(socket);
            assert!(
                tokio::time::timeout(Duration::from_secs(5), dropped)
                    .await
                    .unwrap()
                    .is_err()
            );
            stop.trigger();
            server.await.unwrap().unwrap();
        })
        .unwrap();
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "A failed connection fails this test")]
    fn a_panic_ends_only_its_own_request() {
        use azuniverse_runtime::{BootOptions, boot};
        async fn broken() -> String {
            panic!("in a request")
        }
        boot::block_on_with(&BootOptions::new("panic-test"), |_| async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Shutdown::new();
            let router = Router::new()
                .route("/fine", axum::routing::get(|| async { "fine" }))
                .route("/panic", axum::routing::get(broken))
                .route(
                    "/halfway",
                    axum::routing::get(|| async {
                        let rows = futures_util::stream::iter(0..2);
                        Body::from_stream(rows.then(|row| async move {
                            if row > 0 {
                                // The first part is on its way by then.
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                panic!("in an answer");
                            }
                            Ok::<_, io::Error>("half")
                        }))
                    }),
                );
            let server = exec::spawn(serve(listener, router, stop.clone(), None));
            let mut early = tokio::net::TcpStream::connect(addr).await.unwrap();
            let ask = async |socket: &mut tokio::net::TcpStream, path: &str| {
                let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
                socket.write_all(request.as_bytes()).await.unwrap();
                let mut reply = Vec::new();
                let end = async {
                    while socket.read_buf(&mut reply).await.unwrap() > 0 {
                        if reply.ends_with(b"fine") || reply.ends_with(b"}") {
                            break;
                        }
                    }
                };
                tokio::time::timeout(Duration::from_secs(5), end)
                    .await
                    .unwrap();
                String::from_utf8(reply).unwrap()
            };
            assert!(ask(&mut early, "/panic").await.starts_with("HTTP/1.1 500 "));
            // The same connection goes on, and so do new ones.
            assert!(ask(&mut early, "/fine").await.ends_with("fine"));
            let mut other = tokio::net::TcpStream::connect(addr).await.unwrap();
            let cut = ask(&mut other, "/halfway").await;
            assert!(cut.contains("half") && !cut.ends_with("0\r\n\r\n"), "{cut}");
            assert!(ask(&mut early, "/fine").await.ends_with("fine"));
            stop.trigger();
            server.await.unwrap().unwrap();
        })
        .unwrap();
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn a_panic_during_a_push_leaves_nothing_behind() {
        let root = tempfile::tempdir_in(".").unwrap();
        let clock = azuniverse_clock::TestClock::frozen(std::time::UNIX_EPOCH);
        let app = crate::auth::tests::fixture(&root, Arc::new(clock)).await;
        let repo = app.repos.by_id("az-site").unwrap().clone();
        let objects = root.path().join("az-site").join("objects");
        let unfinished = move || {
            std::fs::read_dir(&objects)
                .unwrap()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().contains("incoming-"))
        };
        // A new branch, and a pack that promises 1 MiB and stops earlier.
        let (none, new) = ("0".repeat(40), "1".repeat(40));
        let command = format!("{none} {new} refs/heads/broken\0report-status");
        let mut push = format!("{:04x}{command}0000PACK", command.len() + 4).into_bytes();
        push.extend(b"\0\0\0\x02\0\0\0\x01\xb0\x80\x80\x04\x78\x01");
        for _ in 0..4 {
            push.extend(b"\0\xff\xff\0\0");
            push.extend([0; 65_535]);
        }
        let started = unfinished.clone();
        let body = futures_util::stream::iter([Ok::<_, io::Error>(push)]).chain(
            futures_util::stream::once(async move {
                for _ in 0..500 {
                    if started() {
                        panic!("while Git is receiving");
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(io::Error::other("Git never started"))
            }),
        );
        let input = Input {
            body: Body::from_stream(body),
            gzip: false,
            publication: Publication(watch::channel(Phase::Idle).0),
        };
        let reply = repo
            .rpc(true, false, false, input, app, "azforge-writer".into())
            .await;
        assert_eq!(reply.unwrap_err(), S::INTERNAL_SERVER_ERROR);
        assert!(!unfinished());
        // Nothing holds the repository, and it still answers.
        let drained = tokio::time::timeout(Duration::from_secs(5), repo.drain_push()).await;
        assert!(drained.is_ok());
        assert!(repo.text(&["rev-parse", "main"]).await.is_ok());
    }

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

    #[tokio::test]
    #[allow(
        clippy::unwrap_used,
        reason = "A failed process start must fail this test"
    )]
    async fn everything_is_read_even_if_git_has_stopped() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut git = crate::git::git_command(std::path::Path::new("."))
            .arg("version")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = git.stdin.take().unwrap();
        git.wait().await.unwrap();
        let sent = Arc::new(AtomicUsize::new(0));
        let count = sent.clone();
        let body = Body::from_stream(futures_util::stream::iter(0..64).map(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok::<_, io::Error>(Bytes::from(vec![0; 64 * 1024]))
        }));
        let input = git_body(
            &HeaderMap::new(),
            body,
            Publication(watch::channel(Phase::Idle).0),
        );
        assert_eq!(input.unwrap().prefix(&mut stdin).await, Ok(None));
        assert_eq!(sent.load(Ordering::Relaxed), 64);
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
