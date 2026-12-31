//! Keeps other users of this computer out of the repositories, and refuses what
//! they put there while they could.

use azuniverse_runtime::{keep_private, prepare_data_dir};
use std::{fs, io, path::Path};

/// Closes a data directory that an earlier version left open. Call it with the
/// directory locked, but before Git runs or anything in there is read. Returns
/// false if private files made in it later have to be closed one by one.
pub fn close(root: &Path, repositories: &[String]) -> io::Result<bool> {
    // On Windows, everything inside follows the directory. Elsewhere it stays
    // open for reading, because others may look for the public certificate.
    #[cfg(windows)]
    let done = windows::close(root)?;
    #[cfg(not(windows))]
    let done = false;
    prepare_data_dir(root)?;
    if done {
        return Ok(true);
    }
    // Others can make files in there, so check everything that is used.
    for name in ["azforge-ca.pem", "azforge-leaf.pem"] {
        let path = root.join(name);
        if exists(&path)? {
            check_owner(&path, &owned_or_roots)?;
        }
    }
    let private = [
        azuniverse_runtime::ADMIN_TOKEN_FILE,
        ".azforge-grants",
        ".azforge-grants.next",
        crate::tls::PENDING,
        azuniverse_tls::CA_BUNDLE_NAME,
        azuniverse_tls::SELF_SIGNED_BUNDLE_NAME,
    ];
    let mut open = Vec::new();
    for name in repositories.iter().map(String::as_str).chain(private) {
        let path = root.join(name);
        if !exists(&path)? {
            continue;
        }
        check_owner(&path, &owned)?;
        match keep_private(&path) {
            #[cfg(windows)]
            Ok(()) => windows::check_contents(&path)?,
            #[cfg(not(windows))]
            Ok(()) => {}
            Err(problem) if cfg!(windows) => return Err(io::Error::other(problem)),
            // Such as a drive without permissions.
            Err(problem) => open.push(problem),
        }
    }
    if let Some(first) = open.first() {
        let more = match open.len() - 1 {
            0 => String::new(),
            n => format!(". The same goes for {n} more"),
        };
        crate::log::line(format!("Warning: {first}{more}"));
    }
    Ok(false)
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(crate::import::at(path)(e)),
    }
}

/// Whoever owns a file on Windows can give itself access to it at any time, even
/// in a directory that has been closed since.
fn owned(path: &Path) -> io::Result<bool> {
    // Git asks the same before it trusts a repository. Administrators count as
    // the user if the user is one.
    gix::sec::identity::is_path_owned_by_current_user(path)
}

/// A public certificate may also belong to root, as after restoring a backup, if
/// nobody else can change it. Its content is compared with ours before use. That
/// isn't enough for tokens and keys: others may have chosen what's in root's file.
fn owned_or_roots(path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        if meta.uid() == 0 && meta.mode() & 0o022 == 0 {
            return Ok(true);
        }
    }
    owned(path)
}

fn check_owner(path: &Path, owned: &dyn Fn(&Path) -> io::Result<bool>) -> io::Result<()> {
    if owned(path).map_err(crate::import::at(path))? {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{} belongs to another user of this computer, who may have put it there and can still \
         change it. Look at what it is. Then move it away, or make yourself its owner if you \
         trust it",
        path.display()
    )))
}

/// Whether nothing in the directory belongs to someone else, who may need it.
#[cfg(windows)]
fn only_ours(root: &Path) -> bool {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    let certificates = [
        azuniverse_tls::CA_BUNDLE_NAME,
        azuniverse_tls::SELF_SIGNED_BUNDLE_NAME,
        "azforge-ca.pem",
        "azforge-leaf.pem",
    ];
    // Closing a whole drive is never right, even an empty one.
    std::path::absolute(root).is_ok_and(|path| path.parent().is_some())
        && entries.into_iter().all(|entry| {
            entry.is_ok_and(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with(".azforge-")
                    || name.starts_with(".seed-")
                    // Files that were being written when it was killed.
                    || name.starts_with(".tmp")
                    || certificates.contains(&&*name)
                    || name == azuniverse_runtime::ADMIN_TOKEN_FILE
                    || entry.path().join("azforge-fixture").exists()
            })
        })
}

