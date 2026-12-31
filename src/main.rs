#![deny(
    clippy::print_stderr,
    clippy::dbg_macro,
    reason = "a full stderr pipe would block the caller; use log::line"
)]

mod api;
mod app_jwt;
mod auth;
mod azure;
mod bare;
mod blob;
mod browse;
mod catalog;
mod changes;
mod config;
mod directory;
mod git;
mod hosts;
mod identity;
mod import;
mod log;
mod objects;
mod pages;
mod private;
mod settings;
mod tls;
mod transport;
#[cfg(windows)]
mod windows_job;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use azuniverse_clock::Clock;
use azuniverse_runtime::{
    AdminAuth, AdminToken, AdminTokenSource, BootOptions, ConfigError, InvalidAdminToken,
    ProductEnv, RuntimeArgs, RuntimeConfig, RuntimeDefaults, Shutdown, boot, shutdown_on_signal,
};
use clap::{CommandFactory, FromArgMatches, Parser};
use serde_json::json;
use std::{io, net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{Mutex, RwLock},
};

#[derive(Parser)]
#[command(version)]
enum Cli {
    /// Serve synthetic GitHub and Azure Repos fixtures
    Serve {
        /// TOML repository list; replaces the four samples
        #[arg(long)]
        config: Option<PathBuf>,
        #[command(flatten)]
        import: config::Import,
        #[command(flatten)]
        tls: tls::Options,
        #[arg(long, default_value_t = 10070)]
        port: u16,
        #[arg(long, default_value_t = 10071)]
        admin_port: u16,
        /// File holding the admin API token, instead of AZFORGE_ADMIN_TOKEN or
        /// AZFORGE_ADMIN_TOKEN_FILE; without any, Azforge generates one into admin-token
        /// in the data directory
        #[arg(long, value_name = "PATH")]
        admin_token_file: Option<PathBuf>,
        #[arg(long, default_value = "127.0.0.1")]
        bind: Ipv4Addr,
        /// Origin advertised by provider APIs (does not change local discovery)
        #[arg(long,value_parser=transport::public_origin)]
        public_url: Option<String>,
        /// GitHub clone origin, overriding --public-url
        #[arg(long,value_parser=transport::public_origin)]
        github_public_url: Option<String>,
        /// GitHub REST origin for pagination links, defaulting to the GitHub clone origin
        #[arg(long,value_parser=transport::public_origin)]
        github_api_public_url: Option<String>,
        /// Azure Repos clone origin, overriding --public-url
        #[arg(long,value_parser=transport::public_origin)]
        azure_public_url: Option<String>,
        /// Another host name clients use for this server (repeatable)
        #[arg(long, value_delimiter = ',', value_parser = hosts::parse)]
        allowed_host: Vec<String>,
        #[arg(long, alias = "location")]
        data_dir: Option<PathBuf>,
        #[arg(long, conflicts_with = "data_dir")]
        in_memory: bool,
        #[arg(long)]
        shutdown_on_stdin_eof: bool,
        #[arg(long,default_value_t=3600,value_parser=clap::value_parser!(u32).range(1..=3600))]
        token_ttl_seconds: u32,
        /// Refuse a push that sends more than this, for example 500m or 2g (no limit by default)
        #[arg(long, value_name = "SIZE", value_parser = git::size)]
        max_push_size: Option<u64>,
        /// Local synthetic App RSA public key (SPKI PEM); replaces fixture App auth
        #[arg(long, requires = "github_app_issuer")]
        github_app_public_key: Option<PathBuf>,
        /// Exact synthetic GitHub App ID or client ID
        #[arg(long, requires = "github_app_public_key")]
        github_app_issuer: Option<String>,
        #[command(flatten)]
        azure: identity::Options,
    },
}

/// Like clap's own exit, but through the log so that it can't hang.
fn refuse(error: clap::Error) -> ! {
    log::line(error.to_string().trim_end());
    log::flush();
    std::process::exit(error.exit_code())
}

