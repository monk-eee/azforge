use crate::catalog::{Definition, samples};
use crate::import::{Source, at, relative};
use azuniverse_seed::{SeedError, load_seed_file};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read},
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    github: Vec<Github>,
    #[serde(default)]
    azure: Vec<Azure>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Github {
    owner: String,
    installation: u64,
    #[serde(default = "crate::auth::defaults")]
    permissions: crate::auth::Permissions,
    app_issuer: Option<String>,
    app_public_key: Option<std::path::PathBuf>,
    sample_logins: Option<bool>,
    repositories: Vec<Repository>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Azure {
    organization: String,
    project: String,
    repositories: Vec<Repository>,
    sample_logins: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    name: String,
    default_branch: Option<String>,
    folder: Option<String>,
    bare: Option<String>,
}

#[derive(clap::Args)]
pub struct Import {
    /// One local repository: github:owner/repo or azure:org/project/repo
    #[arg(long, requires = "source", conflicts_with = "config")]
    import: Option<String>,
    /// Snapshot regular files without importing .git
    #[arg(long, requires = "import", group = "source")]
    folder: Option<std::path::PathBuf>,
    /// Import all refs and reachable history from a local bare repository
    #[arg(long, requires = "import", group = "source")]
    bare: Option<std::path::PathBuf>,
    /// Keep the public sample logins for the imported repository, or turn them off
    #[arg(long, requires = "import", value_name = "true|false")]
    sample_logins: Option<bool>,
}

fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).into(),
        [one, two] => format!("{one} and {two}"),
        [one, rest @ ..] => format!("{one} and {} more", rest.len()),
    }
}

/// Refuses a configuration nobody could log in to. Otherwise returns a warning
/// for a provider that is closed to everybody, and one when the public logins
/// are on and the user hasn't said that's fine.
pub fn check_logins(
    defs: &[Definition],
    imported: bool,
    github_signed: bool,
    azure_signed: bool,
) -> io::Result<Vec<String>> {
    use crate::auth::Access;
    let setting = if imported {
        "--sample-logins"
    } else {
        "sample_logins"
    };
    let (mut closed, mut working) = (Vec::new(), false);
    let (mut push, mut read) = (Vec::new(), Vec::new());
    for (github, signed) in [(true, github_signed), (false, azure_signed)] {
        let mine: Vec<_> = defs
            .iter()
            .filter(|def| def.project.is_none() == github)
            .collect();
        // Signed logins replace the sample ones for the whole provider.
        if mine.is_empty() || signed {
            working |= signed;
            continue;
        }
        if !mine.iter().any(|def| def.has_sample_logins()) {
            closed.push(match (github, imported) {
                (true, true) => {
                    "GitHub has no working login: add --github-app-issuer and --github-app-public-key"
                }
                (true, false) => {
                    "GitHub has no working login: add app_issuer and app_public_key to each [[github]] section"
                }
                (false, _) => {
                    "Azure Repos has no working login: add --azure-issuer, --azure-jwks and --azure-member"
                }
            });
            continue;
        }
        working = true;
        for def in mine {
            if def.sample || def.sample_logins.is_some() {
                continue;
            }
            let (name, allowed) = if github {
                (&def.owner, def.permissions.get("contents").copied())
            } else {
                (&def.scope, Some(Access::Write))
            };
            let names = match allowed {
                Some(Access::Write) => &mut push,
                Some(_) => &mut read,
                None => continue,
            };
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
    }
    let mut warnings: Vec<_> = closed
        .iter()
        .map(|reason| format!("{reason}, or set {setting} to true"))
        .collect();
    if !working && !closed.is_empty() {
        return Err(io::Error::other(warnings.join(". ")));
    }
    let allowed = [("read and push to", &push), ("read", &read)]
        .into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(verb, names)| format!("{verb} {}", list(names)))
        .collect::<Vec<_>>();
    if !allowed.is_empty() {
        warnings.push(format!(
            "The public sample logins are on: anyone who can reach this port can {}. Set {setting} to true or false to choose and hide this message.",
            allowed.join(", and ")
        ));
    }
    Ok(warnings)
}

impl Import {
    pub fn is_used(&self) -> bool {
        self.import.is_some()
    }

