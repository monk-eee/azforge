use super::*;
use std::fs;

pub(super) const CONFIG: &str = r#"
[[github]]
owner="fern"
installation=17
repositories=[{name="guide",default_branch="trunk"},{name="news"}]
[[github]]
owner="garden"
installation=18
repositories=[{name="guide"}]
[[azure]]
organization="garden"
project="web"
repositories=[{name="guide"},{name="news"}]
[[azure]]
organization="garden"
project="other"
repositories=[{name="guide"}]
[[azure]]
organization="fern"
project="web"
repositories=[{name="guide"}]
"#;

fn launch(root: &Path, config: &str) -> Server {
    let file = root.join("azforge.toml");
    fs::write(&file, config).unwrap();
    let mut cmd = Server::command();
    cmd.env("AZFORGE_CONFIG", file)
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
            "--data-dir",
        ])
        .arg(root.join("store"));
    Server::launch(cmd)
}

fn grant(app: &Server, id: u64, body: Value, status: u16) -> Value {
    let response = app
        .http
        .post(format!("{}/app/installations/{id}/access_tokens", app.git))
        .bearer_auth("azforge-app")
        .json(&body)
        .send()
        .unwrap();
    assert_eq!(response.status(), status);
    response.json().unwrap()
}

pub(super) fn deny_git(app: &Server, path: &str, token: &str) {
    for op in ["git-receive-pack", "git-upload-pack"] {
        app.get(&format!("{path}/info/refs?service={op}"), token, 403);
        assert_eq!(
            app.http
                .post(format!("{}{path}/{op}", app.git))
                .bearer_auth(token)
                .body("0000")
                .send()
                .unwrap()
                .status(),
            403
        );
    }
}

pub(super) fn publish(root: &Path, url: &str, branch: &str, token: &str) -> String {
    let work = tempfile::tempdir_in(root).unwrap();
    let run = |args: &[&str]| git(work.path(), token, args, true);
    run(&["init", "-b", branch]);
    fs::write(work.path().join("page"), "fern").unwrap();
    run(&["add", "page"]);
    run(&["commit", "-m", "garden"]);
    run(&["push", url, branch]);
    run(&["clone", url, "new"]);
    let sha = run(&["rev-parse", "HEAD"]);
    assert_eq!(run(&["-C", "new", "rev-parse", "HEAD"]), sha);
    sha
}

#[test]
fn installations_and_git_are_scoped_to_the_owner() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = launch(root.path(), CONFIG);
    for (owner, id) in [("fern", 17), ("garden", 18)] {
        for path in [
            format!("/repos/{owner}/guide"),
            format!("/users/{owner}"),
            format!("/orgs/{owner}"),
        ] {
            let result = app.get(&format!("{path}/installation"), "azforge-app", 200);
            assert_eq!(result["id"], id);
            assert_eq!(result["account"]["login"], owner);
        }
    }
    grant(&app, 42, json!({}), 404);
    let issue = |id| {
        grant(
            &app,
            id,
            json!({"repositories":["guide"],"permissions":{"contents":"write"}}),
            201,
        )["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let fern = issue(17);
    let garden = issue(18);
    let url = format!("{}/fern/guide.git", app.git);
    let meta = app.get("/repos/fern/guide", &fern, 200);
    assert_eq!(meta["clone_url"], url);
    assert_eq!(meta["default_branch"], "trunk");
    grant(&app, 18, json!({"repository_ids":[meta["id"]]}), 403);
    grant(&app, 18, json!({"repositories":["news"]}), 403);
    let sha = publish(root.path(), &url, "trunk", &fern);
    let blob = app.get("/repos/fern/guide/contents/page", &fern, 200)["sha"]
        .as_str()
        .unwrap()
        .to_owned();
    for route in [
        "",
        "/branches",
        "/commits",
        "/contents/page",
        "/git/ref/heads/trunk",
        "/git/refs/heads",
        "/compare/trunk...trunk",
        &format!("/commits/{sha}"),
        &format!("/git/trees/{sha}"),
        &format!("/git/blobs/{blob}"),
    ] {
        app.get(&format!("/repos/fern/guide{route}"), &garden, 403);
    }
    app.get(
        &format!("/repos/garden/guide/git/blobs/{blob}"),
        &garden,
        404,
    );
    deny_git(&app, "/fern/guide", &garden);
    deny_git(&app, "/fern/guide.git", &garden);
    deny_git(&app, "/fern/news.git", &fern);
    drop(app);
    let app = launch(root.path(), CONFIG);
    let token = grant(&app, 17, json!({"repository_ids":[meta["id"]]}), 201);
    assert_eq!(
        app.get(
            "/repos/fern/guide/commits",
            token["token"].as_str().unwrap(),
            200
        )[0]["sha"],
        sha
    );
}

#[test]
fn projects_resolve_by_org_or_legacy_host() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = launch(root.path(), CONFIG);
    let reader = "azforge-reader";
    assert_eq!(
        app.get("/garden/_apis/projects?api-version=7.0", reader, 200)["count"],
        2
    );
    app.get(
        "/garden/_apis/git/repositories/guide?api-version=7.0",
        reader,
        409,
    );
    let repo = app.get(
        "/garden/web/_apis/git/repositories/guide?api-version=7.0",
        reader,
        200,
    );
    let sha = publish(
        root.path(),
        repo["remoteUrl"].as_str().unwrap(),
        "main",
        "azforge-writer",
    );
    let id = repo["id"].as_str().unwrap();
    for path in ["/garden/other", "/fern/web", "/fern"] {
        app.get(
            &format!("{path}/_apis/git/repositories/{id}?api-version=7.0"),
            reader,
            404,
        );
    }
    let legacy = app
        .http
        .get(format!(
            "{}/defaultcollection/web/_apis/git/repositories/{id}/commits?api-version=7.0",
            app.git
        ))
        .header("host", "garden.visualstudio.com")
        .bearer_auth(reader)
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(legacy["value"][0]["commitId"], sha);
    let git_url = format!("{}/DefaultCollection/web/_git/guide", app.git);
    let refs = git(
        root.path(),
        reader,
        &[
            "-c",
            "http.extraHeader=Host: garden.visualstudio.com",
            "ls-remote",
            &git_url,
        ],
        true,
    );
    assert!(refs.contains(&sha));
    assert_eq!(
        app.http
            .get(format!(
                "{}/garden/web/_apis/git/repositories/{id}?api-version=7.0",
                app.git
            ))
            .header("host", "fern.visualstudio.com")
            .bearer_auth(reader)
            .send()
            .unwrap()
            .status(),
        403
    );
}

