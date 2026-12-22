use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::RsaKeyPair;
use std::{
    io::Write,
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

struct Issuer {
    url: String,
    address: std::net::SocketAddr,
    body: Arc<Mutex<Value>>,
    requests: std::sync::mpsc::Receiver<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Issuer {
    fn start(ca: &Path) -> Self {
        let fixture = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        std::fs::write(ca, fixture.cert.pem()).unwrap();
        #[allow(
            deprecated,
            reason = "Match the platform's ring-only TLS provider in the test issuer"
        )]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![fixture.cert.der().clone()],
                    rustls::pki_types::PrivatePkcs8KeyDer::from(
                        fixture.signing_key.serialize_der(),
                    )
                    .into(),
                )
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = Arc::new(Mutex::new(Value::Null));
        let response = body.clone();
        let (notify, requests) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            for conn in listener.incoming() {
                let stream = conn.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let session = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut tls = rustls::StreamOwned::new(session, stream);
                let mut reader = BufReader::new(&mut tls);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                assert_eq!(line, "GET /keys HTTP/1.1\r\n");
                while !line.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                }
                let _ = notify.try_send(());
                let body = response.lock().unwrap().to_string();
                write!(
                    tls,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                tls.flush().unwrap();
            }
        });
        Self {
            url: format!("https://localhost:{}/keys", address.port()),
            address,
            body,
            requests,
            worker: Some(worker),
        }
    }

    fn publish(&self, kid: &str, key: &RsaKeyPair) {
        use x509_parser::{prelude::FromDer, public_key::RSAPublicKey};
        let (_, public) = RSAPublicKey::from_der(key.public().as_ref()).unwrap();
        let n = URL_SAFE_NO_PAD.encode(public.modulus.strip_prefix(&[0]).unwrap_or(public.modulus));
        let e = URL_SAFE_NO_PAD.encode(public.exponent);
        *self.body.lock().unwrap() =
            json!({"keys":[{"kty":"RSA","alg":"RS256","kid":kid,"n":n,"e":e}]});
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        if let Some(worker) = self.worker.take() {
            assert!(worker.join().is_ok() || std::thread::panicking())
        }
    }
}

#[test]
fn env_only_signed_providers_and_local_explorer() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let ca = dir.path().join("ca.pem");
    let issuer = Issuer::start(&ca);
    let (_, key) = key_pair();
    issuer.publish("a", &key);
    let (public, app_key) = key_pair();
    let path = dir.path().join("public.pem");
    std::fs::write(&path, public).unwrap();
    let store = dir.path().join("store");
    let mut cmd = Server::command();
    cmd.envs([
        ("AZFORGE_BIND", "127.0.0.1"),
        ("AZFORGE_PORT", "0"),
        ("AZFORGE_ADMIN_PORT", "0"),
        ("AZFORGE_IN_MEMORY", "false"),
        ("AZFORGE_SHUTDOWN_ON_STDIN_EOF", "true"),
        ("AZFORGE_TOKEN_TTL_SECONDS", "120"),
        ("AZFORGE_PUBLIC_URL", "https://fallback.example.invalid"),
        (
            "AZFORGE_GITHUB_PUBLIC_URL",
            "https://github.example.invalid",
        ),
        ("AZFORGE_AZURE_PUBLIC_URL", "https://azure.example.invalid"),
        ("AZFORGE_GITHUB_APP_ISSUER", "12345"),
        ("AZFORGE_AZURE_ISSUER", "synthetic"),
        ("AZFORGE_AZURE_JWKS", issuer.url.as_str()),
        (
            "AZFORGE_AZURE_MEMBER",
            "appid:writer:site:contribute,sub:reader:site:read",
        ),
        ("AZFORGE_AZURE_AUDIENCE", "one,two"),
        ("GIT_CONFIG_COUNT", "invalid"),
    ])
    .env("AZFORGE_DATA_DIR", &store)
    .env("AZFORGE_GITHUB_APP_PUBLIC_KEY", path)
    .env("AZFORGE_AZURE_CA_FILE", ca);
    let app = Server::launch(cmd);
    assert!(store.join(".azforge-lock").is_file());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let jwt = signed_app(
        &app_key,
        "RS256",
        &json!({"iss":"12345","iat":now,"exp":now+300}),
    );
    assert_eq!(app.issue(json!({})).status(), 401);
    let grant: Value = app.issue_as(&jwt, json!({})).json().unwrap();
    assert_eq!(
        app.get("/repos/octo/docs", grant["token"].as_str().unwrap(), 200)["clone_url"],
        "https://github.example.invalid/octo/docs.git"
    );
    let azure = signed(
        &key,
        json!({"alg":"RS256","kid":"a"}),
        &json!({"iss":"synthetic","exp":now+300,"sub":"reader","aud":"two"}),
    );
    let repo = "/acme/site/_apis/git/repositories/docs?api-version=7.0";
    app.get(repo, "azforge-reader", 401);
    assert_eq!(
        app.get(repo, &azure, 200)["remoteUrl"],
        "https://azure.example.invalid/acme/site/_git/docs"
    );
    let repos = app.admin("/explorer/repos");
    for entry in repos["repos"].as_array().unwrap() {
        assert!(entry["cloneUrl"].as_str().unwrap().starts_with(&app.git));
        assert_eq!(entry["permissions"], json!([]));
    }
}

