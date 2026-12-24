//! Git starts programs that a repository's own settings name. Someone who could
//! once change a data directory may have left such a setting there, so look at
//! them before Git does.

use std::{io, path::Path};

/// Refuses a repository with settings that Azforge doesn't write and that
/// aren't known to be harmless.
pub fn check(repo: &Path) -> io::Result<()> {
    // Git would take its settings from these instead, or as well.
    // The last two make it read, and pass on, the objects of other repositories.
    for name in [
        ".git",
        "commondir",
        "config.worktree",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        let path = repo.join(name);
        if std::fs::symlink_metadata(&path).is_ok() {
            return Err(io::Error::other(format!(
                "{} doesn't belong there. Because of it, Git could start a program or read \
                 other repositories. Move it away and start again. {WHO}",
                path.display()
            )));
        }
    }
    let path = repo.join("config");
    let data = std::fs::read(&path).map_err(crate::import::at(&path))?;
    if let Some((line, problem)) = unexpected(&String::from_utf8_lossy(&data)) {
        return Err(io::Error::other(format!(
            "{}, line {line}: {problem}. Git can start programs that its settings name, so \
             Azforge allows only harmless ones. Remove it and start again. {WHO}",
            path.display()
        )));
    }
    // Whoever made a file can still change it on Windows, even in a directory
    // that has been closed since. So make it ours.
    #[cfg(windows)]
    {
        use std::io::Write;
        let mut own = tempfile::NamedTempFile::new_in(repo)?;
        own.write_all(&data)?;
        let mut own = Some(own.into_temp_path());
        crate::git::retry_while_held(|| match own.take().map(|own| own.persist(&path)) {
            Some(Err(e)) => {
                own = Some(e.path);
                Err(e.error)
            }
            _ => Ok(()),
        })
        .map_err(crate::import::at(&path))?;
    }
    Ok(())
}

const WHO: &str = "If you didn't add it, someone else could change files here";

/// Finds the first setting that isn't known to be harmless. Git's format has
/// more to it than this. Anything unusual counts as unexpected, so that Git
/// can't find a setting that this doesn't see.
fn unexpected(text: &str) -> Option<(usize, String)> {
    const SPACE: [char; 3] = [' ', '\t', '\r'];
    let name = |text: &str| {
        text.starts_with(|c: char| c.is_ascii_alphabetic())
            && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let mut section = String::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, line) in text.split('\n').enumerate() {
        let line = line.trim_matches(SPACE);
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let unclear = || Some((index + 1, "Azforge can't read this line".to_owned()));
        // A backslash at the end continues on the next line.
        if line.ends_with('\\') {
            return unclear();
        }
        if let Some(header) = line.strip_prefix('[') {
            let Some(header) = header.strip_suffix(']') else {
                return unclear();
            };
            let (title, rest) = header.split_once(SPACE).unwrap_or((header, "\"\""));
            let quoted = rest
                .trim_matches(SPACE)
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'));
            if !name(title) || quoted.is_none_or(|name| name.contains(['"', '\\'])) {
                return unclear();
            }
            section = title.to_ascii_lowercase();
            continue;
        }
        let (key, value) = line.split_once('=').unwrap_or((line, "true"));
        let key = key.trim_matches(SPACE);
        if !name(key) {
            return unclear();
        }
        let key = key.to_ascii_lowercase();
        // A quoted value never matches, so this needn't look for quotes.
        let value = value.split(['#', ';']).next().unwrap_or_default();
        if !harmless(&section, &key, value.trim_matches(SPACE)) {
            return Some((index + 1, format!("the setting {section}.{key}")));
        }
    }
    None
}

