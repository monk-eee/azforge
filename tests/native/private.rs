//! Other users of this computer can't get at the repositories.

use super::*;
use std::fs;

#[test]
fn a_repository_that_names_a_program_is_refused_until_it_is_removed() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    let config = store.join("az-site").join("config");
    let before = fs::read_to_string(&config).unwrap();
    let changed = format!("{before}[gc]\n\tauto = 9000\n\trecentObjectsHook = ./run-me\n");
    fs::write(&config, &changed).unwrap();
    let line = format!("line {}", changed.lines().count());
    let message = startup::failure(dir.path(), &[]);
    for part in ["az-site", "config", &line, "gc.recentobjectshook"] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert!(!message.contains("run-me"), "{message}");

    // The setting that starts nothing may stay.
    let harmless = changed.replace("\trecentObjectsHook = ./run-me\n", "");
    fs::write(&config, &harmless).unwrap();
    drop(Server::start(&store, None));
    assert_eq!(fs::read_to_string(&config).unwrap(), harmless);

    // Git would look here before it looks at the repository itself.
    fs::create_dir(store.join("az-site").join(".git")).unwrap();
    let message = startup::failure(dir.path(), &[]);
    assert!(message.contains(".git doesn't belong there"), "{message}");
}

#[cfg(unix)]
#[test]
fn an_open_repository_is_closed_and_an_open_directory_gets_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    drop(Server::start(&store, None));
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let repo = store.join("gh-docs");
    assert_eq!(mode(&repo), 0o700);
    fs::set_permissions(&repo, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o777)).unwrap();
    let output = Server::command()
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
        ])
        .arg("--data-dir")
        .arg(&store)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    assert_eq!(mode(&repo), 0o700);
    // Others may need the public certificate in here.
    assert_eq!(mode(&store), 0o777);
    let warnings = log
        .lines()
        .filter(|line| line.starts_with("Warning: other users"));
    assert_eq!(warnings.count(), 1, "{log}");

    // Without a data directory, everything is in a temporary one.
    let mut cmd = Server::command();
    cmd.env("TMPDIR", dir.path());
    cmd.args([
        "--port",
        "0",
        "--admin-port",
        "0",
        "--shutdown-on-stdin-eof",
    ]);
    let app = Server::launch(cmd);
    let temporary = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("gh-docs").exists() && *path != store)
        .unwrap();
    assert_eq!(mode(&temporary), 0o700);
    drop(app);
}

#[cfg(windows)]
#[test]
fn a_data_directory_that_others_could_change_is_closed() {
    const USERS: &str = "*S-1-5-32-545:(OI)(CI)M";
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let icacls = |path: &Path, args: &[&str]| {
        let done = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    let open = |path: &Path| {
        let saved = dir.path().join("saved");
        icacls(path, &["/save", saved.to_str().unwrap()]);
        let bytes = fs::read(saved).unwrap();
        let text: Vec<u16> = bytes
            .as_chunks()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        // Everyone, signed-in users and Users.
        let text = String::from_utf16(&text).unwrap();
        [";WD)", ";AU)", ";BU)"]
            .iter()
            .any(|who| text.contains(who))
    };
    drop(Server::start(&store, None));
    let config = store.join("gh-docs").join("config");
    assert!(!open(&store) && !open(&config));

    // As an earlier version left it, for example directly on a drive.
    icacls(&store, &["/grant", USERS]);
    assert!(open(&config));
    drop(Server::start(&store, None));
    assert!(!open(&store) && !open(&config));

    // A file can have permissions of its own.
    icacls(&store, &["/grant", USERS]);
    icacls(&config, &["/inheritance:r", "/grant:r", "*S-1-5-32-545:M"]);
    drop(Server::start(&store, None));
    assert!(!open(&config));

    // Something else in there may be shared on purpose, so close only ours.
    fs::write(store.join("notes.txt"), "shared").unwrap();
    icacls(&store, &["/grant", USERS]);
    let app = Server::start(&store, None);
    app.token(json!({}));
    app.token(json!({}));
    let grants = || {
        [".azforge-grants", ".azforge-grants.next"]
            .map(|name| store.join(name))
            .into_iter()
            .filter(|path| path.exists())
            .collect::<Vec<_>>()
    };
    assert!(!grants().is_empty() && !grants().iter().any(|path| open(path)));
    drop(app);
    assert!(!grants().is_empty() && !grants().iter().any(|path| open(path)));
    assert!(open(&store) && open(&store.join("notes.txt")) && !open(&config));
}

#[cfg(windows)]
#[test]
fn a_new_trust_file_is_protected_without_a_warning() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let trust = dir.path().join("trust.pem");
    let output = Server::command()
        .args([
            "--port",
            "0",
            "--admin-port",
            "0",
            "--shutdown-on-stdin-eof",
        ])
        .args(["--tls-generate", "--tls-self-signed", "--tls-export"])
        .arg(&trust)
        .arg("--data-dir")
        .arg(dir.path().join("store"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && log.is_empty(), "{log}");
}

#[cfg(windows)]
#[test]
fn a_link_in_a_repository_is_refused_and_not_followed() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let (store, outside) = (dir.path().join("store"), dir.path().join("outside"));
    drop(Server::start(&store, None));
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("note"), "").unwrap();
    let icacls = |args: &[&str]| {
        let note = outside.join("note");
        let done = Command::new("icacls")
            .arg(note)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        done.stdout
    };
    icacls(&["/grant", "*S-1-5-32-545:M"]);
    let before = icacls(&[]);
    let link = store.join("gh-docs").join("refs").join("link");
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output();
    assert!(made.unwrap().status.success());
    let message = startup::failure(dir.path(), &[]);
    assert!(message.contains("link is a link"), "{message}");
    assert_eq!(icacls(&[]), before);
}