#[cfg(windows)]
mod windows {
    use super::{Path, check_owner, fs, io, keep_private, only_ours, owned};
    use azuniverse_runtime::NotPrivate;
    use std::{
        collections::BTreeSet,
        os::windows::process::CommandExt,
        path::PathBuf,
        process::{Command, Stdio},
    };

    /// Returns false if the directory has to stay open. This looks at everything
    /// at every start. A file that says it was done before would be no proof,
    /// because others could have made it.
    pub fn close(root: &Path) -> io::Result<bool> {
        let ours = only_ours(root);
        let result = if ours {
            keep_private(root)
        } else {
            // Only find out whether this drive has permissions and owners.
            keep_private(tempfile::tempdir_in(root)?.path())
        };
        match result {
            // Nobody can be kept out. `prepare_data_dir` warns about it.
            Err(problem) if unsupported(&problem) => Ok(true),
            Err(problem) => Err(io::Error::other(problem)),
            Ok(()) if !ours => Ok(false),
            Ok(()) => check_contents(root).map(|()| true),
        }
    }

    fn unsupported(problem: &NotPrivate) -> bool {
        std::error::Error::source(problem)
            .and_then(|reason| reason.downcast_ref::<io::Error>())
            .is_some_and(|reason| reason.kind() == io::ErrorKind::Unsupported)
    }

    /// Checks who owns what is inside, and leaves only the permissions of `path`.
    pub fn check_contents(path: &Path) -> io::Result<()> {
        if !path.is_dir() {
            return check_owners(path, &owned).map(drop);
        }
        // In here, because others may be able to change a temporary directory.
        let saved = tempfile::Builder::new()
            .prefix(".azforge-permissions-")
            .tempfile_in(path)?
            .into_temp_path();
        // First, because `icacls` follows links to files elsewhere.
        let count = check_owners(path, &owned)?;
        // Reading them took about 0.3 ms for each on a busy PC, and a reset 1 ms.
        if count >= 10_000 {
            crate::log::line(format!(
                "Checking the permissions of {count} files and folders in {}",
                path.display()
            ));
        }
        if same_access(&permissions(path, &saved)?, count) {
            return Ok(());
        }
        // Without /c it stops at the first failure. With it, it would report
        // success even if every file failed.
        icacls(&path.join("*"), &["/reset", "/t", "/q"])?;
        // Until then, a folder inside could have been open.
        check_owners(path, &owned).map(drop)
    }

    /// Returns how many files and folders there are.
    pub(super) fn check_owners(
        path: &Path,
        owned: &dyn Fn(&Path) -> io::Result<bool>,
    ) -> io::Result<usize> {
        let mut count = 0;
        let mut pending = vec![path.to_owned()];
        while let Some(path) = pending.pop() {
            let meta = fs::symlink_metadata(&path).map_err(crate::import::at(&path))?;
            if !crate::import::plain(&meta) {
                return Err(io::Error::other(format!(
                    "{} is a link. Azforge doesn't make links in its data directory, so move it \
                     away",
                    path.display()
                )));
            }
            check_owner(&path, owned)?;
            count += 1;
            if meta.is_dir() {
                for entry in fs::read_dir(&path).map_err(crate::import::at(&path))? {
                    pending.push(entry?.path());
                }
            }
        }
        Ok(count)
    }

    fn permissions(path: &Path, saved: &Path) -> io::Result<String> {
        let to = saved.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        icacls(path, &["/save", to, "/t", "/q"])?;
        let text: Vec<u16> = fs::read(saved)?
            .as_chunks()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        Ok(String::from_utf16_lossy(&text))
    }

    /// Reads what `icacls /save` wrote: a name, then its permissions on a line of
    /// their own, with those of the closed directory first. Everything inside must
    /// let in exactly the accounts that the directory passes on, with the same
    /// rights. Whatever looks different is reset.
    fn same_access(saved: &str, count: usize) -> bool {
        let mut lists = saved.lines().filter_map(|line| line.strip_prefix("D:"));
        let passed_on = lists.next().and_then(|own| access(own, "OICI"));
        let Some(passed_on) = passed_on.filter(|access| !access.is_empty()) else {
            return false;
        };
        let mut seen = 1;
        lists.all(|list| {
            seen += 1;
            access(list, "").as_ref() == Some(&passed_on)
        }) && seen == count
    }

