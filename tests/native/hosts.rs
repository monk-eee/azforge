use super::*;
use std::io::{Read, Write};

const SETTING: &str = "--allowed-host";

/// One request with exactly these header lines: the status and the body.
fn send(address: &str, path: &str, lines: &str) -> (u16, String) {
    let lines = format!("{lines}Authorization: Bearer azforge-writer\r\n");
    exchange(address, &format!("GET {path}"), &lines, b"")
}

fn exchange(address: &str, target: &str, lines: &str, body: &[u8]) -> (u16, String) {
    let address = address.strip_prefix("http://").unwrap();
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    write!(
        stream,
        "{target} HTTP/1.1\r\n{lines}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (
        head.split(' ').nth(1).unwrap().parse().unwrap(),
        body.to_owned(),
    )
}

const AZURE: &str = "/acme/site/_apis/git/repositories/docs?api-version=7.1";
const AZURE_GIT: &str = "/acme/site/_git/docs/info/refs?service=git-upload-pack";
const GITHUB: &str = "/repos/octo/docs/installation";
const GITHUB_GIT: &str = "/octo/docs.git/info/refs?service=git-upload-pack";

#[test]
fn unknown_hosts_and_origins_are_refused_in_the_clients_own_format() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    for host in [
        "127.0.0.1",
        "localhost:9",
        "[::1]:10070",
        "172.17.0.2:10070",
        "203.0.113.5",
        "[2001:db8::1]:10070",
        "azforge:10070",
        "host.docker.internal:10070",
        "host.containers.internal",
        "git.example.invalid",
        "dev.azure.com",
        "acme.visualstudio.com",
    ] {
        let line = format!("Host: {host}\r\n");
        assert_eq!(send(&app.git, AZURE, &line).0, 200, "{host}");
        assert_eq!(send(&app.git, AZURE_GIT, &line).0, 200, "{host}");
        // The writer is an Azure login, so GitHub gets as far as rejecting it.
        assert_eq!(send(&app.git, GITHUB, &line).0, 401, "{host}");
    }
    for host in [
        "fern.example",
        "fern.example:10070",
        "localhost.fern.example",
    ] {
        for lines in [
            format!("Host: {host}\r\n"),
            format!("Host: localhost\r\nOrigin: http://{host}\r\n"),
        ] {
            for path in [AZURE, GITHUB] {
                let (status, body) = send(&app.git, path, &lines);
                assert_eq!(status, 403, "{lines}{path}");
                let body: Value = serde_json::from_str(&body).unwrap();
                assert!(
                    body["message"].as_str().unwrap().contains(SETTING),
                    "{body}"
                );
                assert_eq!(body["typeKey"].is_string(), path == AZURE);
            }
            for path in [AZURE_GIT, GITHUB_GIT] {
                let (status, body) = send(&app.git, path, &lines);
                assert_eq!(status, 403, "{lines}{path}");
                assert!(!body.starts_with('{') && body.contains(SETTING), "{body}");
            }
        }
        // Container probes send whatever name they like.
        assert_eq!(
            send(&app.git, "/readyz", &format!("Host: {host}\r\n")).0,
            200
        );
    }
    for (lines, status) in [
        ("Host: localhost\r\nOrigin: http://localhost:3000\r\n", 200),
        ("Host: localhost\r\nOrigin: null\r\n", 403),
        ("Host: localhost\r\nOrigin: http://203.0.113.5\r\n", 403),
        ("Host: localhost\r\nOrigin: http://192.168.1.20\r\n", 403),
        ("Host: localhost\r\nOrigin: http://azforge\r\n", 403),
        ("Host: localhost\r\nOrigin: https://[::1]:8443\r\n", 200),
        // A page may call the very address it came from, and no other.
        (
            "Host: 192.168.1.20:81\r\nOrigin: http://192.168.1.20:81\r\n",
            200,
        ),
        (
            "Host: 192.168.1.20\r\nOrigin: http://192.168.1.20:80\r\n",
            200,
        ),
        (
            "Host: 192.168.1.20:81\r\nOrigin: http://192.168.1.20\r\n",
            403,
        ),
        (
            "Host: 192.168.1.20:81\r\nOrigin: https://192.168.1.20:81\r\n",
            403,
        ),
        ("Host: localhost:port\r\n", 400),
        ("Host: localhost:99999\r\n", 400),
        (
            "Host: localhost\r\nOrigin: http://localhost\r\nOrigin: http://fern.example\r\n",
            403,
        ),
        ("Host: localhost\r\nHost: localhost\r\n", 403),
        ("Host: localhost\r\nHost: fern.example\r\n", 403),
        ("Host: fern@localhost\r\n", 403),
        ("Host: local host\r\n", 400),
        ("Host: localhost/fern\r\n", 400),
        ("Host: \r\n", 400),
        ("", 400),
    ] {
        assert_eq!(send(&app.git, AZURE, lines).0, status, "{lines}");
    }
    // A full URL in the request line can't name a different host.
    let full = format!("http://fern.example{AZURE}");
    assert_eq!(send(&app.git, &full, "Host: localhost\r\n").0, 400);
}

