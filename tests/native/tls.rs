use super::*;
use std::fs;

#[test]
fn half_closed_tls_git_request_still_receives_the_full_advertisement() {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    use std::io::{Read, Write};
    let root = tempfile::tempdir_in(".").unwrap();
    let app = Server::with_args(
        root.path(),
        None,
        None,
        &["--tls-generate", "--tls-self-signed"],
    );
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(root.path().join("azforge-leaf.pem")).unwrap())
        .unwrap();
    #[allow(deprecated, reason = "Match the server's ring-only provider")]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let config = std::sync::Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let fetch = |half_close| {
        let tcp = std::net::TcpStream::connect(app.git.strip_prefix("https://").unwrap()).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let conn =
            rustls::ClientConnection::new(config.clone(), "127.0.0.1".try_into().unwrap()).unwrap();
        let mut stream = rustls::StreamOwned::new(conn, tcp);
        stream.write_all(b"GET /acme/site/_git/docs/info/refs?service=git-upload-pack HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Bearer azforge-reader\r\n\r\n").unwrap();
        if half_close {
            stream.conn.send_close_notify();
            stream.flush().unwrap();
            stream.sock.shutdown(std::net::Shutdown::Write).unwrap();
        }
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.0 200"));
        assert!(body.contains("refs/heads/main") && body.ends_with("0000"));
        body.to_owned()
    };
    assert_eq!(fetch(true), fetch(false));
}

