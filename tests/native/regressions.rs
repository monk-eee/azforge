use super::*;
use std::{
    io::{Read, Write},
    net::TcpStream,
};

#[cfg(windows)]
#[test]
fn fetch_during_loose_ref_packing() {
    for count in [20, 1000] {
        for external in [false, true] {
            let dir = tempfile::tempdir_in(".").unwrap();
            let app = Server::start(dir.path(), None);
            let bare = dir.path().join("gh-docs");
            let token = app.token(json!({"permissions":{"contents":"write"}}));
            let url = format!("{}/octo/docs.git", app.git);
            let client = dir.path().join("client");
            git(dir.path(), &token, &["clone", &url, "client"], true);
            let tip = git(&client, "", &["rev-parse", "HEAD"], true);
            let loose = bare.join("refs/heads");
            for i in 0..count {
                std::fs::write(loose.join(format!("batch-{i}")), format!("{tip}\n")).unwrap();
            }
            std::thread::scope(|scope| {
                if external {
                    scope.spawn(|| git(&bare, "", &["pack-refs", "--all"], true));
                } else {
                    // A successful push schedules the server's auto-maintenance.
                    git(&client, &token, &["push", "origin", "HEAD:trigger"], true);
                }
                git(&client, &token, &["fetch", "--prune"], true);
            });
            let refs = git(
                &client,
                "",
                &[
                    "for-each-ref",
                    "--format=%(objectname)",
                    "refs/remotes/origin/batch-*",
                ],
                true,
            );
            assert_eq!(refs.lines().count(), count);
            assert!(refs.lines().all(|id| id == tip));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while loose.join("batch-0").exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "packing never finished"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(bare.join("packed-refs").is_file());
        }
    }
}

#[test]
fn clone_and_fetch_with_unborn_head() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let bare = dir.path().join("gh-docs");
    let token = app.token(json!({}));
    let url = format!("{}/octo/docs.git", app.git);
    let tip = git(&bare, "", &["rev-parse", "HEAD"], true);
    for name in git(&bare, "", &["for-each-ref", "--format=%(refname)"], true).lines() {
        git(&bare, "", &["update-ref", "-d", name], true);
    }
    for state in ["empty", "other"] {
        if state == "other" {
            git(&bare, "", &["update-ref", "refs/heads/other", &tip], true);
            git(
                &bare,
                "",
                &["symbolic-ref", "refs/heads/dangling", "refs/heads/missing"],
                true,
            );
        }
        for version in ["protocol.version=0", "protocol.version=2"] {
            let name = format!("{state}-{version}");
            git(
                dir.path(),
                &token,
                &["-c", version, "clone", &url, &name],
                true,
            );
            let client = dir.path().join(name);
            git(&client, &token, &["-c", version, "fetch", "--prune"], true);
            let refs = git(
                &client,
                "",
                &["for-each-ref", "--format=%(refname) %(objectname)"],
                true,
            );
            if state == "other" {
                assert_eq!(refs, format!("refs/remotes/origin/other {tip}"));
            } else {
                assert!(refs.is_empty());
            }
        }
    }
}

#[test]
fn fetch_while_branches_change() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let bare = dir.path().join("gh-docs");
    let token = app.token(json!({}));
    let url = format!("{}/octo/docs.git", app.git);
    let client = dir.path().join("client");
    git(dir.path(), &token, &["clone", &url, "client"], true);
    let tip = git(&bare, "", &["rev-parse", "HEAD"], true);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..24 {
                let name = format!("refs/heads/transient-{i}");
                git(&bare, "", &["update-ref", &name, &tip], true);
                git(&bare, "", &["update-ref", "-d", &name], true);
            }
        });
        let root = std::path::absolute(dir.path()).unwrap();
        for i in 0..8 {
            let trace = root.join(format!("fetch-{i}"));
            let mut fetch = git_command(&client, &git_login(&token));
            fetch
                .env("LC_ALL", "C")
                .env("GIT_TRACE_PACKET", &trace)
                // Suppress normal pruning progress, not errors or warnings.
                .args(["fetch", "--prune", "--quiet"]);
            let result = fetch.output().unwrap();
            if !result.status.success() {
                // #67: Unix Git can advertise a loose ref at zero if its file
                // disappears mid-listing. Require evidence from this fetch.
                let error = String::from_utf8(result.stderr).unwrap();
                let zero = "0".repeat(40);
                // Git and curl can report the rejected ID and closed stream
                // in either order. The curl text varies by client version.
                let fatal = format!("fatal: remote error: upload-pack: not our ref {zero}");
                let closed = "error: RPC failed; curl ";
                let lines: Vec<_> = error.lines().collect();
                let known = match lines.as_slice() {
                    [line] => *line == fatal,
                    [first, second] => {
                        (*first == fatal && second.starts_with(closed))
                            || (*second == fatal && first.starts_with(closed))
                    }
                    _ => false,
                };
                assert!(cfg!(unix) && known, "{error}");
                let packets = std::fs::read_to_string(trace).unwrap();
                let marker = format!("< {zero} ");
                let mut refs = packets
                    .lines()
                    .filter_map(|line| line.split_once(&marker))
                    .peekable();
                assert!(refs.peek().is_some(), "{error}");
                for (_, rest) in refs {
                    let name = rest.split_whitespace().next().unwrap();
                    assert!((0..24).any(|n| name == format!("refs/heads/transient-{n}")));
                    assert!(!bare.join(name).try_exists().unwrap());
                }
                eprintln!("retrying fetch after Git listed a deleted transient branch at zero");
                let retry = fetch.output().unwrap();
                assert!(
                    retry.status.success(),
                    "{}",
                    String::from_utf8_lossy(&retry.stderr)
                );
            }
            assert_eq!(git(&client, "", &["rev-parse", "origin/main"], true), tip);
        }
    });
}

#[test]
fn token_scheme_only_authorizes_installation_grants() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    let read = app.token(json!({"repositories":["docs"]}));
    for (path, token, status) in [
        ("/repos/octo/docs", read.as_str(), 200),
        ("/repos/octo/other", &read, 404),
        ("/repos/octo/docs/installation", "azforge-app", 401),
        (
            "/acme/_apis/projects?api-version=7.0",
            "azforge-reader",
            401,
        ),
    ] {
        let res = app
            .http
            .get(format!("{}{path}", app.git))
            .header("authorization", format!("token {token}"))
            .send()
            .unwrap();
        assert_eq!(res.status(), status);
    }
}

#[test]
fn more_than_1024_unexpired_grants_remain_usable() {
    let mut cmd = Server::command();
    cmd.args([
        "--port",
        "0",
        "--admin-port",
        "0",
        "--shutdown-on-stdin-eof",
        "--in-memory",
    ]);
    let app = Server::launch(cmd);
    let first = app.token(json!({}));
    for _ in 0..1023 {
        app.token(json!({}));
    }
    let latest = app.token(json!({}));
    for token in [&first, &latest] {
        app.get("/repos/octo/docs", token, 200);
    }
}

