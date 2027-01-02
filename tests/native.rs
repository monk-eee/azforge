#![allow(
    clippy::unwrap_used,
    reason = "A failed fixture prerequisite must fail the test"
)]

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

#[path = "native/bare.rs"]
mod bare;
#[path = "native/catalog.rs"]
mod catalog;
#[path = "native/client_reads.rs"]
mod client_reads;
#[path = "native/hosts.rs"]
mod hosts;
#[path = "native/identity.rs"]
mod identity;
#[path = "native/import.rs"]
mod import;
#[path = "native/log.rs"]
mod log;
#[path = "native/logins.rs"]
mod logins;
#[path = "native/private.rs"]
mod private;
#[path = "native/providers.rs"]
mod providers;
#[path = "native/regressions.rs"]
mod regressions;
#[path = "native/startup.rs"]
mod startup;
#[path = "native/tls.rs"]
mod tls;
#[cfg(windows)]
#[path = "native/version_resource.rs"]
mod version_resource;

struct Server {
    child: Child,
    git: String,
    admin: String,
    http: Client,
}

/// The synthetic admin token that `Server::command` gives Azforge.
const ADMIN_TOKEN: &str = "azadm_fixture_0123456789abcdef0123456789abcdef";

impl Drop for Server {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let status = self.child.wait().unwrap();
        if !std::thread::panicking() {
            assert!(status.success())
        }
    }
}

impl Server {
    fn command() -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_azforge"));
        cmd.arg("serve")
            .env_remove("AZUNIVERSE_ADMIN_URL")
            .env_remove("AZUNIVERSE_ADMIN_TOKEN")
            .env_remove("AZUNIVERSE_ADMIN_TOKEN_FILE");
        for (name, _) in std::env::vars_os() {
            if name
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("AZFORGE_")
            {
                cmd.env_remove(name);
            }
        }
        cmd.env("AZFORGE_ADMIN_TOKEN", ADMIN_TOKEN);
        cmd
    }
    fn start(dir: &Path, host: Option<&str>) -> Self {
        Self::configured(dir, host, None)
    }
    fn configured(dir: &Path, host: Option<&str>, app_key: Option<&Path>) -> Self {
        Self::with_args(dir, host, app_key, &[])
    }
    fn with_args(dir: &Path, host: Option<&str>, app_key: Option<&Path>, extra: &[&str]) -> Self {
        let mut cmd = Self::command();
        if let Some(path) = app_key {
            cmd.arg("--github-app-public-key")
                .arg(path)
                .args(["--github-app-issuer", "12345"]);
        }
        cmd.args(extra);
        if let Some(host) = host {
            cmd.env("AZUNIVERSE_ADMIN_URL", host);
        }
        cmd.args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
            "--data-dir",
        ])
        .arg(dir);
        Self::launch(cmd)
    }
    fn launch(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let line = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let config: Value = serde_json::from_str(&line).unwrap();
        let server = Self {
            child,
            git: config["git"].as_str().unwrap().into(),
            admin: config["admin"].as_str().unwrap().into(),
            http: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap(),
        };
        assert_eq!(server.admin("/healthz")["status"], "ok");
        server
    }
    /// A request to the admin API with the fixture's admin token.
    fn admin_get(&self, path: &str) -> reqwest::blocking::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.admin))
            .bearer_auth(ADMIN_TOKEN)
    }
    fn admin(&self, path: &str) -> Value {
        self.admin_get(path)
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .unwrap()
    }
    fn explorer_permissions(&self) -> Value {
        let mut permissions = json!({});
        let data = self.admin("/explorer/repos");
        for repo in data["repos"].as_array().unwrap() {
            permissions[repo["id"].as_str().unwrap()] = repo["permissions"].clone();
        }
        permissions
    }
    fn issue(&self, body: Value) -> reqwest::blocking::Response {
        self.issue_as("azforge-app", body)
    }
    fn issue_as(&self, app: &str, body: Value) -> reqwest::blocking::Response {
        self.http
            .post(format!("{}/app/installations/42/access_tokens", self.git))
            .bearer_auth(app)
            .json(&body)
            .send()
            .unwrap()
    }
    fn token(&self, body: Value) -> String {
        let res = self.issue(body);
        assert_eq!(res.status(), 201);
        let grant: Value = res.json().unwrap();
        assert!(grant["expires_at"].is_string());
        grant["token"].as_str().unwrap().into()
    }
    fn get(&self, path: &str, token: &str, status: u16) -> Value {
        let res = self
            .http
            .get(format!("{}{path}", self.git))
            .bearer_auth(token)
            .send()
            .unwrap();
        assert_eq!(res.status(), status, "{path}");
        if status == 200 {
            res.json().unwrap()
        } else {
            Value::Null
        }
    }
}

