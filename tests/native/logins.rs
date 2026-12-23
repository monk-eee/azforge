use super::*;
use std::fs;

const WARNING: &str = "The public sample logins are on:";

// A file that v0.1.0 accepts, with one project closed to everybody.
const V010: &str = r#"
[[github]]
owner = "fern"
installation = 17
permissions = { contents = "write", metadata = "read" }
repositories = [{ name = "guide" }]

[[azure]]
organization = "garden"
project = "web"
repositories = [{ name = "guide", default_branch = "trunk" }]

[[azure]]
organization = "garden"
project = "closed"
sample_logins = false
repositories = [{ name = "plans" }]
"#;

struct Run {
    app: Server,
    log: std::path::PathBuf,
}

/// Starts with this configuration in `root`, keeping what it logs.
fn start(root: &Path, config: &str, args: &[&str]) -> Run {
    fs::write(root.join("azforge.toml"), config).unwrap();
    let log = root.join("log.txt");
    let mut cmd = Server::command();
    cmd.current_dir(root)
        .args(["--config", "azforge.toml", "--data-dir", "store"])
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
        ])
        .args(args)
        .stderr(fs::File::create(&log).unwrap());
    Run {
        app: Server::launch(cmd),
        log,
    }
}

fn refusal(root: &Path, args: &[&str]) -> String {
    let result = Server::command()
        .current_dir(root)
        .args(["--port", "0", "--admin-port", "0", "--data-dir", "refused"])
        .args(args)
        .output()
        .unwrap();
    assert!(!result.status.success() && result.stdout.is_empty());
    assert!(!root.join("refused").exists());
    String::from_utf8(result.stderr).unwrap()
}

fn issue(app: &Server, installation: u64, login: &str) -> reqwest::blocking::Response {
    app.http
        .post(format!(
            "{}/app/installations/{installation}/access_tokens",
            app.git
        ))
        .bearer_auth(login)
        .send()
        .unwrap()
}

const AZURE: &str = "_apis/git/repositories?api-version=7.1";

#[test]
fn a_v010_configuration_behaves_the_same_and_warns_once() {
    let dir = tempfile::tempdir_in(".").unwrap();
    for _ in 0..2 {
        let Run { app, log } = start(dir.path(), V010, &[]);
        let token: Value = issue(&app, 17, "azforge-app").json().unwrap();
        let token = token["token"].as_str().unwrap();
        assert_eq!(app.get("/repos/fern/guide", token, 200)["name"], "guide");
        let open = app.get(&format!("/garden/web/{AZURE}"), "azforge-writer", 200);
        assert_eq!(open["value"][0]["defaultBranch"], "refs/heads/trunk");
        let all = app.get(&format!("/garden/{AZURE}"), "azforge-writer", 200);
        assert_eq!(all["count"], 1, "{all}");
        drop(app);
        let text = fs::read_to_string(log).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(
            text.starts_with(WARNING) && text.contains("can read and push to fern and garden/web."),
            "{text}"
        );
    }
}

#[test]
fn choosing_sample_logins_hides_the_warning() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let config = V010.replace(
        "repositories = [{ name = \"guide\"",
        "sample_logins = true\nrepositories = [{ name = \"guide\"",
    );
    assert_ne!(config, V010);
    let Run { app, log } = start(dir.path(), &config, &[]);
    assert_eq!(issue(&app, 17, "azforge-app").status(), 201);
    drop(app);
    assert_eq!(fs::read_to_string(log).unwrap(), "");
}

#[test]
fn samples_do_not_warn() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let log = dir.path().join("log.txt");
    let mut cmd = Server::command();
    cmd.args([
        "--port",
        "0",
        "--admin-port",
        "0",
        "--shutdown-on-stdin-eof",
    ])
    .stderr(fs::File::create(&log).unwrap());
    drop(Server::launch(cmd));
    assert_eq!(fs::read_to_string(log).unwrap(), "");
}

#[test]
fn the_warning_says_what_the_permissions_allow() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let config = format!(
        "{}\n{}",
        V010.replace("contents = \"write\"", "contents = \"read\""),
        "[[github]]\nowner = \"moss\"\ninstallation = 18\npermissions = { issues = \"read\" }\nrepositories = [{ name = \"guide\" }]\n"
    );
    let Run { app, log } = start(dir.path(), &config, &[]);
    drop(app);
    let text = fs::read_to_string(log).unwrap();
    // Nobody can read files in moss, so it isn't mentioned.
    assert!(
        text.contains("can read and push to garden/web, and read fern."),
        "{text}"
    );
}

/// `V010` with sample logins off for GitHub, for Azure Repos, or for both.
fn closing(github: bool, azure: bool) -> String {
    let mut config = V010.to_owned();
    if github {
        config = config.replace(
            "installation = 17",
            "installation = 17\nsample_logins = false",
        );
    }
    if azure {
        config = config.replace(
            "project = \"web\"",
            "project = \"web\"\nsample_logins = false",
        );
    }
    config
}

