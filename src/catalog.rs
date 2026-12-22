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
    pub fn new(rows: Vec<Repo>) -> io::Result<Self> {
        let mut ids = HashMap::new();
        let mut routes = HashMap::new();
        let mut snapshot = Vec::new();
        for (index, row) in rows.iter().enumerate() {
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
            rows,
            ids,
            routes,
            snapshot: crate::pages::fingerprint(&snapshot),
        })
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

pub fn git_request(path: &str) -> Option<(&str, &str)> {
    ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .into_iter()
        .find_map(|tail| path.strip_suffix(tail).map(|prefix| (prefix, tail)))
}
