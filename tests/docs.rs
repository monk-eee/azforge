#![allow(
    clippy::unwrap_used,
    reason = "A missing or unreadable page must fail the test"
)]

//! Keeps release-specific references in the docs in step with the latest published release,
//! the newest `vX.Y.Z` Git tag, and Azuniverse versions in step with `Cargo.toml`.
//!
//! A line may keep an older version on purpose, such as the release a test ran against,
//! with `<!-- keep-version X.Y.Z: why -->`. The marker needs a reason, and the test fails
//! once the line stops naming that version.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const RELEASE_MARKERS: [&str; 5] = [
    "ghcr.io/monk-eee/azforge:",
    "monk-eee/azforge/releases/tag/v",
    "monk-eee/azforge/releases/download/v",
    "monk-eee/azforge/blob/v",
    "monk-eee/azforge/tree/v",
];

fn markdown_files(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            markdown_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            found.push(path);
        }
    }
}

/// Every page except the changelog, which records past releases on purpose.
fn pages() -> Vec<(String, String)> {
    let root = Path::new(ROOT);
    let mut files = vec![
        root.join("README.md"),
        root.join("CONTRIBUTING.md"),
        root.join("fstop").join("README.md"),
    ];
    markdown_files(&root.join("docs"), &mut files);
    files
        .into_iter()
        .map(|path| {
            let label = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (label, fs::read_to_string(&path).unwrap())
        })
        .collect()
}

/// The `X.Y.Z` at the start of `text`, if there is one.
fn leading_version(text: &str) -> Option<&str> {
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let version = text[..end].trim_end_matches('.');
    (version.split('.').count() == 3 && version.split('.').all(|part| !part.is_empty()))
        .then_some(version)
}

/// `[X, Y, Z]` for a `vX.Y.Z` release tag; pre-releases and other tags are not releases.
fn release_tag(tag: &str) -> Option<[u64; 3]> {
    let version = tag.strip_prefix('v')?;
    let parts: Vec<u64> = version
        .split('.')
        .map(|part| {
            part.parse()
                .ok()
                .filter(|_| part.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn tags(repository: &Path, selection: &[&str]) -> Vec<[u64; 3]> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["tag", "--list", "v*"])
        .args(selection)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git tag: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .split_whitespace()
        .filter_map(release_tag)
        .collect()
}

/// The newest release tag reachable from `HEAD`, not counting a tag on `HEAD` itself: a
/// tagged build runs before its docs can name it, so it is checked against the release
/// before it. Works offline, but needs the tags: `fetch-depth: 0` in CI.
fn latest_release(repository: &Path) -> Option<String> {
    let on_head = tags(repository, &["--points-at", "HEAD"]);
    tags(repository, &["--merged", "HEAD"])
        .into_iter()
        .filter(|tag| !on_head.contains(tag))
        .max()
        .map(|[x, y, z]| format!("{x}.{y}.{z}"))
}

fn released() -> String {
    latest_release(Path::new(ROOT))
        .unwrap_or_else(|| panic!("no vX.Y.Z release tag is reachable from HEAD; fetch the tags"))
}

fn release_mentions(line: &str) -> Vec<&str> {
    RELEASE_MARKERS
        .iter()
        .flat_map(|marker| {
            line.match_indices(marker)
                .filter_map(|(index, _)| leading_version(&line[index + marker.len()..]))
        })
        .collect()
}

fn azuniverse_mentions(line: &str) -> Vec<&str> {
    line.match_indices("azuniverse-")
        .filter_map(|(index, _)| {
            leading_version(
                line[index..]
                    .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '-')
                    .trim_start_matches(['`', ' ', '=']),
            )
        })
        .collect()
}

/// Versions that `find` reads from a line must be `current`, which `source` explains.
struct Rule<'a> {
    subject: &'a str,
    current: &'a str,
    source: String,
    find: fn(&str) -> Vec<&str>,
}

/// The `<!-- keep-version X.Y.Z: why -->` markers on `line` as (version, why), and the line
/// without them.
fn kept_versions(line: &str) -> (Vec<(&str, &str)>, String) {
    let mut kept = Vec::new();
    let mut rest = String::new();
    let mut text = line;
    while let Some(start) = text.find("<!--") {
        let Some(length) = text[start..].find("-->") else {
            break;
        };
        let end = start + length + 3;
        let marker = text[start + 4..start + length]
            .trim()
            .strip_prefix("keep-version ")
            .map(|marker| {
                let (version, why) = marker.split_once(':').unwrap_or((marker, ""));
                (version.trim().trim_start_matches('v'), why.trim())
            })
            .filter(|(version, _)| leading_version(version) == Some(version));
        match marker {
            Some(marker) => {
                kept.push(marker);
                rest.push_str(&text[..start]);
            }
            None => rest.push_str(&text[..end]),
        }
        text = &text[end..];
    }
    rest.push_str(text);
    (kept, rest)
}

