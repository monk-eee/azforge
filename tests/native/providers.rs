use super::*;

#[test]
fn rest_names_can_end_with_git_service_suffixes() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(&root.path().join("store"), None);
    let token = app.token(json!({"permissions":{"contents":"write"}}));
    git(
        root.path(),
        &token,
        &["clone", &format!("{}/octo/docs.git", app.git), "work"],
        true,
    );
    let work = root.path().join("work");
    let files = [
        "api/info/refs",
        "man/git-upload-pack",
        "man/git-receive-pack",
        "docs/installation",
        "installation/page",
    ];
    for path in files {
        std::fs::create_dir_all(work.join(path).parent().unwrap()).unwrap();
        std::fs::write(work.join(path), path).unwrap();
    }
    git(&work, "", &["add", "."], true);
    git(&work, "", &["commit", "-m", "fern"], true);
    let sha = git(&work, "", &["rev-parse", "HEAD"], true);
    git(
        &work,
        &token,
        &["push", "origin", "main", "HEAD:refs/heads/topic/info/refs"],
        true,
    );
    git(
        &work,
        "azforge-writer",
        &[
            "push",
            &format!("{}/acme/site/_git/docs", app.git),
            "HEAD:refs/heads/topic/info/refs",
        ],
        true,
    );
    for path in files {
        assert_eq!(
            app.get(&format!("/repos/octo/docs/contents/{path}"), &token, 200)["content"],
            STANDARD.encode(path)
        );
    }
    for (route, status) in [
        ("contents/docs/installation", 200),
        ("contents/installation", 200),
        ("installation", 401),
    ] {
        let response = app
            .http
            .get(format!("{}/repos/octo/docs/{route}", app.git))
            .header("authorization", format!("token {token}"))
            .send()
            .unwrap();
        assert_eq!(response.status(), status, "{route}");
    }
    assert_eq!(
        app.get("/repos/octo/docs/commits/topic/info/refs", &token, 200)["sha"],
        sha
    );
    assert_eq!(
        app.get(
            "/repos/octo/docs/git/ref/heads/topic/info/refs",
            &token,
            200
        )["object"]["sha"],
        sha
    );
    assert_eq!(
        app.get(
            "/acme/site/_apis/git/repositories/docs/refs/heads/topic/info/refs?api-version=7.0",
            "azforge-reader",
            200
        )["value"][0]["objectId"],
        sha
    );
}

#[test]
fn azure_changed_files_on_commit_batch_and_diff() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let root = "/acme/site/_apis/git/repositories/docs";
    let token = "azforge-reader";
    let commits = app.get(
        &format!("{root}/commits?api-version=7.1&version=preview"),
        token,
        200,
    );
    let tip = &commits["value"][0];
    let id = tip["commitId"].as_str().unwrap();
    let one = app.get(
        &format!("{root}/commits/{id}?api-version=7.1&changeCount=1"),
        token,
        200,
    );
    assert_eq!(one["changeCounts"]["Edit"], 1);
    assert_eq!(one["changes"][0]["item"]["path"], "/README.md");
    assert_eq!(one["parents"][0], commits["value"][1]["commitId"]);
    let parent = one["parents"][0].as_str().unwrap();
    let initial = app.get(
        &format!("{root}/commits/{parent}?api-version=7.1&changeCount=2"),
        token,
        200,
    );
    assert_eq!(initial["changeCounts"]["Add"], 3);
    assert_eq!(initial["changes"].as_array().unwrap().len(), 2);
    assert_eq!(initial["changes"][1]["item"]["isFolder"], true);
    let next = app.get(
        &format!("{root}/commits/{parent}/changes?api-version=7.1&top=1&skip=1"),
        token,
        200,
    );
    assert_eq!(next["changeCounts"], initial["changeCounts"]);
    assert_eq!(next["changes"], json!([initial["changes"][1]]));
    app.get(
        &format!("{root}/commits/{parent}/changes?api-version=7.1&top=-1"),
        token,
        400,
    );
    let batch = app
        .http
        .post(format!("{}{root}/commitsbatch?api-version=7.1", app.git))
        .bearer_auth(token)
        .json(&json!({"ids":[parent,id]}))
        .send()
        .unwrap();
    assert_eq!(batch.status(), 200);
    let batch: Value = batch.json().unwrap();
    assert_eq!(batch["value"][0]["commitId"], parent);
    assert_eq!(batch["value"][1]["commitId"], id);
    let diff=app.get(&format!("{root}/diffs/commits?api-version=7.1&baseVersion=main&targetVersion={id}&targetVersionType=commit"),token,200);
    assert_eq!(diff["aheadCount"], 1);
    assert_eq!(diff["changes"][0]["changeType"], "edit");
    assert_eq!(diff["allChangesIncluded"], true);
    for body in [
        json!({"ids":[id]}),
        json!({"itemVersion":{"version":"main","versionType":"branch"},"compareVersion":{"version":"preview"}}),
    ] {
        let response = app
            .http
            .post(format!("{}{root}/commitsBatch?api-version=7.1", app.git))
            .bearer_auth(token)
            .json(&body)
            .send()
            .unwrap();
        assert_eq!(response.status(), 200);
        let batch: Value = response.json().unwrap();
        assert_eq!(batch["count"], 1);
        assert_eq!(&batch["value"][0], tip);
    }
}