#[test]
fn inactive_grants_expire_from_storage_without_another_mutation() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::with_args(dir.path(), None, None, &["--token-ttl-seconds", "1"]);
    let token = app.token(json!({}));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let store = dir.path().join(".azforge-grants");
    while std::fs::read_to_string(&store).unwrap() != "{}" {
        assert!(
            std::time::Instant::now() < deadline,
            "expired grant still on disk"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    app.get("/repos/octo/docs", &token, 401);
}

#[test]
fn optional_grant_request_body_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    for body in ["", "null", "{}"] {
        let res = app
            .http
            .post(format!("{}/app/installations/42/access_tokens", app.git))
            .bearer_auth("azforge-app")
            .body(body)
            .send()
            .unwrap();
        assert_eq!(res.status(), 201);
        let grant: Value = res.json().unwrap();
        assert_eq!(grant["permissions"]["contents"], "write");
        assert_eq!(grant["permissions"]["metadata"], "read");
        let timestamp = grant["expires_at"].as_str().unwrap();
        assert!(timestamp.ends_with('Z') && !timestamp.contains('.'));
    }
    assert_eq!(app.issue(json!({"repositories":null})).status(), 422);
    let name = "a".repeat(100);
    assert_eq!(
        app.issue(json!({"repositories":vec![&name;500]})).status(),
        403
    );
    for count in [501, 800] {
        let res = app.issue(json!({"repositories":vec![&name;count]}));
        assert_eq!(res.status(), 422);
        assert!(res.text().unwrap().contains("500"));
    }
}

#[test]
fn refs_filter_is_a_prefix_not_an_ignored_selector() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    let base = "/acme/site/_apis/git/repositories/docs/refs?api-version=7.0";
    let refs = app.get(&format!("{base}&filter=heads%2Fpre"), "azforge-reader", 200);
    assert_eq!(refs["count"], 1);
    assert_eq!(refs["value"][0]["name"], "refs/heads/preview");
    assert_eq!(
        app.get(&format!("{base}&filter=tags/"), "azforge-reader", 200)["count"],
        0
    );
    app.get(
        &format!("{base}&filterContains=main"),
        "azforge-reader",
        400,
    );
}

#[test]
fn encoded_refs_and_extensionless_clone() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(&dir.path().join("store"), None);
    let token = app.token(json!({"permissions":{"contents":"write"}}));
    let url = format!("{}/octo/docs.git", app.git);
    git(dir.path(), &token, &["clone", &url, "writer"], true);
    git(
        &dir.path().join("writer"),
        &token,
        &["push", "origin", "HEAD:refs/heads/feature/x"],
        true,
    );
    let commit = app.get("/repos/octo/docs/commits/feature%2Fx", &token, 200);
    let tree = app.get("/repos/octo/docs/git/trees/feature%2Fx", &token, 200);
    assert_eq!(commit["sha"], tree["sha"]);
    let work = dir.path().join("writer");
    git(
        &work,
        &token,
        &["tag", "-a", "file", "-m", "file", "HEAD:README.md"],
        true,
    );
    git(&work, &token, &["push", "origin", "refs/tags/file"], true);
    app.get("/repos/octo/docs/commits/file", &token, 404);
    git(
        dir.path(),
        &token,
        &["clone", url.trim_end_matches(".git"), "reader"],
        true,
    );
}

#[test]
fn cumulative_pack_size_does_not_break_clone() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut app = Server::start(&store, None);
    let url = format!("{}/acme/site/_git/docs", app.git);
    let token = "azforge-writer";
    git(dir.path(), token, &["clone", &url, "writer"], true);
    let work = dir.path().join("writer");
    let mut upload = stalled(
        &app.git,
        "POST /acme/site/_git/docs/git-receive-pack HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-git-receive-pack-request\r\nAuthorization: Bearer azforge-writer\r\nExpect: 100-continue\r\nContent-Length: 50000\r\n\r\n",
    );
    let mut interim = [0; 25];
    upload.read_exact(&mut interim).unwrap();
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    upload.write_all(b"0001").unwrap();
    let failed = app
        .http
        .post(format!("{url}/git-receive-pack"))
        .header("content-type", "application/x-git-receive-pack-request")
        .bearer_auth(token)
        .timeout(Duration::from_secs(15))
        .body("zzzz")
        .send()
        .unwrap();
    assert_eq!(failed.status(), 400);
    std::fs::write(work.join("embedded-zero.bin"), b"abc\0def").unwrap();
    std::fs::write(work.join("bad.bin"), b"abc\xffdef").unwrap();
    git(&work, token, &["add", "embedded-zero.bin", "bad.bin"], true);
    let mut bytes = vec![0; 9 * 1024 * 1024];
    use ring::rand::SecureRandom;
    for name in ["first.bin", "second.bin"] {
        ring::rand::SystemRandom::new().fill(&mut bytes).unwrap();
        std::fs::write(work.join(name), &bytes).unwrap();
        git(&work, token, &["add", name], true);
        git(&work, token, &["commit", "-m", name], true);
        git(&work, token, &["push", "origin", "main"], true);
    }
    git(dir.path(), token, &["clone", &url, "fresh"], true);
    assert!(std::fs::read(dir.path().join("fresh/second.bin")).unwrap() == bytes);
    let items = "/acme/site/_apis/git/repositories/docs/items?api-version=7.1";
    for path in ["first.bin", "embedded-zero.bin", "bad.bin"] {
        app.get(&format!("{items}&path={path}&$format=json"), token, 415);
    }
    let mut download = stalled(
        &app.git,
        &format!(
            "GET {items}&path=second.bin HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer azforge-writer\r\n\r\n"
        ),
    );
    let mut status = [0; 12];
    download.read_exact(&mut status).unwrap();
    assert_eq!(&status, b"HTTP/1.1 200");
    drop(app.child.stdin.take());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while app.child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            drop(upload);
            drop(download);
            panic!("stalled peers prevented shutdown");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(app);
    drop(Server::start(&store, None));
}

fn stalled(base: &str, request: &str) -> TcpStream {
    let mut stream = TcpStream::connect(base.strip_prefix("http://").unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    stream
}

#[test]
fn a_second_server_on_the_same_directory_stops_quickly() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let first = Server::start(&store, None);
    let started = std::time::Instant::now();
    let second = Server::command()
        .args(["--port", "0", "--admin-port", "0", "--data-dir"])
        .arg(&store)
        .output()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(!second.status.success() && second.stdout.is_empty());
    let log = String::from_utf8(second.stderr).unwrap();
    assert!(
        log.contains("another Azforge is using it") && !log.contains("waiting up to"),
        "{log}"
    );
    assert_eq!(first.admin("/health")["status"], "ok");
}

#[test]
#[cfg(unix)]
fn restart_waits_for_a_writer_that_outlived_a_kill() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let wrapper = dir.path().join("git");
    let real = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    std::fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
case " $* " in
  *" receive-pack --stateless-rpc . "*)
    touch refs/heads/main.lock
    for i in $(seq 1 200); do
      [ -e resume ] && exit 0
      sleep 0.05
    done
    exit 1 ;;
esac
exec "{}" "$@"
"#,
            real.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = Server::command();
    cmd.env(
        "PATH",
        format!(
            "{}:{}",
            dir.path().canonicalize().unwrap().display(),
            std::env::var("PATH").unwrap()
        ),
    )
    .args(["--port", "0", "--admin-port", "0", "--data-dir"])
    .arg(&store);
    let mut server = cmd.stdout(Stdio::piped()).spawn().unwrap();
    let line = BufReader::new(server.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let urls: Value = serde_json::from_str(&line).unwrap();
    let _request = stalled(
        urls["git"].as_str().unwrap(),
        "POST /acme/site/_git/docs/git-receive-pack HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-git-receive-pack-request\r\nAuthorization: Bearer azforge-writer\r\nContent-Length: 4\r\n\r\n0000",
    );
    let repo = store.join("az-site");
    let lock = repo.join("refs/heads/main.lock");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !lock.exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    server.kill().unwrap();
    server.wait().unwrap();
    let mut restart = Server::command()
        .args(["--port", "0", "--admin-port", "0"])
        .args(["--shutdown-on-stdin-eof", "--data-dir"])
        .arg(&store)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(restart.stderr.take().unwrap()).lines();
    let waiting = log.next().unwrap().unwrap();
    assert!(
        waiting.contains("Git finishing its work") && waiting.contains("waiting up to"),
        "{waiting}"
    );
    let output = BufReader::new(restart.stdout.take().unwrap());
    let (ready, started) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            let _ = ready.send(line.unwrap());
        }
    });
    // Neither serve nor clean up while Git may still be writing.
    let early = started.recv_timeout(Duration::from_millis(500));
    assert!(early.is_err() && lock.is_file());
    assert!(restart.try_wait().unwrap().is_none());
    std::fs::write(repo.join("resume"), b"").unwrap();
    let line = started.recv_timeout(Duration::from_secs(10)).unwrap();
    let urls: Value = serde_json::from_str(&line).unwrap();
    assert!(urls["git"].is_string() && !lock.exists());
    drop(restart.stdin.take());
    assert!(restart.wait().unwrap().success());
    reader.join().unwrap();
}