/// By name, because a new version of Git can add one that starts a program.
/// Git writes the first ones under `core` itself. The others only change how it
/// stores and packs objects, or what it accepts and shows.
fn harmless(section: &str, key: &str, value: &str) -> bool {
    // These can make Git use other files than the ones here.
    let fixed: &[&str] = match (section, key) {
        ("core", "bare") => &["true"],
        ("extensions", "refstorage") => &["files"],
        ("extensions", "objectformat") => &["sha1", "sha256"],
        _ => &[],
    };
    if !fixed.is_empty() {
        return fixed.contains(&value.to_ascii_lowercase().as_str());
    }
    let known: &[&str] = match section {
        "core" => &[
            "repositoryformatversion",
            "filemode",
            "logallrefupdates",
            "ignorecase",
            "precomposeunicode",
            "symlinks",
            "sharedrepository",
            "hidedotfiles",
            "autocrlf",
            "bigfilethreshold",
            "commitgraph",
            "compression",
            "deltabasecachelimit",
            "eol",
            "fscache",
            "fsync",
            "fsyncmethod",
            "fsyncobjectfiles",
            "longpaths",
            "loosecompression",
            "multipackindex",
            "packedgitlimit",
            "packedgitwindowsize",
            "quotepath",
            "safecrlf",
        ],
        "gc" => &[
            "aggressivedepth",
            "aggressivewindow",
            "auto",
            "autodetach",
            "autopacklimit",
            "bigpackthreshold",
            "cruftpacks",
            "maxcruftsize",
            "packrefs",
            "pruneexpire",
            "reflogexpire",
            "reflogexpireunreachable",
            "writecommitgraph",
        ],
        "pack" => &[
            "compression",
            "deltacachelimit",
            "deltacachesize",
            "depth",
            "indexversion",
            "packsizelimit",
            "threads",
            "window",
            "windowmemory",
            "writereverseindex",
        ],
        "repack" => &["packkeptobjects", "usedeltabaseoffset", "writebitmaps"],
        "receive" => &[
            "advertiseatomic",
            "autogc",
            "denydeletecurrent",
            "denydeletes",
            "denynonfastforwards",
            "fsckobjects",
            "maxinputsize",
            "unpacklimit",
        ],
        "transfer" => &["fsckobjects", "hiderefs", "unpacklimit"],
        "uploadpack" => &[
            "allowanysha1inwant",
            "allowfilter",
            "allowreachablesha1inwant",
            "allowtipsha1inwant",
            "hiderefs",
        ],
        "user" => &["email", "name"],
        "remote" => &[
            "fetch", "mirror", "prune", "push", "pushurl", "tagopt", "url",
        ],
        "branch" => &["description", "merge", "rebase", "remote"],
        _ => &[],
    };
    known.contains(&key)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
mod tests {
    use super::*;

    #[test]
    fn ordinary_settings_are_fine() {
        let ordinary = "\u{feff}# Made by hand\r\n[core]\r\n\trepositoryformatversion = 0\r\n\
            \tbare = true\n\tignorecase\n\tcompression = 1 # fast\n\tbigFileThreshold = 32m\n\n\
            [gc]\n\tpruneExpire = 2.weeks.ago ; soon\n[Pack]\nthreads=4\n\
            [remote \"backup\"]\n\turl = /srv/backup.git\n\tfetch = +refs/*:refs/*\n";
        assert_eq!(unexpected(ordinary), None);
    }

    #[test]
    fn settings_that_can_start_programs_are_found() {
        for (text, line, name) in [
            (
                "[core]\n\tbare = true\n\tsshCommand = run me\n",
                3,
                "core.sshcommand",
            ),
            (
                "[core]\nalternateRefsCommand=x",
                2,
                "core.alternaterefscommand",
            ),
            ("[CORE]\nFsMonitor = ./x", 2, "core.fsmonitor"),
            ("[core]\nworktree = 1", 2, "core.worktree"),
            (
                "[receive]\ndenyCurrentBranch = updateInstead",
                2,
                "receive.denycurrentbranch",
            ),
            (
                "[core]\nalternateRefsCommand = 1",
                2,
                "core.alternaterefscommand",
            ),
            ("[core]\nattributesFile = 1", 2, "core.attributesfile"),
            (
                "[core]\n\tfilemode = true\n\tignorecase = true\n\tbare = false",
                4,
                "core.bare",
            ),
            (
                "[extensions]\nrefStorage = files:///somewhere/else",
                2,
                "extensions.refstorage",
            ),
            (
                "[extensions]\nobjectFormat = x",
                2,
                "extensions.objectformat",
            ),
            ("[core]\nfsmonitor = true", 2, "core.fsmonitor"),
            ("[core]\nsshCommand = 1", 2, "core.sshcommand"),
            ("[core]\nnewInGit = 1", 2, "core.newingit"),
            ("[fsck]\nskipList = /etc/passwd", 2, "fsck.skiplist"),
            ("[maintenance]\nstrategy = x", 2, "maintenance.strategy"),
            ("[include]\n\tpath = more", 2, "include.path"),
            ("[includeIf \"gitdir:/\"]\npath = 1", 2, "includeif.path"),
            (
                "[extensions]\nworktreeConfig = true",
                2,
                "extensions.worktreeconfig",
            ),
            ("[diff \"a\"]\ntextconv = x", 2, "diff.textconv"),
            ("[filter \"a\"]\nclean = x", 2, "filter.clean"),
            ("[hook \"a\"]\ncommand = x", 2, "hook.command"),
            ("[gc]\nrecentObjectsHook = x", 2, "gc.recentobjectshook"),
            (
                "[uploadpack]\npackObjectsHook = x",
                2,
                "uploadpack.packobjectshook",
            ),
            ("[remote \"a\"]\nreceivepack = x", 2, "remote.receivepack"),
            ("[gpg]\nprogram = x", 2, "gpg.program"),
            // Ways to write something that Git sees and a simple reader doesn't.
            ("[core] sshCommand = x", 1, "can't read"),
            ("[core.a]\nb = 1", 1, "can't read"),
            ("[gc]\nauto = 1 \\\n[core]\nsshCommand = x", 2, "can't read"),
            ("[core\nsshCommand = x", 1, "can't read"),
            ("[gc \"a\\\"]\"]\nauto = 1", 1, "can't read"),
            ("[core]\n\u{a0}bare = true", 2, "can't read"),
        ] {
            let found = unexpected(text).unwrap();
            assert_eq!(found.0, line, "{text}");
            assert!(found.1.contains(name), "{text}: {}", found.1);
        }
    }

    /// Shows that the danger is real with the options Azforge gives Git, and
    /// that a repository Git has just made passes.
    #[tokio::test]
    async fn git_would_start_a_program_that_a_repository_names() {
        let root = tempfile::tempdir_in(".").unwrap();
        let git = async |dir: &Path, args: &[&str]| {
            let mut command = crate::git::git_command(dir);
            let output = command.args(args).output().await.unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        for name in ["other", "repo"] {
            let dir = root.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            git(&dir, &["init", "--quiet", "--bare", "--template="]).await;
            check(&dir).unwrap();
        }
        let repo = root.path().join("repo");
        std::fs::create_dir_all(repo.join("objects/info")).unwrap();
        std::fs::write(
            repo.join("objects/info/alternates"),
            "../../other/objects\n",
        )
        .unwrap();
        let config = std::fs::read_to_string(repo.join("config")).unwrap();
        std::fs::write(
            repo.join("config"),
            config + "[core]\n\talternateRefsCommand = echo >started\n",
        )
        .unwrap();
        git(
            &repo,
            &["receive-pack", "--stateless-rpc", "--advertise-refs", "."],
        )
        .await;
        assert!(repo.join("started").exists());
        // Either of the two is enough to refuse it.
        let error = check(&repo).unwrap_err().to_string();
        assert!(error.contains("alternates"), "{error}");
        std::fs::remove_file(repo.join("objects/info/alternates")).unwrap();
        std::fs::create_dir(repo.join("objects/info/alternates")).unwrap();
        assert!(check(&repo).unwrap_err().to_string().contains("alternates"));
        std::fs::remove_dir(repo.join("objects/info/alternates")).unwrap();
        let error = check(&repo).unwrap_err().to_string();
        assert!(error.contains("core.alternaterefscommand"), "{error}");
    }
}