#[test]
fn octokit_enterprise_prefix_preserves_repository_scope_and_page_links() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({"repositories":["docs"]}));
    let response = app
        .http
        .get(format!(
            "{}/api/v3/repos/OcTo/DocS/commits?sha=preview&per_page=1",
            app.git
        ))
        .header("authorization", format!("Token {token}"))
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(
        response.headers()["link"]
            .to_str()
            .unwrap()
            .contains("/api/v3/repos/octo/docs/commits?")
    );
    app.get("/api/v3/repos/octo/docs/commits/preview", "invalid", 401);
    app.get("/api/v3/repos/octo/other/commits/preview", &token, 404);
    app.get(
        "/api/v3/acme/_apis/projects?api-version=7.1",
        "azforge-reader",
        404,
    );
}

#[test]
fn azure_git_sdk_discovers_scoped_operations_and_negotiates_json_version() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let options = |org: &str, token: &str| {
        app.http
            .request(
                reqwest::Method::OPTIONS,
                format!("{}/{org}/_apis/git", app.git),
            )
            .bearer_auth(token)
            .send()
            .unwrap()
    };
    let token = "azforge-reader";
    assert_eq!(options("acme", "invalid").status(), 401);
    assert_eq!(options("unknown", token).status(), 404);
    let data: Value = options("acme", token).json().unwrap();
    let advertised: Vec<_> = data["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r["area"], "git", "{r}");
            for field in ["minVersion", "maxVersion", "releasedVersion"] {
                assert_eq!(r[field], "7.1", "{r}");
            }
            (
                r["id"].as_str().unwrap(),
                r["resourceName"].as_str().unwrap(),
                r["resourceVersion"].as_u64().unwrap(),
                r["routeTemplate"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        advertised,
        [
            (
                "5bf884f5-3e07-42e9-afb8-1b872267bf16",
                "changes",
                1,
                "{project}/_apis/git/repositories/{repositoryId}/commits/{commitId}/changes",
            ),
            (
                "c2570c3b-5b3f-41b8-98bf-5407bfde8d58",
                "commits",
                2,
                "{project}/_apis/git/repositories/{repositoryId}/commits/{commitId}",
            ),
            (
                "6400dfb2-0bcb-462b-b992-5a57f8f1416c",
                "commitsbatch",
                2,
                "{project}/_apis/git/repositories/{repositoryId}/commitsbatch",
            ),
            (
                "615588d5-c0c7-4b88-88f8-e625306446e8",
                "diffs",
                1,
                "{project}/_apis/git/repositories/{repositoryId}/diffs/commits",
            ),
            (
                "fb93c0db-47ed-4a31-8c20-47552878fb44",
                "items",
                1,
                "{project}/_apis/git/repositories/{repositoryId}/items",
            ),
        ]
    );
    let root = format!("{}/acme/site/_apis/git/repositories/docs", app.git);
    let call = |query: &str| {
        app.http
            .get(format!("{root}/{query}"))
            .header("accept", "application/json;api-version=7.1")
            .bearer_auth(token)
            .send()
            .unwrap()
    };
    let diff: Value = call("diffs/commits?baseVersionType=0&baseVersion=main&targetVersionType=0&targetVersion=preview").json().unwrap();
    let sha = diff["targetCommit"].as_str().unwrap();
    // Discovery alone proves nothing: send each read to the route it advertises.
    for (_, name, _, template) in &advertised {
        let path = template
            .replace("{project}", "site")
            .replace("{repositoryId}", "docs")
            .replace("{commitId}", sha);
        let query = match *name {
            "diffs" => {
                "baseVersionType=0&baseVersion=main&targetVersionType=0&targetVersion=preview"
                    .to_owned()
            }
            "items" => format!(
                "path=/README.md&versionDescriptor.versionType=2&versionDescriptor.version={sha}"
            ),
            _ => String::new(),
        };
        let url = format!("{}/acme/{path}?{query}", app.git);
        let request = if *name == "commitsbatch" {
            app.http.post(url).json(&json!({"ids": [sha]}))
        } else {
            app.http.get(url)
        };
        let response = request
            .header("accept", "application/json;api-version=7.1")
            .bearer_auth(token)
            .send()
            .unwrap();
        assert_eq!(response.status(), 200, "{name}");
        let body: Value = response.json().unwrap();
        match *name {
            "changes" => assert!(body["changes"].is_array(), "{body}"),
            "commits" => assert_eq!(body["commitId"], sha),
            "commitsbatch" => assert_eq!(body["value"][0]["commitId"], sha),
            "diffs" => assert_eq!(body["targetCommit"], sha),
            "items" => assert_eq!(body["content"], "# Preview\n"),
            _ => unreachable!("{name}"),
        }
    }
    assert_eq!(call("items?api-version=bad").status(), 400);
}

#[test]
fn commit_lists_filter_before_paging_and_reject_unknown_filters() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    let gh = |q: &str, status| {
        app.get(
            &format!("/repos/octo/docs/commits?sha=preview&{q}"),
            &token,
            status,
        )
    };
    let az = |q: &str, status| {
        app.get(
            &format!(
                "/acme/site/_apis/git/repositories/docs/commits?api-version=7.0&version=preview&{q}"
            ),
            "azforge-reader",
            status,
        )
    };
    assert_eq!(
        gh("path=docs/index.md&per_page=1", 200)[0]["commit"]["message"],
        "Seed docs"
    );
    for (path, next) in [
        ("README.md", true),
        ("docs/index.md", false),
        ("absent", false),
    ] {
        let response = app
            .http
            .get(format!(
                "{}/repos/octo/docs/commits?sha=preview&path={path}&per_page=1",
                app.git
            ))
            .bearer_auth(&token)
            .send()
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response
                .headers()
                .get("link")
                .is_some_and(|h| h.to_str().unwrap().contains("rel=\"next\"")),
            next,
            "{path}"
        );
        if next {
            let links = response.headers()["link"].to_str().unwrap();
            assert!(links.contains("page=2>; rel=\"last\""), "{links}");
            let page: Value = response.json().unwrap();
            assert_eq!(page.as_array().unwrap().len(), 1);
            assert_eq!(page[0]["commit"]["message"], "Preview");
        }
    }
    assert_eq!(
        gh("path=README.md&page=2&per_page=1", 200)[0]["commit"]["message"],
        "Seed docs"
    );
    assert_eq!(
        gh("page=2&per_page=1", 200)[0]["commit"]["message"],
        "Seed docs"
    );
    assert_eq!(gh("page=3&per_page=1", 200), json!([]));
    assert_eq!(gh("path=*.md", 200), json!([]));
    for q in ["page=0", "since=2020", "path=../docs"] {
        gh(q, 400);
    }
    assert_eq!(
        az("searchCriteria.itemPath=/docs/index.md&$top=1", 200)["value"][0]["comment"],
        "Seed docs"
    );
    for q in [
        "$top=1&$skip=1",
        "searchCriteria.$top=1&searchCriteria.$skip=1",
    ] {
        let result = az(q, 200);
        assert_eq!(result["count"], 1);
        assert_eq!(result["value"][0]["comment"], "Seed docs");
    }
    assert_eq!(az("$skip=2", 200)["count"], 0);
    assert_eq!(az("searchCriteria.author=unknown", 200)["count"], 0);
    for q in ["searchCriteria.unsupported=unknown", "$skip=-1", "$top=0"] {
        az(q, 400);
    }
    let latest =
        "/acme/site/_apis/git/repositories/docs/commits?api-version=7.1&itemPath=README.md&$top=1";
    let read = || app.get(latest, "azforge-reader", 200)["value"][0]["comment"].clone();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| assert_eq!(read(), "Seed docs"));
        }
    });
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
        &["push", "origin", "origin/preview:refs/heads/main"],
        true,
    );
    assert_eq!(read(), "Preview");
    assert_eq!(
        app.get(&format!("{latest}&$skip=1"), "azforge-reader", 200)["value"][0]["comment"],
        "Seed docs"
    );
}