#[test]
fn interrupted_packs_release_disk_without_restart() {
    use ring::rand::SecureRandom;
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let app = Server::start(&root.join("store"), None);
    let repo = root.join("store/az-site");
    let url = format!("{}/acme/site/_git/docs", app.git);
    git(root, "azforge-writer", &["clone", &url, "writer"], true);
    let work = root.join("writer");
    let mut bytes = vec![0; 256 * 1024];
    ring::rand::SystemRandom::new().fill(&mut bytes).unwrap();
    std::fs::write(work.join("data"), bytes).unwrap();
    git(&work, "", &["add", "data"], true);
    git(&work, "", &["commit", "-m", "test"], true);
    let sha = git(&work, "", &["rev-parse", "HEAD"], true);
    let mut child = Command::new("git")
        .current_dir(&work)
        .args(["pack-objects", "--stdout", "--revs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{sha}").unwrap();
    let pack = child.wait_with_output().unwrap();
    assert!(pack.status.success());
    let line = format!(
        "{} {sha} refs/heads/partial\0report-status\n",
        "0".repeat(40)
    );
    let mut body = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    body.extend_from_slice(&pack.stdout[..192 * 1024]);
    fn disk(path: &Path) -> u64 {
        std::fs::read_dir(path)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    disk(&entry.path())
                } else {
                    entry.metadata().unwrap().len()
                }
            })
            .sum()
    }
    let before = disk(&repo.join("objects"));
    for attempt in 1..=100 {
        let mut peer = stalled(
            &app.git,
            &format!(
                "POST /acme/site/_git/docs/git-receive-pack HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-git-receive-pack-request\r\nAuthorization: Bearer azforge-writer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len() + 1
            ),
        );
        peer.write_all(&body).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while quarantine(&repo).is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        // A disconnected writer need not read an HTTP error. Wait for the
        // actual disk cleanup before starting another interrupted upload.
        drop(peer);
        while quarantine(&repo).is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "upload {attempt} left a quarantine"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(disk(&repo.join("objects")), before);
    assert_eq!(
        app.get(
            "/acme/site/_apis/git/repositories/docs/refs?api-version=7.1&filter=heads/partial",
            "azforge-reader",
            200
        )["count"],
        0
    );
}

#[test]
#[cfg(unix)]
fn shutdown_delivers_the_result_of_an_authorized_push() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let store = root.join("store");
    let wrapper = root.join("git");
    let real = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    std::fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
case " $* " in
  *" receive-pack --stateless-rpc . "*)
    cat > pending
    touch authorized
    for i in $(seq 1 500); do
      [ -e resume ] && exec "{}" "$@" < pending
      sleep 0.05
    done
    exit 1 ;;