#[test]
fn bad_catalog_and_unknown_grants_are_startup_errors() {
    let root = tempfile::tempdir_in(".").unwrap();
    let file = root.path().join("azforge.toml");
    for value in ["", "  "] {
        for setting in ["AZFORGE_CONFIG", "AZFORGE_CONIFG"] {
            assert!(
                !Server::command()
                    .env(setting, value)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
    }
    for cfg in [
        CONFIG.replace("18", "17"),
        CONFIG.replace("news", "guide"),
        CONFIG.replace("trunk", "../bad"),
        CONFIG.replace("fern", "../fern"),
        CONFIG.replace("owner", "unknown"),
    ] {
        fs::write(&file, cfg).unwrap();
        let status = Server::command()
            .arg("--config")
            .arg(&file)
            .arg("--shutdown-on-stdin-eof")
            .output()
            .unwrap();
        assert!(!status.status.success());
    }
    fs::write(&file, CONFIG).unwrap();
    for project in ["web", "unknown/web", "garden/unknown"] {
        let result = Server::command()
            .arg("--config")
            .arg(&file)
            .args([
                "--azure-issuer",
                "synthetic",
                "--azure-jwks",
                "http://127.0.0.1:1/keys",
                "--azure-member",
                &format!("appid:viewer:{project}:read"),
            ])
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(project));
    }
}

#[test]
fn explorer_lists_all_pages_in_declaration_order() {
    let root = tempfile::tempdir_in(".").unwrap();
    let repos = (0..103)
        .map(|i| format!("{{name=\"guide-{i}\"}}"))
        .collect::<Vec<_>>()
        .join(",");
    let app = launch(
        root.path(),
        &format!("[[github]]\nowner=\"fern\"\ninstallation=17\nrepositories=[{repos}]"),
    );
    let first = app.admin("/explorer/repos");
    assert_eq!(first["repos"].as_array().unwrap().len(), 100);
    let end = app.admin(&format!(
        "/explorer/repos?cursor={}",
        first["nextCursor"].as_str().unwrap()
    ));
    assert_eq!(end["repos"][2]["name"], "guide-102");
    assert_eq!(end["repos"][2]["owner"], "fern");
    assert!(end.get("nextCursor").is_none());
    let filtered = app.admin("/explorer/repos?q=FERN%2Fguide-102");
    assert_eq!(filtered["repos"], json!([end["repos"][2]]));
    let changed = app
        .http
        .get(format!(
            "{}/explorer/repos?q=garden&cursor={}",
            app.admin,
            first["nextCursor"].as_str().unwrap()
        ))
        .send()
        .unwrap();
    assert_eq!(changed.status(), 409);
}