#[test]
fn refused_requests_change_nothing() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    let grants = dir.path().join(".azforge-grants");
    let repo = dir.path().join("gh-docs");
    let before = (
        std::fs::read(&grants).unwrap(),
        git(&repo, "", &["for-each-ref"], true),
    );
    // Create a branch at an existing commit, so the pack is empty.
    let tip = git(&repo, "", &["rev-parse", "main"], true);
    let line = format!("{} {tip} refs/heads/cut\0report-status\n", "0".repeat(40));
    let mut push = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    let pack = b"PACK\0\0\0\x02\0\0\0\0";
    push.extend_from_slice(pack);
    push.extend_from_slice(
        ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, pack).as_ref(),
    );
    let login = format!("Authorization: Bearer {token}\r\n");
    let app_login = "Authorization: Bearer azforge-app\r\nContent-Type: application/json\r\n";
    let kind = "Content-Type: application/x-git-receive-pack-request\r\n";
    let push_to = "POST /octo/docs.git/git-receive-pack";
    let issue = "POST /app/installations/42/access_tokens";
    for refused in [
        "Host: fern.example\r\n",
        "Host: localhost\r\nOrigin: http://fern.example\r\n",
        "Host: localhost\r\nOrigin: null\r\n",
    ] {
        let lines = format!("{refused}{login}{kind}");
        assert_eq!(exchange(&app.git, push_to, &lines, &push).0, 403);
        let lines = format!("{refused}{app_login}");
        assert_eq!(exchange(&app.git, issue, &lines, b"{}").0, 403);
    }
    for wrong in [
        "",
        "Content-Type: text/plain\r\n",
        "Content-Type: application/x-git-upload-pack-request\r\n",
    ] {
        let lines = format!("Host: localhost\r\n{login}{wrong}");
        assert_eq!(exchange(&app.git, push_to, &lines, &push).0, 415, "{wrong}");
    }
    let after = (
        std::fs::read(&grants).unwrap(),
        git(&repo, "", &["for-each-ref"], true),
    );
    assert!(before == after);
    // The same push goes through when it is sent the way Git sends it.
    let lines = format!("Host: localhost\r\n{login}{kind}");
    let (status, body) = exchange(&app.git, push_to, &lines, &push);
    assert!(
        status == 200 && body.contains("ok refs/heads/cut"),
        "{body}"
    );
    assert_eq!(git(&repo, "", &["rev-parse", "cut"], true), tip);
}

#[test]
fn admin_refuses_other_origins() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let admin = format!("Authorization: Bearer {ADMIN_TOKEN}\r\n");
    for (lines, status) in [
        ("Host: localhost\r\n", 200),
        ("Host: [::1]:10071\r\n", 200),
        ("Host: localhost\r\nOrigin: http://127.0.0.1:10000\r\n", 200),
        ("Host: localhost\r\nOrigin: http://fern.example\r\n", 403),
        ("Host: localhost\r\nOrigin: http://azforge\r\n", 403),
        ("Host: localhost\r\nOrigin: null\r\n", 403),
        ("Host: azforge\r\n", 403),
        ("Host: localhost\r\nHost: localhost\r\n", 403),
        ("", 403),
    ] {
        for path in ["/healthz", "/explorer/repos"] {
            let with_token = format!("{lines}{admin}");
            let got = exchange(&app.admin, &format!("GET {path}"), &with_token, b"").0;
            assert_eq!(got, status, "{path} {lines}");
        }
        // Other websites are refused before the token is checked.
        let wrong = if status == 200 { 401 } else { 403 };
        assert_eq!(
            send(&app.admin, "/explorer/repos", lines).0,
            wrong,
            "{lines}"
        );
    }
}

