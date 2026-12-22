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

#[test]
fn ambiguous_case_only_legacy_stores_name_both_directories() {
    use ring::digest::{SHA256, digest};
    let root = tempfile::tempdir_in(".").unwrap();
    let routes = ["/fern/guide.git", "/Fern/guide.git"];
    let ids = routes.map(|route| {
        format!(
            "repo-{}",
            digest(&SHA256, route.as_bytes())
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    });
    for id in &ids {
        let dir = root.path().join(id);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("azforge-fixture"), id).unwrap();
    }
    let config = root.path().join("config.toml");
    fs::write(
        &config,
        CONFIG.replacen("owner=\"fern\"", "owner=\"Fern\"", 1),
    )
    .unwrap();
    let output = Server::command()
        .arg("--config")
        .arg(config)
        .arg("--data-dir")
        .arg(root.path())
        .arg("--shutdown-on-stdin-eof")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(ids.iter().all(|id| error.contains(id.as_str())), "{error}");
}

#[test]
fn restart_preserves_mixed_case_routes_and_ids() {
    let root = tempfile::tempdir_in(".").unwrap();
    let first = CONFIG
        .replace("fern", "FeRn")
        .replace("guide", "GuIdE")
        .replace("web", "Web");
    let app = launch(root.path(), &first);
    let token = grant(&app, 17, json!({"repositories":["guide"]}), 201)["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let meta = app.get("/repos/fern/guide", &token, 200);
    let sha = publish(
        root.path(),
        meta["clone_url"].as_str().unwrap(),
        "trunk",
        &token,
    );
    let azure = app.get(
        "/garden/web/_apis/git/repositories/guide?api-version=7.0",
        "azforge-reader",
        200,
    );
    drop(app);
    let app = launch(root.path(), CONFIG);
    assert_eq!(app.get("/repos/fern/guide", &token, 200)["id"], meta["id"]);
    assert_eq!(
        app.get("/repos/fern/guide/commits/trunk", &token, 200)["sha"],
        sha
    );
    let reopened = app.get(
        "/garden/web/_apis/git/repositories/guide?api-version=7.0",
        "azforge-reader",
        200,
    );
    assert_eq!(reopened["id"], azure["id"]);
    assert_eq!(reopened["project"]["id"], azure["project"]["id"]);
}

#[test]
fn short_project_grants_must_be_unique_regardless_of_case() {
    let root = tempfile::tempdir_in(".").unwrap();
    let config = root.path().join("config.toml");
    fs::write(
        &config,
        CONFIG.replacen("project=\"web\"", "project=\"Web\"", 1),
    )
    .unwrap();
    let output = Server::command()
        .arg("--config")
        .arg(config)
        .args([
            "--azure-issuer",
            "synthetic",
            "--azure-jwks",
            "http://127.0.0.1:1/keys",
            "--azure-member",
            "appid:reader:web:read",
            "--shutdown-on-stdin-eof",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ambiguous Azure project: web"));
}

#[test]
fn legacy_host_accepts_short_rest_project_paths() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = launch(root.path(), CONFIG);
    let response = app
        .http
        .get(format!(
            "{}/web/_apis/git/repositories?api-version=7.1",
            app.git
        ))
        .header("host", "garden.visualstudio.com")
        .bearer_auth("azforge-reader")
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().unwrap()["count"], 2);
}

#[test]
fn mixed_case_git_marker_checks_legacy_organization() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = launch(root.path(), CONFIG);
    for marker in ["_git", "_Git", "_GIT"] {
        for service in ["git-upload-pack", "git-receive-pack"] {
            let base = format!("{}/garden/web/{marker}/guide", app.git);
            for request in [
                app.http.get(format!("{base}/info/refs?service={service}")),
                app.http.post(format!("{base}/{service}")),
            ] {
                let response = request
                    .header("host", "fern.visualstudio.com")
                    .bearer_auth("azforge-writer")
                    .send()
                    .unwrap();
                assert_eq!(response.status(), 403);
            }
        }
    }
    for prefix in ["garden/web", "web", "DefaultCollection/web"] {
        let response = app
            .http
            .get(format!(
                "{}/{prefix}/_GIT/guide/info/refs?service=git-upload-pack",
                app.git
            ))
            .header("host", "garden.visualstudio.com")
            .bearer_auth("azforge-reader")
            .send()
            .unwrap();
        assert_eq!(response.status(), 200);
    }
}