#[test]
fn path_index_is_built_at_start_repaired_and_extended_by_a_push() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let repo = dir.path().join("gh-docs");
    let whole = repo.join("objects/info/commit-graph");
    let wait = |ready: &dyn Fn() -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !ready() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let has_paths =
        || std::fs::read(&whole).is_ok_and(|graph| graph.windows(4).any(|name| name == b"BIDX"));
    let app = Server::start(dir.path(), None);
    wait(&has_paths);
    drop(app);
    // Git's own maintenance can write a graph that has no paths in it.
    std::fs::remove_file(&whole).unwrap();
    git(
        &repo,
        "",
        &["commit-graph", "write", "--reachable", "--split"],
        true,
    );
    let chain = repo.join("objects/info/commit-graphs/commit-graph-chain");
    assert!(chain.is_file());
    let app = Server::start(dir.path(), None);
    wait(&|| has_paths() && !chain.exists());
    let token = app.token(json!({"permissions":{"contents":"write"}}));
    let url = format!("{}/octo/docs.git", app.git);
    git(dir.path(), &token, &["clone", &url, "checkout"], true);
    let work = dir.path().join("checkout");
    git(
        &work,
        &token,
        &["push", "origin", "origin/preview:refs/heads/main"],
        true,
    );
    git(
        &work,
        &token,
        &["commit", "--allow-empty", "-m", "Next"],
        true,
    );
    git(&work, &token, &["push", "origin", "HEAD:next"], true);
    wait(&|| chain.is_file());
    drop(app);
    git(&repo, "", &["commit-graph", "verify"], true);
}

