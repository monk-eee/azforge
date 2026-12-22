use super::*;
use std::io::Write;

fn load(root: &Path, data: &[u8]) {
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["--git-dir=.", "fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn commit_detail_uses_three_hundred_files_unless_client_sets_size() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    for count in [31, 300, 301] {
        let mut data = format!(
            "commit refs/heads/files{count}\ncommitter Val <val@example.invalid> 1700000000 +0000\ndata 1\nx\n"
        );
        for i in 0..count {
            data.push_str(&format!("M 100644 inline file{i}\ndata 1\nx\n"));
        }
        load(&dir.path().join("gh-docs"), data.as_bytes());
        let path = format!("/repos/octo/docs/commits/files{count}");
        let response = app
            .http
            .get(format!("{}{path}", app.git))
            .bearer_auth(&token)
            .send()
            .unwrap();
        assert_eq!(response.headers().contains_key("link"), count == 301);
        let row: Value = response.json().unwrap();
        assert_eq!(row["files"].as_array().unwrap().len(), count.min(300));
        if count == 301 {
            load(&dir.path().join("az-site"), data.as_bytes());
            let response=app.get(&format!("/acme/site/_apis/git/repositories/docs/commits/{}/changes?top=300&skip=1&api-version=7.1",row["sha"].as_str().unwrap()),"azforge-reader",200);
            assert_eq!(response["changeCounts"]["Add"], 301);
            assert_eq!(response["changes"].as_array().unwrap().len(), 300);
            assert_eq!(
                response["changes"][0]["item"]["path"],
                format!("/{}", row["files"][1]["filename"].as_str().unwrap())
            );
            let second = app.get(&format!("{path}?page=2"), &token, 200);
            assert_eq!(second["files"].as_array().unwrap().len(), 1);
            assert_ne!(second["files"][0], row["files"][0]);
            app.get(&format!("{path}?per_page=101"), &token, 400);
        }
    }
}

#[test]
fn history_matches_whole_identities_not_suffixes_or_patterns() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    load(&dir.path().join("gh-docs"),b"commit refs/heads/names\ncommitter Val <123+val@users.noreply.github.com> 1700000001 +0000\ndata 1\nx\n");
    let token = app.token(json!({}));
    for (name, count) in [
        ("Al", 0),
        ("V.l", 0),
        ("val", 1),
        ("123%2Bval@users.noreply.github.com", 1),
    ] {
        let rows = app.get(
            &format!("/repos/octo/docs/commits?sha=names&author={name}"),
            &token,
            200,
        );
        assert_eq!(rows.as_array().unwrap().len(), count, "{name}");
    }
}

#[test]
fn since_filters_commit_time_before_paging_even_across_an_older_tip() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let data=b"commit refs/heads/skew\ncommitter Val <val@example.invalid> 1700000000 +0000\ndata 1\nx\nfrom refs/heads/preview\n";
    for store in ["gh-docs", "az-site"] {
        load(&dir.path().join(store), data);
    }
    let token = app.token(json!({}));
    let date = "2023-11-14T22:13:20.500Z";
    let gh = app.get(
        &format!("/repos/octo/docs/commits?sha=skew&since={date}&per_page=1"),
        &token,
        200,
    );
    assert_eq!(gh[0]["commit"]["message"], "Preview");
    let az=app.get(&format!("/acme/site/_apis/git/repositories/docs/commits?api-version=7.1&version=skew&fromDate={date}"),"azforge-reader",200);
    assert_eq!(az["count"], 1);
    assert_eq!(az["value"][0]["comment"], "Preview");
}

#[test]
fn invalid_git_text_does_not_discard_other_rows() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let data=b"commit refs/heads/odd\ncommitter V\xffl <val@example.invalid> 1700000001 +0000\ndata 2\nx\xff\nfrom refs/heads/main\nM 100644 inline odd\xff\ndata 1\nx\nM 100644 inline odd\xef\xbf\xbd\ndata 1\ny\n";
    for store in ["gh-docs", "az-site"] {
        load(&dir.path().join(store), data);
    }
    let token = app.token(json!({}));
    let rows = app.get("/repos/octo/docs/commits?sha=odd", &token, 200);
    assert_eq!(rows[1]["commit"]["message"], "Seed docs");
    let row = app.get("/repos/octo/docs/commits/odd", &token, 200);
    assert_eq!(row["files"][0]["filename"], "odd�");
    let sha = row["sha"].as_str().unwrap();
    let azure = app.get(
        &format!(
            "/acme/site/_apis/git/repositories/docs/commits/{sha}?changeCount=5&api-version=7.1"
        ),
        "azforge-reader",
        200,
    );
    assert_eq!(azure["changes"][0]["item"]["path"], "/odd�");
    let explorer = app.admin(&format!("/explorer/repos/gh-docs/commits?sha={sha}"));
    assert_eq!(explorer["commits"][0]["subject"], "x�");
    assert_eq!(explorer["commits"][0]["author"], "V�l");
    let tree = app.admin(&format!("/explorer/repos/gh-docs/tree?sha={sha}"));
    let matches: Vec<_> = tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["path"] == "odd�")
        .collect();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches.iter().filter(|e| e["lossy"] == true).count(), 1);
    let file = app.admin(&format!(
        "/explorer/repos/gh-docs/file?sha={sha}&path=odd%EF%BF%BD"
    ));
    assert_eq!(file["text"], "y");
}

#[test]
fn gitlinks_are_metadata_not_blobs_or_trees() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let data=b"commit refs/heads/links\ncommitter Val <val@example.invalid> 1700000001 +0000\ndata 1\nx\nfrom refs/heads/main\nM 160000 1111111111111111111111111111111111111111 module\n";
    for store in ["gh-docs", "az-site"] {
        load(&dir.path().join(store), data);
    }
    let token = app.token(json!({}));
    let github = |op: &str| app.get(&format!("/repos/octo/docs/{op}"), &token, 200);
    let azure = |op: &str| {
        app.get(
            &format!("/acme/site/_apis/git/repositories/docs/{op}&api-version=7.1"),
            "azforge-reader",
            200,
        )
    };
    let sha = github("commits/links")["sha"].as_str().unwrap().to_owned();
    let find = |list: &Value, key: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|e| e[key] == "module" || e[key] == "/module")
            .unwrap()
            .clone()
    };
    assert_eq!(
        find(&github("contents?ref=links"), "path")["type"],
        "submodule"
    );
    assert_eq!(github("contents/module?ref=links")["type"], "submodule");
    let entry = find(&github("git/trees/links?recursive=1")["tree"], "path");
    assert_eq!(entry["type"], "commit");
    assert_eq!(entry["mode"], "160000");
    assert_eq!(
        find(
            &azure(&format!("trees/{sha}?recursive=true"))["treeEntries"],
            "relativePath"
        )["gitObjectType"],
        "commit"
    );
    assert_eq!(
        azure("items?version=links&path=/module")["gitObjectType"],
        "commit"
    );
    assert_eq!(
        find(
            &azure("items?version=links&recursionLevel=OneLevel")["value"],
            "path"
        )["gitObjectType"],
        "commit"
    );
    let tree = app.admin(&format!("/explorer/repos/gh-docs/tree?sha={sha}"));
    assert_eq!(find(&tree["entries"], "path")["kind"], "submodule");
}