#[test]
fn one_closed_provider_warns_and_the_other_keeps_working() {
    for (github, reason) in [
        (true, "GitHub has no working login"),
        (false, "Azure Repos has no working login"),
    ] {
        let dir = tempfile::tempdir_in(".").unwrap();
        let Run { app, log } = start(dir.path(), &closing(github, !github), &[]);
        let (app_status, azure) = if github { (401, 200) } else { (201, 403) };
        assert_eq!(issue(&app, 17, "azforge-app").status(), app_status);
        let path = "/garden/web/_git/guide/info/refs?service=git-upload-pack";
        let status = app
            .http
            .get(format!("{}{path}", app.git))
            .bearer_auth("azforge-writer")
            .send()
            .unwrap()
            .status();
        assert_eq!(status, azure);
        drop(app);
        let text = fs::read_to_string(log).unwrap();
        let named: Vec<_> = text
            .lines()
            .filter(|l| l.contains("no working login"))
            .collect();
        assert!(
            named.len() == 1 && named[0].starts_with(reason) && named[0].contains("sample_logins"),
            "{text}"
        );
    }
}

#[test]
fn a_configuration_without_any_login_is_refused_by_name() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let both = closing(true, true);
    fs::write(root.join("both.toml"), &both).unwrap();
    fs::write(
        root.join("github.toml"),
        both.split_once("[[azure]]").unwrap().0,
    )
    .unwrap();
    for (file, providers) in [
        ("both.toml", &["GitHub", "Azure Repos"][..]),
        ("github.toml", &["GitHub"]),
    ] {
        let message = refusal(root, &["--config", file]);
        assert!(message.contains("sample_logins"), "{message}");
        for provider in ["GitHub", "Azure Repos"] {
            let named = message.contains(&format!("{provider} has no working login"));
            assert_eq!(named, providers.contains(&provider), "{message}");
        }
    }
    fs::create_dir(root.join("pages")).unwrap();
    fs::write(root.join("pages/README.md"), "# Fern\n").unwrap();
    for (target, signed) in [
        ("github:fern/guide", "--github-app-issuer"),
        ("azure:garden/web/guide", "--azure-issuer"),
    ] {
        let source = ["--import", target, "--folder", "pages"];
        let message = refusal(root, &[&source[..], &["--sample-logins", "false"]].concat());
        assert!(
            message.contains(signed) && message.contains("--sample-logins"),
            "{message}"
        );
    }
}

#[test]
fn signed_logins_work_without_the_sample_ones() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let (public, _) = key_pair();
    fs::write(root.join("app.pem"), public).unwrap();
    let github = V010.split_once("[[azure]]").unwrap().0;
    let github = github.replace(
        "installation = 17",
        "installation = 17\nsample_logins = false",
    );
    let signed = [
        "--github-app-issuer",
        "12345",
        "--github-app-public-key",
        "app.pem",
    ];
    let Run { app, log } = start(root, &github, &signed);
    assert_eq!(issue(&app, 17, "azforge-app").status(), 401);
    drop(app);
    assert_eq!(fs::read_to_string(log).unwrap(), "");
}

#[test]
fn turning_sample_logins_off_ends_their_tokens() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    let config = |fern: bool| {
        format!(
            r#"
[[github]]
owner = "fern"
installation = 17
sample_logins = {fern}
repositories = [{{ name = "guide" }}]
[[github]]
owner = "moss"
installation = 18
sample_logins = true
repositories = [{{ name = "guide" }}]
"#
        )
    };
    let token = |app: &Server, id| {
        let body: Value = issue(app, id, "azforge-app").json().unwrap();
        body["token"].as_str().unwrap().to_owned()
    };
    let Run { app, .. } = start(root, &config(true), &[]);
    let (fern, moss) = (token(&app, 17), token(&app, 18));
    app.get("/repos/fern/guide", &fern, 200);
    drop(app);
    let Run { app, .. } = start(root, &config(false), &[]);
    app.get("/repos/fern/guide", &fern, 401);
    app.get("/repos/moss/guide", &moss, 200);
    assert_eq!(issue(&app, 17, "azforge-app").status(), 401);
    assert_eq!(issue(&app, 18, "azforge-app").status(), 201);
}

#[test]
fn imports_take_the_choice_from_a_flag_or_the_environment() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let root = dir.path();
    fs::create_dir(root.join("pages")).unwrap();
    fs::write(root.join("pages/README.md"), "# Fern\n").unwrap();
    for (index, (flag, variable, warns)) in [
        (None, None, true),
        (Some("true"), None, false),
        (None, Some("true"), false),
    ]
    .into_iter()
    .enumerate()
    {
        let log = root.join(format!("log-{index}.txt"));
        let mut cmd = Server::command();
        cmd.current_dir(root)
            .args(["--import", "azure:garden/web/guide", "--folder", "pages"])
            .args([
                "--port",
                "0",
                "--admin-port",
                "0",
                "--shutdown-on-stdin-eof",
            ])
            .stderr(fs::File::create(&log).unwrap());
        if let Some(value) = flag {
            cmd.args(["--sample-logins", value]);
        }
        if let Some(value) = variable {
            cmd.env("AZFORGE_SAMPLE_LOGINS", value);
        }
        let app = Server::launch(cmd);
        app.get(&format!("/garden/web/{AZURE}"), "azforge-reader", 200);
        drop(app);
        let text = fs::read_to_string(log).unwrap();
        assert_eq!(text.contains(WARNING), warns, "{text}");
    }
}