// Test-only OpenSSL pipes: no signing material in files, arguments or logs.
fn openssl(args: &[&str], input: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut process = Command::new("openssl")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    process.stdin.take().unwrap().write_all(input).unwrap();
    let out = process.wait_with_output().unwrap();
    assert!(out.status.success(), "synthetic OpenSSL fixture failed");
    out.stdout
}

fn key_pair() -> (Vec<u8>, ring::signature::RsaKeyPair) {
    let ephemeral = openssl(
        &[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ],
        &[],
    );
    let public = openssl(&["pkey", "-pubout"], &ephemeral);
    let der = openssl(
        &["pkcs8", "-topk8", "-nocrypt", "-outform", "DER"],
        &ephemeral,
    );
    (
        public,
        ring::signature::RsaKeyPair::from_pkcs8(&der).unwrap(),
    )
}

fn signed_app(key: &ring::signature::RsaKeyPair, alg: &str, claims: &Value) -> String {
    signed(key, json!({"typ":"JWT","alg":alg}), claims)
}
fn signed(key: &ring::signature::RsaKeyPair, header: Value, claims: &Value) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ring::{rand::SystemRandom, signature::RSA_PKCS1_SHA256};
    let header = URL_SAFE_NO_PAD.encode(header.to_string());
    let body = URL_SAFE_NO_PAD.encode(claims.to_string());
    let message = format!("{header}.{body}");
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        message.as_bytes(),
        &mut sig,
    )
    .unwrap();
    format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig))
}

