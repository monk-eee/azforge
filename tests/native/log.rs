//! A script that starts Azforge and never reads stderr must not freeze it.

use super::*;
use std::{
    fs,
    io::{Read, Write},
    sync::mpsc,
};

/// Starts with a stderr pipe that nobody reads. A server that hangs before its
/// first line fails the test instead of hanging it.
fn start_unread(mut cmd: Command) -> (Server, std::io::PipeReader) {
    let (log, output) = std::io::pipe().unwrap();
    cmd.stderr(output);
    let (done, ready) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(Server::launch(cmd));
    });
    let app = ready.recv_timeout(Duration::from_secs(120)).unwrap();
    (app, log)
}

/// A stderr that is full from the start and stays full until it is dropped.
fn full_pipe() -> (std::io::PipeReader, std::io::PipeWriter) {
    let (log, output) = std::io::pipe().unwrap();
    let mut filler = output.try_clone().unwrap();
    let written = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = written.clone();
    std::thread::spawn(move || {
        while filler.write_all(b"x").is_ok() {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    // Full once the filler stops getting anywhere. It takes any room that
    // appears later, too.
    let mut before = usize::MAX;
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let now = written.load(std::sync::atomic::Ordering::Relaxed);
        if now > 0 && now == before {
            return (log, output);
        }
        before = now;
    }
}

#[test]
fn a_full_pipe_stops_neither_a_start_nor_the_exit_of_a_failed_one() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    for name in ["one", "two", "three"] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(root.join(name).join("README.md"), "# Fern\n").unwrap();
    }
    let config = |last: &str| {
        let rows = ["one", "two", last]
            .map(|name| format!("{{ name = \"{name}\", folder = \"{name}\" }}"))
            .join(", ");
        format!("[[github]]\nowner = \"fern\"\ninstallation = 17\nrepositories = [{rows}]\n")
    };
    // A start, an import that fails after the others, and a rejected option.
    for (last, port, code) in [("three", "0", 0), ("missing", "0", 1), ("three", "x", 2)] {
        let store = root.join(format!("store-{code}"));
        fs::write(root.join("azforge.toml"), config(last)).unwrap();
        let (log, output) = full_pipe();
        let mut cmd = Server::command();
        cmd.current_dir(root)
            .args(["--config", "azforge.toml", "--data-dir"])
            .arg(&store)
            .args(["--port", port, "--admin-port", "0"])
            .arg("--shutdown-on-stdin-eof")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(output);
        let mut child = cmd.spawn().unwrap();
        // Let go of our copy of the pipe.
        drop(cmd);
        let mut stdout = child.stdout.take().unwrap();
        if code == 0 {
            let (done, ready) = mpsc::channel();
            std::thread::spawn(move || {
                let mut first = [0];
                let _ = done.send(stdout.read_exact(&mut first).map(|()| first));
            });
            let first = ready.recv_timeout(Duration::from_secs(60)).unwrap();
            assert_eq!(&first.unwrap(), b"{");
            drop(child.stdin.take());
        }
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > Duration::from_secs(15) {
                child.kill().unwrap();
                panic!("still running with a full stderr, expected exit code {code}");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(code));
        let imported = fs::read_dir(&store).map_or(0, |entries| {
            entries
                .filter(|entry| entry.as_ref().unwrap().path().join("HEAD").exists())
                .count()
        });
        assert_eq!(imported, [3, 2, 0][code as usize]);
        drop(log);
    }
}

fn stop(mut app: Server) {
    drop(app.child.stdin.take());
    let started = std::time::Instant::now();
    while app.child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(30) {
            app.child.kill().unwrap();
            panic!("the server did not stop");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn many_imports_start_and_leave_one_summary() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    fs::create_dir(root.join("pages")).unwrap();
    fs::write(root.join("pages/README.md"), "# Fern\n").unwrap();
    // At a line each, more than a Windows pipe holds.
    let repositories = (0..240)
        .map(|i| format!("{{ name = \"guide-{i}\", folder = \"pages\" }}"))
        .collect::<Vec<_>>()
        .join(",\n");
    fs::write(
        root.join("azforge.toml"),
        format!("[[azure]]\norganization = \"garden\"\nproject = \"web\"\nsample_logins = true\nrepositories = [{repositories}]\n"),
    )
    .unwrap();
    for expected in ["Imported 240 repositories\n", ""] {
        let mut cmd = Server::command();
        cmd.current_dir(root)
            .args(["--config", "azforge.toml", "--data-dir", "store"])
            .args([
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ]);
        let (app, mut log) = start_unread(cmd);
        stop(app);
        let mut text = String::new();
        log.read_to_string(&mut text).unwrap();
        // An import that takes over a second also reports its progress.
        let text: String = text
            .split_inclusive('\n')
            .filter(|line| !line.starts_with("Import: "))
            .collect();
        assert_eq!(text, expected);
    }
}

#[test]
fn repeated_errors_nobody_reads_block_neither_requests_nor_shutdown() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let mut cmd = Server::command();
    cmd.args([
        "--port",
        "0",
        "--admin-port",
        "0",
        "--shutdown-on-stdin-eof",
    ])
    .arg("--data-dir")
    .arg(dir.path());
    let (app, mut log) = start_unread(cmd);
    fs::write(
        dir.path().join("az-site/refs/heads/damaged"),
        "not a commit\n",
    )
    .unwrap();
    let path = "/acme/site/_apis/git/repositories/docs/refs?api-version=7.1";
    // Each request logs a line, more than a pipe holds: 4 KiB on Windows and
    // 64 KiB on Linux.
    for _ in 0..1500 {
        app.get(path, "azforge-reader", 500);
    }
    assert_eq!(app.admin("/health")["status"], "ok");
    stop(app);
    let mut text = String::new();
    log.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("Git repository read failed"), "{text}");
}
