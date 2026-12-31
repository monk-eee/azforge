use super::*;
use std::fs;

pub(super) fn failure(root: &Path, args: &[&str]) -> String {
    let result = Server::command()
        .current_dir(root)
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--data-dir",
            "store",
            "--shutdown-on-stdin-eof",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
    String::from_utf8(result.stderr).unwrap()
}

#[cfg(windows)]
#[test]
fn unsupported_git_is_refused_before_writing_data() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let start = || {
        let result = Server::command()
            .current_dir(root)
            .env("PATH", fs::canonicalize(&bin).unwrap())
            .args(["--port", "0", "--admin-port", "0", "--data-dir", "store"])
            .arg("--shutdown-on-stdin-eof")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!result.status.success() && result.stdout.is_empty());
        assert!(!root.join("store").exists());
        String::from_utf8(result.stderr).unwrap()
    };
    let msg = start();
    assert!(
        msg.contains("2.48.1") && msg.contains("no git.exe"),
        "{msg}"
    );
    // A stand-in git.exe that prints the file beside it.
    let source = root.join("git.rs");
    fs::write(
        &source,
        "fn main() { let exe = std::env::current_exe().unwrap(); \
         print!(\"{}\", std::fs::read_to_string(exe.with_file_name(\"version\")).unwrap()) }",
    )
    .unwrap();
    let built = Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(bin.join("git.exe"))
        .status()
        .unwrap();
    assert!(built.success());
    for (version, expected) in [
        (
            "git version 2.48.0.windows.1\n",
            "found git version 2.48.0.windows.1",
        ),
        ("git version unknown\n", "can't be read"),
    ] {
        fs::write(bin.join("version"), version).unwrap();
        let msg = start();
        assert!(msg.contains("2.48.1") && msg.contains(expected), "{msg}");
    }
}

#[test]
fn config_diagnostics_locate_unknown_keys_without_showing_values() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let path = dir.path().join("garden.toml");
    fs::write(&path, "[[github]]\n  ownr = 'do-not-print'\n").unwrap();
    let msg = failure(dir.path(), &["--config", "garden.toml"]);
    assert!(
        msg.contains("garden.toml:2:3") && msg.contains("ownr") && !msg.contains("do-not-print"),
        "{msg}"
    );
    fs::write(
        path,
        "[[github]]\nowner='fern'\ninstallation='do-not-print'\n",
    )
    .unwrap();
    let msg = failure(dir.path(), &["--config", "garden.toml"]);
    assert!(
        msg.contains("garden.toml:3:") && !msg.contains("do-not-print"),
        "{msg}"
    );
}

#[test]
fn missing_config_names_the_file() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let msg = failure(dir.path(), &["--config", "missing.toml"]);
    assert!(
        msg.contains("missing.toml") && !msg.contains("Os {"),
        "{msg}"
    );
}

fn admin_status(app: &Server, path: &str, token: Option<&str>) -> reqwest::blocking::Response {
    let request = app.http.get(format!("{}{path}", app.admin));
    match token {
        Some(token) => request.bearer_auth(token),
        None => request,
    }
    .send()
    .unwrap()
}

/// Reads Azforge's log until the line that says where the admin token is.
fn token_line(stderr: &mut impl BufRead) -> String {
    let mut line = String::new();
    while !line.contains("admin API token") {
        line.clear();
        assert_ne!(
            stderr.read_line(&mut line).unwrap(),
            0,
            "no admin token line"
        );
    }
    line.trim_end().to_owned()
}