#[test]
fn signed_app_lookup_issue_read_and_fail_closed() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let path = dir.path().join("synthetic-public.pem");
    let (public, key) = key_pair();
    std::fs::write(&path, public).unwrap();
    let app = Server::configured(dir.path(), None, Some(&path));
    assert_eq!(
        app.explorer_permissions(),
        json!({"gh-docs":[],"gh-other":[],"az-site":["Read","Contribute"],"az-private":["No access"]})
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({"iss":"12345","iat":now-60,"exp":now+600});
    let jwt = signed_app(&key, "RS256", &claims);
    let lookup = "/repos/octo/docs/installation";
    assert_eq!(app.get(lookup, &jwt, 200)["id"], 42);
    for prefix in ["users", "orgs"] {
        let path = format!("/{prefix}/octo/installation");
        assert_eq!(app.get(&path, &jwt, 200)["id"], 42);
        app.get(&path, "azforge-app", 401);
    }
    let numeric = signed_app(&key, "RS256", &json!({"iss":12345,"iat":now,"exp":now+300}));
    assert_eq!(app.get(lookup, &numeric, 200)["id"], 42);
    let grant = app.issue_as(
        &jwt,
        json!({"repository_ids":["101"],"permissions":{"contents":"read"}}),
    );
    assert_eq!(grant.status(), 201);
    let grant: Value = grant.json().unwrap();
    let token = grant["token"].as_str().unwrap();
    let file = "/repos/octo/docs/contents/README.md?ref=main";
    assert_eq!(
        app.get(file, token, 200)["content"],
        STANDARD.encode("# Azforge\n")
    );
    app.get(file, &jwt, 401);
    app.get("/repos/octo/other", token, 404);
    app.get(
        "/octo/docs.git/info/refs?service=git-receive-pack",
        token,
        403,
    );
    let (_, wrong) = key_pair();
    let mut invalid = vec![
        "azforge-app".to_owned(),
        token.to_owned(),
        "malformed".to_owned(),
        signed_app(&wrong, "RS256", &claims),
        signed_app(&key, "HS256", &claims),
    ];
    for claims in [
        json!({"iss":"not-12345","iat":now,"exp":now+100}),
        json!({"iss":"12345","iat":now-30,"exp":now}),
        json!({"iss":"12345","iat":now+100,"exp":now+200}),
        json!({"iss":"12345","iat":now,"exp":now+900}),
        json!({"iss":"12345","iat":now-900,"exp":now+100}),
        json!({"iss":"12345","iat":now,"exp":now+200,"nbf":now+100}),
        json!({"iss":"12345","exp":now+100}),
        json!({"iss":"12345","iat":now}),
        json!({"iat":now,"exp":now+100}),
    ] {
        invalid.push(signed_app(&key, "RS256", &claims))
    }
    for bad in invalid {
        app.get(lookup, &bad, 401);
        assert_eq!(app.issue_as(&bad, json!({})).status(), 401);
    }
    assert_eq!(
        app.http
            .get(format!("{}{lookup}", app.git))
            .basic_auth("app", Some(&jwt))
            .send()
            .unwrap()
            .status(),
        401
    );
}

#[test]
fn invalid_or_partial_app_configuration_rejected_before_serving() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let path = dir.path().join("invalid.pem");
    std::fs::write(&path, b"not an RSA public key").unwrap();
    for flags in [
        vec!["--github-app-public-key", path.to_str().unwrap()],
        vec!["--github-app-issuer", "12345"],
        vec![
            "--github-app-issuer",
            "12345",
            "--github-app-public-key",
            path.to_str().unwrap(),
        ],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_azforge"))
            .env_remove("AZUNIVERSE_ADMIN_URL")
            .args([
                "serve",
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ])
            .args(flags)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
    }
}

fn git_login(token: &str) -> String {
    format!(
        "Basic {}",
        STANDARD.encode(format!("x-access-token:{token}"))
    )
}
fn git(dir: &Path, token: &str, args: &[&str], success: bool) -> String {
    git_auth(dir, &git_login(token), args, success)
}
fn git_command(dir: &Path, authorization: &str) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "http.extraHeader")
        .env(
            "GIT_CONFIG_VALUE_0",
            format!("Authorization: {authorization}"),
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("NO_PROXY", "127.0.0.1")
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.autocrlf=false",
        ]);
    command
}
fn git_auth(dir: &Path, authorization: &str, args: &[&str], success: bool) -> String {
    let result = git_command(dir, authorization).args(args).output().unwrap();
    assert_eq!(
        result.status.success(),
        success,
        "{args:?} {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(if success {
        result.stdout
    } else {
        result.stderr
    })
    .unwrap()
    .trim_end()
    .into()
}