#[test]
fn azure_signed_grants_private_ca_and_rotation() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let ca = dir.path().join("root.pem");
    let issuer = Issuer::start(&ca);
    let (_, key) = key_pair();
    let (_, next) = key_pair();
    issuer.publish("a", &key);
    let app = Server::with_args(
        &dir.path().join("store"),
        None,
        None,
        &[
            "--azure-issuer",
            "https://issuer.example.invalid",
            "--azure-audience",
            "custom",
            "--azure-jwks",
            &issuer.url,
            "--azure-ca-file",
            ca.to_str().unwrap(),
            "--azure-member",
            "appid:viewer:site:read",
            "--azure-member",
            "sub:writer:site:contribute",
            "--azure-member",
            "oid:reviewer:private:read",
        ],
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({"iss":"https://issuer.example.invalid","exp":now+900,"nbf":now-1,"aud":"499b84ac-1321-427f-aa17-267ca6975798","appid":"viewer"});
    let jwt = |key: &RsaKeyPair, kid: &str, patch: Value| {
        let mut payload = claims.clone();
        for (k, v) in patch.as_object().unwrap() {
            payload[k] = v.clone()
        }
        signed(key, json!({"alg":"RS256","kid":kid}), &payload)
    };
    let projects = "/acme/_apis/projects?api-version=7.0";
    assert_eq!(
        app.explorer_permissions(),
        json!({
            "gh-docs":["Contents: read","Contents: write"],
            "gh-other":["Contents: read","Contents: write"],
            "az-site":[],"az-private":[]
        })
    );
    let reader = jwt(&key, "a", json!({}));
    let writer = jwt(
        &key,
        "a",
        json!({"appid":"other","sub":"writer","aud":"custom"}),
    );
    let private = jwt(&key, "a", json!({"appid":"other","oid":"reviewer"}));
    *issuer.body.lock().unwrap() = Value::Null;
    assert_eq!(
        app.get(projects, &private, 200)["value"][0]["name"],
        "private"
    );
    assert_eq!(
        app.get(
            "/defaultcollection/_apis/git/repositories?api-version=7.0",
            &private,
            200
        )["value"][0]["project"]["name"],
        "private"
    );
    app.get(projects, "azforge-writer", 401);
    app.get(
        projects,
        &jwt(&key, "a", json!({"appid":"unknown","roles":["contribute"]})),
        403,
    );
    app.get(projects, &jwt(&next, "a", json!({})), 401);
    for bad in [
        json!({"iss":"elsewhere"}),
        json!({"aud":"elsewhere"}),
        json!({"exp":now-1}),
        json!({"nbf":now+900}),
        json!({"exp":null}),
    ] {
        app.get(projects, &jwt(&key, "a", bad), 401);
    }
    app.get(
        "/acme/private/_apis/git/repositories?api-version=7.0",
        &writer,
        403,
    );
    app.get(
        "/acme/private/_git/docs/info/refs?service=git-upload-pack",
        &reader,
        403,
    );
    let url = format!("{}/acme/site/_git/docs", app.git);
    let basic = |jwt: &str| format!("Basic {}", STANDARD.encode(format!(":{jwt}")));
    assert_eq!(
        app.http
            .get(format!("{}{projects}", app.git))
            .header("authorization", basic(&reader))
            .send()
            .unwrap()
            .status(),
        200
    );
    git_auth(
        dir.path(),
        &basic(&reader),
        &["clone", &url, "reader"],
        true,
    );
    let local = dir.path().join("reader");
    git_auth(&local, &format!("Bearer {reader}"), &["fetch"], true);
    let push = ["push", "origin", "HEAD:refs/heads/test"];
    git_auth(&local, &basic(&reader), &push, false);
    git_auth(&local, &basic(&writer), &push, true);
    issuer.publish("b", &next);
    issuer.requests.try_recv().unwrap();
    let rotating = jwt(&next, "b", json!({}));
    std::thread::scope(|scope| {
        let pause = issuer.body.lock().unwrap();
        scope.spawn(|| app.get(projects, &rotating, 200));
        issuer
            .requests
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        let response = app
            .http
            .get(format!("{}{projects}", app.git))
            .bearer_auth(&reader)
            .timeout(Duration::from_secs(2))
            .send();
        drop(pause);
        assert_eq!(response.unwrap().status(), 200);
    });
    app.get(projects, &reader, 401);
}