fn cli() -> Cli {
    let command = Cli::command().mut_subcommand("serve", |serve| {
        let known = serve
            .get_arguments()
            .filter_map(|arg| arg.get_long())
            .map(env_name)
            .chain([
                "AZFORGE_LOCATION".to_owned(),
                ADMIN_TOKEN_VARIABLE.to_owned(),
            ])
            .collect::<Vec<_>>();
        for (key, value) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if !key.to_ascii_uppercase().starts_with("AZFORGE_") {
                continue;
            }
            let identity = (key.starts_with("AZFORGE_AZURE_") && key != "AZFORGE_AZURE_PUBLIC_URL")
                || key.starts_with("AZFORGE_GITHUB_APP_")
                || key.starts_with("AZFORGE_TLS_")
                || matches!(
                    key.as_ref(),
                    "AZFORGE_CONFIG"
                        | "AZFORGE_IMPORT"
                        | "AZFORGE_FOLDER"
                        | "AZFORGE_BARE"
                        | "AZFORGE_SAMPLE_LOGINS"
                );
            if !known.iter().any(|k| k == &key)
                || (identity && value.to_string_lossy().trim().is_empty())
            {
                refuse(clap::Error::raw(
                    clap::error::ErrorKind::InvalidValue,
                    format!(
                        "unknown or blank environment setting: {}\n",
                        key.escape_default()
                    ),
                ));
            }
        }
        serve.mut_args(|arg| {
            let Some(long) = arg.get_long() else {
                return arg;
            };
            // The runtime reads AZFORGE_ADMIN_TOKEN_FILE itself, so that it
            // refuses it together with AZFORGE_ADMIN_TOKEN and when it's blank.
            if long == "admin-token-file" {
                return arg;
            }
            let mut env = env_name(long);
            if long == "data-dir"
                && std::env::var_os(&env).is_none_or(|v| v.is_empty())
                && std::env::var_os("AZFORGE_LOCATION").is_some()
            {
                env = "AZFORGE_LOCATION".into();
            }
            // Clap would count an explicit false switch as present when
            // checking conflicts. Leave a disabled switch at its default.
            if std::env::var_os(&env).is_some_and(|v| {
                v.to_string_lossy().trim().is_empty()
                    || (matches!(arg.get_action(), clap::ArgAction::SetTrue) && v == "false")
            }) {
                return arg;
            }
            arg.env(env).hide_env_values(true)
        })
    });
    let result = command
        .try_get_matches()
        .and_then(|mut matches| Cli::from_arg_matches_mut(&mut matches));
    match result {
        Ok(cli) => cli,
        Err(error) if !error.use_stderr() => error.exit(),
        // hide_env_values only affects help. Clap's normal diagnostics can
        // also quote rejected values or reprint them in generated usage.
        Err(error) => refuse(clap::Error::raw(
            error.kind(),
            "invalid or incomplete configuration; see azforge serve --help\n",
        )),
    }
}

fn env_name(long: &str) -> String {
    format!("AZFORGE_{}", long.replace('-', "_").to_ascii_uppercase())
}

const ADMIN_TOKEN_VARIABLE: &str = "AZFORGE_ADMIN_TOKEN";

/// Where the admin token comes from (ADR-0031): `--admin-token-file`, then
/// `AZFORGE_ADMIN_TOKEN` or `AZFORGE_ADMIN_TOKEN_FILE`, else a file generated in
/// the data directory, or in a temporary one without it.
fn admin_token_config(
    data_dir: Option<PathBuf>,
    file: Option<PathBuf>,
    env: &ProductEnv,
) -> Result<RuntimeConfig, ConfigError> {
    let defaults = RuntimeDefaults {
        product: "azforge",
        admin_port: 0,
        location: PathBuf::new(),
    };
    RuntimeArgs {
        admin_token_file: file,
        in_memory: Some(data_dir.is_none()),
        location: data_dir,
        ..RuntimeArgs::default()
    }
    .resolve_in(&defaults, env)
}