#[test]
fn push_fetch_clone_rest_and_restart() {
    for github in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = root.join("data");
        let app = Server::start(&store, None);
        let (route, writer, reader, id) = if github {
            (
                "/octo/docs.git",
                app.token(json!({"repository_ids":["101"],"permissions":{"contents":"write"}})),
                app.token(json!({"repositories":["docs"],"permissions":{"contents":"read"}})),
                "gh-docs",
            )
        } else {
            (
                "/acme/site/_git/docs",
                "azforge-writer".to_owned(),
                "azforge-reader".to_owned(),
                "az-site",
            )
        };
        let url = format!("{}{route}", app.git);
        git(root, &reader, &["clone", &url, "reader"], true);
        git(root, &writer, &["clone", &url, "writer"], true);
        let work = root.join("writer");
        assert_eq!(
            std::fs::read(work.join("README.md")).unwrap(),
            b"# Azforge\n"
        );
        assert_eq!(
            git(&work, &reader, &["rev-parse", "origin/preview"], true),
            "9845e2e061c0cf571858384c03b6b1f8ff8f403e"
        );
        let content = "new documentation\n";
        std::fs::write(work.join("README.md"), content).unwrap();
        git(&work, &writer, &["commit", "-am", "Publish"], true);
        let sha = git(&work, &writer, &["rev-parse", "HEAD"], true);
        git(&work, &reader, &["push", "origin", "main"], false);
        git(&work, &writer, &["push", "origin", "main"], true);
        git(&root.join("reader"), &reader, &["fetch", "origin"], true);
        assert_eq!(
            git(
                &root.join("reader"),
                &reader,
                &["rev-parse", "origin/main"],
                true
            ),
            sha
        );
        if github {
            assert_eq!(
                app.get("/repos/octo/docs/commits/main", &reader, 200)["sha"],
                sha
            );
            assert_eq!(
                app.get("/repos/octo/docs/contents/README.md?ref=main", &reader, 200)["content"],
                STANDARD.encode(content)
            );
        } else {
            let base = "/acme/site/_apis/git/repositories/docs";
            assert_eq!(
                app.get(&format!("{base}/commits?api-version=7.0"), &reader, 200)["value"][0]["commitId"],
                sha
            );
            assert_eq!(
                app.get(
                    &format!("{base}/items?api-version=7.0&path=/README.md&includeContent=true"),
                    &reader,
                    200
                )["content"],
                content
            );
        }

        let base = format!("/explorer/repos/{id}");
        assert_eq!(
            app.admin(&format!("{base}/refs"))["branches"][0]["sha"],
            sha
        );
        assert_eq!(
            app.admin(&format!("{base}/commits?sha={sha}"))["commits"][0]["subject"],
            "Publish"
        );
        assert_eq!(
            app.admin(&format!("{base}/file?sha={sha}&path=README.md"))["text"],
            content
        );
        assert_eq!(
            app.admin(&format!("{base}/tree?sha={sha}&path=docs"))["entries"][0]["name"],
            "index.md"
        );
        assert!(
            app.admin(&format!("{base}/diff?sha={sha}"))["diff"]
                .as_str()
                .unwrap()
                .contains("+new documentation")
        );
        drop(app);
        let restarted = Server::start(&store, None);
        let token = if github {
            restarted.token(json!({"repository_ids":[101]}))
        } else {
            reader
        };
        git(
            root,
            &token,
            &["clone", &format!("{}{route}", restarted.git), "fresh"],
            true,
        );
        assert_eq!(
            git(&root.join("fresh"), &token, &["rev-parse", "HEAD"], true),
            sha
        );
        assert_eq!(
            std::fs::read(root.join("fresh/README.md")).unwrap(),
            content.as_bytes()
        );
    }
}