    pub fn load(
        self,
        path: Option<&Path>,
        root: &Path,
        tls: &crate::tls::Options,
    ) -> io::Result<Vec<Definition>> {
        let rows = if let Some(target) = self.import {
            let parts = target.split('/').collect::<Vec<_>>();
            let (org, project, repo) = match parts.as_slice() {
                [owner, name] if owner.starts_with("github:") => (&owner[7..], None, *name),
                [org, project, name] if org.starts_with("azure:") => {
                    (&org[6..], Some(*project), *name)
                }
                _ => {
                    return Err(io::Error::other(
                        "use github:owner/repo or azure:org/project/repo",
                    ));
                }
            };
            let repository = Repository {
                name: repo.into(),
                default_branch: None,
                folder: None,
                bare: None,
            };
            let cfg = if let Some(project) = project {
                Config {
                    github: vec![],
                    azure: vec![Azure {
                        organization: org.into(),
                        project: project.into(),
                        repositories: vec![repository],
                        sample_logins: self.sample_logins,
                    }],
                }
            } else {
                Config {
                    github: vec![Github {
                        owner: org.into(),
                        installation: 42,
                        permissions: crate::auth::defaults(),
                        app_issuer: None,
                        app_public_key: None,
                        sample_logins: self.sample_logins,
                        repositories: vec![repository],
                    }],
                    azure: vec![],
                }
            };
            let mut defs = definitions(cfg, Path::new("."))?;
            if let Some(id) = defs[0].installation {
                crate::log::line(format!("GitHub installation: {id}"));
            }
            defs[0].source = self
                .folder
                .map(Source::Folder)
                .or_else(|| self.bare.map(Source::Bare));
            defs
        } else if let Some(path) = path {
            let size = std::fs::metadata(path).map_err(at(path))?.len();
            let cfg = load_seed_file(path, size).map_err(|e| config_error(path, e))?;
            definitions(cfg, path.parent().unwrap_or(Path::new("."))).map_err(at(path))?
        } else {
            samples()
        };
        for def in &rows {
            if let Some(input) = &def.source
                && !root.join(&def.id).try_exists()?
            {
                input
                    .check(root)
                    .and_then(|()| tls.check_source(input))
                    .map_err(|e| io::Error::other(format!("{}: {e}", def.route)))?;
            }
        }
        Ok(rows)
    }
}

fn config_error(path: &Path, error: SeedError) -> io::Error {
    let SeedError::Toml { offset } = error else {
        return at(path)(io::Error::other(error));
    };
    // The shared loader deliberately redacts the input. Recover the location
    // and a bare key only, never the rejected value or full source line.
    let mut bytes = Vec::new();
    if let Err(e) = std::fs::File::open(path).and_then(|file| {
        file.take(offset.saturating_add(128) as u64)
            .read_to_end(&mut bytes)
    }) {
        return at(path)(e);
    }
    let text = String::from_utf8_lossy(&bytes);
    let (before, rest) = text.split_at(text.floor_char_boundary(offset.min(text.len())));
    let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .count()
        + 1;
    let prefix = before.rsplit('\n').next().unwrap_or_default().trim_end();
    let key = rest
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
        .next()
        .unwrap_or_default();
    let detail = if (prefix.is_empty() || prefix.ends_with(['{', ',']))
        && !key.is_empty()
        && rest[key.len()..].trim_start().starts_with('=')
    {
        format!("unknown or invalid setting `{key}`")
    } else {
        "invalid TOML setting or value".to_owned()
    };
    io::Error::other(format!("{}:{line}:{column}: {detail}", path.display()))
}

fn name(v: &str, github_repo: bool) -> io::Result<()> {
    if v.is_empty()
        || (!github_repo && v.starts_with('.'))
        || v.ends_with('.')
        || v.to_ascii_lowercase().ends_with(".git")
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(io::Error::other(format!(
            "invalid repository or account name: {}",
            v.escape_default()
        )));
    }
    Ok(())
}

fn account(v: &str) -> io::Result<()> {
    name(v, false)?;
    if matches!(
        v.to_ascii_lowercase().as_str(),
        "app"
            | "orgs"
            | "repos"
            | "users"
            | "installation"
            | "defaultcollection"
            | "readyz"
            | "rate_limit"
    ) {
        return Err(io::Error::other(format!("reserved account name: {v}")));
    }
    Ok(())
}

pub(crate) fn branch(v: &str) -> io::Result<()> {
    if v.starts_with('-')
        || v.ends_with('.')
        || v.contains("..")
        || v.contains("@{")
        || v.split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        || v.bytes()
            .any(|b| b.is_ascii_control() || b" ~^:?*[\\".contains(&b))
    {
        return Err(io::Error::other(format!(
            "invalid default branch: {}",
            v.escape_default()
        )));
    }
    Ok(())
}

fn key(value: &str) -> (String, u64) {
    let hash = digest(&SHA256, value.to_ascii_lowercase().as_bytes());
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&hash.as_ref()[..8]);
    // Numeric IDs must round-trip through JavaScript clients.
    let number = u64::from_be_bytes(bytes) >> 11;
    let id = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    (id, number)
}