/// Needs an administrator, who may give a file to someone else. CI has one.
#[test]
fn what_another_user_put_there_stops_the_start() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let give_away = |path: &Path| {
        #[cfg(windows)]
        let mut command = Command::new("icacls");
        #[cfg(windows)]
        command
            .arg(path)
            .args(["/setowner", "*S-1-5-19", "/t", "/q"]);
        #[cfg(unix)]
        let mut command = Command::new("sudo");
        #[cfg(unix)]
        command.args(["-n", "chown", "1"]).arg(path);
        let done = command.stdin(Stdio::null()).output();
        let done = done.is_ok_and(|output| output.status.success());
        assert!(
            done || std::env::var_os("CI").is_none(),
            "{}",
            path.display()
        );
        done
    };
    // As if someone had made it while the directory was open.
    // Something else in it keeps the directory open on Windows.
    let made = [".azforge-grants.next", "local-ca.pem", "azforge-ca.pem"];
    let mut cases = made.map(|name| (name, true)).to_vec();
    if cfg!(windows) {
        cases.extend(["gh-docs", "gh-docs/config", ""].map(|name| (name, false)));
        cases.extend([("gh-docs/config", true), (".azforge-grants.next", false)]);
    }
    for (name, shared) in cases {
        let _ = fs::remove_dir_all(&store);
        drop(Server::start(&store, None));
        let path = store.join(name);
        if made.contains(&name) {
            fs::write(&path, "{}").unwrap();
        }
        if shared {
            fs::write(store.join("notes.txt"), "").unwrap();
        }
        if !give_away(&path) {
            eprintln!("not tested: this needs an administrator");
            return;
        }
        let message = startup::failure(dir.path(), &[]);
        assert!(message.contains("belongs to another user"), "{message}");
    }
}

/// Needs sudo without a password. CI has it.
#[cfg(unix)]
#[test]
fn of_roots_files_only_a_closed_certificate_is_accepted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in(".").unwrap();
    let store = dir.path().join("store");
    let start = || Server::with_args(&store, None, None, &["--tls-generate"]);
    drop(start());
    let trust = store.join("azforge-ca.pem");
    let before = fs::read(&trust).unwrap();
    let give_to_root = |path: &Path| {
        let mut command = Command::new("sudo");
        command.args(["-n", "chown", "0:0"]).arg(path);
        let done = command.stdin(Stdio::null()).output();
        let done = done.is_ok_and(|output| output.status.success());
        assert!(done || std::env::var_os("CI").is_none(), "sudo failed");
        done
    };
    if !give_to_root(&trust) {
        eprintln!("not tested: this needs sudo");
        return;
    }
    drop(start());
    assert_eq!(fs::read(&trust).unwrap(), before);

    // Others could still change this one, and clients trust what is in it.
    let refused = |name: &str| {
        let message = startup::failure(dir.path(), &["--tls-generate"]);
        let expected = format!("{name} belongs to another user");
        assert!(message.contains(&expected), "{message}");
    };
    fs::remove_file(&trust).unwrap();
    fs::write(&trust, &before).unwrap();
    fs::set_permissions(&trust, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(give_to_root(&trust));
    refused("azforge-ca.pem");
    fs::remove_file(&trust).unwrap();

    // Someone else may have chosen the tokens in this one.
    let grants = store.join(".azforge-grants.next");
    fs::write(&grants, "{}").unwrap();
    assert!(give_to_root(&grants));
    refused(".azforge-grants.next");
}