#[test]
fn distinct_grants_rechecked_on_every_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    let probe = app.http.get(format!("{}/readyz", app.git)).send().unwrap();
    assert_eq!(probe.status(), 200);
    assert!(probe.bytes().unwrap().is_empty());
    for path in [
        "/health",
        "/explorer/repos",
        "/repos/octo/docs/installation",
    ] {
        let denied = app.http.get(format!("{}{path}", app.git)).send().unwrap();
        assert_eq!(denied.status(), 401);
    }
    let lookup = "/repos/octo/docs/installation";
    assert_eq!(app.get(lookup, "azforge-app", 200)["id"], 42);
    app.get(lookup, "azforge-writer", 401);
    for request in [
        json!({"repositories":[]}),
        json!({"repository_ids":null}),
        json!({"repositories":["docs"],"repository_ids":[101]}),
        json!({"permissions":{"contents":"admin"}}),
        json!({"permissions":{"unknown":"read"}}),
        json!({"permissions":null}),
        json!({"repository_ids":["docs"]}),
    ] {
        assert_eq!(app.issue(request).status(), 422);
    }
    for body in [
        json!({"repositories":["101"]}),
        json!({"repository_ids":[101,201]}),
    ] {
        assert_eq!(app.issue(body).status(), 403)
    }
    let read = app.token(json!({"repository_ids":[101],"permissions":{"contents":"read"}}));
    app.get("/repos/octo/other", &read, 404);
    app.get(
        "/octo/other.git/info/refs?service=git-upload-pack",
        &read,
        403,
    );
    let denied = app
        .http
        .get(format!(
            "{}/octo/docs.git/info/refs?service=git-receive-pack",
            app.git
        ))
        .bearer_auth(&read)
        .send()
        .unwrap();
    assert_eq!(denied.status(), 403);
    assert_eq!(
        denied.text().unwrap().trim(),
        "Write access to repository not granted."
    );
    let rpc = format!("{}/octo/docs.git/git-receive-pack", app.git);
    assert_eq!(
        app.http
            .post(&rpc)
            .bearer_auth(&read)
            .send()
            .unwrap()
            .status(),
        403
    );
    let write = app.token(json!({"repositories":["docs"],"permissions":{"contents":"write"}}));
    assert_eq!(
        app.http
            .delete(format!("{}/installation/token", app.git))
            .bearer_auth(&write)
            .send()
            .unwrap()
            .status(),
        204
    );
    app.get("/repos/octo/docs", &write, 401);
    assert_eq!(
        app.http
            .post(&rpc)
            .bearer_auth(&write)
            .send()
            .unwrap()
            .status(),
        401
    );
    app.get("/repos/octo/docs", &read, 200);
    app.get("/repos/octo/docs", "azforge-reader", 401);
    app.get("/acme/_apis/projects?api-version=7.0", &read, 401);
    for org in ["acme", "defaultcollection"] {
        let projects = app.get(
            &format!("/{org}/_apis/projects?api-version=7.0"),
            "azforge-reader",
            200,
        );
        assert_eq!(projects["value"][0]["name"], "site");
        assert!(projects["value"][0]["id"].is_string());
        assert_eq!(projects["value"].as_array().unwrap().len(), 1);
    }
    let discovery = app.get(
        "/acme/site/_apis/git/repositories?api-version=7.0",
        "azforge-reader",
        200,
    );
    assert_eq!(
        discovery["value"][0]["remoteUrl"],
        format!("{}/acme/site/_git/docs", app.git)
    );
    app.get(
        "/acme/private/_apis/git/repositories?api-version=7.0",
        "azforge-writer",
        403,
    );
    app.get(
        "/acme/private/_git/docs/info/refs?service=git-upload-pack",
        "azforge-writer",
        403,
    );
    app.get(
        "/acme/site/_git/docs/info/refs?service=git-receive-pack",
        "azforge-reader",
        403,
    );
    let repos = app.admin("/explorer/repos");
    assert_eq!(repos["repos"][0]["id"], "gh-docs");
    assert_eq!(
        app.explorer_permissions(),
        json!({
            "gh-docs":["Contents: read","Contents: write"],
            "gh-other":["Contents: read","Contents: write"],
            "az-site":["Read","Contribute"],"az-private":["No access"]
        })
    );
    let url = "/explorer/repos/gh-docs/file?sha=main&path=README.md";
    assert_eq!(app.admin_get(url).send().unwrap().status(), 400);
}

/// Each request's headers and body, as a host admin API received them.
type Received = std::sync::mpsc::Receiver<(String, Vec<u8>)>;