fn definitions(cfg: Config, parent: &Path) -> io::Result<Vec<Definition>> {
    let mut defs = Vec::new();
    let mut installations = HashSet::new();
    let mut owners = HashMap::new();
    let mut projects = HashSet::new();
    for group in cfg.github {
        let owner = group.owner;
        account(&owner)?;
        if let Some(previous) = owners.insert(owner.to_ascii_lowercase(), owner.clone()) {
            return Err(io::Error::other(format!(
                "duplicate GitHub owners {previous} and {owner} (case-insensitive); only one GitHub App installation per owner is supported"
            )));
        }
        if !installations.insert(group.installation)
            || group.installation == 0
            || group.repositories.is_empty()
        {
            return Err(io::Error::other(format!(
                "empty repository list or duplicate or invalid installation for {owner}: {}",
                group.installation
            )));
        }
        let app = match (group.app_issuer, group.app_public_key) {
            (Some(issuer), Some(path)) => Some((issuer, parent.join(path))),
            (None, None) => None,
            _ => {
                return Err(io::Error::other(
                    "configure both app_issuer and app_public_key",
                ));
            }
        };
        let mut permissions = group.permissions;
        crate::auth::validate(&mut permissions)
            .map_err(|_| io::Error::other("invalid GitHub permissions"))?;
        for repo in group.repositories {
            let mut def = repo.define(
                &owner,
                None,
                Some(group.installation),
                group.sample_logins,
                parent,
            )?;
            def.permissions = permissions.clone();
            def.app = app.clone();
            defs.push(def);
        }
    }
    let mut orgs = HashMap::new();
    for group in cfg.azure {
        let org = group.organization;
        let project = group.project;
        account(&org)?;
        name(&project, false)?;
        if orgs
            .insert(org.to_ascii_lowercase(), org.clone())
            .is_some_and(|previous| previous != org)
            || !projects.insert(format!("{org}/{project}").to_ascii_lowercase())
            || group.repositories.is_empty()
            || project == "_apis"
            || uuid::Uuid::parse_str(&project).is_ok()
        {
            return Err(io::Error::other(format!(
                "invalid, duplicate or empty project {org}/{project}"
            )));
        }
        for repo in group.repositories {
            defs.push(repo.define(&org, Some(&project), None, group.sample_logins, parent)?);
        }
    }
    if defs.is_empty() {
        return Err(io::Error::other("no repositories in configuration"));
    }
    let mut routes = HashSet::new();
    let mut numbers = HashSet::new();
    for def in &defs {
        if !routes.insert(def.route.to_ascii_lowercase()) || !numbers.insert(def.number) {
            return Err(io::Error::other(format!(
                "duplicate repository or ID: {}",
                def.route
            )));
        }
    }
    Ok(defs)
}

impl Repository {
    fn define(
        self,
        owner: &str,
        project: Option<&str>,
        installation: Option<u64>,
        sample_logins: Option<bool>,
        parent: &Path,
    ) -> io::Result<Definition> {
        name(&self.name, project.is_none())?;
        if self.bare.is_some() && (self.folder.is_some() || self.default_branch.is_some()) {
            return Err(io::Error::other(
                "bare uses its own default branch; omit folder and default_branch",
            ));
        }
        let default_branch = self.default_branch.unwrap_or_else(|| "main".into());
        branch(&default_branch)?;
        let route = if let Some(p) = project {
            if uuid::Uuid::parse_str(&self.name).is_ok() {
                return Err(io::Error::other(format!(
                    "ambiguous repository name: {}",
                    self.name
                )));
            }
            format!("/{owner}/{p}/_git/{}", self.name)
        } else {
            format!("/{owner}/{}.git", self.name)
        };
        let (id, number) = key(&route);
        Ok(Definition {
            source: if let Some(path) = self.bare {
                Some(Source::Bare(relative(parent, &path)?))
            } else {
                self.folder
                    .as_deref()
                    .map(|v| relative(parent, v).map(Source::Folder))
                    .transpose()?
            },
            id: format!("repo-{id}"),
            route,
            name: self.name,
            number,
            owner: owner.into(),
            project: project.map(str::to_owned),
            project_id: project
                .map(|p| {
                    uuid::Uuid::parse_str(&key(&format!("{owner}/{p}")).0[..32])
                        .map(|v| v.to_string())
                })
                .transpose()
                .map_err(io::Error::other)?
                .unwrap_or_default(),
            scope: project.map(|p| format!("{owner}/{p}")).unwrap_or_default(),
            installation,
            permissions: Default::default(),
            app: None,
            default_branch,
            sample_logins,
            sample: false,
        })
    }
}