/// Lets only `/healthz`, `/readyz` and requests with the admin token through.
async fn require_admin_token(
    State(auth): State<AdminAuth>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    match auth.check(request.uri().path(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(refusal) => {
            azuniverse_runtime::discard_body(request.into_body()).await;
            refusal
                .into_response()
                .map(axum::body::Body::from)
                .into_response()
        }
    }
}

struct Forge {
    stop: Shutdown,
    identity: Option<identity::Identity>,
    app_keys: app_jwt::Keys,
    clock: Arc<dyn azuniverse_clock::Clock>,
    ttl: u32,
    max_push_size: Option<u64>,
    git: String,
    github_public_url: String,
    github_api_public_url: String,
    azure_public_url: String,
    hosts: hosts::Names,
    repos: catalog::Catalog,
    tokens: Arc<RwLock<auth::Tokens>>,
    token_writer: Arc<Mutex<()>>,
    token_file: Option<PathBuf>,
}
type Shared = Arc<Forge>;
type Reply = Result<Response, StatusCode>;

async fn data(State(app): State<Shared>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    match api::handle(&app, req).await {
        Ok(response) => response,
        Err(browse::TOO_LARGE) => problem(
            &path,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(
                "These commits take more than 64 MiB, or one of them is that large. Ask for fewer at a time, with per_page or $top.",
            ),
        ),
        Err(objects::NEEDS_MEMORY) => problem(
            &path,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("Reading this needs more than 256 MiB of memory. Clone the repository to see it."),
        ),
        Err(status) => problem(&path, status, None),
    }
}

/// An error in the shape the client for this path expects.
fn problem(path: &str, status: StatusCode, detail: Option<&str>) -> Response {
    let azure = azure::route(path);
    let git = ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .iter()
        .any(|s| path.ends_with(s))
        && !path.starts_with("/repos/")
        && !path.contains("/_apis/");
    let message = detail.unwrap_or(status.canonical_reason().unwrap_or("Request failed"));
    let body = if azure {
        json!({"$id":"1","innerException":null,"message":message,"typeKey":"VssServiceException","typeName":"Microsoft.VisualStudio.Services.Common.VssServiceException","errorCode":0,"eventId":0})
    } else {
        json!({"message":message,"status":status.as_str()})
    };
    let mut response = if git {
        let reason = match (azure, status) {
            _ if detail.is_some() => message,
            (true, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => {
                "TF401019: The Git repository does not exist or you do not have permissions for the operation you are attempting."
            }
            (false, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND) => "Repository not found.",
            (true, StatusCode::UNAUTHORIZED) => "Azure Repos: Authentication failed.",
            (false, StatusCode::UNAUTHORIZED) => "GitHub: Invalid username or token.",
            _ => message,
        };
        (status, format!("{reason}\n")).into_response()
    } else {
        (status, Json(body)).into_response()
    };
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            "www-authenticate",
            axum::http::HeaderValue::from_static("Basic realm=\"Azforge\""),
        );
    }
    response
}

/// The host's admin token, which `azuniverse up` passes as a value or as a file
/// (ADR-0031). None without either, for hosts that don't ask for one.
fn host_token(
    value: Option<std::ffi::OsString>,
    file: Option<std::ffi::OsString>,
) -> Result<Option<AdminToken>, String> {
    match (value, file) {
        (None, None) => Ok(None),
        (Some(_), Some(_)) => {
            Err("set AZUNIVERSE_ADMIN_TOKEN or AZUNIVERSE_ADMIN_TOKEN_FILE, not both".into())
        }
        (Some(value), None) => value
            .to_str()
            .and_then(|value| AdminToken::parse(value).ok())
            .map(Some)
            .ok_or_else(|| format!("AZUNIVERSE_ADMIN_TOKEN: {InvalidAdminToken}")),
        (None, Some(path)) => AdminToken::read_file(std::path::Path::new(&path))
            .map(Some)
            .map_err(|e| e.to_string()),
    }
}

async fn announce(stop: Shutdown, admin: String, git: String, port: u16, own: AdminToken) {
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
    let value = std::env::var_os("AZUNIVERSE_ADMIN_TOKEN");
    let file = std::env::var_os("AZUNIVERSE_ADMIN_TOKEN_FILE");
    let token =
        match azuniverse_runtime::exec::spawn_blocking(move || host_token(value, file)).await {
            Ok(Ok(token)) => token,
            Ok(Err(problem)) => {
                log::line(format!("Azforge won't register with Azuniverse: {problem}"));
                return;
            }
            Err(_) => return,
        };
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    let authorized = |request: reqwest::RequestBuilder| match &token {
        Some(token) => request.bearer_auth(token.expose()),
        None => request,
    };
    let endpoint = azuniverse_discovery::EndpointEntry {
        name: "git".into(),
        url: git,
        port,
    };
    let mut body = json!({"name":"azforge","admin_url":admin,"endpoints":[endpoint]});
    // A host that asks for its own token calls Azforge's admin API with this one.
    // Older hosts refuse fields they don't know, and never get either.
    if token.is_some() {
        body["admin_token"] = own.expose().into();
    }
    let target = format!("{base}discovery/register");
    let mut refused = false;
    loop {
        let sent = authorized(client.post(&target))
            .header("x-azuniverse-ui", "1")
            .json(&body)
            .send()
            .await;
        // Say once why Azforge doesn't show up, instead of retrying silently.
        if !refused && let Ok(response) = &sent {
            let status = response.status();
            if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                refused = true;
                log::line(format!(
                    "Azuniverse refused to register Azforge ({status}). Start Azforge with the \
                     host's AZUNIVERSE_ADMIN_TOKEN or AZUNIVERSE_ADMIN_TOKEN_FILE."
                ));
            }
        }
        tokio::select! {
            ()=stop.wait()=>break,
            ()=tokio::time::sleep(Duration::from_secs(3))=>{}
        }
    }
    let _ = authorized(client.delete(format!("{target}/azforge")))
        .header("x-azuniverse-ui", "1")
        .send()
        .await;
}