#[test]
fn unknown_push_does_not_match_an_existing_prefix_or_create_a_repository() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({"permissions":{"contents":"write"}}));
    for route in ["/octo/docs-new.git", "/octo/docs.git/new"] {
        app.get(
            &format!("{route}/info/refs?service=git-receive-pack"),
            &token,
            404,
        );
        let result = app
            .http
            .post(format!("{}{route}/git-receive-pack", app.git))
            .bearer_auth(&token)
            .body("0000")
            .send()
            .unwrap();
        assert_eq!(result.status(), 404);
    }
    assert_eq!(
        app.admin("/explorer/repos")["repos"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn github_account_lookup_limits_and_unknown_routes() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let grant = app.token(json!({"repositories":["other"]}));
    for prefix in ["users", "orgs"] {
        let lookup = format!("/{prefix}/octo/installation");
        assert_eq!(app.get(&lookup, "azforge-app", 200)["id"], 42);
        app.get(&lookup, &grant, 401);
        app.get(
            &format!("/{prefix}/missing/installation"),
            "azforge-app",
            404,
        );
    }
    let rate = app
        .http
        .get(format!("{}/rate_limit", app.git))
        .header("authorization", format!("token {grant}"))
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert!(rate["rate"]["remaining"].is_number());
    assert_eq!(rate["rate"], rate["resources"]["core"]);
    assert!(rate["resources"]["graphql"]["reset"].is_number());
    app.get("/rate_limit", "azforge-app", 401);
    app.get("/repos/octo/docs/git/refs/heads", &grant, 404);
    for path in [
        "/unknown",
        "/repos/octo/other/issues",
        "/repos/absent/other",
    ] {
        let response = app
            .http
            .get(format!("{}{path}", app.git))
            .bearer_auth(&grant)
            .send()
            .unwrap();
        assert_eq!(response.status(), 404);
        let body = response.json::<Value>().unwrap();
        assert_eq!(body["message"], "Not Found");
        assert!(body.get("typeKey").is_none());
    }
}

#[test]
fn provider_links_filters_and_git_denials() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::with_args(
        dir.path(),
        None,
        None,
        &[
            "--github-public-url",
            "https://git.example.invalid",
            "--github-api-public-url",
            "https://api.example.invalid",
        ],
    );
    let token = app.token(json!({"repositories":["docs"]}));
    let response = app
        .http
        .get(format!(
            "{}/repos/octo/docs/commits?sha=preview&per_page=1&author=fixture@example.invalid",
            app.git
        ))
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    let links = response.headers()["link"].to_str().unwrap();
    for relation in ["next", "last"] {
        let link = links
            .split(", ")
            .find(|s| s.ends_with(&format!("rel=\"{relation}\"")))
            .unwrap();
        assert!(link.starts_with("<https://api.example.invalid/repos/octo/docs/commits?"));
        assert!(link.contains("page=2>"));
    }
    for (filter, message) in [
        ("since=2023-11-14T22:13:21Z", "Preview"),
        ("until=2023-11-14T22:13:20Z", "Seed docs"),
    ] {
        let rows = app.get(
            &format!("/repos/octo/docs/commits?sha=preview&{filter}"),
            &token,
            200,
        );
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["commit"]["message"], message);
    }
    assert_eq!(
        app.get("/repos/octo/docs/commits?author=unrelated", &token, 200),
        json!([])
    );
    let root=app.get("/acme/site/_apis/git/repositories/docs/items?version=preview&versionType=bRaNcH&api-version=7.1","azforge-reader",200);
    assert_eq!(root["count"], 1);
    let root = &root["value"][0];
    assert_eq!(root["isFolder"], true);
    assert_eq!(root["path"], "/");
    assert_eq!(root["gitObjectType"], "tree");
    for (route, credential, reason) in [
        ("octo/other.git", token.as_str(), "Repository not found."),
        ("acme/private/_git/docs", "azforge-reader", "TF401019"),
    ] {
        let diagnostics = git(
            dir.path(),
            credential,
            &["ls-remote", &format!("{}/{route}", app.git)],
            false,
        );
        assert!(
            diagnostics.contains(&format!("remote: {reason}")),
            "{diagnostics}"
        );
    }
}

