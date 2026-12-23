use super::*;
use std::fs;

fn source(root: &Path) -> (std::path::PathBuf, String) {
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let run = |args: &[&str]| git(&work, "", args, true);
    run(&["init", "-b", "trunk"]);
    fs::write(work.join("fern"), "garden").unwrap();
    run(&["add", "fern"]);
    run(&["commit", "-m", "fern"]);
    let base = run(&["rev-parse", "HEAD"]);
    run(&["tag", "-a", "release", "-m", "garden"]);
    run(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{base},module"),
    ]);
    run(&["commit", "-m", "gitlink"]);
    run(&["branch", "garden"]);
    let sha = run(&["rev-parse", "HEAD"]);
    run(&["clone", "--no-local", "--bare", ".", "../guide.git"]);
    let bare = root.join("guide.git");
    git(&bare, "", &["pack-refs", "--all"], true);
    git(&bare, "", &["branch", "loose"], true);
    (bare, sha)
}

fn fails(root: &Path, source: &Path) {
    let result = Server::command()
        .args(["--import", "azure:garden/web/guide", "--bare"])
        .arg(source)
        .arg("--data-dir")
        .arg(root.join("data"))
        .arg("--shutdown-on-stdin-eof")
        .output()
        .unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
}

#[test]
fn bare_import_keeps_history_packed_and_loose_refs_without_source_settings() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let (bare, sha) = source(root);
    let tag = git(&bare, "", &["rev-parse", "release"], true);
    // Git refuses to operate in this source if the importer reads its config.
    fs::write(bare.join("config"), "[invalid\n").unwrap();
    fs::create_dir_all(bare.join("hooks")).unwrap();
    fs::write(bare.join("hooks/pre-receive"), "#!/bin/sh\nexit 1\n").unwrap();
    let app = import::serve(root, "--bare", &bare);
    #[cfg(windows)]
    {
        let imported = fs::read_dir(root.join("data"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.join("azforge-fixture").is_file())
            .unwrap();
        assert!(!imported.join("refs/heads/loose").exists());
        assert!(bare.join("refs/heads/loose").is_file());
    }
    assert_eq!(import::clone_into(&app, root, "copy"), sha);
    let work = root.join("copy");
    let run = |args: &[&str]| git(&work, "azforge-writer", args, true);
    assert_eq!(run(&["branch", "--show-current"]), "trunk");
    for name in ["origin/garden", "origin/loose"] {
        assert_eq!(run(&["rev-parse", name]), sha);
    }
    assert_eq!(run(&["rev-parse", "release"]), tag);
    assert!(run(&["ls-tree", "HEAD", "module"]).starts_with("160000 commit "));
    run(&["commit", "--allow-empty", "-m", "new"]);
    run(&["push"]);
    let pushed = run(&["rev-parse", "HEAD"]);
    drop(app);
    assert_eq!(
        fs::read_to_string(bare.join("config")).unwrap(),
        "[invalid\n"
    );
    fs::remove_dir_all(&bare).unwrap();
    assert_eq!(
        import::clone_into(&import::serve(root, "--bare", &bare), root, "restart"),
        pushed
    );
}

#[test]
fn incomplete_sources_are_never_published_and_retry_cleanly() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let (bare, sha) = source(root);
    fails(root, &root.join("work"));
    fails(root, &root.join("work/.git"));
    git(
        root,
        "",
        &["-C", "work", "worktree", "add", "--detach", "../linked"],
        true,
    );
    fails(root, &root.join("linked"));
    git(
        root,
        "",
        &[
            "clone",
            "--no-local",
            "--depth=1",
            "--bare",
            "work",
            "short.git",
        ],
        true,
    );
    fails(root, &root.join("short.git"));
    git(
        root,
        "",
        &["-C", "work", "config", "uploadpack.allowFilter", "true"],
        true,
    );
    git(
        root,
        "",
        &[
            "clone",
            "--no-local",
            "--filter=blob:none",
            "--bare",
            "work",
            "partial.git",
        ],
        true,
    );
    fails(root, &root.join("partial.git"));
    for path in [
        "shallow",
        "objects/pack/pack-sample.promisor",
        "objects/info/alternates",
        "commondir",
    ] {
        let marker = bare.join(path);
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, &sha).unwrap();
        fails(root, &bare);
        fs::remove_file(marker).unwrap();
    }
    let stale = root.join("data/.seed-interrupted");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("azforge-pending"), "import-1").unwrap();
    fs::write(stale.join("HEAD"), "partial").unwrap();
    let server = import::serve(root, "--bare", &bare);
    assert_eq!(import::clone_into(&server, root, "retry"), sha);
    assert!(!stale.exists());
}
