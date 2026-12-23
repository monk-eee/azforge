use crate::{catalog::Definition, git::Repo, identity::Access};
use axum::http::StatusCode as S;
use std::{
    collections::{HashMap, HashSet},
    io,
};

#[derive(Default)]
pub struct Installation {
    pub owner: String,
    pub permissions: crate::auth::Permissions,
    pub sample_logins: bool,
    pub names: HashMap<String, u64>,
    pub numbers: HashSet<u64>,
}

#[derive(Default)]
struct Scope {
    repos: Vec<usize>,
    lookup: HashMap<String, Vec<usize>>,
}

impl Scope {
    fn add(&mut self, repo: &Definition, index: usize) {
        self.repos.push(index);
        for key in [repo.name.to_ascii_lowercase(), repo.azure_id()] {
            self.lookup.entry(key).or_default().push(index);
        }
    }
}

#[derive(Default)]
struct Organization {
    all: Scope,
    projects: HashMap<String, Scope>,
    ids: HashMap<String, String>,
}

#[derive(Default)]
pub struct Directory {
    pub owners: HashMap<String, u64>,
    pub installations: HashMap<u64, Installation>,
    orgs: HashMap<String, Organization>,
    aliases: HashMap<String, String>,
    pub projects: HashMap<String, Option<String>>,
}

impl Directory {
    pub fn index(defs: &[Definition]) -> io::Result<Self> {
        let mut directory = Self::default();
        for (i, row) in defs.iter().enumerate() {
            if let Some(installation) = row.installation {
                directory
                    .owners
                    .insert(row.owner.to_ascii_lowercase(), installation);
                let group = directory.installations.entry(installation).or_default();
                group.owner = row.owner.clone();
                group.permissions = row.permissions.clone();
                group.sample_logins = row.has_sample_logins();
                group
                    .names
                    .insert(row.name.to_ascii_lowercase(), row.number);
                group.numbers.insert(row.number);
            } else {
                let project = row
                    .project
                    .as_ref()
                    .ok_or_else(|| io::Error::other("missing project"))?;
                let org = directory.orgs.entry(row.owner.clone()).or_default();
                directory
                    .aliases
                    .insert(row.owner.to_ascii_lowercase(), row.owner.clone());
                org.all.add(row, i);
                org.projects
                    .entry(project.to_ascii_lowercase())
                    .or_default()
                    .add(row, i);
                if org
                    .ids
                    .insert(row.project_id.clone(), project.clone())
                    .is_some_and(|other| other != *project)
                {
                    return Err(io::Error::other(format!(
                        "conflicting project ID: {project}"
                    )));
                }
                directory
                    .projects
                    .insert(row.scope.to_ascii_lowercase(), Some(row.scope.clone()));
                directory
                    .projects
                    .entry(project.to_ascii_lowercase())
                    .and_modify(|prev| {
                        if prev.as_ref() != Some(&row.scope) {
                            *prev = None;
                        }
                    })
                    .or_insert_with(|| Some(row.scope.clone()));
            }
        }
        Ok(directory)
    }
    pub fn host_org(&self, host: &str) -> Option<&str> {
        self.aliases.get(host).map(String::as_str)
    }
    pub fn only_org(&self) -> Option<&str> {
        if self.orgs.len() == 1 {
            self.orgs.keys().next().map(String::as_str)
        } else {
            None
        }
    }
    pub fn azure<'a>(
        &self,
        rows: &'a [Repo],
        owner: &str,
        project: Option<&str>,
        key: Option<&str>,
        access: &Access<'_>,
    ) -> Result<Vec<&'a Repo>, S> {
        let owner = self
            .host_org(&owner.to_ascii_lowercase())
            .ok_or(S::NOT_FOUND)?;
        let org = self.orgs.get(owner).ok_or(S::NOT_FOUND)?;
        let scope = if let Some(p) = project {
            let p = org
                .ids
                .get(&p.to_ascii_lowercase())
                .map_or(p, String::as_str);
            let subset = org
                .projects
                .get(&p.to_ascii_lowercase())
                .ok_or(S::FORBIDDEN)?;
            if !access.allows(&rows[subset.repos[0]], false) {
                return Err(S::FORBIDDEN);
            }
            subset
        } else {
            &org.all
        };
        let ids = match key {
            Some(k) => scope
                .lookup
                .get(&k.to_ascii_lowercase())
                .ok_or(S::NOT_FOUND)?,
            None => &scope.repos,
        };
        let visible = ids
            .iter()
            .map(|i| &rows[*i])
            .filter(|repo| access.allows(repo, false))
            .collect::<Vec<_>>();
        if visible.is_empty() {
            return Err(S::FORBIDDEN);
        }
        Ok(visible)
    }
}