esac
exec "{}" "$@"
"#,
            real.trim(),
            real.trim()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = Server::command();
    cmd.env(
        "PATH",
        format!("{}:{}", root.display(), std::env::var("PATH").unwrap()),
    )
    .args([
        "--port",
        "0",
        "--admin-port",
        "0",
        "--shutdown-on-stdin-eof",
        "--data-dir",
    ])
    .arg(&store);
    let mut app = Server::launch(cmd);
    let repo = store.join("az-site");
    let url = format!("{}/acme/site/_git/docs", app.git);
    git(&root, "azforge-writer", &["clone", &url, "checkout"], true);
    std::thread::scope(|s| {
        s.spawn(|| {
            git(
                &root.join("checkout"),
                "azforge-writer",
                &["push", "origin", "main:refs/heads/done"],
                true,
            );
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !repo.join("authorized").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(app.child.stdin.take());
        while TcpStream::connect(app.git.strip_prefix("http://").unwrap()).is_ok() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::write(repo.join("resume"), b"").unwrap();
    });
    drop(app);
    assert_eq!(
        git(&repo, "", &["rev-parse", "done"], true),
        git(&repo, "", &["rev-parse", "main"], true)
    );
}

#[test]
fn disconnected_pushes_finish_and_leave_every_ref_writable() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let app = Server::start(&store, None);
    let repo = store.join("az-site");
    let tip = git(&repo, "", &["--git-dir=.", "rev-parse", "preview"], true);
    let pack = Command::new("git")
        .current_dir(&repo)
        .args(["--git-dir=.", "pack-objects", "--stdout"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(pack.status.success());
    // Complete Git payload, but no HTTP chunk terminator. The request has
    // not finished even though Git could already verify the pack.
    let line = format!(
        "{} {tip} refs/heads/incomplete\0report-status\n",
        "0".repeat(40)
    );
    let mut payload = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    payload.extend(&pack.stdout);
    let mut refs = vec![];
    // Hold every request open until Git has accepted another one. A
    // fail-fast per-repo writer gate would return 409 instead of Continue.
    let mut pending = Vec::new();
    for n in 0..64 {
        let name = format!("refs/heads/cut-{n}");
        let line = format!("{} {tip} {name}\0report-status\n", "0".repeat(40));
        let mut body = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
        body.extend(&pack.stdout);
        let mut s = stalled(
            &app.git,
            &format!(
                "POST /acme/site/_git/docs/git-receive-pack HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-git-receive-pack-request\r\nAuthorization: Bearer azforge-writer\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n",
                body.len()
            ),
        );
        let mut interim = [0; 25];
        s.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        pending.push((s, body));
        if pending.len() == 4 {
            for (mut s, body) in pending.drain(..) {
                s.write_all(&body).unwrap();
            }
        }
        refs.push(format!("+main:{name}"));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    for n in 0..64 {
        // Background maintenance may pack the ref before we observe its
        // loose file. Check its published target, not the storage format.
        let path = format!(
            "/acme/site/_apis/git/repositories/docs/refs?api-version=7.1&filter=heads/cut-{n}"
        );
        loop {
            let result = app.get(&path, "azforge-reader", 200);
            if let Some(row) = result["value"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == format!("refs/heads/cut-{n}"))
            {
                assert_eq!(row["objectId"], tip);
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cut-{n} never became visible through the API"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // A malformed transfer schedules exclusive recovery. Start it after
    // the overlap test so it cannot queue between two held-open requests.
    let mut cut = stalled(
        &app.git,
        &format!(
            "POST /acme/site/_git/docs/git-receive-pack HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-git-receive-pack-request\r\nAuthorization: Bearer azforge-writer\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            payload.len()
        ),
    );
    cut.write_all(&payload).unwrap();
    cut.write_all(b"\r\n").unwrap();
    cut.shutdown(std::net::Shutdown::Write).unwrap();
    let mut response = Vec::new();
    cut.read_to_end(&mut response).unwrap();
    drop(app);
    assert!(
        !Command::new("git")
            .current_dir(&repo)
            .args([
                "--git-dir=.",
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/incomplete"
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(quarantine(&repo).is_none());
    let app = Server::start(&store, None);
    git(&repo, "", &["--git-dir=.", "fsck", "--strict"], true);
    let url = format!("{}/acme/site/_git/docs", app.git);
    git(
        dir.path(),
        "azforge-writer",
        &["clone", &url, "checkout"],
        true,
    );
    let mut args = vec!["push", "origin"];
    args.extend(refs.iter().map(String::as_str));
    git(&dir.path().join("checkout"), "azforge-writer", &args, true);
}

#[test]
fn restart_cleans_real_abandoned_receive_pack_quarantine() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    let repo = store.join("az-site");
    let tip = git(&repo, "", &["rev-parse", "preview"], true);
    let line = format!("{} {tip} refs/heads/cut\0report-status\n", "0".repeat(40));
    // Kill receive-pack itself, not Git for Windows' cmd\git.exe launcher.
    #[cfg(windows)]
    let executable = Path::new(&git(&repo, "", &["--exec-path"], true)).join("../../bin/git.exe");
    #[cfg(not(windows))]
    let executable = "git";
    let mut git = Command::new(executable)
        .current_dir(&repo)
        .args(["receive-pack", "--stateless-rpc", "."])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = git.stdin.take().unwrap();
    write!(input, "{:04x}{line}0000", line.len() + 4).unwrap();
    // Let receive-pack read the pack header, then stall on the first object.
    input.write_all(b"PACK\0\0\0\x02\0\0\0\x01").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let abandoned = loop {
        if let Some(dir) = quarantine(&repo) {
            break dir;
        }
        assert!(git.try_wait().unwrap().is_none());
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    git.kill().unwrap();
    git.wait().unwrap();
    drop(input);
    assert!(abandoned.is_dir());
    let legacy = repo.join("objects/incoming-legacy");
    std::fs::create_dir(&legacy).unwrap();
    drop(Server::start(&store, None));
    assert!(!abandoned.exists() && !legacy.exists());
}

#[test]
fn restart_cleans_an_index_cut_off_by_a_kill() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    let repo = store.join("az-site");
    let main = git(&repo, "", &["rev-parse", "main"], true);
    import(&repo, false, 20_000, &main);
    let graphs = repo.join("objects/info/commit-graphs");
    let partial = || {
        std::fs::read_dir(&graphs)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap())
            .find(|e| e.file_name().to_string_lossy().starts_with("tmp_graph_"))
            .map(|e| e.path())
    };
    // Kill Git itself, not Git for Windows' cmd\git.exe launcher.
    #[cfg(windows)]
    let executable = Path::new(&git(&repo, "", &["--exec-path"], true)).join("../../bin/git.exe");
    #[cfg(not(windows))]
    let executable = std::path::PathBuf::from("git");
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    // The file exists only briefly, so try until a kill lands in time.
    let left = loop {
        assert!(std::time::Instant::now() < deadline);
        let _ = std::fs::remove_dir_all(&graphs);
        let mut git = Command::new(&executable)
            .current_dir(&repo)
            .args(["commit-graph", "write", "--reachable", "--split"])
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while partial().is_none() && git.try_wait().unwrap().is_none() {}
        let _ = git.kill();
        git.wait().unwrap();
        if let Some(path) = partial() {
            break path;
        }
    };
    // Other names Git uses for unfinished files among its objects.
    let others = [
        "objects/pack/tmp_bitmap_cut",
        "objects/pack/tmp_mtimes_cut",
        "objects/pack/multi-pack-index.d/tmp_midx_cut",
        "objects/ab/tmp_obj_cut",
        "objects/info/packs_cut",
    ]
    .map(|name| repo.join(name));
    for path in &others {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"interrupted").unwrap();
    }
    drop(Server::start(&store, None));
    for path in others.iter().chain([&left]) {
        assert!(!path.exists(), "{}", path.display());
    }
    git(&repo, "", &["fsck", "--full"], true);
}

#[cfg(windows)]
#[test]
fn a_leftover_that_is_open_elsewhere_does_not_stop_the_start_but_a_lock_does() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    let repo = store.join("az-site");
    let graph = repo.join("objects/info/commit-graphs/tmp_graph_held");
    let incoming = repo.join("objects/tmp_objdir-incoming-held");
    let object = incoming.join("tmp_obj_held");
    let lock = repo.join("refs/heads/held.lock");
    // Like a scanner that reads the file and doesn't let anyone delete it.
    let hold = |path: &Path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"interrupted").unwrap();
        std::fs::File::options()
            .read(true)
            .share_mode(1)
            .open(path)
            .unwrap()
    };
    let start = || {
        Server::command()
            .args(["--port", "0", "--admin-port", "0"])
            .args(["--shutdown-on-stdin-eof", "--data-dir"])
            .arg(&store)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let held = [hold(&graph), hold(&object)];
    let result = start();
    let log = String::from_utf8(result.stderr).unwrap();
    assert!(
        result.status.success() && !result.stdout.is_empty(),
        "{log}"
    );
    assert_eq!(log.lines().count(), 2, "{log}");
    for name in ["tmp_graph_held", "tmp_objdir-incoming-held"] {
        let lines = log.lines().filter(|line| {
            line.starts_with("could not remove") && line.contains(&format!("{name},"))
        });
        assert_eq!(lines.count(), 1, "{name}: {log}");
    }
    assert!(graph.exists() && object.exists());
    drop(held);
    assert!(start().status.success());
    assert!(!graph.exists() && !incoming.exists());

    let held = hold(&lock);
    let result = start();
    let log = String::from_utf8(result.stderr).unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
    assert!(
        log.contains("held.lock") && log.contains("Close the program"),
        "{log}"
    );
    drop(held);
    assert!(start().status.success() && !lock.exists());
}

fn quarantine(repo: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(repo.join("objects"))
        .unwrap()
        .map(|e| e.unwrap())
        .find(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("incoming-") || name.starts_with("tmp_objdir-incoming-")
        })
        .map(|e| e.path())
}

#[test]
fn restart_recovers_stale_ref_locks_only_in_managed_repositories() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    let repo = store.join("az-site");
    let outside = store.join("unrelated.lock");
    let pack = repo.join("objects/pack");
    let garbage = [
        "tmp_pack_cut",
        "tmp_idx_cut",
        "tmp_rev_cut",
        ".tmp-123-pack",
    ];
    for name in garbage {
        std::fs::write(pack.join(name), b"interrupted").unwrap();
    }
    std::fs::write(repo.join("tmp_pack_cut"), b"keep").unwrap();
    std::fs::write(&outside, b"keep").unwrap();
    for path in [
        "refs/heads/main.lock",
        "refs/heads/preview.lock",
        "packed-refs.lock",
    ] {
        std::fs::write(repo.join(path), b"stale").unwrap();
    }
    let app = Server::start(&store, None);
    assert_eq!(std::fs::read(outside).unwrap(), b"keep");
    assert_eq!(std::fs::read(repo.join("tmp_pack_cut")).unwrap(), b"keep");
    for name in garbage {
        assert!(!pack.join(name).exists());
    }
    assert!(!repo.join("packed-refs.lock").exists());
    git(&repo, "", &["--git-dir=.", "fsck", "--strict"], true);
    let url = format!("{}/acme/site/_git/docs", app.git);
    git(
        dir.path(),
        "azforge-writer",
        &["clone", &url, "checkout"],
        true,
    );
    git(
        &dir.path().join("checkout"),
        "azforge-writer",
        &[
            "push",
            "origin",
            "origin/preview:refs/heads/main",
            "main:refs/heads/preview",
            "--force",
        ],
        true,
    );
}

#[test]
fn idle_headers_cannot_exhaust_readiness() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let _idle: Vec<_> = (0..128)
        .map(|_| stalled(&app.git, "GET / HTTP/1.1\r\n"))
        .collect();
    let ready = app
        .http
        .get(format!("{}/readyz", app.git))
        .timeout(Duration::from_secs(3))
        .send()
        .unwrap();
    assert_eq!(ready.status(), 200);
}

#[test]
fn stalled_issuance_does_not_starve_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    let request = "POST /app/installations/42/access_tokens HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\nAuthorization: Bearer invalid\r\n\r\n";
    let mut bad: Vec<_> = (0..4).map(|_| stalled(&app.git, request)).collect();
    let mut buf = [0u8; 32];
    for s in &mut bad {
        let n = s.read(&mut buf).unwrap();
        assert!(buf[..n].starts_with(b"HTTP/1.1 401"));
    }
    let mut idle: Vec<_> = (0..4)
        .map(|_| stalled(&app.git, &request.replace("invalid", "azforge-app")))
        .collect();
    assert_eq!(
        app.http
            .get(format!("{}/readyz", app.git))
            .send()
            .unwrap()
            .status(),
        200
    );
    let n = idle[0].read(&mut buf).unwrap();
    assert!(buf[..n].starts_with(b"HTTP/1.1 408"));
}