#[test]
fn failed_snapshot_write_reports_failure_but_does_not_reauthorize() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(root.path(), None);
    let token = app.token(json!({}));
    let blocked = root.path().join(".azforge-grants.next");
    fs::create_dir(&blocked).unwrap();
    let response = app
        .http
        .delete(format!("{}/installation/token", app.git))
        .bearer_auth(&token)
        .send()
        .unwrap();
    assert_eq!(response.status(), 500);
    app.get("/repos/octo/docs", &token, 401);
    fs::remove_dir(blocked).unwrap();
    app.token(json!({}));
    drop(app);
    Server::start(root.path(), None).get("/repos/octo/docs", &token, 401);
}

#[cfg(windows)]
fn deny_replacement(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::File::options()
        .read(true)
        .share_mode(1)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[test]
fn locked_snapshot_cannot_restore_a_revoked_grant() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(root.path(), None);
    let token = app.token(json!({}));
    let lock = deny_replacement(&root.path().join(".azforge-grants"));
    let revoked = app
        .http
        .delete(format!("{}/installation/token", app.git))
        .bearer_auth(&token)
        .send()
        .unwrap();
    app.get("/repos/octo/docs", &token, 401);
    assert_eq!(revoked.status(), 204);
    let second = app.token(json!({}));
    drop(app);
    let app = Server::start(root.path(), None);
    app.get("/repos/octo/docs", &token, 401);
    app.get("/repos/octo/docs", &second, 200);
    drop(app);
    drop(lock);
    let app = Server::start(root.path(), None);
    app.get("/repos/octo/docs", &token, 401);
    app.get("/repos/octo/docs", &second, 200);
}

#[cfg(windows)]
#[test]
fn locked_expired_snapshot_does_not_block_startup() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(root.path(), None);
    let token = app.token(json!({}));
    drop(app);
    let store = root.path().join(".azforge-grants");
    let mut data: Value = serde_json::from_slice(&fs::read(&store).unwrap()).unwrap();
    for grant in data.as_object_mut().unwrap().values_mut() {
        grant["expires"] = json!(0)
    }
    fs::write(&store, data.to_string()).unwrap();
    let _lock = deny_replacement(&store);
    let app = Server::start(root.path(), None);
    app.get("/repos/octo/docs", &token, 401);
}

#[test]
fn restart_removes_only_staged_grant_files() {
    let root = tempfile::tempdir_in(".").unwrap();
    let staged = root.path().join(".azforge-grants-tmp-abcdef");
    let other = root.path().join(".tmpabcdef");
    for path in [&staged, &other] {
        fs::write(path, b"pending").unwrap()
    }
    let _app = Server::start(root.path(), None);
    assert!(!staged.exists());
    assert!(other.exists());
}