#[test]
fn the_admin_api_needs_the_token_from_azforge_admin_token() {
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
    .arg(dir.path().join("store"))
    .stderr(Stdio::piped());
    let mut app = Server::launch(cmd);
    let stderr = app.child.stderr.take().unwrap();
    assert!(!dir.path().join("store/admin-token").exists());
    for path in ["/healthz", "/readyz"] {
        assert_eq!(admin_status(&app, path, None).status(), 200, "{path}");
    }
    let wrong = "azadm_wrong_0123456789abcdef0123456789abcdef";
    for path in ["/health", "/status", "/explorer/repos", "/missing"] {
        let refused = admin_status(&app, path, None);
        assert_eq!(refused.status(), 401, "{path}");
        let challenge = refused.headers()["www-authenticate"].to_str().unwrap();
        assert_eq!(challenge, r#"Bearer realm="azforge admin""#, "{path}");
        let refused = admin_status(&app, path, Some(wrong));
        assert_eq!(refused.status(), 401, "{path}");
        let challenge = refused.headers()["www-authenticate"].to_str().unwrap();
        assert!(challenge.contains(r#"error="invalid_token""#), "{path}");
        let body = refused.text().unwrap();
        assert!(body.contains("AZFORGE_ADMIN_TOKEN") && !body.contains(ADMIN_TOKEN));
    }
    for path in ["/health", "/status", "/explorer/repos"] {
        assert_eq!(admin_status(&app, path, Some(ADMIN_TOKEN)).status(), 200);
    }
    drop(app);
    // A chosen token needs no line in the log, and the token never appears there.
    let mut log = String::new();
    std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut log).unwrap();
    assert!(log.is_empty(), "{log}");
}

#[test]
fn admin_token_settings_are_checked_before_serving() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let secret = "do not print this value, which is long but has spaces";
    let file = root.join("token");
    fs::write(&file, format!("{ADMIN_TOKEN}\n")).unwrap();
    let file = file.to_str().unwrap();
    for (variables, args, code, expected) in [
        (
            vec![("AZFORGE_ADMIN_TOKEN", "")],
            vec![],
            2,
            "AZFORGE_ADMIN_TOKEN is invalid",
        ),
        (
            vec![("AZFORGE_ADMIN_TOKEN", " ")],
            vec![],
            2,
            "AZFORGE_ADMIN_TOKEN is invalid",
        ),
        (
            vec![("AZFORGE_ADMIN_TOKEN", secret)],
            vec![],
            2,
            "AZFORGE_ADMIN_TOKEN is invalid",
        ),
        (
            vec![
                ("AZFORGE_ADMIN_TOKEN", ADMIN_TOKEN),
                ("AZFORGE_ADMIN_TOKEN_FILE", file),
            ],
            vec![],
            2,
            "set AZFORGE_ADMIN_TOKEN or AZFORGE_ADMIN_TOKEN_FILE, not both",
        ),
        (
            vec![("AZFORGE_ADMIN_TOKEN_FILE", "")],
            vec![],
            2,
            "AZFORGE_ADMIN_TOKEN_FILE is invalid",
        ),
        (
            vec![],
            vec!["--admin-token-file", "missing"],
            1,
            "could not read the admin token",
        ),
    ] {
        let mut cmd = Server::command();
        cmd.env_remove("AZFORGE_ADMIN_TOKEN");
        for (name, value) in &variables {
            cmd.env(name, value);
        }
        let result = cmd
            .current_dir(root)
            .args(["--port", "0", "--admin-port", "0", "--data-dir", "store"])
            .args(&args)
            .arg("--shutdown-on-stdin-eof")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let msg = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(code), "{msg}");
        assert!(result.stdout.is_empty());
        assert!(msg.contains(expected), "{msg}");
        assert!(!msg.contains(secret) && !msg.contains(ADMIN_TOKEN), "{msg}");
        if code == 2 {
            assert!(!root.join("store").exists(), "{msg}");
        }
    }
}

#[test]
fn a_generated_admin_token_is_kept_in_the_data_directory() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let start = || {
        let mut cmd = Server::command();
        cmd.env_remove("AZFORGE_ADMIN_TOKEN")
            .args([
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ])
            .arg("--data-dir")
            .arg(&store)
            .stderr(Stdio::piped());
        let mut app = Server::launch(cmd);
        let mut stderr = BufReader::new(app.child.stderr.take().unwrap());
        let line = token_line(&mut stderr);
        let token = fs::read_to_string(store.join("admin-token")).unwrap();
        assert!(token.starts_with("azadm_"), "a generated token");
        assert!(
            line.contains("admin-token") && !line.contains(&token),
            "{line}"
        );
        assert_eq!(admin_status(&app, "/status", None).status(), 401);
        assert_eq!(admin_status(&app, "/status", Some(&token)).status(), 200);
        drop(app);
        token
    };
    assert_eq!(start(), start());
}

#[test]
fn without_a_data_directory_the_admin_token_is_temporary() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let file = dir.path().join("token");
    fs::write(&file, ADMIN_TOKEN).unwrap();
    let mut generated = None;
    for chosen in [false, true] {
        let mut cmd = Server::command();
        cmd.env_remove("AZFORGE_ADMIN_TOKEN")
            .args([
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ])
            .stderr(Stdio::piped());
        if chosen {
            cmd.arg("--admin-token-file").arg(&file);
        }
        let mut app = Server::launch(cmd);
        let token = if chosen {
            ADMIN_TOKEN.to_owned()
        } else {
            let mut stderr = BufReader::new(app.child.stderr.take().unwrap());
            let line = token_line(&mut stderr);
            let path = Path::new(line.split_once(" is in ").unwrap().1).to_owned();
            let token = fs::read_to_string(&path).unwrap();
            assert!(
                token.starts_with("azadm_") && !line.contains(&token),
                "{line}"
            );
            generated = Some(path);
            token
        };
        assert_eq!(admin_status(&app, "/status", None).status(), 401);
        assert_eq!(admin_status(&app, "/status", Some(&token)).status(), 200);
        drop(app);
    }
    // The generated token goes with the instance.
    assert!(!generated.unwrap().exists());
}