#[test]
fn parallel_reads_wait_for_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                app.get("/repos/octo/docs/commits/main", &token, 200);
            });
        }
    });
}

#[test]
fn admin_rejects_remote_host() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    for (host, status) in [
        ("localhost", 200),
        ("127.0.0.1:10071", 200),
        ("rebind.example.invalid", 403),
        ("localhost.example.invalid", 403),
    ] {
        let res = app
            .http
            .get(format!("{}/explorer/repos", app.admin))
            .header("host", host)
            .send()
            .unwrap();
        assert_eq!(res.status(), status);
    }
}

#[test]
fn incomplete_headers_do_not_hold_the_store_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = Server::start(dir.path(), None);
    let mut stream = stalled(&app.git, "GET /readyz HTTP/1.1\r\nHost: localhost\r\n");
    app.admin("/health");
    drop(app.child.stdin.take());
    let mut bytes = Vec::new();
    let result = stream.read_to_end(&mut bytes);
    drop(stream);
    assert!(
        !matches!(result,Err(ref e) if matches!(e.kind(),std::io::ErrorKind::TimedOut|std::io::ErrorKind::WouldBlock))
    );
    drop(app);
    drop(Server::start(dir.path(), None));
}

fn import(dir: &Path, branches: bool, count: usize, base: &str) {
    let mut child = Command::new("git")
        .current_dir(dir)
        .arg(if dir.join(".git").is_dir() {
            "--git-dir=.git"
        } else {
            "--git-dir=."
        })
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for n in 0..count {
        let name = if branches {
            format!("many-{n}")
        } else {
            "main".to_owned()
        };
        writeln!(input,"commit refs/heads/{name}\ncommitter Fixture <fixture@example.invalid> {} +0000\ndata 6\nlocal",1700010000+n).unwrap();
        if n == 0 || branches {
            writeln!(input, "from {base}").unwrap()
        }
        writeln!(input).unwrap();
    }
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn pruning_loose_ref_after_same_timestamp_pack_never_rewinds_a_read() {
    use std::fs;
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let bare = dir.path().join("gh-docs");
    let token = app.token(json!({}));
    let packed = bare.join("packed-refs");
    let loose = bare.join("refs/heads/main");
    let get = |path: &str| app.get(&format!("/repos/octo/docs/{path}"), &token, 200);
    git(&bare, "", &["pack-refs", "--all"], true);
    let old_time = packed.metadata().unwrap().modified().unwrap();
    let old = get("commits/main")["sha"].as_str().unwrap().to_owned();
    let new = get("commits/preview")["sha"].as_str().unwrap().to_owned();
    assert_ne!(old, new);
    fs::write(&loose, format!("{new}\n")).unwrap();
    assert_eq!(get("branches")[0]["commit"]["sha"], new);
    assert_eq!(get("commits/main")["sha"], new);
    // Pack the newer value while keeping the directory entry. Simulate a
    // filesystem on which both publications have the same timestamp.
    git(&bare, "", &["pack-refs", "--all", "--no-prune"], true);
    fs::File::options()
        .write(true)
        .open(&packed)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    fs::remove_file(&loose).unwrap();
    let exact = get("commits/main");
    let listed = get("branches");
    assert_eq!(
        (&exact["sha"], &listed[0]["commit"]["sha"]),
        (&json!(new), &json!(new))
    );
}

// Some drives can't replace a file that anyone has open. std::fs::rename can
// fall back to a POSIX rename that hides this on NTFS. On Windows, tempfile's
// persist is a plain MoveFileExW, so it can't.
#[test]
fn packed_refs_can_be_replaced_after_a_read() {
    use std::fs;
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let bare = dir.path().join("gh-docs");
    let token = app.token(json!({}));
    let packed = bare.join("packed-refs");
    let main = git(&bare, "", &["rev-parse", "main"], true);
    // Large enough that gix maps the file on some platforms.
    let mut refs = String::from("# pack-refs with: peeled fully-peeled sorted \n");
    for i in 0..1000 {
        refs.push_str(&format!("{main} refs/heads/packed-{i:04}\n"));
    }
    fs::write(&packed, &refs).unwrap();
    for path in ["git/ref/heads/packed-0007", "branches"] {
        app.get(&format!("/repos/octo/docs/{path}"), &token, 200);
        let mut next = tempfile::NamedTempFile::new_in(&bare).unwrap();
        std::io::Write::write_all(&mut next, refs.as_bytes()).unwrap();
        let mut next = next.into_temp_path();
        // A virus scanner may hold the file briefly; the server must not.
        let start = std::time::Instant::now();
        while let Err(e) = next.persist(&packed) {
            assert!(start.elapsed() < Duration::from_secs(10), "{path}: {e}");
            next = e.path;
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
#[cfg(windows)]
fn unreadable_refs_never_reach_clone_or_prune() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let bare = dir.path().join("gh-docs");
    let token = app.token(json!({}));
    let url = format!("{}/octo/docs.git", app.git);
    let list = |prefix: &str| {
        let line = format!("ref-prefix {prefix}\n");
        app.http
            .post(format!("{url}/git-upload-pack"))
            .basic_auth("x-access-token", Some(&token))
            .header("Git-Protocol", "version=2")
            .header("Content-Type", "application/x-git-upload-pack-request")
            .body(format!(
                "0014command=ls-refs\n0001000csymrefs\n{:04x}{line}0000",
                line.len() + 4
            ))
            .send()
            .unwrap()
    };
    for (name, prefix) in [
        ("refs/heads/preview", "refs/heads/"),
        ("refs/tags/sample", "refs/tags/"),
        ("refs/heads/main", "HEAD"),
    ] {
        let value = git(&bare, "", &["rev-parse", "HEAD"], true);
        std::fs::create_dir_all(bare.join("refs/tags")).unwrap();
        std::fs::write(bare.join(name), format!("{value}\n")).unwrap();
        let denied = std::fs::File::options()
            .read(true)
            .share_mode(0)
            .open(bare.join(name))
            .unwrap();
        assert_eq!(list(prefix).status(), 503, "{name}");
        if name == "refs/heads/preview" {
            for path in ["branches", "git/ref/heads/preview"] {
                let response = app
                    .http
                    .get(format!("{}/repos/octo/docs/{path}", app.git))
                    .bearer_auth(&token)
                    .send()
                    .unwrap();
                assert!(response.status().is_server_error(), "{path}: {response:?}");
            }
        }
        drop(denied);
        let ok = list(prefix);
        assert_eq!(ok.status(), 200);
        assert!(ok.text().unwrap().contains(&format!("{value} {prefix}")));
    }
    git(dir.path(), &token, &["clone", &url, "client"], true);
    git(
        dir.path(),
        &token,
        &["-c", "protocol.version=0", "ls-remote", &url],
        true,
    );
    // Simulate a successful listing silently omitting a branch, with no
    // zero ID to detect. Never let --prune accept that incomplete answer.
    git(
        &bare,
        "",
        &["config", "uploadpack.hideRefs", "refs/heads/preview"],
        true,
    );
    assert_eq!(list("refs/heads/").status(), 503);
    let client = dir.path().join("client");
    git(&client, &token, &["fetch", "--prune"], false);
    git(
        &client,
        "",
        &["rev-parse", "--verify", "origin/preview"],
        true,
    );
}

#[test]
fn reads_during_external_maintenance() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let store = root.join("store");
    let app = Server::start(&store, None);
    let bare = store.join("gh-docs");
    let token = app.token(json!({"repositories":["docs"],"permissions":{"contents":"write"}}));
    let url = format!("{}/octo/docs.git", app.git);
    git(root, &token, &["clone", &url, "writer"], true);
    let work = root.join("writer");
    let mut versions = vec![(
        git(&work, &token, &["rev-parse", "HEAD"], true),
        "Seed docs".to_owned(),
        "# Azforge\n".to_owned(),
    )];
    for i in 1..=8 {
        let title = format!("Publish {i}");
        let content = format!("Revision {i}\n");
        std::fs::write(work.join("README.md"), &content).unwrap();
        git(&work, &token, &["commit", "-am", &title], true);
        versions.push((
            git(&work, &token, &["rev-parse", "HEAD"], true),
            title,
            content,
        ));
    }
    let published = AtomicUsize::new(0);
    let verify = || {
        let minimum = published.load(Ordering::Acquire);
        let get = |path: &str| app.get(&format!("/repos/octo/docs/{path}"), &token, 200);
        let branches = get("branches");
        assert_eq!(branches.as_array().unwrap().len(), 2);
        assert_eq!(branches[0]["name"], "main");
        assert_eq!(branches[1]["name"], "preview");
        let sha = branches[0]["commit"]["sha"].as_str().unwrap();
        let index = versions.iter().position(|v| v.0 == sha).unwrap();
        assert!(index >= minimum);
        let current = get("commits/main");
        assert!(
            versions[index..]
                .iter()
                .any(|v| current["sha"] == v.0 && current["commit"]["message"] == v.1)
        );
        let commit = get(&format!("commits/{sha}"));
        assert_eq!(commit["sha"], sha);
        assert_eq!(commit["commit"]["message"], versions[index].1);
        let tree = get(&format!(
            "git/trees/{}",
            commit["commit"]["tree"]["sha"].as_str().unwrap()
        ));
        assert_eq!(tree["tree"][0]["path"], "README.md");
        let blob = get(&format!(
            "git/blobs/{}",
            tree["tree"][0]["sha"].as_str().unwrap()
        ));
        assert_eq!(blob["content"], STANDARD.encode(&versions[index].2));
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for (i, (sha, _, _)) in versions.iter().enumerate().skip(1) {
                git(
                    &work,
                    &token,
                    &["push", "origin", &format!("{sha}:refs/heads/main")],
                    true,
                );
                published.store(i, Ordering::Release);
            }
        });
        scope.spawn(|| {
            for _ in 0..12 {
                git(&bare, &token, &["pack-refs", "--all"], true);
                git(&bare, &token, &["repack", "-ad"], true);
            }
        });
        scope.spawn(|| {
            for i in 0..4 {
                let minimum = published.load(Ordering::Acquire);
                let target = format!("reader-{i}");
                git(root, &token, &["clone", &url, &target], true);
                let path = root.join(target);
                let sha = git(&path, &token, &["rev-parse", "HEAD"], true);
                let version = versions[minimum..].iter().find(|v| v.0 == sha).unwrap();
                assert_eq!(
                    std::fs::read_to_string(path.join("README.md"))
                        .unwrap()
                        .replace("\r\n", "\n"),
                    version.2
                );
            }
        });
        for _ in 0..2 {
            scope.spawn(|| {
                for _ in 0..48 {
                    verify();
                    if published.load(Ordering::Acquire) == versions.len() - 1 {
                        break;
                    }
                }
            });
        }
    });
    verify();
}