// Read before the workers start: from a worker pinned to one core this is 1.
static CPUS: std::sync::LazyLock<usize> =
    std::sync::LazyLock::new(|| std::thread::available_parallelism().map_or(1, usize::from));

fn main() -> std::process::ExitCode {
    log::catch_panics();
    std::sync::LazyLock::force(&log::GUARD);
    log::catch_shared_reports();
    let result = run();
    if let Err(error) = &result {
        log::line(format!("Azforge could not start: {error}"));
    }
    log::flush();
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}

fn run() -> io::Result<()> {
    std::sync::LazyLock::force(&CPUS);
    #[cfg(target_os = "linux")]
    std::sync::LazyLock::force(&git::CORES);
    let cli = cli();
    let Cli::Serve {
        data_dir,
        admin_token_file,
        ..
    } = &cli;
    let admin_token = admin_token_config(
        data_dir.clone(),
        admin_token_file.clone(),
        &ProductEnv::from_process("azforge"),
    )
    .unwrap_or_else(|error| {
        refuse(clap::Error::raw(
            clap::error::ErrorKind::InvalidValue,
            format!("{error}\n"),
        ))
    });
    // Create and destroy the disposable directory on the caller thread,
    // outside the worker pool and only after Git and its open files close.
    let disposable = data_dir
        .is_none()
        .then(|| azuniverse_runtime::create_private_temp_dir("azforge-"))
        .transpose()?;
    let root = data_dir
        .clone()
        .or_else(|| disposable.as_ref().map(|d| d.path().to_owned()))
        .ok_or_else(|| io::Error::other("missing data directory"))?;
    boot::disable_seismograph_recording();
    let start = || {
        boot::block_on_with(&BootOptions::new("azforge"), |_| {
            serve(cli, root, admin_token)
        })
        .map_err(|e| io::Error::other(e.to_string()))?
    };
    #[cfg(windows)]
    return windows_job::run(start);
    #[cfg(not(windows))]
    start()
}