#[test]
fn allowed_and_configured_hosts_work_with_git() {
    for from_environment in [false, true] {
        let dir = tempfile::tempdir_in(".").unwrap();
        let mut cmd = Server::command();
        if from_environment {
            cmd.env("AZFORGE_ALLOWED_HOST", "Git.Fern.Example,docs.fern.example");
        } else {
            cmd.args([SETTING, "Git.Fern.Example", SETTING, "docs.fern.example"]);
        }
        cmd.args(["--public-url", "https://public.fern.example:8443"])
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
        let url = format!("{}/acme/site/_git/docs", app.git);
        for (host, works) in [
            ("git.fern.example", true),
            ("docs.fern.example:10070", true),
            ("public.fern.example:8443", true),
            ("other.fern.example", false),
        ] {
            let header = format!("http.extraHeader=Host: {host}");
            let output = git(
                dir.path(),
                "azforge-reader",
                &["-c", &header, "ls-remote", &url],
                works,
            );
            let expected = if works { "refs/heads/main" } else { SETTING };
            assert!(output.contains(expected), "{host}: {output}");
        }
        // Only names given with the setting may also call from a web page.
        for (origin, status) in [("git.fern.example", 200), ("public.fern.example", 403)] {
            let lines = format!("Host: localhost\r\nOrigin: https://{origin}\r\n");
            assert_eq!(send(&app.git, AZURE, &lines).0, status, "{origin}");
        }
    }
    let result = Server::command()
        .args(["--port", "0", "--admin-port", "0"])
        .args([SETTING, "https://git.fern.example"])
        .output()
        .unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
}

#[test]
fn provider_names_work_without_allowed_host_as_in_v010() {
    const NAMES: [&str; 4] = [
        "github.com",
        "api.github.com",
        "dev.azure.com",
        "acme.visualstudio.com",
    ];
    for https in [false, true] {
        let dir = tempfile::tempdir_in(".").unwrap();
        // Over HTTPS the certificate has to name them, as before.
        let mut args = vec![];
        if https {
            args.push("--tls-generate");
            args.extend(NAMES.iter().flat_map(|name| ["--tls-host", name]));
        }
        let mut app = Server::with_args(dir.path(), None, None, &args);
        let (scheme, address) = app.git.split_once("://").unwrap();
        assert_eq!(scheme == "https", https);
        let address: std::net::SocketAddr = address.parse().unwrap();
        // Connect by name, so that Host and the TLS name are the real ones.
        let mut http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20));
        for name in NAMES {
            http = http.resolve(name, address);
        }
        if https {
            let pem = std::fs::read(dir.path().join("azforge-ca.pem")).unwrap();
            http = http.add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap());
        }
        app.http = http.build().unwrap();
        let token = app.token(json!({}));
        for (name, path, login) in [
            ("github.com", GITHUB_GIT, token.as_str()),
            ("api.github.com", "/repos/octo/docs/branches", &token),
            ("dev.azure.com", AZURE, "azforge-reader"),
            ("dev.azure.com", AZURE_GIT, "azforge-reader"),
            ("acme.visualstudio.com", AZURE, "azforge-reader"),
            ("acme.visualstudio.com", AZURE_GIT, "azforge-reader"),
        ] {
            let url = format!("{scheme}://{name}:{}{path}", address.port());
            let response = app.http.get(&url).bearer_auth(login).send().unwrap();
            assert_eq!(response.status(), 200, "{url}");
        }
    }
}

#[test]
fn https_accepts_the_names_on_a_supplied_certificate() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let pair = rcgen::generate_simple_self_signed(vec![
        "localhost".into(),
        "127.0.0.1".into(),
        "git.fern.example".into(),
    ])
    .unwrap();
    let (cert, key) = (root.join("chain.pem"), root.join("key.pem"));
    std::fs::write(&cert, pair.cert.pem()).unwrap();
    std::fs::write(&key, pair.signing_key.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let server = Server::with_args(
        &root.join("store"),
        None,
        None,
        &[
            "--tls-cert",
            cert.to_str().unwrap(),
            "--tls-key",
            key.to_str().unwrap(),
        ],
    );
    let address = server.git.strip_prefix("https://").unwrap();
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .add_root_certificate(reqwest::Certificate::from_pem(pair.cert.pem().as_bytes()).unwrap())
        .resolve("git.fern.example", address.parse().unwrap())
        .build()
        .unwrap();
    let port = address.rsplit(':').next().unwrap();
    let get = |name: &str, host: Option<&str>| {
        let mut request = http
            .get(format!("https://{name}:{port}{AZURE}"))
            .bearer_auth("azforge-reader");
        if let Some(host) = host {
            request = request.header("host", host);
        }
        request.send().unwrap().status().as_u16()
    };
    assert_eq!(get("git.fern.example", None), 200);
    assert_eq!(get("127.0.0.1", None), 200);
    // An allowed name that isn't the one TLS was opened for, and an unknown one.
    assert_eq!(get("git.fern.example", Some("localhost")), 421);
    assert_eq!(get("git.fern.example", Some("other.fern.example")), 403);
}