#[test]
fn clone_large_negotiation_with_small_post_buffer() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    // Seed many distinct tips offline rather than timing a 1,500-ref push.
    import(&store.join("az-site"), true, 1500, "refs/heads/main");
    let bare = store.join("az-site");
    git(
        &bare,
        "",
        &["--git-dir=.", "tag", "-a", "preview", "main", "-m", "fern"],
        true,
    );
    let tip = |name: &str| git(&bare, "", &["--git-dir=.", "rev-parse", name], true);
    let main_sha = tip("refs/heads/main");
    let preview_sha = tip("refs/heads/preview");
    git(
        &store.join("az-site"),
        "",
        &["--git-dir=.", "pack-refs", "--all"],
        true,
    );
    let app = Server::start(&store, None);
    let url = format!("{}/acme/site/_git/docs", app.git);
    let first = app
        .http
        .get(format!(
            "{}/acme/site/_apis/git/repositories/docs/refs?api-version=7.1&$top=1",
            app.git
        ))
        .bearer_auth("azforge-reader")
        .send()
        .unwrap();
    let cursor = first.headers()["x-ms-continuationtoken"]
        .to_str()
        .unwrap()
        .to_owned();
    let next = app.get(
        &format!("/acme/site/_apis/git/repositories/docs/refs?api-version=7.1&$top=1&continuationToken={cursor}"),
        "azforge-reader",
        200,
    );
    assert_ne!(first.json::<Value>().unwrap()["value"][0], next["value"][0]);
    let refs = app.admin("/explorer/repos/az-site/refs");
    let cursor = refs["nextCursor"].as_str().unwrap();
    let more = app.admin(&format!("/explorer/repos/az-site/refs?cursor={cursor}"));
    assert_ne!(refs["branches"][0], more["branches"][0]);
    assert!(
        refs["branches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["name"] != "preview")
    );
    assert_eq!(
        app.admin("/explorer/repos/az-site/refs?branch=preview"),
        json!({"branches":[{"name":"preview","sha":preview_sha}],"tags":[]})
    );
    assert_eq!(
        app.admin("/explorer/repos/az-site/refs?tag=preview"),
        json!({"branches":[],"tags":[{"name":"preview","sha":main_sha}]})
    );
    assert_eq!(
        app.admin("/explorer/repos/az-site/refs?tag=main"),
        json!({"branches":[],"tags":[]})
    );
    for query in ["branch=main&tag=preview", "branch=main&cursor=stale"] {
        let response = app
            .http
            .get(format!("{}/explorer/repos/az-site/refs?{query}", app.admin))
            .send()
            .unwrap();
        assert_eq!(response.status(), 400);
    }
    let main = app.get(
        "/acme/site/_apis/git/repositories/docs/items?api-version=7.1&path=README.md&$format=json",
        "azforge-reader",
        200,
    );
    assert!(main["content"].is_string());
    let v2 = app
        .http
        .get(format!("{url}/info/refs?service=git-upload-pack"))
        .header("git-protocol", "version=2")
        .bearer_auth("azforge-reader")
        .send()
        .unwrap()
        .bytes()
        .unwrap();
    assert!(v2.starts_with(b"000eversion 2\n"));
    let response = app
        .http
        .post(format!("{url}/git-upload-pack"))
        .header("content-type", "application/x-git-upload-pack-request")
        .bearer_auth("azforge-reader")
        .body("0000")
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.bytes().unwrap().is_empty());
    git(
        dir.path(),
        "azforge-reader",
        &["-c", "http.postBuffer=65536", "clone", &url, "clone"],
        true,
    );
    assert_eq!(
        git(
            &dir.path().join("clone"),
            "",
            &["rev-parse", "origin/many-1499"],
            true
        ),
        git(
            &store.join("az-site"),
            "",
            &["rev-parse", "many-1499"],
            true
        )
    );
}