    /// The rights and accounts in a list such as `AI(A;OICIID;FA;;;SY)`, where the
    /// flags of an entry start with `flags`. They only say where it came from and
    /// who inherits it, and Windows doesn't always write them the same way. None
    /// for anything but plain permissions, or if there is no list at all.
    fn access<'a>(list: &'a str, flags: &str) -> Option<BTreeSet<(&'a str, &'a str)>> {
        let (kind, entries) = list.split_once('(')?;
        if !["", "P", "AI", "PAI"].contains(&kind) {
            return None;
        }
        let mut access = BTreeSet::new();
        for entry in entries.split('(') {
            let fields: Vec<_> = entry.strip_suffix(')')?.split(';').collect();
            let ["A", own, rights, "", "", account] = fields[..] else {
                return None;
            };
            if own.starts_with(flags) {
                access.insert((rights, account));
            }
        }
        Some(access)
    }

    #[test]
    fn only_the_same_access_needs_no_reset() {
        let saved = |lists: &[&str]| -> String {
            lists
                .iter()
                .map(|list| format!("name\r\nD:{list}\r\n"))
                .collect()
        };
        let root = "PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;OW)";
        let folder = "AI(A;OICIID;FA;;;SY)(A;OICIID;FA;;;OW)";
        let file = "AI(A;ID;FA;;;SY)(A;ID;FA;;;OW)";
        assert!(same_access(&saved(&[root, folder, file]), 3));
        assert!(!same_access(&saved(&[root, folder, file]), 4));
        // In a profile, and in a profile on Windows Server, which also gives a
        // system component access to the profile itself.
        assert!(same_access(
            &saved(&["(A;OICIID;FA;;;SY)", "(A;ID;FA;;;SY)"]),
            2
        ));
        let server = "P(A;OICI;FA;;;SY)(A;;0x100020;;;S-1-15-3-1)";
        assert!(same_access(&saved(&[server, "(A;;FA;;;SY)"]), 2));
        for other in [
            "NO_ACCESS_CONTROL",
            "P",
            "PAI(A;;FA;;;SY)",
            "AI(A;ID;FA;;;SY)(A;ID;FA;;;OW)(A;ID;0x1301bf;;;BU)",
            "AI(A;ID;FA;;;SY)(A;ID;FR;;;OW)",
            "AI(D;;FA;;;SY)(A;ID;FA;;;SY)(A;ID;FA;;;OW)",
            "AI(XA;;FA;;;SY;(1==1))(A;ID;FA;;;SY)(A;ID;FA;;;OW)",
        ] {
            assert!(!same_access(&saved(&[root, folder, other]), 3), "{other}");
        }
        let open = "NO_ACCESS_CONTROL";
        assert!(!same_access(&saved(&[open, open]), 2));
    }

    /// Runs it from Windows' own folder, never one that PATH finds first.
    fn icacls(path: &Path, args: &[&str]) -> io::Result<()> {
        const NO_WINDOW: u32 = 0x0800_0000;
        let windows = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::other("the variable SystemRoot isn't set"))?;
        let output = Command::new(windows.join("System32").join("icacls.exe"))
            .arg(path)
            .args(args)
            .stdin(Stdio::null())
            .creation_flags(NO_WINDOW)
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        // The exit code is the Windows error.
        let error = output.status.code().map(io::Error::from_raw_os_error);
        Err(crate::import::at(path)(
            error.unwrap_or_else(|| io::Error::other("icacls was stopped")),
        ))
    }

    #[test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    fn anything_of_another_user_stops_the_start() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let root = dir.path().join("data");
        fs::create_dir_all(root.join("repo/objects")).unwrap();
        for name in ["repo/config", "repo/objects/pack", ".azforge-grants.next"] {
            fs::write(root.join(name), "").unwrap();
        }
        check_owners(&root, &owned).unwrap();
        let inside = ["repo", r"repo\objects\pack", ".azforge-grants.next"];
        for foreign in inside
            .map(|name| root.join(name))
            .into_iter()
            .chain([root.clone()])
        {
            let error = check_owners(&root, &|path| Ok(path != foreign)).unwrap_err();
            let start = format!("{} belongs to", foreign.display());
            assert!(error.to_string().starts_with(&start), "{error}");
        }
    }
}
