use super::*;
use std::fs;

pub(super) fn serve(root: &Path, kind: &str, source: &Path) -> Server {
    Server::with_args(
        &root.join("data"),
        None,
        None,
        &[
            "--import",
            "azure:garden/web/guide",
            kind,
            source.to_str().unwrap(),
        ],
    )
}

pub(super) fn clone_into(server: &Server, dir: &Path, name: &str) -> String {
    let url = format!("{}/garden/web/_git/guide", server.git);
    git(dir, "azforge-writer", &["clone", &url, name], true);
    git(&dir.join(name), "", &["rev-parse", "HEAD"], true)
}

#[test]
fn folder_import_with_linked_disposable_store() {
    let temp = tempfile::tempdir_in(".").unwrap();
    let root = temp.path();
    let source = root.join("pages");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("page"), "fern").unwrap();
    fs::create_dir(root.join("temp")).unwrap();
    let link = root.join("linked");
    #[cfg(unix)]
    std::os::unix::fs::symlink("temp", &link).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd.exe")
            .current_dir(root)
            .args(["/d", "/c", "mklink", "/J", "linked", "temp"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut cmd = Server::command();
    cmd.env("TMPDIR", &link)
        .env("TMP", &link)
        .env("TEMP", &link)
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
            "--import",
            "azure:garden/web/guide",
            "--folder",
        ])
        .arg(&source);
    let app = Server::launch(cmd);
    clone_into(&app, root, "copy");
    assert_eq!(fs::read_to_string(root.join("copy/page")).unwrap(), "fern");
    drop(app);
    assert!(fs::read_dir(root.join("temp")).unwrap().next().is_none());
}

#[test]
fn folder_snapshot_is_reproducible_and_never_replaces_a_push() {
    let temp = tempfile::tempdir_in(".").unwrap();
    let root = temp.path();
    let source = root.join("pages");
    fs::create_dir_all(source.join(".git")).unwrap();
    fs::write(source.join(".git/config"), "ignored").unwrap();
    fs::create_dir(source.join("garden")).unwrap();
    let bytes = [0, 1, 2, 255];
    fs::write(source.join("garden/fern page"), bytes).unwrap();
    let server = serve(root, "--folder", &source);
    let sha = clone_into(&server, root, "first");
    let first = root.join("first");
    assert_eq!(fs::read(first.join("garden/fern page")).unwrap(), bytes);
    assert_eq!(git(&first, "", &["ls-files"], true), "garden/fern page");
    git(&first, "", &["commit", "--allow-empty", "-m", "new"], true);
    git(&first, "azforge-writer", &["push"], true);
    let pushed = git(&first, "", &["rev-parse", "HEAD"], true);
    drop(server);
    let cfg = root.join("azforge.toml");
    fs::write(
        &cfg,
        "[[github]]\nowner='fern'\ninstallation=17\nrepositories=[{name='guide',folder='pages'}]",
    )
    .unwrap();
    let app = Server::with_args(
        &root.join("data"),
        None,
        None,
        &["--config", cfg.to_str().unwrap()],
    );
    let token = app
        .http
        .post(format!("{}/app/installations/17/access_tokens", app.git))
        .bearer_auth("azforge-app")
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(
        app.get(
            "/repos/fern/guide/commits",
            token["token"].as_str().unwrap(),
            200
        )[0]["sha"],
        sha
    );
    drop(app);
    fs::remove_dir_all(&source).unwrap();
    assert_eq!(
        clone_into(&serve(root, "--folder", &source), root, "second"),
        pushed
    );
}

#[test]
fn refuse_overlapping_data_directory_before_touching_the_source() {
    let root = tempfile::tempdir_in(".").unwrap();
    let store = root.path().join("data");
    let status = Server::command()
        .args(["--import", "github:fern/guide", "--folder"])
        .arg(root.path())
        .arg("--data-dir")
        .arg(&store)
        .arg("--shutdown-on-stdin-eof")
        .output()
        .unwrap();
    assert!(!status.status.success());
    assert!(!store.exists());
}

#[cfg(unix)]
#[test]
fn links_cannot_import_files_outside_the_snapshot() {
    let temp = tempfile::tempdir_in(".").unwrap();
    let root = temp.path();
    let source = root.join("pages");
    fs::create_dir(&source).unwrap();
    fs::write(root.join("outside"), "outside").unwrap();
    std::os::unix::fs::symlink("../outside", source.join("link")).unwrap();
    let result = Server::command()
        .args(["--import", "azure:garden/web/guide", "--folder"])
        .arg(&source)
        .arg("--data-dir")
        .arg(root.join("data"))
        .arg("--shutdown-on-stdin-eof")
        .output()
        .unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
    fs::remove_file(source.join("link")).unwrap();
    fs::write(source.join("page"), "fern").unwrap();
    clone_into(&serve(root, "--folder", &source), root, "ok");
    assert_eq!(fs::read_to_string(root.join("ok/page")).unwrap(), "fern");
}