#[test]
fn github_dot_repositories_are_not_path_segments() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    for target in ["github:fern/.", "github:fern/..", "azure:garden/web/.docs"] {
        let msg = failure(root, &["--import", target, "--folder", "pages"]);
        assert!(msg.contains("invalid"), "{msg}");
    }
    let file = root.join("garden.toml");
    fs::write(&file,"[[github]]\nowner='fern'\ninstallation=42\nrepositories=[{name='.github'},{name='.tools'}]").unwrap();
    let app = Server::with_args(
        &root.join("data"),
        None,
        None,
        &["--config", file.to_str().unwrap()],
    );
    let token = app.token(json!({}));
    for name in [".github", ".tools"] {
        assert_eq!(
            app.get(&format!("/repos/fern/{name}"), &token, 200)["name"],
            name
        );
    }
}

#[test]
fn exact_refs_preserve_spelling_and_find_packed_only_names() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    drop(Server::start(root, None));
    let repo = root.join("gh-docs");
    let head = git(&repo, "", &["rev-parse", "main"], true);
    let other = git(&repo, "", &["rev-parse", "preview"], true);
    let long = "x".repeat(260);
    let mut packed = String::new();
    for kind in ["heads", "tags"] {
        fs::create_dir_all(repo.join(format!("refs/{kind}/Group"))).unwrap();
        for name in ["Group/Loose", "Caf\u{e9}"] {
            fs::write(
                repo.join(format!("refs/{kind}/{name}")),
                format!("{head}\n"),
            )
            .unwrap();
        }
        for name in ["Group./packed", "Group/loose", "aux", "a|b", &long, "zz\"q"] {
            packed.push_str(&format!("{other} refs/{kind}/{name}\n"));
        }
    }
    fs::write(repo.join("packed-refs"), packed).unwrap();
    let app = Server::start(root, None);
    let token = app.token(json!({}));
    for (kind, query, rows) in [("heads", "branch", "branches"), ("tags", "tag", "tags")] {
        for (name, sha) in [
            ("Group/Loose", Some(&head)),
            ("Group./Loose", None),
            ("Group./packed", Some(&other)),
            ("Caf\u{e9}", Some(&head)),
            ("Cafe\u{301}", None),
            ("GROUP/Loose", None),
            ("Group/LOOSE", None),
            ("Group/loose", Some(&other)),
            ("a|b", Some(&other)),
            ("aux", Some(&other)),
            ("zz\"q", Some(&other)),
            (&long, Some(&other)),
            ("a|missing", None),
            ("con", None),
            (&"y".repeat(260), None),
        ] {
            let data = app.admin(&format!("/explorer/repos/gh-docs/refs?{query}={name}"));
            let expected = sha.map_or(json!([]), |id| json!([{"name":name,"sha":id}]));
            assert_eq!(data[rows], expected, "{name}");
            let result = app.get(
                &format!("/repos/octo/docs/git/ref/{kind}/{name}"),
                &token,
                if sha.is_some() { 200 } else { 404 },
            );
            if let Some(id) = sha {
                assert_eq!(result["object"]["sha"], *id);
            }
        }
    }
}

#[test]
fn one_failed_seed_does_not_cancel_other_repositories() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    fs::create_dir(root.join("pages")).unwrap();
    fs::write(root.join("pages/doc"), "garden").unwrap();
    fs::write(root.join("garden.toml"),"[[github]]\nowner='fern'\ninstallation=42\nrepositories=[{name='missing',folder='absent'},{name='ok',folder='pages'}]").unwrap();
    let msg = failure(root, &["--config", "garden.toml"]);
    assert!(
        msg.contains("/fern/missing.git") && msg.contains("absent"),
        "{msg}"
    );
    assert!(
        fs::read_dir(root.join("store")).unwrap().any(|entry| entry
            .unwrap()
            .path()
            .join("azforge-fixture")
            .is_file())
    );
}

#[test]
fn bare_failure_identifies_the_relative_path() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    git(root, "", &["init", "--bare", "guide.git"], true);
    fs::write(root.join("guide.git/refs/heads/pending.lock"), "").unwrap();
    let msg = failure(
        root,
        &["--import", "github:fern/guide", "--bare", "guide.git"],
    );
    assert!(
        msg.replace('\\', "/").contains("refs/heads/pending.lock"),
        "{msg}"
    );
}

