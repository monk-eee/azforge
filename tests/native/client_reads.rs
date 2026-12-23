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
fn azure_changes_include_both_sides_of_moves_and_default_to_merge_base() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let data=b"commit refs/heads/start\ncommitter Val <val@example.invalid> 1700000001 +0000\ndata 1\nx\nfrom refs/heads/main\nM 100644 inline before\ndata 14\n1\n2\n3\n4\n5\n6\n7\n\nM 100644 inline gone\ndata 1\ng\n\ncommit refs/heads/moved\ncommitter Val <val@example.invalid> 1700000002 +0000\ndata 1\nx\nfrom refs/heads/start\nR README.md moved.md\nD before\nD gone\nM 100644 inline after\ndata 14\n1\n2\n3\n4\n5\n6\n8\n\n\ncommit refs/heads/side\ncommitter Val <val@example.invalid> 1700000003 +0000\ndata 1\nx\nfrom refs/heads/start\nM 100644 inline side\ndata 1\na\n";
    load(&dir.path().join("az-site"), data);
    let get = |path: &str| {
        app.get(
            &format!("/acme/site/_apis/git/repositories/docs/{path}&api-version=7.1"),
            "azforge-reader",
            200,
        )
    };
    let route = "diffs/commits?baseVersion=side&targetVersion=moved";
    let diff = get(route);
    assert_eq!(diff, get(&format!("{route}&diffCommonCommit=true")));
    assert_eq!(
        get(&format!("{route}&diffCommonCommit=false"))["changes"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let counts = json!({"Rename":1,"Edit, Rename":1,"Delete, SourceRename":2,"Delete":1});
    let id = diff["targetCommit"].as_str().unwrap();
    for result in [
        diff.clone(),
        get(&format!("commits/{id}?changeCount=100")),
        get(&format!("commits/{id}/changes?top=100")),
    ] {
        assert_eq!(result["changeCounts"], counts);
        let rows = result["changes"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        for row in rows {
            let path = row["item"]["path"].as_str().unwrap();
            match path {
                "/moved.md" => assert_eq!(row["sourceServerItem"], "/README.md"),
                "/after" => {
                    assert_eq!(row["sourceServerItem"], "/before");
                    assert_eq!(row["changeType"], "edit, rename");
                }
                _ => {
                    assert!(row["item"].get("objectId").is_none());
                    assert!(row["item"]["originalObjectId"].is_string());
                    assert_eq!(
                        row["changeType"],
                        if path == "/gone" {
                            "delete"
                        } else {
                            "delete, sourceRename"
                        }
                    );
                }
            }
        }
    }
    for i in 0..5 {
        let page = get(&format!("{route}&$top=1&$skip={i}"));
        assert_eq!(page["changes"], json!([diff["changes"][i]]));
        assert_eq!(page["changeCounts"], counts);
        assert_eq!(
            page.get("allChangesIncluded"),
            (i == 4).then_some(&Value::Bool(true))
        );
    }
}

#[test]
fn azure_item_lists_do_not_require_undocumented_continuation_tokens() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let mut data = String::from(
        "blob\nmark :1\ndata 1\nx\ncommit refs/heads/many\ncommitter Val <val@example.invalid> 1700000001 +0000\ndata 1\nx\n",
    );
    for i in 0..1100 {
        data.push_str(&format!("M 100644 :1 file{i:04}\n"));
    }
    data.push_str("M 100644 :1 folder/item\n");
    load(&dir.path().join("az-site"), data.as_bytes());
    for (level, count, last) in [
        ("OneLevel", 1102, "/folder"),
        ("Full", 1103, "/folder/item"),
    ] {
        let list=app.get(&format!("/acme/site/_apis/git/repositories/docs/items?api-version=7.1&version=many&recursionLevel={level}"),"azforge-reader",200);
        assert_eq!(list["count"], count);
        assert_eq!(list["value"].as_array().unwrap().len(), count);
        assert_eq!(list["value"][count - 1]["path"], last);
        let id = list["value"][0]["objectId"].as_str().unwrap();
        let tree = app.get(
            &format!(
                "/acme/site/_apis/git/repositories/docs/trees/{id}?api-version=7.1&recursive={}",
                level == "Full"
            ),
            "azforge-reader",
            200,
        );
        assert_eq!(tree["treeEntries"].as_array().unwrap().len(), count - 1);
    }
}

#[test]
fn github_matching_refs_returns_the_complete_prefix_by_default() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    let mut data = String::new();
    for i in 0..47 {
        data.push_str(&format!(
            "reset refs/heads/topic{i:02}\nfrom refs/heads/main\n\n"
        ));
    }
    load(&dir.path().join("gh-docs"), data.as_bytes());
    let refs = app.get("/repos/octo/docs/git/refs/heads/topic", &token, 200);
    assert_eq!(refs.as_array().unwrap().len(), 47);
    assert_eq!(refs[46]["ref"], "refs/heads/topic46");
    assert_eq!(
        app.get(
            "/repos/octo/docs/git/matching-refs/heads/topic?per_page=1",
            &token,
            200
        ),
        refs
    );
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
fn latest_file_counts_respect_filters_readds_and_merges() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    load(&dir.path().join("gh-docs"),b"commit refs/heads/drop\ncommitter Val <val@example.invalid> 1700000010 +0000\ndata 1\nx\nfrom refs/heads/main\nD README.md\n\ncommit refs/heads/readd\ncommitter Val <val@example.invalid> 1700000020 +0000\ndata 1\nx\nfrom refs/heads/drop\nM 100644 inline README.md\ndata 1\na\n\ncommit refs/heads/joined\ncommitter Kim <kim@example.invalid> 1700000030 +0000\ndata 1\nx\nfrom refs/heads/readd\nmerge refs/heads/preview\nM 100644 inline README.md\ndata 1\nb\n");
    for (query, count) in [
        ("main", 1),
        ("readd", 3),
        ("joined", 5),
        ("joined&author=kim%40example.invalid", 1),
        ("preview&since=2023-11-14T22:13:20.500Z", 1),
    ] {
        let response = app
            .http
            .get(format!(
                "{}/repos/octo/docs/commits?path=README.md&per_page=1&sha={query}",
                app.git
            ))
            .bearer_auth(&token)
            .send()
            .unwrap();
        let link = response
            .headers()
            .get("link")
            .map_or("", |h| h.to_str().unwrap());
        assert_eq!(link.contains("rel=\"next\""), count > 1, "{query}");
        let last = format!("page={count}>; rel=\"last\"");
        assert_eq!(link.contains(&last), count > 1, "{query}: {link}");
        assert_eq!(
            response.json::<Value>().unwrap().as_array().unwrap().len(),
            1,
            "{query}"
        );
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

#[test]
fn whole_trees_match_git_in_order_and_across_pages() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let repo = dir.path().join("gh-docs");
    let mut data = b"commit refs/heads/many\ncommitter Val <val@example.invalid> 1700000000 +0000\ndata 1\nx\n".to_vec();
    for i in 0..3000 {
        let path = format!("part-{}/deep-{}/{i}.md", i % 40, i % 7);
        data.extend(format!("M 100644 inline {path}\ndata 1\nx\n").as_bytes());
    }
    data.extend(
        b"M 100644 inline odd\xff/name\ndata 1\nx\nM 100755 inline a'\xc3\xa9b\ndata 1\nx\n",
    );
    load(&repo, &data);
    let token = app.token(json!({}));
    let rows = |query: &str| {
        let tree = app.get(
            &format!("/repos/octo/docs/git/trees/many?{query}"),
            &token,
            200,
        );
        let rows = tree["tree"].as_array().unwrap().clone();
        let list = rows
            .iter()
            .map(|row| {
                assert_eq!(row["name"], row["path"]);
                ["mode", "type", "sha", "path"].map(|key| row[key].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>();
        (list, tree["truncated"].clone(), rows)
    };
    let output = std::process::Command::new("git")
        .args(["--git-dir=.", "ls-tree", "-r", "-t", "-z", "many"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let wanted = String::from_utf8_lossy(&output.stdout)
        .split_terminator('\0')
        .map(|line| {
            let (head, path) = line.split_once('\t').unwrap();
            let mut head = head.split(' ').map(str::to_owned);
            [(); 3]
                .map(|()| head.next().unwrap())
                .into_iter()
                .chain([path.to_owned()])
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let (all, truncated, raw) = rows("recursive=1");
    assert_eq!(all.len(), 3000 + 40 + 280 + 3);
    let found = all.iter().map(|row| row.to_vec()).collect::<Vec<_>>();
    assert!(found == wanted);
    assert_eq!(truncated, false);
    assert_eq!(raw.iter().filter(|row| row["lossy"] == true).count(), 2);
    assert_eq!(
        rows("recursive=1&per_page=100&page=2"),
        (all[100..200].to_vec(), json!(true), raw[100..200].to_vec())
    );
    assert_eq!(
        rows("recursive=1&per_page=100&page=99"),
        (vec![], json!(false), vec![])
    );
    assert_eq!(rows("").0.len(), 42);
}

#[test]
fn listing_finishes_with_a_hundred_thousand_folders_side_by_side() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let repo = dir.path().join("gh-docs");
    // Every entry points at the same loose tree. Write the sorted tree once
    // instead of asking mktree to look up that object 100,000 times.
    let folder = git(&repo, "", &["rev-parse", "HEAD:docs"], true);
    let id = gix::ObjectId::from_hex(folder.as_bytes()).unwrap();
    let mut rows = Vec::with_capacity(3_300_000);
    for i in 0..100_000 {
        write!(rows, "40000 {i:06}\0").unwrap();
        rows.extend_from_slice(id.as_bytes());
    }
    let mut child = Command::new("git")
        .current_dir(&repo)
        .args(["hash-object", "-w", "-t", "tree", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&rows).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let root = String::from_utf8(output.stdout).unwrap();
    let commit = git(&repo, "", &["commit-tree", root.trim(), "-m", "wide"], true);
    git(&repo, "", &["update-ref", "refs/heads/wide", &commit], true);
    let token = app.token(json!({}));
    let tree = app.get("/repos/octo/docs/git/trees/wide?recursive=1", &token, 200);
    let rows = tree["tree"].as_array().unwrap();
    assert_eq!((rows.len(), &tree["truncated"]), (100_000, &json!(true)));
    assert_eq!(rows[99_998]["path"], "049999");
    assert_eq!(rows[99_999]["path"], "049999/index.md");
}

#[test]
fn large_commit_batches_hold_the_same_commits_as_pages() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let repo = dir.path().join("az-site");
    let mut data = Vec::new();
    for i in 0..1200 {
        let name = ["Val", "Kim"][i % 2];
        let day = 1_700_000_000 + i * 60;
        write!(data, "commit refs/heads/long\nauthor {name} <{name}@example.invalid> {day} +0000\ncommitter {name} <{name}@example.invalid> {day} +0000\ndata <<END\nChange {i}\nEND\n").unwrap();
    }
    load(&repo, &data);
    let list = |args: &[&str]| -> Vec<Value> {
        let ids = git(&repo, "", &[&["rev-list", "long"], args].concat(), true);
        ids.lines().map(|id| json!(id)).collect()
    };
    let ask = |body: &Value| {
        app.http
            .post(format!(
                "{}/acme/site/_apis/git/repositories/docs/commitsBatch?api-version=7.1",
                app.git
            ))
            .bearer_auth("azforge-reader")
            .json(body)
            .send()
            .unwrap()
    };
    let rows = |body: &Value| -> Vec<Value> {
        let batch: Value = ask(body).json().unwrap();
        let rows = batch["value"].as_array().unwrap().clone();
        assert_eq!(batch["count"], rows.len());
        rows
    };
    let ids =
        |rows: &[Value]| -> Vec<Value> { rows.iter().map(|row| row["commitId"].clone()).collect() };
    let version = json!({"version":"long","versionType":"branch"});
    let every = rows(&json!({"itemVersion":version,"$top":5000}));
    assert_eq!(ids(&every), list(&[]));
    let page = rows(&json!({"itemVersion":version,"$top":1000,"$skip":7}));
    assert_eq!(page, every[7..1007]);
    let skipped = rows(&json!({"itemVersion":version,"$top":1100,"$skip":50}));
    assert_eq!(skipped, every[50..1150]);
    let own = rows(&json!({"itemVersion":version,"$top":5000,"$skip":10,"author":"Kim"}));
    assert_eq!(ids(&own), list(&["--author=Kim", "--skip=10"]));

    let mut wanted = list(&["--reverse", "--max-count=1100"]);
    assert_eq!(ids(&rows(&json!({"ids":wanted}))), wanted);
    wanted.push(json!("1".repeat(40)));
    assert_eq!(ask(&json!({"ids":wanted})).status(), 404);
}

#[test]
fn a_history_page_that_takes_too_much_memory_says_what_to_do() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let message = format!("Wordy\n\n{}", "x".repeat(33 * 1024 * 1024));
    let mut data = Vec::new();
    for day in [1_700_000_000, 1_700_000_060] {
        write!(data, "commit refs/heads/wordy\ncommitter Val <val@example.invalid> {day} +0000\ndata {}\n{message}\n", message.len()).unwrap();
    }
    load(&dir.path().join("gh-docs"), &data);
    let token = app.token(json!({}));
    let get = |query: &str| {
        app.http
            .get(format!(
                "{}/repos/octo/docs/commits?sha=wordy&{query}",
                app.git
            ))
            .bearer_auth(&token)
            .send()
            .unwrap()
    };
    for query in ["per_page=2", "per_page=2&author=val@example.invalid"] {
        let response = get(query);
        assert_eq!(response.status(), 422, "{query}");
        let error: Value = response.json().unwrap();
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("per_page"), "{message}");
    }
    assert_eq!(get("per_page=1").status(), 200);
    let tip = git(
        &dir.path().join("gh-docs"),
        "",
        &["rev-parse", "wordy"],
        true,
    );
    let page = format!(
        "{}/explorer/repos/gh-docs/commits?sha={}",
        app.admin,
        tip.trim()
    );
    assert_eq!(app.http.get(page).send().unwrap().status(), 422);
}

#[cfg(target_os = "linux")]
#[test]
fn a_history_page_needs_only_a_few_times_its_size() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let message = format!("Wordy\n\n{}", "x".repeat(1024 * 1024));
    let mut data = Vec::new();
    for i in 0..48 {
        write!(data, "commit refs/heads/wordy\ncommitter Val <val@example.invalid> {} +0000\ndata {}\n{message}\n", 1_700_000_000 + i, message.len()).unwrap();
    }
    load(&dir.path().join("az-site"), &data);
    let memory = |name: &str| -> usize {
        let status = std::fs::read_to_string(format!("/proc/{}/status", app.child.id())).unwrap();
        let line = status.lines().find(|line| line.starts_with(name)).unwrap();
        let kib = line.split_ascii_whitespace().nth(1).unwrap();
        kib.parse::<usize>().unwrap() / 1024
    };
    let before = memory("VmRSS:");
    let path = "/acme/site/_apis/git/repositories/docs/commits?searchCriteria.itemVersion.version=wordy&api-version=7.1";
    assert_eq!(app.get(path, "azforge-reader", 200)["count"], 48);
    let used = memory("VmHWM:") - before;
    // The page has 48 MiB of text, which is held at most twice.
    assert!(used < 48 * 3, "{used} MiB");
}

#[cfg(target_os = "linux")]
#[test]
fn a_clone_limits_the_memory_git_packs_with() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let repo = dir.path().join("az-site").canonicalize().unwrap();
    // Too much to wait in pipes and sockets, so Git can't finish until it is read.
    let mut seed = 1_u64;
    let noise = (0..4 << 20).flat_map(|_| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed.to_le_bytes()
    });
    let mut data = b"commit refs/heads/noise\ncommitter Val <val@example.invalid> 1700000000 +0000\ndata 1\nx\nM 100644 inline noise\ndata 33554432\n".to_vec();
    data.extend(noise);
    data.push(b'\n');
    load(&repo, &data);
    let tip = git(&repo, "", &["rev-parse", "noise"], true);
    let want = format!("want {}\n", tip.trim());
    let unread = app
        .http
        .post(format!("{}/acme/site/_git/docs/git-upload-pack", app.git))
        .bearer_auth("azforge-reader")
        .header("content-type", "application/x-git-upload-pack-request")
        .body(format!("{:04x}{want}00000009done\n", want.len() + 4))
        .send()
        .unwrap();
    assert_eq!(unread.status(), 200);
    let settings = || {
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .find_map(|process| {
                let read = |name| {
                    let bytes = std::fs::read(process.path().join(name)).ok()?;
                    Some(String::from_utf8_lossy(&bytes).into_owned())
                };
                let here = process.path().join("cwd").read_link().ok()? == repo;
                (here && read("cmdline")?.contains("pack-objects")).then(|| read("environ"))?
            })
    };
    let started = std::time::Instant::now();
    let settings = loop {
        if let Some(settings) = settings() {
            break settings.to_ascii_lowercase();
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no pack-objects"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(unread);
    assert!(settings.contains("pack.windowmemory"), "{settings}");
}

/// Adds a small object that is stored as a change to one of 257 MiB.
fn load_change_to_huge(repo: &Path, kind: &str, small: &[u8]) -> String {
    let git = |args: &[&str], input: &[u8]| {
        let mut child = Command::new("git")
            .current_dir(repo)
            .args(["-c", "core.compression=1"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{args:?}");
        output.stdout
    };
    const HUGE: usize = 257 << 20;
    let write = ["hash-object", "-w", "--literally", "-t", kind, "--stdin"];
    let huge = git(&write, &vec![0; HUGE]);
    let mut pack = git(&["pack-objects", "--quiet", "--stdout"], &huge);
    // Replace the checksum with a second object and count it.
    pack.truncate(pack.len() - 20);
    pack[11] = 2;
    let varint = |mut size: usize| {
        let mut bytes = Vec::new();
        while size >= 0x80 {
            bytes.push(size as u8 | 0x80);
            size >>= 7;
        }
        bytes.push(size as u8);
        bytes
    };
    // The change keeps nothing: it only inserts the new content.
    let mut delta = [varint(HUGE), varint(small.len())].concat();
    delta.push(small.len() as u8);
    delta.extend(small);
    assert!(small.len() < 0x80 && (0x10..0x800).contains(&delta.len()));
    let mut distance = pack.len() - 12;
    pack.extend([0xe0 | (delta.len() & 0xf) as u8, (delta.len() >> 4) as u8]);
    let mut offset = vec![(distance & 0x7f) as u8];
    while distance >= 0x80 {
        distance = (distance >> 7) - 1;
        offset.push(0x80 | (distance & 0x7f) as u8);
    }
    pack.extend(offset.iter().rev());
    let mut zlib = flate2::write::ZlibEncoder::new(pack, flate2::Compression::fast());
    zlib.write_all(&delta).unwrap();
    let mut pack = zlib.finish().unwrap();
    let checksum = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &pack);
    pack.extend(checksum.as_ref());
    git(&["index-pack", "--stdin"], &pack);
    let id = git(
        &["hash-object", "--literally", "-t", kind, "--stdin"],
        small,
    );
    String::from_utf8(id).unwrap().trim().to_owned()
}

#[test]
fn small_objects_stored_as_changes_to_huge_ones_do_not_fill_the_memory() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let repo = dir.path().join("gh-docs");
    let commit = |branch: &str, tree: &str| {
        let id = git(
            &repo,
            "",
            &[
                "-c",
                "user.name=Val",
                "-c",
                "user.email=val@example.invalid",
                "commit-tree",
                "-m",
                "x",
                tree,
            ],
            true,
        );
        git(
            &repo,
            "",
            &["update-ref", &format!("refs/heads/{branch}"), id.trim()],
            true,
        );
        id.trim().to_owned()
    };
    let file = load_change_to_huge(&repo, "blob", b"a small file\n");
    let mut row = b"100644 note\0".to_vec();
    row.extend((0..20).map(|i| u8::from_str_radix(&file[2 * i..2 * i + 2], 16).unwrap()));
    let mut hash = Command::new("git")
        .current_dir(&repo)
        .args(["hash-object", "-w", "-t", "tree", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    hash.stdin.take().unwrap().write_all(&row).unwrap();
    let plain = String::from_utf8(hash.wait_with_output().unwrap().stdout).unwrap();
    commit("file", plain.trim());
    row[7..11].copy_from_slice(b"page");
    let folder = commit("folder", &load_change_to_huge(&repo, "tree", &row));

    let token = app.token(json!({}));
    let note = app.get("/repos/octo/docs/contents/note?ref=file", &token, 200);
    assert_eq!(note["content"], STANDARD.encode("a small file\n"));
    let reply = app
        .http
        .get(format!("{}/repos/octo/docs/contents/?ref=folder", app.git))
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert_eq!(reply.status(), 422);
    let error: Value = reply.json().unwrap();
    assert!(
        error["message"].as_str().unwrap().contains("256 MiB"),
        "{error}"
    );
    let page = format!("{}/explorer/repos/gh-docs/tree?sha={folder}", app.admin);
    assert_eq!(app.http.get(page).send().unwrap().status(), 422);
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{}/status", app.child.id())).unwrap();
        let peak = status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .unwrap();
        let kib: usize = peak.trim().trim_end_matches(" kB").parse().unwrap();
        assert!(kib < 128 * 1024, "{kib} KiB");
    }
}