#[test]
fn follows_links_and_reassembles_utf8_pages_from_one_commit() {
    let root = tempfile::tempdir().unwrap();
    let app = Server::start(&root.path().join("store"), None);
    let token = app.token(json!({"permissions":{"contents":"write"}}));
    let first = app
        .http
        .get(format!("{}/repos/octo/docs/branches?per_page=1", app.git))
        .bearer_auth(&token)
        .send()
        .unwrap();
    let link = first.headers()["link"].to_str().unwrap();
    assert!(link.contains("rel=\"last\""));
    let url = link
        .split(", ")
        .next()
        .unwrap()
        .strip_prefix('<')
        .unwrap()
        .strip_suffix(">; rel=\"next\"")
        .unwrap();
    let next: Value = app
        .http
        .get(url)
        .bearer_auth(&token)
        .send()
        .unwrap()
        .json()
        .unwrap();
    assert_ne!(first.json::<Value>().unwrap()[0]["name"], next[0]["name"]);
    let url = format!("{}/octo/docs.git", app.git);
    git(root.path(), &token, &["clone", &url, "writer"], true);
    let work = root.path().join("writer");
    let text = format!("{}🦀\n", "a".repeat(256 * 1024 - 1)).repeat(5);
    std::fs::write(work.join("page.txt"), &text).unwrap();
    git(&work, "", &["add", "page.txt"], true);
    git(&work, "", &["commit", "-m", "long text"], true);
    git(&work, &token, &["push", "origin", "main"], true);
    let sha = git(&work, "", &["rev-parse", "HEAD"], true);
    let base = format!("/explorer/repos/gh-docs/file?sha={sha}&path=page.txt");
    let mut url = base.clone();
    let mut assembled = String::new();
    loop {
        let page = app.admin(&url);
        assembled.push_str(page["text"].as_str().unwrap());
        assert!(assembled.len() <= text.len());
        let Some(cursor) = page["nextCursor"].as_str() else {
            break;
        };
        url = format!("{base}&cursor={cursor}");
    }
    assert!(assembled == text);
    let file = app.get("/repos/octo/docs/contents/page.txt", &token, 200);
    assert!(
        file["content"] == base64::Engine::encode(&base64::engine::general_purpose::STANDARD, text)
    );
    import(&work, false, 251, "refs/remotes/origin/main");
    git(&work, &token, &["push", "origin", "main"], true);
    let first = app
        .http
        .get(format!("{}/repos/octo/docs/compare/{sha}...main", app.git))
        .bearer_auth(&token)
        .send()
        .unwrap();
    let next = first.headers()["link"]
        .to_str()
        .unwrap()
        .split('>')
        .next()
        .unwrap()
        .trim_start_matches('<')
        .to_owned();
    assert_eq!(
        first.json::<Value>().unwrap()["commits"]
            .as_array()
            .unwrap()
            .len(),
        250
    );
    let last = app
        .http
        .get(next)
        .bearer_auth(&token)
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(last["commits"].as_array().unwrap().len(), 1);
    assert_eq!(
        last["commits"][0]["sha"],
        git(&work, "", &["rev-parse", "main"], true)
    );
}

#[test]
fn real_git_clone_many_heads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = Server::start(&root.join("store"), None);
    let url = format!("{}/acme/site/_git/docs", app.git);
    git(root, "azforge-reader", &["clone", &url, "writer"], true);
    let work = root.join("writer");
    import(&work, true, 60, "refs/remotes/origin/main");
    git(&work, "azforge-writer", &["push", "--all", "origin"], true);
    git(root, "azforge-reader", &["clone", &url, "fresh"], true);
    assert_eq!(
        git(
            &root.join("fresh"),
            "",
            &["rev-parse", "origin/many-59"],
            true
        ),
        git(&work, "", &["rev-parse", "many-59"], true)
    );
}

#[test]
fn real_git_fetch_with_local_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = Server::start(&root.join("store"), None);
    let url = format!("{}/acme/site/_git/docs", app.git);
    for who in ["reader", "writer"] {
        git(root, "azforge-reader", &["clone", &url, who], true);
    }
    let local = root.join("reader");
    import(&local, false, 60, "refs/remotes/origin/main");
    let remote = root.join("writer");
    git(
        &remote,
        "",
        &["commit", "--allow-empty", "-m", "Remote update"],
        true,
    );
    git(&remote, "azforge-writer", &["push", "origin", "main"], true);
    git(
        &local,
        "azforge-reader",
        &[
            "-c",
            "fetch.negotiationAlgorithm=consecutive",
            "fetch",
            "origin",
        ],
        true,
    );
    assert_eq!(
        git(&local, "", &["rev-parse", "origin/main"], true),
        git(&remote, "", &["rev-parse", "HEAD"], true)
    );
}

#[test]
fn accepts_single_gzip_member_and_rejects_trailing_data() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::start(dir.path(), None);
    let url = format!("{}/acme/site/_git/docs/git-upload-pack", app.git);
    let member = |bytes: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    for (encoded, status) in [
        (member(b"0000"), 200),
        ([member(b"00"), member(b"00")].concat(), 400),
    ] {
        let response = app
            .http
            .post(&url)
            .header("content-type", "application/x-git-upload-pack-request")
            .bearer_auth("azforge-reader")
            .header("Content-Encoding", "gzip")
            .body(encoded)
            .send()
            .unwrap();
        assert_eq!(response.status(), status);
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::copy(
        &mut std::io::repeat(0).take(8 * 1024 * 1024 + 1),
        &mut encoder,
    )
    .unwrap();
    let body = encoder.finish().unwrap();
    for (encoding, status) in [("gzip", 400), ("x-gzip", 400), ("unsupported", 415)] {
        let response = app
            .http
            .post(&url)
            .header("content-type", "application/x-git-upload-pack-request")
            .bearer_auth("azforge-reader")
            .header("Content-Encoding", encoding)
            .body(body.clone())
            .send()
            .unwrap();
        assert_eq!(response.status(), status);
    }
}

#[test]
fn environment_precedence_and_blank_settings() {
    let mut cmd = Server::command();
    cmd.envs([
        ("AZFORGE_PORT", "invalid"),
        ("AZFORGE_ADMIN_PORT", "0"),
        (
            "AZFORGE_GITHUB_PUBLIC_URL",
            "https://unused.example.invalid",
        ),
        ("AZFORGE_PUBLIC_URL", "https://shared.example.invalid"),
        ("AZFORGE_AZURE_PUBLIC_URL", ""),
        ("AZFORGE_SHUTDOWN_ON_STDIN_EOF", "true"),
        ("AZFORGE_IN_MEMORY", "true"),
        ("AZFORGE_DATA_DIR", ""),
    ])
    .args([
        "--port",
        "0",
        "--github-public-url",
        "https://override.example.invalid",
    ]);
    let app = Server::launch(cmd);
    let token = app.token(json!({}));
    assert_eq!(
        app.get("/repos/octo/docs", &token, 200)["clone_url"],
        "https://override.example.invalid/octo/docs.git"
    );
    assert_eq!(
        app.get(
            "/acme/site/_apis/git/repositories/docs?api-version=7.0",
            "azforge-reader",
            200
        )["remoteUrl"],
        "https://shared.example.invalid/acme/site/_git/docs"
    );
}