/// What is wrong with the versions `text` names under `rules`.
fn problems(label: &str, text: &str, rules: &[Rule<'_>]) -> Vec<String> {
    let mut problems = Vec::new();
    for (number, line) in (1..).zip(text.lines()) {
        let (kept, line) = kept_versions(line);
        for (version, why) in &kept {
            if why.is_empty() {
                problems.push(format!(
                    "{label}:{number}: keep-version {version} needs a reason after the colon"
                ));
            }
        }
        let mut found = Vec::new();
        for rule in rules {
            for version in (rule.find)(&line) {
                found.push(version.to_owned());
                if version != rule.current && !kept.iter().any(|(kept, _)| *kept == version) {
                    problems.push(format!(
                        "{label}:{number}: names {} {version}; {}",
                        rule.subject, rule.source
                    ));
                }
            }
        }
        for (version, _) in &kept {
            if !found.iter().any(|found| found == version) {
                problems.push(format!(
                    "{label}:{number}: keep-version {version}, but the line no longer names it; \
                     remove the marker"
                ));
            }
        }
    }
    problems
}

fn platform_pin() -> String {
    let manifest = fs::read_to_string(Path::new(ROOT).join("Cargo.toml")).unwrap();
    let mut pins: Vec<&str> = manifest
        .lines()
        .filter(|line| line.trim_start().starts_with("azuniverse-"))
        .map(|line| {
            let start = line.find("\"=").unwrap() + 2;
            let end = start + line[start..].find('"').unwrap();
            &line[start..end]
        })
        .collect();
    pins.dedup();
    assert_eq!(
        pins.len(),
        1,
        "azuniverse-* crates need one exact pin: {pins:?}"
    );
    pins[0].to_owned()
}

#[test]
fn docs_name_the_latest_release_and_the_azuniverse_pin() {
    let released = released();
    let pin = platform_pin();
    let rules = [
        Rule {
            subject: "Azforge",
            current: &released,
            source: format!("the latest release is v{released}"),
            find: release_mentions,
        },
        Rule {
            subject: "Azuniverse",
            current: &pin,
            source: format!("Cargo.toml pins ={pin}"),
            find: azuniverse_mentions,
        },
    ];
    let mut stale: Vec<String> = pages()
        .iter()
        .flat_map(|(label, text)| problems(label, text, &rules))
        .collect();
    let pack = fs::read_to_string(Path::new(ROOT).join("fstop").join("pack.yaml")).unwrap();
    if !pack
        .lines()
        .any(|line| line == format!("version: \"{released}\""))
    {
        stale.push(format!("fstop/pack.yaml: version is not \"{released}\""));
    }
    assert!(stale.is_empty(), "{}", stale.join("\n"));
}

#[test]
fn a_kept_version_needs_a_reason_and_must_still_be_named() {
    let rules = [Rule {
        subject: "Azforge",
        current: "0.2.0",
        source: "the latest release is v0.2.0".to_owned(),
        find: release_mentions,
    }];
    let page = "\
        ghcr.io/monk-eee/azforge:0.2.0 and ghcr.io/monk-eee/azforge:0.1.0\n\
        Ran ghcr.io/monk-eee/azforge:0.1.0. <!-- keep-version 0.1.0: a dated run --> <!-- note -->\n\
        Ran ghcr.io/monk-eee/azforge:0.1.0. <!-- keep-version 0.1.0: -->\n\
        Ran it. <!-- keep-version 0.1.0: a dated run -->\n\
        Ran ghcr.io/monk-eee/azforge:0.1.0. <!-- keep-version 0.0.9: the wrong version -->\n\
        Document `<!-- keep-version X.Y.Z: why -->` without keeping anything.\n";
    assert_eq!(
        problems("p.md", page, &rules),
        [
            "p.md:1: names Azforge 0.1.0; the latest release is v0.2.0",
            "p.md:3: keep-version 0.1.0 needs a reason after the colon",
            "p.md:4: keep-version 0.1.0, but the line no longer names it; remove the marker",
            "p.md:5: names Azforge 0.1.0; the latest release is v0.2.0",
            "p.md:5: keep-version 0.0.9, but the line no longer names it; remove the marker",
        ]
    );
}

#[test]
fn the_latest_release_is_the_newest_tag_before_head() {
    let repository = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(repository.path())
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    let commit = |tag: Option<&str>| {
        git(&["commit", "-q", "--allow-empty", "-m", "change"]);
        if let Some(tag) = tag {
            git(&["tag", tag]);
        }
    };
    git(&["init", "-q", "-b", "main"]);
    commit(None);
    assert_eq!(latest_release(repository.path()), None);
    commit(Some("v0.9.0"));
    commit(Some("v0.10.0"));
    assert_eq!(latest_release(repository.path()).as_deref(), Some("0.9.0"));
    commit(Some("v0.10.1-rc.1"));
    git(&["checkout", "-q", "-b", "side"]);
    commit(Some("v9.9.9"));
    git(&["checkout", "-q", "main"]);
    assert_eq!(latest_release(repository.path()).as_deref(), Some("0.10.0"));
}

#[test]
fn leading_version_reads_only_full_versions() {
    assert_eq!(leading_version("0.1.3 -c"), Some("0.1.3"));
    assert_eq!(leading_version("0.1.3."), Some("0.1.3"));
    assert_eq!(leading_version("latest"), None);
    assert_eq!(leading_version("0.3"), None);
    assert_eq!(release_tag("v0.10.1"), Some([0, 10, 1]));
    assert_eq!(release_tag("v0.10.1-rc.1"), None);
    assert_eq!(release_tag("v0.10"), None);
}