#[test]
fn github_reads_subtrees_commits_and_comparison() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let token = app.token(json!({}));
    let read = |path: &str| app.get(&format!("/repos/octo/docs/{path}"), &token, 200);
    let preview = read("git/ref/heads/preview");
    assert_eq!(preview["ref"], "refs/heads/preview");
    assert_eq!(read("git/refs/heads/pre"), json!([preview]));
    let commits = read("commits?sha=preview&per_page=1");
    assert_eq!(commits.as_array().unwrap().len(), 1);
    assert_eq!(commits[0]["sha"], preview["object"]["sha"]);
    assert_eq!(commits[0]["commit"]["message"], "Preview");
    let detail = read("commits/preview");
    assert_eq!(detail["files"][0]["filename"], "README.md");
    assert_eq!(detail["files"][0]["status"], "modified");
    assert_eq!(detail["parents"][0]["sha"], read("commits/main")["sha"]);
    assert_eq!(
        detail["html_url"],
        format!(
            "{}/octo/docs/commit/{}",
            app.git,
            detail["sha"].as_str().unwrap()
        )
    );
    assert_eq!(detail["commit"], commits[0]["commit"]);
    for person in ["author", "committer"] {
        assert_eq!(detail["commit"][person]["email"], "fixture@example.invalid");
        assert_eq!(detail["commit"][person]["name"], "Fixture");
    }
    app.get("/repos/octo/docs/commits?sha=main&per_page=0", &token, 400);
    let contents = read("contents");
    let docs = &contents[1];
    assert_eq!(docs["type"], "dir");
    let tree = read(&format!("git/trees/{}", docs["sha"].as_str().unwrap()));
    let file = &read("contents/docs?ref=main")[0];
    assert_eq!(tree["tree"][0]["sha"], file["sha"]);
    assert_eq!(file["path"], "docs/index.md");
    let blob = read(&format!("git/blobs/{}", file["sha"].as_str().unwrap()));
    assert_eq!(blob["content"], STANDARD.encode("# Documentation"));
    let diff = read("compare/main...preview");
    assert_eq!(diff["status"], "ahead");
    assert_eq!(diff["ahead_by"], 1);
    assert_eq!(diff["commits"][0]["sha"], preview["object"]["sha"]);
    assert_eq!(diff["files"][0]["filename"], "README.md");
    assert_eq!(read("compare/preview...main")["status"], "behind");
    assert_eq!(read("compare/main...main")["status"], "identical");
}