#[test]
fn signed_project_membership_never_crosses_organization_or_project() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let ca = dir.path().join("root.pem");
    let issuer = Issuer::start(&ca);
    let (_, key) = key_pair();
    issuer.publish("a", &key);
    let cfg = dir.path().join("azforge.toml");
    std::fs::write(&cfg, catalog::CONFIG).unwrap();
    let app = Server::with_args(
        &dir.path().join("store"),
        None,
        None,
        &[
            "--config",
            cfg.to_str().unwrap(),
            "--azure-issuer",
            "https://issuer.example.invalid",
            "--azure-jwks",
            &issuer.url,
            "--azure-ca-file",
            ca.to_str().unwrap(),
            "--azure-member",
            "appid:fern:fern/web:contribute",
            "--azure-member",
            "appid:garden:garden/web:contribute",
            "--azure-member",
            "appid:other:other:read",
        ],
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = |id: &str| {
        signed(
            &key,
            json!({"alg":"RS256","kid":"a"}),
            &json!({"iss":"https://issuer.example.invalid","exp":now+900,"aud":"499b84ac-1321-427f-aa17-267ca6975798","appid":id}),
        )
    };
    let writer = token("garden");
    let path = "/garden/web/_apis/git/repositories/guide";
    let meta = app.get(&format!("{path}?api-version=7.0"), &writer, 200);
    let sha = catalog::publish(
        dir.path(),
        meta["remoteUrl"].as_str().unwrap(),
        "main",
        &writer,
    );
    let tree =
        app.get(&format!("{path}/commits?api-version=7.0"), &writer, 200)["value"][0]["treeId"]
            .as_str()
            .unwrap()
            .to_owned();
    let blob = app.get(
        &format!("{path}/trees/{tree}?api-version=7.0"),
        &writer,
        200,
    )["treeEntries"][0]["objectId"]
        .as_str()
        .unwrap()
        .to_owned();
    for denied in [token("fern"), token("other")] {
        catalog::deny_git(&app, "/garden/web/_git/guide", &denied);
        for repo in ["guide", meta["id"].as_str().unwrap()] {
            for op in [
                "",
                "/refs",
                "/commits",
                "/items",
                &format!("/trees/{tree}"),
                &format!("/blobs/{blob}"),
            ] {
                app.get(
                    &format!("/garden/web/_apis/git/repositories/{repo}{op}?api-version=7.0"),
                    &denied,
                    403,
                );
            }
        }
        for op in [
            "_git/guide/info/refs?service=git-upload-pack",
            "_apis/git/repositories/guide?api-version=7.0",
        ] {
            assert_eq!(
                app.http
                    .get(format!("{}/DefaultCollection/web/{op}", app.git))
                    .header("host", "garden.visualstudio.com")
                    .bearer_auth(&denied)
                    .send()
                    .unwrap()
                    .status(),
                403
            );
        }
    }
    for op in [
        format!("commits?version={sha}&"),
        format!("blobs/{blob}?"),
        format!("trees/{tree}?"),
    ] {
        app.get(
            &format!("/fern/web/_apis/git/repositories/guide/{op}api-version=7.0"),
            &token("fern"),
            404,
        );
    }
}

#[test]
fn incomplete_or_nonlocal_azure_configuration_fails_closed() {
    for args in [
        vec!["--azure-issuer", "local"],
        vec!["--azure-member", "oid:reader:site:read"],
        vec![
            "--azure-issuer",
            "local",
            "--azure-jwks",
            "http://192.0.2.1/keys",
            "--azure-member",
            "appid:reader:site:read",
        ],
        vec![
            "--azure-issuer",
            "local",
            "--azure-jwks",
            "http://127.0.0.1/keys",
            "--azure-member",
            "sub:id:site:owner",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_azforge"))
            .args([
                "serve",
                "--shutdown-on-stdin-eof",
                "--port",
                "0",
                "--admin-port",
                "0",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
    }
}