#[test]
fn single_public_origin_keeps_both_explorer_clone_urls_local() {
    for flag in ["--github-public-url", "--azure-public-url"] {
        let root = tempfile::tempdir_in(".").unwrap();
        let config = root.path().join("repos.toml");
        fs::write(
            &config,
            r#"
[[github]]
owner = "fern"
installation = 42
repositories = [{name = "guide"}]
[[azure]]
organization = "garden"
project = "web"
repositories = [{name = "guide"}]
"#,
        )
        .unwrap();
        let mut app = Server::with_args(
            root.path(),
            None,
            None,
            &[
                "--config",
                config.to_str().unwrap(),
                "--tls-generate",
                "--tls-self-signed",
                flag,
                "https://public.example.invalid",
            ],
        );
        let pem = fs::read(root.path().join("azforge-leaf.pem")).unwrap();
        app.http = Client::builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
            .build()
            .unwrap();
        let token = app.token(json!({}));
        let repos = app.admin("/explorer/repos");
        let entries = repos["repos"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        for entry in entries {
            let github = entry["provider"] == "github";
            let auth = if github {
                token.as_str()
            } else {
                "azforge-reader"
            };
            let url = entry["cloneUrl"].as_str().unwrap();
            assert!(url.starts_with(&app.git));
            let request = || {
                app.http
                    .get(format!("{url}/info/refs?service=git-upload-pack"))
                    .bearer_auth(auth)
            };
            assert_eq!(request().send().unwrap().status(), 200, "{flag} {url}");
            if github != (flag == "--github-public-url") {
                let wrong = request()
                    .header("host", "public.example.invalid")
                    .send()
                    .unwrap();
                assert_eq!(wrong.status(), 421);
            }
        }
    }
}

#[test]
fn https_for_multiple_hosts_with_plain_loopback_admin() {
    let tmp = tempfile::tempdir_in(".").unwrap();
    let root = tmp.path();
    let cert = root.join("trust.pem");
    let mut server = Server::with_args(
        &root.join("store"),
        None,
        None,
        &[
            "--tls-generate",
            "--tls-host",
            "git.example.invalid",
            "--tls-host",
            "api.example.invalid",
            "--tls-export",
            cert.to_str().unwrap(),
        ],
    );
    assert!(server.git.starts_with("https://127.0.0.1:"));
    assert!(server.admin.starts_with("http://127.0.0.1:"));
    let pem = fs::read_to_string(&cert).unwrap();
    assert!(!pem.contains("PRIVATE KEY"));
    let addr = server
        .git
        .strip_prefix("https://")
        .unwrap()
        .parse()
        .unwrap();
    server.http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
        .resolve("git.example.invalid", addr)
        .resolve("api.example.invalid", addr)
        .resolve("absent.example.invalid", addr)
        .build()
        .unwrap();
    for host in [
        "git.example.invalid",
        "api.example.invalid",
        "absent.example.invalid",
    ] {
        let url = server.git.replace("127.0.0.1", host);
        let response = server.http.get(format!("{url}/readyz")).send();
        if host == "absent.example.invalid" {
            assert!(response.is_err());
        } else {
            assert_eq!(response.unwrap().status(), 200);
        }
    }
    let token = server.token(json!({}));
    for (host, path, credential) in [
        (
            "api.github.com",
            "/acme/site/_apis/git/repositories/docs?api-version=7.0",
            "azforge-reader",
        ),
        (
            "GITHUB.com.:443",
            "/acme/site/_git/docs/info/refs?service=git-upload-pack",
            "azforge-reader",
        ),
        ("dev.azure.com", "/repos/octo/docs", &token),
        (
            "acme.visualstudio.com",
            "/octo/docs.git/info/refs?service=git-upload-pack",
            &token,
        ),
    ] {
        let response = server
            .http
            .get(format!("{}{path}", server.git))
            .header("host", host)
            .bearer_auth(credential)
            .send()
            .unwrap();
        assert_eq!(response.status(), 421, "{host} {path}");
    }
    let mismatched = server
        .http
        .get(format!(
            "{}/repos/octo/docs",
            server.git.replace("127.0.0.1", "api.example.invalid")
        ))
        .header("host", "git.example.invalid")
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert_eq!(mismatched.status(), 421);
    let branches = server
        .http
        .get(format!(
            "{}/repos/octo/docs/branches?per_page=1",
            server.git
        ))
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert!(
        branches.headers()["link"]
            .to_str()
            .unwrap()
            .starts_with(&format!("<{}/repos/octo/docs/branches?", server.git))
    );
    let url = format!("{}/octo/docs.git", server.git);
    assert_eq!(
        server.get("/repos/octo/docs", &token, 200)["clone_url"],
        url
    );
    assert_eq!(
        server.get(
            "/acme/site/_apis/git/repositories/docs?api-version=7.0",
            "azforge-reader",
            200
        )["remoteUrl"],
        format!("{}/acme/site/_git/docs", server.git)
    );
}

#[test]
fn https_direct_trust_survives_restart_and_refuses_different_names() {
    let tmp = tempfile::tempdir_in(".").unwrap();
    let root = tmp.path();
    let flags = [
        "--tls-generate",
        "--tls-self-signed",
        "--tls-host",
        "git.example.invalid",
    ];
    let cert = root.join("azforge-leaf.pem");
    let first = Server::with_args(root, None, None, &flags);
    let trust = fs::read(&cert).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(root.join("local-leaf.pem"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    drop(first);
    let mut second = Server::with_args(root, None, None, &flags);
    assert_eq!(fs::read(&cert).unwrap(), trust);
    let url = format!("{}/readyz", second.git);
    #[cfg(windows)]
    {
        // Schannel checks revocation by default. Avoid PATH's Git-for-Windows curl.
        let curl = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32/curl.exe");
        assert!(
            String::from_utf8_lossy(&Command::new(&curl).arg("-V").output().unwrap().stdout)
                .contains("Schannel")
        );
        assert!(
            Command::new(curl)
                .args([
                    "-q",
                    "--noproxy",
                    "*",
                    "--max-time",
                    "10",
                    "-fsS",
                    "--cacert"
                ])
                .arg(&cert)
                .arg(&url)
                .status()
                .unwrap()
                .success()
        );
    }
    second.http = Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_pem(&trust).unwrap())
        .build()
        .unwrap();
    assert_eq!(second.http.get(url).send().unwrap().status(), 200);
    let token = second.token(json!({}));
    let ca = format!("http.sslCAInfo={}", cert.display());
    let clone = format!("{}/octo/docs.git", second.git);
    git(root, &token, &["-c", &ca, "clone", &clone, "copy"], true);
    assert!(root.join("copy/.git/HEAD").is_file());
    drop(second);
    let result = Server::command()
        .args(flags)
        .args([
            "--tls-host",
            "extra.example.invalid",
            "--shutdown-on-stdin-eof",
            "--data-dir",
        ])
        .arg(root)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}

#[test]
fn https_accepts_a_pem_pair_and_keeps_override() {
    use std::io::Write;
    let tmp = tempfile::tempdir_in(".").unwrap();
    let root = tmp.path();
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let cert = root.join("server.pem");
    fs::write(&cert, identity.cert.pem()).unwrap();
    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    let key = source.join("server.key");
    let mut opts = fs::File::options();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&key)
        .unwrap()
        .write_all(identity.signing_key.serialize_pem().as_bytes())
        .unwrap();
    let store = root.join("store");
    let denied = Server::command()
        .args(["--shutdown-on-stdin-eof", "--tls-cert"])
        .arg(&cert)
        .arg("--tls-key")
        .arg(&key)
        .args(["--import", "github:fern/guide", "--folder"])
        .arg(&source)
        .arg("--data-dir")
        .arg(&store)
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
    assert!(!store.exists());
    let mut app = Server::with_args(
        &store,
        None,
        None,
        &[
            "--tls-cert",
            cert.to_str().unwrap(),
            "--tls-key",
            key.to_str().unwrap(),
            "--public-url",
            "https://git.example.invalid",
        ],
    );
    app.http = Client::builder()
        .no_proxy()
        .add_root_certificate(reqwest::Certificate::from_der(identity.cert.der()).unwrap())
        .build()
        .unwrap();
    let token = app.token(json!({}));
    assert_eq!(
        app.get("/repos/octo/docs", &token, 200)["clone_url"],
        "https://git.example.invalid/octo/docs.git"
    );
}

// A client that knows only this trust file, plus the names it should reach.
fn trusting(server: &mut Server, trust: &[u8], hosts: &[&str]) {
    let addr = server
        .git
        .strip_prefix("https://")
        .unwrap()
        .parse()
        .unwrap();
    let mut client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .add_root_certificate(reqwest::Certificate::from_pem(trust).unwrap());
    for host in hosts {
        client = client.resolve(host, addr);
    }
    server.http = client.build().unwrap();
}

fn refused(flags: &[&str], store: &Path) -> String {
    let result = Server::command()
        .args(["--port", "0", "--admin-port", "0"])
        .args(flags)
        .args(["--shutdown-on-stdin-eof", "--data-dir"])
        .arg(store)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    String::from_utf8(result.stderr).unwrap()
}

#[test]
fn a_new_certificate_keeps_repositories_and_tokens_and_survives_a_crash() {
    for (mode, bundle) in [
        (Some("--tls-self-signed"), "local-leaf.pem"),
        (None, "local-ca.pem"),
    ] {
        let tmp = tempfile::tempdir_in(".").unwrap();
        let root = tmp.path();
        let store = root.join("store");
        let bundle = store.join(bundle);
        let pending = store.join(".azforge-tls");
        let trust = root.join("trust.pem");
        let mut flags = vec![
            "--tls-generate",
            "--tls-export",
            trust.to_str().unwrap(),
            "--tls-host",
            "one.example.invalid",
        ];
        flags.extend(mode);

        let mut server = Server::with_args(&store, None, None, &flags);
        let old_trust = fs::read(&trust).unwrap();
        trusting(&mut server, &old_trust, &[]);
        let token = server.token(json!({}));
        let ca = format!("http.sslCAInfo={}", trust.display());
        let mut tls = vec!["-c", ca.as_str()];
        if cfg!(windows) {
            // Schannel refuses the local CA because it can't check revocation.
            tls.extend(["-c", "http.sslBackend=openssl"]);
        }
        let url = format!("{}/octo/docs.git", server.git);
        git(
            root,
            &token,
            &[&tls[..], &["clone", &url, "copy"]].concat(),
            true,
        );
        let copy = root.join("copy");
        git(
            &copy,
            &token,
            &["commit", "--allow-empty", "-m", "kept"],
            true,
        );
        git(
            &copy,
            &token,
            &[&tls[..], &["push", "origin", "HEAD:main"]].concat(),
            true,
        );
        let pushed = git(&copy, &token, &["rev-parse", "HEAD"], true);
        drop(server);
        let old_bundle = fs::read(&bundle).unwrap();

        flags.extend(["--tls-host", "two.example.invalid"]);
        if mode.is_some() {
            let error = refused(&flags, &store);
            assert!(error.contains("two.example.invalid"), "{error}");
            assert!(error.contains("--tls-replace"), "{error}");
            assert_eq!(fs::read(&bundle).unwrap(), old_bundle);
            assert_eq!(fs::read(&trust).unwrap(), old_trust);
        }

        let check = |mut server: Server, trust: &[u8]| {
            trusting(&mut server, &old_trust, &[]);
            let ready = format!("{}/readyz", server.git);
            assert!(server.http.get(&ready).send().is_err());
            trusting(&mut server, trust, &["two.example.invalid"]);
            let two = ready.replace("127.0.0.1", "two.example.invalid");
            assert_eq!(server.http.get(two).send().unwrap().status(), 200);
            let commit = server.get("/repos/octo/docs/commits/main", &token, 200);
            assert_eq!(commit["sha"], pushed);
        };
        let replace = [&flags[..], &["--tls-replace"]].concat();
        let server = Server::with_args(&store, None, None, &replace);
        let new_trust = fs::read(&trust).unwrap();
        assert_ne!(new_trust, old_trust);
        check(server, &new_trust);
        let new_bundle = fs::read(&bundle).unwrap();
        assert_ne!(new_bundle, old_bundle);

        // Put back what a stop on either side of the export leaves behind.
        for exported in [&old_trust, &new_trust] {
            fs::create_dir(&pending).unwrap();
            fs::copy(&bundle, pending.join(bundle.file_name().unwrap())).unwrap();
            fs::write(&bundle, &old_bundle).unwrap();
            fs::write(&trust, exported).unwrap();
            let server = Server::with_args(&store, None, None, &flags);
            assert_eq!(fs::read(&trust).unwrap(), new_trust);
            assert_eq!(fs::read(&bundle).unwrap(), new_bundle);
            assert!(!pending.exists());
            check(server, &new_trust);
        }

        // A replacement that can't finish says which file is in the way. It
        // offers to cancel only while the old pair still works together.
        let stopped = |exported: &[u8]| {
            fs::create_dir_all(&pending).unwrap();
            fs::copy(&bundle, pending.join(bundle.file_name().unwrap())).unwrap();
            fs::write(&bundle, &old_bundle).unwrap();
            fs::write(&trust, exported).unwrap();
        };
        stopped(&old_bundle);
        let error = refused(&flags, &store);
        assert!(error.contains("trust.pem"), "{error}");
        assert!(!error.contains("cancel"), "{error}");
        assert_eq!(fs::read(&trust).unwrap(), old_bundle);
        fs::write(&trust, &new_trust).unwrap();
        drop(Server::with_args(&store, None, None, &flags));
        if mode.is_some() {
            let third = [&flags[..], &["--tls-host", "three.example.invalid"]].concat();
            for (exported, cancel) in [(&new_trust, false), (&old_trust, true)] {
                stopped(exported);
                let error = refused(&third, &store);
                assert!(error.contains(".azforge-tls"), "{error}");
                assert_eq!(error.contains("cancel"), cancel, "{error}");
                if !cancel {
                    drop(Server::with_args(&store, None, None, &flags));
                }
            }
            fs::remove_dir_all(&pending).unwrap();
            let mut server = Server::with_args(&store, None, None, &flags[..6]);
            trusting(&mut server, &old_trust, &[]);
            server.get("/repos/octo/docs/commits/main", &token, 200);
        } else {
            // Changing to direct trust leaves no old CA key behind.
            let direct = [&replace[..], &["--tls-self-signed"]].concat();
            let server = Server::with_args(&store, None, None, &direct);
            assert!(!bundle.exists());
            check(server, &fs::read(&trust).unwrap());
        }
    }
}

#[test]
fn a_replacement_that_reached_the_trust_file_is_never_called_unchanged() {
    let tmp = tempfile::tempdir_in(".").unwrap();
    let root = tmp.path();
    let store = root.join("store");
    let (trust, moved) = (root.join("trust.pem"), root.join("moved.pem"));
    let flags = |export: &Path, more: &[&'static str]| -> Vec<String> {
        ["--tls-generate", "--tls-self-signed", "--tls-export"]
            .into_iter()
            .chain([export.to_str().unwrap()])
            .chain(more.iter().copied())
            .map(String::from)
            .collect()
    };
    let refused = |flags: Vec<String>| {
        refused(
            &flags.iter().map(String::as_str).collect::<Vec<_>>(),
            &store,
        )
    };
    let start = |flags: Vec<String>| {
        let flags = flags.iter().map(String::as_str).collect::<Vec<_>>();
        Server::with_args(&store, None, None, &flags)
    };
    drop(start(flags(&trust, &[])));
    let old_trust = fs::read(&trust).unwrap();
    let old_bundle = fs::read(store.join("local-leaf.pem")).unwrap();

    // Azforge can't delete this, so it stops after replacing the trust file.
    let in_the_way = store.join("local-ca.pem");
    fs::create_dir(&in_the_way).unwrap();
    let error = refused(flags(&trust, &["--tls-replace"]));
    assert!(error.contains("local-ca.pem"), "{error}");
    let new_trust = fs::read(&trust).unwrap();
    assert_ne!(new_trust, old_trust);
    assert_eq!(fs::read(store.join("local-leaf.pem")).unwrap(), old_bundle);

    // Nothing is at the new path, but clients may have the new trust file. The
    // extra name stops the start before it exports anything.
    let extra = ["--tls-host", "three.example.invalid"];
    let error = refused(flags(&moved, &extra));
    assert!(error.contains("isn't finished"), "{error}");
    assert!(!error.contains("cancel"), "{error}");
    assert!(!moved.exists());

    // Starting over with a mistake must not lose the certificate that clients
    // may trust by now. The next start still finishes with that one.
    let mistake = ["--tls-replace", "--tls-host", "not a name"];
    let error = refused(flags(&moved, &mistake));
    assert!(error.contains("isn't finished"), "{error}");
    assert!(!error.contains("cancel"), "{error}");
    fs::remove_dir(&in_the_way).unwrap();
    let mut server = start(flags(&moved, &[]));
    assert_eq!(fs::read(&moved).unwrap(), new_trust);
    assert!(!store.join(".azforge-tls").exists());
    trusting(&mut server, &new_trust, &[]);
    let ready = format!("{}/readyz", server.git);
    assert_eq!(server.http.get(ready).send().unwrap().status(), 200);
}

#[test]
fn an_expired_certificate_is_replaced_only_on_request_and_never_over_a_key() {
    let tmp = tempfile::tempdir_in(".").unwrap();
    let store = tmp.path().join("store");
    fs::create_dir(&store).unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
    params.not_before = rcgen::date_time_ymd(2001, 1, 1);
    params.not_after = rcgen::date_time_ymd(2002, 1, 1);
    let key = rcgen::KeyPair::generate().unwrap();
    let expired = params.self_signed(&key).unwrap().pem();
    let bundle = store.join("local-leaf.pem");
    fs::write(&bundle, key.serialize_pem() + &expired).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bundle, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let before = fs::read(&bundle).unwrap();
    let trust = tmp.path().join("trust.pem");
    let flags = [
        "--tls-generate",
        "--tls-self-signed",
        "--tls-export",
        trust.to_str().unwrap(),
        "--tls-replace",
    ];

    fs::write(&trust, &expired).unwrap();
    let error = refused(&flags[..4], &store);
    assert!(error.contains("--tls-replace"), "{error}");
    assert_eq!(fs::read_to_string(&trust).unwrap(), expired);

    for other in [
        key.serialize_pem(),
        expired.clone() + &key.serialize_pem(),
        expired.repeat(2),
        "[[github]]\n".into(),
    ] {
        fs::write(&trust, &other).unwrap();
        let error = refused(&flags, &store);
        assert!(error.contains("--tls-export"), "{error}");
        assert_eq!(fs::read_to_string(&trust).unwrap(), other);
    }
    assert_eq!(fs::read(&bundle).unwrap(), before);
    assert!(!store.join(".azforge-tls").exists());

    fs::write(&trust, &expired).unwrap();
    let mut server = Server::with_args(&store, None, None, &flags);
    trusting(&mut server, &fs::read(&trust).unwrap(), &[]);
    let ready = format!("{}/readyz", server.git);
    assert_eq!(server.http.get(ready).send().unwrap().status(), 200);
}

#[test]
fn a_wildcard_works_with_either_certificate_and_names_are_limited_by_size() {
    for (mode, trust) in [
        (Some("--tls-self-signed"), "azforge-leaf.pem"),
        (None, "azforge-ca.pem"),
    ] {
        let tmp = tempfile::tempdir_in(".").unwrap();
        let mut flags = vec!["--tls-generate", "--tls-host", "*.fern.example"];
        flags.extend(mode);
        for _ in 0..2 {
            let mut server = Server::with_args(tmp.path(), None, None, &flags);
            let trust = fs::read(tmp.path().join(trust)).unwrap();
            trusting(&mut server, &trust, &["docs.fern.example"]);
            let get = |host: &str| {
                let url = server.git.replace("127.0.0.1", "docs.fern.example");
                let request = server.http.get(url).header("host", host);
                request.send().unwrap().status()
            };
            assert_ne!(get("docs.fern.example"), 403);
            assert_eq!(get("a.docs.fern.example"), 403);
            assert_eq!(get("fern.example"), 403);
        }

        let names = |count: usize| {
            let names = (0..count).map(|n| format!("host{n}.example.invalid"));
            names.collect::<Vec<_>>().join(",")
        };
        let mut flags = vec!["--tls-generate"];
        flags.extend(mode);
        flags.push("--tls-host");
        let many = names(100);
        // Over 32 KiB in the certificate, but short enough for Windows' limit
        // on a command line.
        let over = (0..5000)
            .map(|n| format!("h{n}"))
            .collect::<Vec<_>>()
            .join(",");
        let store = tmp.path().join("many");
        let error = refused(&[&flags[..], &[&over]].concat(), &store);
        assert!(
            error.contains("32 KiB") && error.contains("wildcard"),
            "{error}"
        );
        Server::with_args(&store, None, None, &[&flags[..], &[&many]].concat());
    }
}

#[cfg(unix)]
#[test]
fn a_supplied_key_may_be_linked_and_a_readable_one_gets_a_warning() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let tmp = tempfile::tempdir_in(".").unwrap();
    let real = tmp.path().join("real");
    fs::create_dir(&real).unwrap();
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    fs::write(real.join("server.pem"), identity.cert.pem()).unwrap();
    fs::write(
        real.join("server.key"),
        identity.signing_key.serialize_pem(),
    )
    .unwrap();
    let linked = tmp.path().join("linked");
    symlink("real", &linked).unwrap();
    symlink("server.key", real.join("link.key")).unwrap();
    for (key, mode, warns) in [
        ("server.key", 0o600, false),
        ("link.key", 0o600, false),
        ("link.key", 0o640, true),
        ("server.key", 0o604, true),
    ] {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(real.join("server.key"), mode).unwrap();
        let result = Server::command()
            .args([
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ])
            .arg("--tls-cert")
            .arg(linked.join("server.pem"))
            .arg("--tls-key")
            .arg(linked.join(key))
            .output()
            .unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{error}");
        assert!(!result.stdout.is_empty());
        assert_eq!(error.contains("chmod 600"), warns, "{key} {error}");
        assert!(!error.contains("PRIVATE KEY"));
    }

    // Following links must not hide a key that sits in an import folder.
    symlink("real/server.key", tmp.path().join("outside.key")).unwrap();
    for key in [tmp.path().join("outside.key"), linked.join("server.key")] {
        let result = Server::command()
            .args(["--shutdown-on-stdin-eof", "--tls-cert"])
            .arg(linked.join("server.pem"))
            .arg("--tls-key")
            .arg(key)
            .args(["--import", "github:fern/guide", "--folder"])
            .arg(&real)
            .output()
            .unwrap();
        assert!(!result.status.success());
        let error = String::from_utf8(result.stderr).unwrap();
        assert!(error.contains("must not overlap"), "{error}");
    }
}