#[test]
fn independent_app_issuers_and_grants_survive_only_matching_configuration() {
    let root = tempfile::tempdir_in(".").unwrap();
    let mut config = CONFIG.to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut jwts = Vec::new();
    for id in [17, 18] {
        let (public, key) = key_pair();
        fs::write(root.path().join(format!("{id}.pem")), public).unwrap();
        let entry = format!("installation={id}");
        config=config.replace(&entry,&format!("{entry}\napp_issuer=\"{id}\"\napp_public_key=\"{id}.pem\"\npermissions={{contents=\"read\",issues=\"write\"}}"));
        jwts.push(signed_app(
            &key,
            "RS256",
            &json!({"iss":id,"iat":now-60,"exp":now+600}),
        ));
    }
    let app = launch(root.path(), &config);
    let mut tokens = Vec::new();
    for (i, owner) in ["Fern", "GARDEN"].iter().enumerate() {
        let path = format!("/repos/{owner}/GUIDE/installation");
        let id = 17 + i;
        assert_eq!(app.get(&path, &jwts[i], 200)["app_id"], id);
        app.get(&path, &jwts[1 - i], 401);
        app.get(&path, "azforge-app", 401);
        let issue = |jwt: &str, p: Value| {
            app.http
                .post(format!("{}/app/installations/{id}/access_tokens", app.git))
                .bearer_auth(jwt)
                .json(&p)
                .send()
                .unwrap()
        };
        assert_eq!(issue(&jwts[1 - i], json!({})).status(), 401);
        assert_eq!(
            issue(&jwts[i], json!({"permissions":{"contents":"write"}})).status(),
            422
        );
        let grant: Value = issue(&jwts[i], json!({"repositories":["GuIdE"]}))
            .error_for_status()
            .unwrap()
            .json()
            .unwrap();
        assert_eq!(grant["permissions"]["contents"], "read");
        tokens.push(grant["token"].as_str().unwrap().to_string());
    }
    drop(app);
    let store = fs::read_to_string(root.path().join("store/.azforge-grants")).unwrap();
    assert!(tokens.iter().all(|token| !store.contains(token)));
    let app = launch(root.path(), &config);
    app.get("/repos/FERN/guide", &tokens[0], 200);
    app.get("/repos/FERN/guide", &tokens[1], 404);
    assert_eq!(
        app.http
            .delete(format!("{}/installation/token", app.git))
            .bearer_auth(&tokens[0])
            .send()
            .unwrap()
            .status(),
        204
    );
    drop(app);
    let app = launch(root.path(), &config);
    app.get("/repos/fern/guide", &tokens[0], 401);
    app.get("/repos/garden/guide", &tokens[1], 200);
    drop(app);
    let app = launch(root.path(), CONFIG);
    app.get("/repos/garden/guide", &tokens[1], 401);
    drop(app);
    let app = launch(root.path(), &config);
    app.get("/repos/garden/guide", &tokens[1], 401);
}

#[test]
fn metadata_grant_never_grants_contents_and_route_case_preserves_scope() {
    let root = tempfile::tempdir_in(".").unwrap();
    let app = Server::start(root.path(), None);
    let p = json!({"metadata":"read","pull_requests":"read","statuses":"write","issues":"read","workflows":"write"});
    let g = grant(
        &app,
        42,
        json!({"repositories":["DOCS"],"permissions":p}),
        201,
    );
    assert_eq!(g["permissions"], p);
    let token = g["token"].as_str().unwrap();
    let meta = app.get("/repos/OCTO/Docs", token, 200);
    assert_eq!(meta["owner"]["login"], "octo");
    assert_eq!(meta["private"], true);
    assert_eq!(meta["archived"], false);
    assert_eq!(meta["html_url"], format!("{}/octo/docs", app.git));
    assert_eq!(meta["permissions"]["pull"], false);
    assert_eq!(meta["permissions"]["push"], false);
    app.get("/repos/OCTO/Docs/commits", token, 403);
    app.get("/repos/OCTO/Other", token, 404);
    deny_git(&app, "/Octo/DOCS.git", token);
    let read = app.token(json!({"repositories":["dOcs"],"permissions":{"contents":"read"}}));
    git(
        root.path(),
        &read,
        &["ls-remote", &format!("{}/OCTO/Docs.git", app.git)],
        true,
    );
    git(
        root.path(),
        "azforge-reader",
        &["ls-remote", &format!("{}/Acme/SITE/_git/DOCS", app.git)],
        true,
    );
    app.get(
        "/ACME/sItE/_apis/git/repositories/DOCS?api-version=7.1",
        "azforge-reader",
        200,
    );
    app.get(
        "/ACME/PRIVATE/_apis/git/repositories/DOCS?api-version=7.1",
        "azforge-reader",
        403,
    );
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
        app.get(&format!("/repos/fern/guide{route}"), &garden, 404);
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
    fs::write(&file, CONFIG.replace("owner=\"garden\"", "owner=\"FeRn\"")).unwrap();
    let duplicate = Server::command()
        .arg("--config")
        .arg(&file)
        .arg("--shutdown-on-stdin-eof")
        .output()
        .unwrap();
    assert!(!duplicate.status.success());
    assert!(
        String::from_utf8_lossy(&duplicate.stderr)
            .contains("one GitHub App installation per owner")
    );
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