#[test]
fn azure_legacy_hosts_versions_and_errors() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let projects = "/defaultcollection/_apis//projects";
    for (project, status) in [("site", 200), ("private", 403)] {
        let response = app
            .http
            .get(format!(
                "{}/{project}/_git/docs/info/refs?service=git-upload-pack",
                app.git
            ))
            .header("host", "acme.visualstudio.com:443")
            .bearer_auth("azforge-reader")
            .send()
            .unwrap();
        assert_eq!(response.status(), status);
        if status == 200 {
            assert!(response.text().unwrap().contains("refs/heads/main"));
        }
    }
    for version in [
        "1.0-preview.1",
        "2.0-preview",
        "4.1",
        "6.0",
        "7.0",
        "7.1",
        "7.2",
    ] {
        let response = app
            .http
            .get(format!("{}{projects}?api-version={version}", app.git))
            .header("host", "acme.visualstudio.com:443")
            .bearer_auth("azforge-reader")
            .send()
            .unwrap();
        if version == "7.2" {
            assert_eq!(response.status(), 400);
            assert_eq!(
                response.json::<Value>().unwrap()["typeKey"],
                "VssServiceException"
            );
        } else {
            assert_eq!(response.status(), 200);
            let result = response.json::<Value>().unwrap();
            assert_eq!(result["count"], 1);
            assert_eq!(result["value"][0]["name"], "site");
        }
    }
    for path in [
        "/defaultcollection/_apis//projects?api-version=7.0",
        "/acme/site/_git/docs/info/refs?service=git-upload-pack",
    ] {
        let response = app
            .http
            .get(format!("{}{path}", app.git))
            .header("host", "elsewhere.visualstudio.com")
            .bearer_auth("azforge-writer")
            .send()
            .unwrap();
        assert_eq!(response.status(), 403);
    }
    app.get(
        "/acme//site/_git/docs/info/refs?service=git-upload-pack",
        "azforge-reader",
        404,
    );
    app.get(
        "/defaultcollection/private/_apis//git/repositories?api-version=7.0",
        "azforge-writer",
        403,
    );
}

#[test]
fn azure_collection_reads_share_git_objects() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(dir.path(), None);
    let base = "/defaultcollection/_apis//git/repositories";
    let read = |path: &str| {
        app.get(
            &format!("{base}{path}?api-version=4.1"),
            "azforge-reader",
            200,
        )
    };
    let repos = read("");
    assert_eq!(repos["count"], 1);
    let id = repos["value"][0]["id"].as_str().unwrap();
    assert_eq!(read(&format!("/{id}")), read("/docs"));
    let sha = read("/docs/refs/heads/main")["value"][0]["objectId"].clone();
    assert_eq!(sha, read("/docs/commits")["value"][0]["commitId"]);
    assert_eq!(read("/docs/refs/heads")["count"], 2);
    assert_eq!(read("/docs/refs/")["count"], 2);
    let tree = read(&format!("/{id}/trees/{}", sha.as_str().unwrap()));
    let entry = &tree["treeEntries"][0];
    assert_eq!(entry["relativePath"], "README.md");
    assert_eq!(entry["gitObjectType"], "blob");
    let blob = entry["objectId"].as_str().unwrap();
    let raw = |path: &str| {
        app.http
            .get(format!("{}{base}/docs/{path}", app.git))
            .bearer_auth("azforge-reader")
            .send()
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .unwrap()
    };
    assert_eq!(
        raw(&format!("blobs/{blob}?api-version=1.0-preview.1")),
        "# Azforge\n"
    );
    assert_eq!(
        raw(
            "items?scopepath=/README.md&versionType=Branch&version=preview&api-version=2.0-preview"
        ),
        "# Preview\n"
    );
    assert_eq!(
        raw(&format!(
            "items?path=/README.md&versionDescriptor.versionType=commit&versionDescriptor.version={}&api-version=6.0",
            sha.as_str().unwrap()
        )),
        "# Azforge\n"
    );
    let item = app.get(
        &format!("{base}/docs/items?path=/README.md&api-version=7.1&$format=json"),
        "azforge-reader",
        200,
    );
    assert_eq!(item["objectId"], blob);
    let json = app
        .http
        .get(format!(
            "{}{base}/docs/blobs/{blob}?api-version=7.0",
            app.git
        ))
        .header("accept", "application/json; charset=utf-8")
        .bearer_auth("azforge-reader")
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(json["content"], STANDARD.encode("# Azforge\n"));
}
