use crate::git::Repo;
use std::{collections::HashMap, io};

#[derive(Clone)]
pub struct Definition {
    pub id: String,
    pub route: String,
    pub name: String,
    pub number: u64,
    pub project: Option<String>,
}

pub fn samples() -> Vec<Definition> {
    [
        ("gh-docs", "/octo/docs.git", "docs", 101, None),
        ("gh-other", "/octo/other.git", "other", 102, None),
        ("az-site", "/acme/site/_git/docs", "docs", 201, Some("site")),
        (
            "az-private",
            "/acme/private/_git/docs",
            "docs",
            202,
            Some("private"),
        ),
    ]
    .into_iter()
    .map(|(id, route, name, number, project)| Definition {
        id: id.into(),
        route: route.into(),
        name: name.into(),
        number,
        project: project.map(String::from),
    })
    .collect()
}

// Keep configuration order for discovery, but never scan it to route a Git request.
pub struct Catalog {
    rows: Vec<Repo>,
    ids: HashMap<String, usize>,
    routes: HashMap<String, usize>,
    pub snapshot: String,
}

impl Catalog {
    pub fn index(rows: &[Definition]) -> io::Result<Self> {
        let mut ids = HashMap::new();
        let mut routes = HashMap::new();
        let mut snapshot = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            if !matches!(row.id.split_once('-'),Some(("gh"|"az"|"repo",s)) if !s.is_empty() && s.bytes().all(|b|b.is_ascii_lowercase()||b.is_ascii_digit()))
            {
                return Err(io::Error::other("invalid managed repository ID"));
            }
            if ids.insert(row.id.clone(), index).is_some()
                || routes.insert(row.route.clone(), index).is_some()
                || row.route.strip_suffix(".git").is_some_and(|s| {
                    row.project.is_none() && routes.insert(s.to_owned(), index).is_some()
                })
            {
                return Err(io::Error::other(format!(
                    "duplicate repository {}",
                    row.route
                )));
            }
            snapshot.extend(row.id.as_bytes());
            snapshot.push(0);
        }
        Ok(Self {
            rows: Vec::new(),
            ids,
            routes,
            snapshot: crate::pages::fingerprint(&snapshot),
        })
    }
    pub fn attach(mut self, rows: Vec<Repo>) -> Self {
        self.rows = rows;
        self
    }
    pub fn rows(&self) -> &[Repo] {
        &self.rows
    }
    pub fn by_id(&self, id: &str) -> Option<&Repo> {
        self.ids.get(id).map(|i| &self.rows[*i])
    }
    pub fn route(&self, path: &str) -> Option<&Repo> {
        self.routes.get(path).map(|i| &self.rows[*i])
    }
}

pub fn git_request<'a>(
    catalog: &'a Catalog,
    path: &str,
) -> Result<Option<(&'a Repo, &'static str)>, axum::http::StatusCode> {
    let Some((route, tail)) = ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .into_iter()
        .find_map(|tail| path.strip_suffix(tail).map(|prefix| (prefix, tail)))
    else {
        return Ok(None);
    };
    match catalog.route(route) {
        Some(repo) => Ok(Some((repo, tail))),
        None if path.starts_with("/repos/") || path.contains("/_apis/") => Ok(None),
        None => Err(axum::http::StatusCode::NOT_FOUND),
    }
}

#[test]
fn rejects_unsafe_or_duplicate_store_keys_and_route_aliases() {
    for id in ["../outside", "gh-docs", "gh-DOCS", "D:outside", "repo-a/b"] {
        let mut defs = samples();
        defs[1].id = id.into();
        assert!(Catalog::index(&defs).is_err());
    }
    let mut defs = samples();
    defs[1].route = "/octo/docs".into();
    assert!(Catalog::index(&defs).is_err());
}