#[test]
fn blank_or_misspelled_identity_variables_are_named_and_rejected() {
    for settings in [
        vec![("azforge_azure_issuer", "private-marker")],
        vec![
            ("AZFORGE_AZURE_ISSUER", ""),
            ("AZFORGE_AZURE_JWKS", ""),
            ("AZFORGE_AZURE_MEMBER", ""),
        ],
        vec![
            ("AZFORGE_AZ_ISSUER", "private-marker"),
            ("AZFORGE_AZ_JWKS", "private-marker"),
            ("AZFORGE_AZ_MEMBER", "private-marker"),
        ],
        vec![("AZFORGE_AZURE_ISSUR", "private-marker")],
        vec![
            ("AZFORGE_GITHUB_APP_PUBLIC_KEY", ""),
            ("AZFORGE_GITHUB_APP_ISSUER", ""),
        ],
        vec![("AZFORGE_AZURE_AUDIENCE", "  ")],
        vec![("AZFORGE_UNKNOWN", "")],
    ] {
        let result = Server::command()
            .envs(settings.clone())
            .args([
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ])
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success() && result.stdout.is_empty());
        assert!(
            settings.iter().any(|(name, _)| message.contains(name))
                && !message.contains("private-marker")
        );
    }
}

#[test]
fn environment_fails_closed_and_never_echoes_values() {
    for name in [
        "AZFORGE_AZURE_ISSUER",
        "AZFORGE_AZURE_MEMBER",
        "AZFORGE_AZURE_CA_FILE",
        "AZFORGE_AZURE_JWKS",
        "AZFORGE_GITHUB_APP_ISSUER",
        "AZFORGE_GITHUB_APP_PUBLIC_KEY",
        "AZFORGE_PORT",
        "AZFORGE_AZURE_PUBLIC_URL",
        "AZFORGE_TOKEN_TTL_SECONDS",
    ] {
        let result = Server::command()
            .env(name, "private-marker")
            .env("AZFORGE_SHUTDOWN_ON_STDIN_EOF", "true")
            .output()
            .unwrap();
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{name}"
        );
        assert!(!String::from_utf8_lossy(&result.stderr).contains("private-marker"));
    }
    let output = Server::command()
        .env("AZFORGE_AZURE_MEMBER", "appid:private-marker:site:read")
        .arg("--help")
        .output()
        .unwrap();
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success()
            && help.contains("AZFORGE_AZURE_MEMBER")
            && !help.contains("private-marker")
    );
}

#[test]
fn public_origin_only_changes_provider_urls() {
    let dir = tempfile::tempdir().unwrap();
    let app = Server::with_args(
        dir.path(),
        None,
        None,
        &[
            "--bind",
            "0.0.0.0",
            "--public-url",
            "https://git.example.invalid:8443/",
        ],
    );
    let token = app.token(json!({}));
    assert_eq!(
        app.get("/repos/octo/docs", &token, 200)["clone_url"],
        "https://git.example.invalid:8443/octo/docs.git"
    );
    assert_eq!(
        app.get(
            "/acme/site/_apis/git/repositories/docs?api-version=7.0",
            "azforge-reader",
            200
        )["remoteUrl"],
        "https://git.example.invalid:8443/acme/site/_git/docs"
    );
    assert_eq!(
        app.admin("/explorer/repos")["repos"][0]["cloneUrl"],
        format!("{}/octo/docs.git", app.git)
    );
    for invalid in [
        "ftp://example.invalid",
        "http://user@example.invalid",
        "http://example.invalid/a",
        "https://example.invalid?x",
        "http://example.invalid#fragment",
    ] {
        assert!(
            !Command::new(env!("CARGO_BIN_EXE_azforge"))
                .args([
                    "serve",
                    "--port",
                    "0",
                    "--admin-port",
                    "0",
                    "--shutdown-on-stdin-eof",
                    "--public-url",
                    invalid
                ])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

#[test]
fn a_push_above_the_chosen_size_is_refused_with_the_reason() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let app = Server::with_args(&store, None, None, &["--max-push-size", "1m"]);
    let token = app.token(json!({}));
    let url = format!("{}/octo/docs.git", app.git);
    let slow = format!("http://{}/octo/docs.git", slow_upload(&app.git));
    git(dir.path(), &token, &["clone", &url, "client"], true);
    let client = dir.path().join("client");
    let mut seed = 1_u64;
    let mut push = |url: &str, branch: &str, size: usize, works: bool| {
        let noise = (0..size / 8).flat_map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed.to_le_bytes()
        });
        std::fs::write(client.join("noise"), noise.collect::<Vec<_>>()).unwrap();
        git(&client, "", &["add", "noise"], true);
        let commit = [
            "-c",
            "user.name=Val",
            "-c",
            "user.email=val@example.invalid",
            "commit",
            "-qm",
            branch,
        ];
        git(&client, "", &commit, true);
        let to = format!("HEAD:refs/heads/{branch}");
        let result = Command::new("git")
            .current_dir(&client)
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args([
                "-c",
                &format!(
                    "http.extraHeader=Authorization: Basic {}",
                    STANDARD.encode(format!("x-access-token:{token}"))
                ),
            ])
            .args(["push", url, &to])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&result.stderr).into_owned();
        assert_eq!(result.status.success(), works, "{said}");
        assert_eq!(said.contains("maximum allowed size"), !works, "{said}");
        let there = git(
            &store.join("gh-docs"),
            "",
            &["branch", "--list", branch],
            true,
        );
        assert_eq!(!there.is_empty(), works);
        if !works {
            git(&client, "", &["reset", "-q", "--hard", "HEAD~1"], true);
        }
    };
    push(&url, "small", 200 << 10, true);
    push(&url, "large", 3 << 20, false);
    // These are still being sent when Git refuses them.
    push(&url, "huge", 64 << 20, false);
    push(&slow, "slow", 8 << 20, false);
    push(&slow, "later", 200 << 10, true);
}

/// Passes connections on, but sends to the server only about 8 MiB a second.
fn slow_upload(server: &str) -> std::net::SocketAddr {
    use std::io::Read;
    use std::net::{Shutdown, TcpListener, TcpStream};
    let server = server.strip_prefix("http://").unwrap().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let mut server = TcpStream::connect(&server).unwrap();
            let (mut back, mut answers) =
                (client.try_clone().unwrap(), server.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut answers, &mut back);
                let _ = back.shutdown(Shutdown::Both);
            });
            std::thread::spawn(move || {
                let mut part = [0; 16 << 10];
                while let Ok(n @ 1..) = client.read(&mut part) {
                    if server.write_all(&part[..n]).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = server.shutdown(Shutdown::Write);
            });
        }
    });
    address
}

#[test]
fn a_push_size_that_makes_no_sense_stops_the_start() {
    let dir = tempfile::tempdir_in(".").unwrap();
    for size in ["0", "-1", "2t", "m", "9999999999g"] {
        let result = Server::command()
            .args([&format!("--max-push-size={size}"), "--data-dir"])
            .arg(dir.path())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{size}");
    }
}