/// A host admin API that answers `requests` requests with `status` and passes
/// on each request's headers and body.
fn registry(
    status: &'static str,
    requests: usize,
) -> (String, Received, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        for stream in listener.incoming().take(requests) {
            let mut stream = stream.unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = BufReader::new(&stream);
            let mut headers = String::new();
            let mut len = 0;
            loop {
                let mut line = String::new();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    len = n.trim().parse().unwrap()
                }
                headers.push_str(&line);
            }
            assert!(headers.to_ascii_lowercase().contains("x-azuniverse-ui: 1"));
            assert!(len < 4096);
            let mut bytes = vec![0; len];
            request.read_exact(&mut bytes).unwrap();
            stream
                .write_all(
                    format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
                        .as_bytes(),
                )
                .unwrap();
            if tx.send((headers, bytes)).is_err() {
                break;
            }
        }
    });
    (host, rx, thread)
}

#[test]
fn discovery_reannounces_after_registry_loss_and_deregisters() {
    let (host, rx, thread) = registry("200 OK", 3);
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), Some(&host));
    for _ in 0..2 {
        let (headers, bytes) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(headers.starts_with("POST /discovery/register HTTP"));
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        let info: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            info,
            json!({"name":"azforge","admin_url":app.admin,"endpoints":[{"name":"git","url":app.git,"port":reqwest::Url::parse(&app.git).unwrap().port()}]})
        );
    }
    drop(app);
    assert!(
        rx.recv_timeout(Duration::from_secs(5))
            .unwrap()
            .0
            .starts_with("DELETE /discovery/register/azforge HTTP")
    );
    thread.join().unwrap();
}

#[test]
fn discovery_sends_the_host_token_and_says_once_when_refused() {
    let secret = "azadm_fedcba9876543210fedcba9876543210";
    let dir = tempfile::tempdir().unwrap();
    // `azuniverse up` passes the host's token file when it has one.
    let file = dir.path().join("host-admin-token");
    std::fs::write(&file, format!("{secret}\n")).unwrap();
    let (host, rx, thread) = registry("200 OK", 2);
    let mut cmd = Server::command();
    cmd.env("AZUNIVERSE_ADMIN_URL", &host)
        .env("AZUNIVERSE_ADMIN_TOKEN_FILE", &file)
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
        ])
        .arg("--data-dir")
        .arg(dir.path().join("store"));
    let app = Server::launch(cmd);
    let bearer = format!("authorization: bearer {secret}\r\n");
    let (headers, body) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(headers.starts_with("POST /discovery/register HTTP"));
    assert!(headers.to_ascii_lowercase().contains(&bearer), "{headers}");
    // The host calls Azforge's admin API with Azforge's own token.
    let info: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["admin_token"], ADMIN_TOKEN);
    drop(app);
    let (headers, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(headers.starts_with("DELETE /discovery/register/azforge HTTP"));
    assert!(headers.to_ascii_lowercase().contains(&bearer), "{headers}");
    thread.join().unwrap();

    // Without the token a 0.4.0 host refuses; say so once, not on every retry.
    let (host, rx, thread) = registry("401 Unauthorized", 3);
    let mut cmd = Server::command();
    cmd.env("AZUNIVERSE_ADMIN_URL", &host)
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
        ])
        .arg("--data-dir")
        .arg(dir.path().join("store"))
        .stderr(Stdio::piped());
    let mut app = Server::launch(cmd);
    let stderr = app.child.stderr.take().unwrap();
    for _ in 0..2 {
        let (headers, _) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(headers.starts_with("POST /discovery/register HTTP"));
    }
    drop(app);
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    thread.join().unwrap();
    let lines: Vec<String> = BufReader::new(stderr)
        .lines()
        .map(Result::unwrap)
        .filter(|line| line.contains("Azuniverse refused"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("401"), "{lines:?}");
    assert!(
        lines[0].contains("AZUNIVERSE_ADMIN_TOKEN_FILE"),
        "{lines:?}"
    );
}
