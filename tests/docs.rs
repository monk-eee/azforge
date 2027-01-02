#![allow(
    clippy::unwrap_used,
    reason = "A missing or unreadable page must fail the test"
)]

//! Keeps release-specific references in the docs in step with `Cargo.toml`.

use std::{
    fs,
    path::{Path, PathBuf},
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const VERSION: &str = env!("CARGO_PKG_VERSION");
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
fn release_references_match_the_package_version() {
    let mut stale = Vec::new();
    for (label, text) in pages() {
        for (number, line) in text.lines().enumerate() {
            for marker in RELEASE_MARKERS {
                for (index, _) in line.match_indices(marker) {
                    let found = leading_version(&line[index + marker.len()..]);
                    if found.is_some_and(|found| found != VERSION) {
                        stale.push(format!("{label}:{}: {}", number + 1, line.trim()));
                    }
                }
            }
        }
    }
    let pack = fs::read_to_string(Path::new(ROOT).join("fstop").join("pack.yaml")).unwrap();
    if !pack
        .lines()
        .any(|line| line == format!("version: \"{VERSION}\""))
    {
        stale.push("fstop/pack.yaml: version".to_owned());
    }
    assert!(
        stale.is_empty(),
        "update these to {VERSION}:\n{}",
        stale.join("\n")
    );
}

#[test]
fn azuniverse_versions_match_the_pin() {
    let pin = platform_pin();
    let mut stale = Vec::new();
    for (label, text) in pages() {
        for (number, line) in text.lines().enumerate() {
            for (index, _) in line.match_indices("azuniverse-") {
                let rest = line[index..]
                    .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '-')
                    .trim_start_matches(['`', ' ', '=']);
                if leading_version(rest).is_some_and(|found| found != pin) {
                    stale.push(format!("{label}:{}: {}", number + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        stale.is_empty(),
        "these name an Azuniverse version other than ={pin}:\n{}",
        stale.join("\n")
    );
}

#[test]
fn leading_version_reads_only_full_versions() {
    assert_eq!(leading_version("0.1.3 -c"), Some("0.1.3"));
    assert_eq!(leading_version("0.1.3."), Some("0.1.3"));
    assert_eq!(leading_version("latest"), None);
    assert_eq!(leading_version("0.3"), None);
}