#[test]
fn a_silent_connection_does_not_hold_up_another_client() {
    use std::io::Read;
    let tmp = tempfile::tempdir_in(".").unwrap();
    let mut server = Server::with_args(tmp.path(), None, None, &["--tls-generate"]);
    let mut silent = std::net::TcpStream::connect(&server.git["https://".len()..]).unwrap();
    let trust = fs::read(tmp.path().join("azforge-ca.pem")).unwrap();
    trusting(&mut server, &trust, &[]);
    let ready = format!("{}/readyz", server.git);
    assert_eq!(server.http.get(ready).send().unwrap().status(), 200);
    // It was open and waiting all that time.
    silent
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let error = silent.read(&mut [0]).unwrap_err();
    assert!(
        matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn a_client_that_cannot_be_accepted_is_logged_and_retried() {
    let tmp = tempfile::tempdir_in(".").unwrap();
    let (store, log) = (tmp.path().join("store"), tmp.path().join("log"));
    let serve = Server::command();
    // Not enough open files for the 128 clients that may be connecting at once.
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "ulimit -n 128 && exec \"$@\"", "sh"])
        .arg(serve.get_program())
        .args(serve.get_args())
        .args(["--tls-generate", "--port", "0", "--admin-port", "0"])
        .args(["--shutdown-on-stdin-eof", "--data-dir"])
        .arg(&store)
        .stderr(fs::File::create(&log).unwrap());
    for (name, _) in serve.get_envs() {
        cmd.env_remove(name);
    }
    let mut server = Server::launch(cmd);
    let address = server.git["https://".len()..].to_owned();
    let silent: Vec<_> = (0..140)
        .map(|_| std::net::TcpStream::connect(&address).unwrap())
        .collect();
    let started = std::time::Instant::now();
    while !fs::read_to_string(&log).unwrap().contains("; retrying") {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(silent);
    let trust = fs::read(store.join("azforge-ca.pem")).unwrap();
    trusting(&mut server, &trust, &[]);
    let ready = format!("{}/readyz", server.git);
    assert_eq!(server.http.get(ready).send().unwrap().status(), 200);
    drop(server);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("listener accept failed ("), "{text}");
    // The silent clients never finished connecting, which isn't logged.
    assert!(!text.contains("handshake"), "{text}");
}
