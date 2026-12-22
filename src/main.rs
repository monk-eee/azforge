mod api;
mod app_jwt;
mod auth;
mod browse;
mod git;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use azuniverse_runtime::{Shutdown, shutdown_on_signal};
use clap::Parser;
use serde_json::json;
use std::{io, net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{Mutex, Semaphore},
};

#[derive(Parser)]
#[command(version)]
enum Cli {
    /// Serve synthetic GitHub and Azure Repos fixtures
    Serve {
        #[arg(long, default_value_t = 10070)]
        port: u16,
        #[arg(long, default_value_t = 10071)]
        admin_port: u16,
        #[arg(long, default_value = "127.0.0.1")]
        bind: Ipv4Addr,
        #[arg(long, alias = "location")]
        data_dir: Option<PathBuf>,
        #[arg(long, conflicts_with = "data_dir")]
        in_memory: bool,
        #[arg(long)]
        shutdown_on_stdin_eof: bool,
        #[arg(long,default_value_t=3600,value_parser=clap::value_parser!(u32).range(1..=3600))]
        token_ttl_seconds: u32,
        /// Local synthetic App RSA public key (SPKI PEM); replaces fixture App auth
        #[arg(long, requires = "github_app_issuer")]
        github_app_public_key: Option<PathBuf>,
        /// Exact synthetic GitHub App ID or client ID
        #[arg(long, requires = "github_app_public_key")]
        github_app_issuer: Option<String>,
    },
}

struct Forge {
    app_key: Option<app_jwt::AppKey>,
    clock: Arc<dyn azuniverse_clock::Clock>,
    ttl: u32,
    git: String,
    repos: Vec<git::Repo>,
    tokens: Mutex<auth::Tokens>,
    slots: Semaphore,
}
type Shared = Arc<Forge>;
type Reply = Result<Response, StatusCode>;

async fn data(State(app): State<Shared>, req: Request) -> Response {
    let Ok(_permit) = app.slots.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::time::timeout(Duration::from_secs(45), api::handle(&app, req)).await {
        Ok(Ok(r)) => r,
        Ok(Err(StatusCode::UNAUTHORIZED)) => (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "Basic realm=\"Azforge\"")],
            Json(json!({"message":"Unauthorized"})),
        )
            .into_response(),
        Ok(Err(s)) => s.into_response(),
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

async fn announce(stop: Shutdown, admin: String, git: String, port: u16) {
    let Ok(url) = std::env::var("AZUNIVERSE_ADMIN_URL") else {
        return;
    };
    let Ok(base) = reqwest::Url::parse(&url) else {
        return;
    };
    if base.scheme() != "http"
        || !matches!(base.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
        || base.path() != "/"
        || base.query().is_some()
        || base.fragment().is_some()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return;
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    let endpoint = azuniverse_discovery::EndpointEntry {
        name: "git".into(),
        url: git,
        port,
    };
    let body = json!({"name":"azforge","admin_url":admin,"endpoints":[endpoint]});
    let target = format!("{base}discovery/register");
    loop {
        let _ = client
            .post(&target)
            .header("x-azuniverse-ui", "1")
            .json(&body)
            .send()
            .await;
        tokio::select! {
            ()=stop.wait()=>break,
            ()=tokio::time::sleep(Duration::from_secs(3))=>{}
        }
    }
    let _ = client
        .delete(format!("{target}/azforge"))
        .header("x-azuniverse-ui", "1")
        .send()
        .await;
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let Cli::Serve {
        port,
        admin_port,
        bind,
        data_dir,
        shutdown_on_stdin_eof,
        token_ttl_seconds,
        github_app_public_key,
        github_app_issuer,
        ..
    } = Cli::parse();
    let app_key = match (github_app_public_key, github_app_issuer) {
        (Some(path), Some(issuer)) => Some(app_jwt::AppKey::load(&path, issuer).await?),
        (None, None) => None,
        _ => return Err(io::Error::other("configure both App key and issuer")),
    };
    let disposable = if data_dir.is_none() {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    let root = data_dir
        .or_else(|| disposable.as_ref().map(|d| d.path().to_owned()))
        .ok_or_else(|| io::Error::other("missing data directory"))?;
    tokio::fs::create_dir_all(&root).await?;
    let lock = std::fs::File::create_new(root.join(".azforge-lock")).or_else(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            std::fs::File::open(root.join(".azforge-lock"))
        } else {
            Err(e)
        }
    })?;
    lock.try_lock()?;
    let repos = git::seed(&root).await?;
    let listener = TcpListener::bind((bind, port)).await?;
    let admin_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, admin_port)).await?;
    let port = listener.local_addr()?.port();
    let git = format!(
        "http://{}:{port}",
        if bind.is_unspecified() {
            Ipv4Addr::LOCALHOST
        } else {
            bind
        }
    );
    let admin = format!("http://{}", admin_listener.local_addr()?);
    let app = Arc::new(Forge {
        app_key,
        clock: Arc::new(azuniverse_clock::SystemClock),
        ttl: token_ttl_seconds,
        git: git.clone(),
        repos,
        tokens: Mutex::default(),
        slots: Semaphore::new(4),
    });
    let stop = Shutdown::new();
    let health = axum::routing::get(|| async { Json(json!({"status":"ok"})) });
    let admin_router = Router::new()
        .route("/health", health.clone())
        .route("/readyz", health.clone())
        .route("/healthz", health)
        .route(
            "/status",
            axum::routing::get(|| async {
                Json(json!({"product":"azforge","version":env!("CARGO_PKG_VERSION")}))
            }),
        )
        .fallback(browse::admin)
        .with_state(app.clone());
    let service = Router::new().fallback(data).with_state(app);
    println!("{}", json!({"admin":admin,"git":git}));
    tokio::try_join!(
        shutdown_on_signal(stop.clone(), shutdown_on_stdin_eof),
        async {
            announce(stop.clone(), admin, git, port).await;
            Ok(())
        },
        async {
            let s = stop.clone();
            axum::serve(listener, service)
                .with_graceful_shutdown(async move { s.wait().await })
                .await
        },
        async {
            let s = stop.clone();
            axum::serve(admin_listener, admin_router)
                .with_graceful_shutdown(async move { s.wait().await })
                .await
        }
    )?;
    Ok(())
}