async fn serve(cli: Cli, root: PathBuf, admin_token: RuntimeConfig) -> io::Result<()> {
    let Cli::Serve {
        port,
        admin_port,
        bind,
        public_url,
        github_public_url,
        github_api_public_url,
        azure_public_url,
        shutdown_on_stdin_eof,
        token_ttl_seconds,
        max_push_size,
        github_app_public_key,
        github_app_issuer,
        mut azure,
        config,
        import,
        tls,
        allowed_host,
        data_dir,
        ..
    } = cli;
    let app_key = match (github_app_public_key, github_app_issuer) {
        (Some(path), Some(issuer)) => Some(
            app_jwt::AppKey::load(&path, issuer)
                .await
                .map_err(|e| io::Error::other(format!("GitHub App public key: {e}")))?,
        ),
        (None, None) => None,
        _ => return Err(io::Error::other("configure both App key and issuer")),
    };
    let clock = Arc::new(azuniverse_clock::SystemClock);
    let store = root.clone();
    let imported = import.is_used();
    let (definitions, tls) = azuniverse_runtime::exec::spawn_blocking(move || {
        import
            .load(config.as_deref(), &store, &tls)
            .map(|defs| (defs, tls))
    })
    .await
    .map_err(io::Error::other)??;
    let catalog = catalog::Catalog::index(&definitions)?;
    let app_keys = app_jwt::keys(&definitions, app_key).await?;
    azure.resolve(&catalog.directory)?;
    let identity = azure
        .load(clock.clone())
        .await
        .map_err(|e| io::Error::other(format!("Azure identity: {e}")))?;
    for warning in config::check_logins(
        &definitions,
        imported,
        !app_keys.is_empty(),
        identity.is_some(),
    )? {
        log::line(warning);
    }
    #[cfg(windows)]
    git::require_supported().await?;
    let store_error = |e| io::Error::other(format!("data directory {}: {e}", root.display()));
    let (repos, closed) = git::seed(&root, definitions, catalog, data_dir.is_none())
        .await
        .map_err(store_error)?;
    let tls_hosts = tls.hosts().to_vec();
    let mut tls = tls.prepare(root, clock.now()).await?;
    let token_file = data_dir.map(|dir| dir.join(".azforge-grants"));
    let tokens = auth::load(
        token_file.as_deref(),
        &repos.directory,
        &app_keys,
        time::OffsetDateTime::from(clock.now()).unix_timestamp(),
        // On Unix, a new file is always private.
        cfg!(windows) && !closed,
    )
    .await?;
    // After the repositories, which decide how to keep a new data directory private.
    let generated = matches!(admin_token.admin_token, AdminTokenSource::Generated);
    let admin_auth =
        azuniverse_runtime::exec::spawn_blocking(move || admin_token.load_admin_token())
            .await
            .map_err(io::Error::other)?
            .map_err(|e| io::Error::other(e.to_string()))?;
    // Say where a generated token is, never the token. A chosen one needs no line.
    if generated && let Some(path) = admin_auth.file() {
        log::line(format!("The admin API token is in {}", path.display()));
    }
    let listener = TcpListener::bind((bind, port))
        .await
        .map_err(|e| io::Error::other(format!("cannot listen on {bind}:{port}: {e}")))?;
    let admin_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, admin_port))
        .await
        .map_err(|e| io::Error::other(format!("cannot listen on admin port {admin_port}: {e}")))?;
    let port = listener.local_addr()?.port();
    let scheme = if tls.is_some() { "https" } else { "http" };
    let git = format!(
        "{scheme}://{}:{port}",
        if bind.is_unspecified() {
            Ipv4Addr::LOCALHOST
        } else {
            bind
        }
    );
    let admin = format!("http://{}", admin_listener.local_addr()?);
    let fallback = public_url.unwrap_or_else(|| git.clone());
    let stop = Shutdown::new();
    let github_public_url = github_public_url.unwrap_or_else(|| fallback.clone());
    let github_api_public_url = github_api_public_url.unwrap_or_else(|| github_public_url.clone());
    let azure_public_url = azure_public_url.unwrap_or(fallback);
    let app = Arc::new(Forge {
        stop: stop.clone(),
        app_keys,
        clock,
        identity,
        ttl: token_ttl_seconds,
        max_push_size,
        hosts: hosts::Names::new(
            allowed_host,
            &tls_hosts,
            [
                &git,
                &github_public_url,
                &github_api_public_url,
                &azure_public_url,
            ],
            tls.as_mut().and_then(|t| t.supplied.take()),
        ),
        git: git.clone(),
        github_api_public_url,
        github_public_url,
        azure_public_url,
        repos,
        tokens: Arc::new(RwLock::new(tokens)),
        token_writer: Default::default(),
        token_file,
    });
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
        .layer(axum::middleware::from_fn_with_state(
            admin_auth.clone(),
            require_admin_token,
        ))
        .layer(axum::middleware::from_fn(hosts::local_admin))
        .with_state(app.clone());
    let service = Router::new().fallback(data).with_state(app.clone());
    let mut addresses = json!({"admin":admin,"git":git});
    if let Some(path) = tls.as_ref().and_then(|t| t.public.as_ref()) {
        addresses["trust"] = json!(path);
    }
    println!("{addresses}");
    for repo in app.repos.rows() {
        repo.index_paths();
    }
    tokio::try_join!(
        shutdown_on_signal(stop.clone(), shutdown_on_stdin_eof),
        auth::reap(&app, stop.clone()),
        async {
            announce(stop.clone(), admin, git, port, admin_auth.token().clone()).await;
            Ok(())
        },
        transport::serve(listener, service, stop.clone(), tls.map(|t| t.acceptor)),
        transport::serve(admin_listener, admin_router, stop.clone(), None)
    )?;
    auth::close(&app).await;
    for repo in app.repos.rows() {
        repo.stop_background();
    }
    for repo in app.repos.rows() {
        repo.drain_push().await;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
mod tests {
    use super::*;

    #[test]
    fn the_host_token_comes_from_one_place_and_is_never_echoed() {
        let secret = "azadm_0123456789abcdef0123456789abcdef";
        assert!(host_token(None, None).unwrap().is_none());
        let token = host_token(Some(format!("{secret}\n").into()), None).unwrap();
        assert_eq!(token.unwrap().expose(), secret);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("admin-token");
        std::fs::write(&file, secret).unwrap();
        let token = host_token(None, Some(file.clone().into())).unwrap();
        assert_eq!(token.unwrap().expose(), secret);
        for (value, path, named) in [
            (Some(secret), Some(&file), "not both"),
            (Some("short"), None, "AZUNIVERSE_ADMIN_TOKEN:"),
            (None, Some(&dir.path().join("missing")), "missing"),
        ] {
            let problem = host_token(value.map(Into::into), path.map(Into::into)).unwrap_err();
            assert!(problem.contains(named), "{problem}");
            assert!(!problem.contains(secret), "{problem}");
        }
    }
}