fn link(root: &Path, from: &str, to: &str) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, root.join(from)).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd.exe")
            .current_dir(root)
            .args(["/d", "/c", "mklink", "/J", &from.replace('/', "\\"), to])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn linked_parents_are_resolved_but_not_the_source_or_its_children() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("real/pages")).unwrap();
    fs::write(root.join("real/pages/guide"), "garden").unwrap();
    link(root, "alias", "real");
    let args = ["--import", "github:fern/guide", "--folder", "alias"];
    assert!(failure(root, &args).contains("alias"));
    link(root, "real/pages/nested", "real");
    let msg = failure(
        root,
        &["--import", "github:fern/guide", "--folder", "real/pages"],
    );
    assert!(msg.contains("nested"), "{msg}");
    #[cfg(windows)]
    fs::remove_dir(root.join("real/pages/nested")).unwrap();
    #[cfg(unix)]
    fs::remove_file(root.join("real/pages/nested")).unwrap();
    let server = import::serve(root, "--folder", &root.join("alias/pages"));
    import::clone_into(&server, root, "copy");
    assert_eq!(
        fs::read_to_string(root.join("copy/guide")).unwrap(),
        "garden"
    );
}

#[test]
fn restart_does_not_inspect_either_import_source() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    fs::create_dir(root.join("pages")).unwrap();
    fs::write(root.join("pages/doc"), "garden").unwrap();
    git(
        root,
        "",
        &["init", "--bare", "-b", "main", "guide.git"],
        true,
    );
    let file = root.join("garden.toml");
    fs::write(&file,"[[github]]\nowner='fern'\ninstallation=42\nrepositories=[{name='doc',folder='pages'},{name='guide',bare='guide.git'}]").unwrap();
    let launch = || {
        Server::with_args(
            &root.join("data"),
            None,
            None,
            &[
                "--config",
                file.to_str().unwrap(),
                "--tls-generate",
                "--tls-self-signed",
                "--tls-export",
                root.join("trust.pem").to_str().unwrap(),
            ],
        )
    };
    drop(launch());
    for name in ["pages", "guide.git"] {
        fs::remove_dir_all(root.join(name)).unwrap();
        link(root, name, "data");
        assert_eq!(
            launch().admin("/explorer/repos")["repos"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

#[cfg(unix)]
#[test]
fn folder_clone_preserves_owner_execute_and_case() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let source = root.join("pages");
    fs::create_dir(&source).unwrap();
    for (name, mode) in [("build.sh", 0o700), ("not-executable", 0o611)] {
        let path = source.join(name);
        fs::write(&path, "#!/bin/sh\nprintf 'ran'\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fs::write(source.join("Guide"), "upper").unwrap();
    let case_sensitive = !source.join("guide").exists();
    if case_sensitive {
        fs::write(source.join("guide"), "lower").unwrap();
    }
    // Route through macOS's linked /tmp but keep all files in the checkout.
    #[cfg(target_os = "macos")]
    let source =
        Path::new("/tmp/../..").join(source.canonicalize().unwrap().strip_prefix("/").unwrap());
    import::clone_into(&import::serve(root, "--folder", &source), root, "copy");
    let copy = root.join("copy");
    assert_eq!(
        Command::new(copy.join("build.sh")).output().unwrap().stdout,
        b"ran"
    );
    assert_eq!(
        fs::metadata(copy.join("not-executable"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    assert_eq!(fs::read(copy.join("Guide")).unwrap(), b"upper");
    if case_sensitive {
        assert_eq!(fs::read(copy.join("guide")).unwrap(), b"lower");
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "large synthetic import; run separately on a hosted Linux runner"]
fn folder_blob_over_four_gib() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let source = root.join("pages");
    fs::create_dir(&source).unwrap();
    let size = (1u64 << 32) + 1;
    fs::File::create(source.join("large"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let app = import::serve(root, "--folder", &source);
    let rows = app.admin("/explorer/repos");
    let repo = root
        .join("data")
        .join(rows["repos"][0]["id"].as_str().unwrap());
    assert_eq!(
        git(&repo, "", &["cat-file", "-s", "HEAD:large"], true),
        size.to_string()
    );
}

#[cfg(unix)]
#[test]
fn special_files_fail_with_source_location() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages/sub")).unwrap();
    let path = root.join("pages/sub/pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let args = ["--import", "github:fern/guide", "--folder", "pages"];
    assert!(failure(root, &args).contains("sub/pipe"));
    fs::remove_file(path).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(root.join("pages/sub/sock")).unwrap();
    assert!(failure(root, &args).contains("sub/sock"));
}
