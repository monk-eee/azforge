use crate::{Forge, Reply, git::Repo};
use axum::{
    Json,
    http::{HeaderMap, StatusCode as S},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashMap, sync::Arc};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Serialize, Deserialize, Clone)]
pub struct Grant {
    repos: std::collections::HashSet<u64>,
    permissions: Permissions,
    installation: u64,
    issuer: String,
    expires: i64,
}
type Grants = HashMap<Arc<str>, Arc<Grant>>;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Change {
    Issue(Arc<str>, Arc<Grant>),
    Revoke(Arc<str>),
}

#[derive(Default)]
pub struct Tokens {
    grants: Grants,
    // Made in memory but not yet on disk.
    unsaved: Vec<Change>,
    // The files may not match memory. Only a full save puts that right.
    dirty: bool,
    // Set while changes are being written. If it still is at the next write, that
    // one failed, or never even started, and its changes aren't saved.
    writing: bool,
    // Changes in the journal, or None when a full save has to come first.
    journal: Option<usize>,
    // Others can open what is made in the data directory.
    open: bool,
}

// Changes since the last full save go to a journal in the pending file, which
// replaces the snapshot's grants on restart. Version 0.1.0 reads that file
// first and refuses to start with one. It would otherwise bring back tokens
// that were revoked after the snapshot. A clean stop leaves no journal.
const JOURNAL: &[u8] = b"{\"azforge-grants-journal\":1}\n";

fn identity(keys: &crate::app_jwt::Keys, id: u64) -> String {
    keys.get(&id).map_or_else(
        || "fixture".into(),
        |key| format!("{}:{}", key.issuer, key.fingerprint),
    )
}

pub async fn load(
    path: Option<&std::path::Path>,
    directory: &crate::directory::Directory,
    keys: &crate::app_jwt::Keys,
    now: i64,
    open: bool,
) -> std::io::Result<Tokens> {
    let none = Tokens {
        open,
        ..Tokens::default()
    };
    let Some(path) = path else {
        return Ok(none);
    };
    let store = path.to_owned();
    let current = azuniverse_runtime::exec::spawn_blocking(move || {
        for entry in std::fs::read_dir(
            store
                .parent()
                .ok_or_else(|| std::io::Error::other("invalid grant store path"))?,
        )? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".azforge-grants-tmp-")
                && entry.file_type()?.is_file()
                && std::fs::remove_file(entry.path()).is_err()
            {
                crate::log::line("could not remove staged grant file");
            }
        }
        let pending = store.with_extension("next");
        match pending.symlink_metadata() {
            Ok(_) => Ok(pending),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(store),
            Err(e) => Err(e),
        }
    })
    .await
    .map_err(std::io::Error::other)??;
    let mut tokens: Tokens = match tokio::fs::symlink_metadata(&current).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(none),
        Err(e) => return Err(e),
        Ok(meta) if meta.is_file() => {
            let (current, snapshot) = (current.clone(), path.to_owned());
            let grants =
                azuniverse_runtime::exec::spawn_blocking(move || read(&current, &snapshot))
                    .await
                    .map_err(std::io::Error::other)??;
            Tokens {
                grants,
                journal: Some(0),
                ..none
            }
        }
        _ => return Err(std::io::Error::other("invalid installation grant store")),
    };
    let before = tokens.grants.len();
    tokens.grants.retain(|_, grant| {
        grant.expires > now
            && directory
                .installations
                .get(&grant.installation)
                .is_some_and(|installed| {
                    grant.issuer == identity(keys, grant.installation)
                        && (installed.sample_logins || keys.contains_key(&grant.installation))
                        && grant.repos.is_subset(&installed.numbers)
                        && allowed(&installed.permissions, &grant.permissions)
                })
    });
    // On Windows, someone may have opened the file before it was closed, and could
    // still add a token to it. So always make a new one.
    if cfg!(windows) || tokens.grants.len() != before || current != path {
        let path = path.to_owned();
        return azuniverse_runtime::exec::spawn_blocking(move || {
            match save(&path, &tokens.grants, tokens.open) {
                Ok(published) => tokens.journal = published.then_some(0),
                Err(e) if cfg!(windows) => {
                    return Err(std::io::Error::other(format!(
                        "cannot replace {}: {e}. Another program may have it open. Close that \
                         one and start again",
                        path.display()
                    )));
                }
                Err(e) => {
                    tokens.dirty = true;
                    crate::log::line(format!("could not compact installation grant store: {e}"));
                }
            }
            Ok(tokens)
        })
        .await
        .map_err(std::io::Error::other)?;
    }
    Ok(tokens)
}

fn read(current: &std::path::Path, snapshot: &std::path::Path) -> std::io::Result<Grants> {
    let open = |path: &std::path::Path| {
        crate::git::retry_while_held(|| std::fs::read(path)).map_err(|e| {
            std::io::Error::new(e.kind(), format!("cannot open {}: {e}", path.display()))
        })
    };
    let damaged = |path: &std::path::Path, line: usize, column: usize, why: &str| {
        std::io::Error::other(format!(
            "cannot read installation grants from {} at line {line}, column {column}{why}. \
             Restore the grant files from a backup, or move both .azforge-grants \
             and .azforge-grants.next aside and issue new tokens. Repository data is separate.",
            path.display()
        ))
    };
    let whole = |path: &std::path::Path, data: &[u8]| {
        serde_json::from_slice::<Grants>(data).map_err(|e| damaged(path, e.line(), e.column(), ""))
    };
    let data = open(current)?;
    let Some(journal) = data.strip_prefix(JOURNAL) else {
        return whole(current, &data);
    };
    let mut grants = match open(snapshot) {
        Ok(data) => whole(snapshot, &data)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Grants::new(),
        Err(e) => return Err(e),
    };
    // A crash can cut off the last write or leave zeros in its place. Nobody
    // was told that those changes were saved.
    let zeros = journal
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(journal.len());
    let (sound, tail) = journal.split_at(zeros);
    let end = sound.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
    let mut line = 1;
    for text in sound[..end].split_inclusive(|b| *b == b'\n') {
        line += 1;
        match serde_json::from_slice(text).map_err(|e| damaged(current, line, e.column(), ""))? {
            Change::Issue(key, grant) => {
                grants.insert(key, grant);
            }
            Change::Revoke(key) => {
                grants.remove(&key);
            }
        }
    }
    // Later changes mean that whatever the zeros replaced had been saved. It
    // may have revoked a token, so don't carry on without it.
    let later = tail
        .split_inclusive(|b| *b == b'\n')
        .filter_map(|text| text.rsplit(|b| *b == 0).next())
        .any(|text| text.ends_with(b"\n") && serde_json::from_slice::<Change>(text).is_ok());
    if later {
        let why = ": saved changes are missing here, but later ones follow";
        return Err(damaged(current, line + 1, sound.len() - end + 1, why));
    }
    Ok(grants)
}

fn staged(path: &std::path::Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(".azforge-grants-tmp-")
        .tempfile_in(
            path.parent()
                .ok_or_else(|| std::io::Error::other("invalid grant store path"))?,
        )
}

fn publish(
    tmp: tempfile::NamedTempFile,
    persist: impl Fn(tempfile::TempPath) -> Result<(), tempfile::PathPersistError>,
) -> std::io::Result<()> {
    let mut tmp = Some(tmp.into_temp_path());
    crate::git::retry_while_held(|| match tmp.take().map(&persist) {
        Some(Err(e)) => {
            tmp = Some(e.path);
            Err(e.error)
        }
        _ => Ok(()),
    })
}

fn append(
    path: &std::path::Path,
    changes: &[Change],
    first: bool,
    open: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut data = if first { JOURNAL.to_vec() } else { Vec::new() };
    for change in changes {
        serde_json::to_writer(&mut data, change)?;
        data.push(b'\n');
    }
    let pending = path.with_extension("next");
    if first && open {
        return crate::git::retry_while_held(|| {
            azuniverse_runtime::write_new_private_file(&pending, &data)
        });
    }
    if first {
        let mut tmp = staged(path)?;
        tmp.write_all(&data)?;
        tmp.as_file().sync_all()?;
        return publish(tmp, |tmp| tmp.persist_noclobber(&pending));
    }
    let open = || std::fs::File::options().append(true).open(&pending);
    let mut file = crate::git::retry_while_held(open)?;
    file.write_all(&data)?;
    file.sync_data()
}

// Returns whether the snapshot took its usual name, so a journal can start.
fn save(path: &std::path::Path, grants: &Grants, open: bool) -> std::io::Result<bool> {
    use std::io::Write;
    // Commit to one known location first. If a reader prevents replacement,
    // restart always uses this newer snapshot, never the stale one.
    let pending = path.with_extension("next");
    if open {
        let data = serde_json::to_vec(grants)?;
        crate::git::retry_while_held(|| azuniverse_runtime::write_private_file(&pending, &data))?;
    } else {
        let mut tmp = staged(path)?;
        {
            let mut out = std::io::BufWriter::new(&mut tmp);
            serde_json::to_writer(&mut out, grants)?;
            out.flush()?;
        }
        tmp.as_file().sync_all()?;
        publish(tmp, |tmp| tmp.persist(&pending))?;
    }
    if let Err(e) = crate::git::publish_blocking(&pending, path) {
        crate::log::line(format!(
            "installation grants committed to pending snapshot: {e}"
        ));
        return Ok(false);
    }
    Ok(true)
}

// Reads check expiry against the clock, independently of housekeeping.
pub async fn reap(app: &Forge, stop: azuniverse_runtime::Shutdown) -> std::io::Result<()> {
    let interval = std::time::Duration::from_secs(app.ttl.min(60).into());
    loop {
        tokio::select! {
            ()=stop.wait()=>return Ok(()),
            ()=tokio::time::sleep(interval)=>{}
        }
        {
            let mut tokens = app.tokens.write().await;
            let now = OffsetDateTime::from(app.clock.now()).unix_timestamp();
            let before = tokens.grants.len();
            tokens.grants.retain(|_, g| g.expires > now);
            // Drop expired grants from the files as well.
            tokens.dirty |= tokens.grants.len() != before;
        }
        if persist(app, None).await.is_err() {
            crate::log::line("failed to persist installation grants; will retry");
        }
    }
}

/// Folds the journal into the snapshot, so that an older version can open it.
pub async fn close(app: &Forge) {
    {
        let mut tokens = app.tokens.write().await;
        tokens.dirty |= tokens.journal.is_some_and(|changes| changes > 0);
    }
    if persist(app, None).await.is_err() {
        crate::log::line("could not fold the grant journal into its snapshot");
    }
}

// Saves every change made so far, including other requests'. Only writers
// queue behind disk I/O; authorizations never do.
async fn persist(app: &Forge, issued: Option<Arc<str>>) -> Result<(), S> {
    let writer = app.token_writer.clone().lock_owned().await;
    let (path, work, grants, open) = {
        let mut tokens = app.tokens.clone().write_owned().await;
        let Some(path) = app.token_file.clone() else {
            tokens.unsaved.clear();
            return Ok(());
        };
        let Some(work) = start_write(&mut tokens) else {
            // An earlier writer saved this request's change with its own.
            return Ok(());
        };
        let open = tokens.open;
        let grants = matches!(work, Work::Save).then(|| tokens.downgrade().grants.clone());
        (path, work, grants.unwrap_or_default(), open)
    };
    let state = app.tokens.clone();
    azuniverse_runtime::exec::spawn_blocking(move || {
        let _writer = writer;
        let saved = match work {
            Work::Append(changes, n) => {
                append(&path, &changes, n == 0, open).map(|()| Some(n + changes.len()))
            }
            Work::Save => save(&path, &grants, open).map(|published| published.then_some(0)),
        };
        let mut state = state.blocking_write();
        match saved {
            Ok(journal) => {
                state.journal = journal;
                state.writing = false;
                Ok(())
            }
            Err(e) => {
                if let Some(key) = issued {
                    state.grants.remove(&key);
                }
                crate::log::line(format!("could not save installation grants; revocations may not survive restart until retry: {e}"));
                Err(S::INTERNAL_SERVER_ERROR)
            }
        }
    })
    .await
    .map_err(|_| S::INTERNAL_SERVER_ERROR)?
}

enum Work {
    Append(Vec<Change>, usize),
    Save,
}

/// Takes the changes to write, if there are any. The caller may fail or panic at
/// any point after this. Only `writing = false` says that they were saved.
fn start_write(tokens: &mut Tokens) -> Option<Work> {
    tokens.dirty |= tokens.writing;
    let changes = std::mem::take(&mut tokens.unsaved);
    if !tokens.dirty && changes.is_empty() {
        return None;
    }
    tokens.writing = true;
    // Rewriting everything once the journal is as long as the list keeps
    // the cost of each change the same however many tokens are live.
    let room = |n: &usize| n + changes.len() <= tokens.grants.len();
    match tokens.journal.filter(room) {
        Some(n) if !tokens.dirty => Some(Work::Append(changes, n)),
        _ => {
            tokens.dirty = false;
            Some(Work::Save)
        }
    }
}

pub async fn revoke(app: &Forge, token: &str) -> Result<(), S> {
    let key = crate::pages::fingerprint(token.as_bytes());
    {
        let mut tokens = app.tokens.write().await;
        let (key, grant) = tokens
            .grants
            .remove_entry(key.as_str())
            .ok_or(S::UNAUTHORIZED)?;
        if grant.expires <= OffsetDateTime::from(app.clock.now()).unix_timestamp() {
            return Err(S::UNAUTHORIZED);
        }
        // If this request is cancelled, the expiry sweep still saves it.
        tokens.unsaved.push(Change::Revoke(key));
    }
    persist(app, None).await
}

pub fn credential(headers: &HeaderMap, installation_route: bool) -> Result<String, S> {
    let (scheme, value) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split_once(' '))
        .ok_or(S::UNAUTHORIZED)?;
    if scheme.eq_ignore_ascii_case("bearer")
        || (installation_route && scheme.eq_ignore_ascii_case("token"))
    {
        return Ok(value.to_owned());
    }
    if scheme.eq_ignore_ascii_case("basic") {
        let raw = STANDARD.decode(value).map_err(|_| S::UNAUTHORIZED)?;
        return std::str::from_utf8(&raw)
            .ok()
            .and_then(|s| s.split_once(':'))
            .map(|(_, token)| token.to_owned())
            .ok_or(S::UNAUTHORIZED);
    }
    Err(S::UNAUTHORIZED)
}

pub async fn authorize(app: &Forge, repo: &Repo, token: &str, write: bool) -> Result<(), S> {
    if repo.project.is_some() {
        return crate::identity::access(app, token)
            .await?
            .allows(repo, write)
            .then_some(())
            .ok_or(S::FORBIDDEN);
    }
    let access = installation(app, token, Some(repo.number))
        .await?
        .ok_or(S::NOT_FOUND)?;
    if write && access != Access::Write {
        return Err(S::FORBIDDEN);
    }
    Ok(())
}

pub async fn installation(
    app: &Forge,
    token: &str,
    repo: Option<u64>,
) -> Result<Option<Access>, S> {
    let tokens = app.tokens.read().await;
    let grant = tokens
        .grants
        .get(crate::pages::fingerprint(token.as_bytes()).as_str())
        .ok_or(S::UNAUTHORIZED)?;
    if grant.expires <= OffsetDateTime::from(app.clock.now()).unix_timestamp() {
        return Err(S::UNAUTHORIZED);
    }
    if repo.is_some_and(|n| !grant.repos.contains(&n)) {
        return Err(S::NOT_FOUND);
    }
    Ok(grant.permissions.get("contents").copied())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(default, deserialize_with = "present")]
    repositories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    repository_ids: Option<Vec<Id>>,
    #[serde(default, deserialize_with = "present")]
    permissions: Option<Permissions>,
}
// Missing selectors mean all installed repositories. Explicit null must not.
fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Id {
    Number(u64),
    Text(String),
}
pub type Permissions = std::collections::BTreeMap<String, Access>;
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Read,
    Write,
    Admin,
}

pub fn defaults() -> Permissions {
    [
        "contents",
        "metadata",
        "pull_requests",
        "statuses",
        "workflows",
        "issues",
    ]
    .into_iter()
    .map(|name| {
        (
            name.into(),
            if name == "metadata" {
                Access::Read
            } else {
                Access::Write
            },
        )
    })
    .collect()
}

pub fn validate(p: &mut Permissions) -> Result<(), S> {
    p.entry("metadata".into()).or_insert(Access::Read);
    for (name, access) in p {
        // GitHub's app-permissions schema has several exceptional levels.
        let valid = match name.as_str() {
            "organization_copilot_requests" | "organization_events" | "organization_plan" => {
                *access == Access::Read
            }
            "workflows" | "profile" => *access == Access::Write,
            "repository_projects"
            | "organization_custom_properties"
            | "organization_external_properties_for_repos"
            | "organization_projects"
            | "enterprise_custom_properties_for_organizations" => true,
            "contents"
            | "metadata"
            | "pull_requests"
            | "statuses"
            | "issues"
            | "checks"
            | "actions"
            | "deployments"
            | "packages"
            | "discussions"
            | "administration"
            | "environments"
            | "pages"
            | "repository_hooks"
            | "secrets"
            | "security_events"
            | "members"
            | "organization_hooks"
            | "dependabot_secrets"
            | "codespaces"
            | "merge_queues"
            | "artifact_metadata"
            | "attestations"
            | "code_quality"
            | "repository_custom_properties"
            | "secret_scanning_alerts"
            | "single_file"
            | "vulnerability_alerts"
            | "custom_properties_for_organizations"
            | "organization_administration"
            | "organization_custom_roles"
            | "organization_custom_org_roles"
            | "organization_copilot_seat_management"
            | "organization_copilot_agent_settings"
            | "organization_announcement_banners"
            | "organization_personal_access_tokens"
            | "organization_personal_access_token_requests"
            | "organization_packages"
            | "organization_secrets"
            | "organization_self_hosted_runners"
            | "organization_user_blocking"
            | "email_addresses"
            | "followers"
            | "git_ssh_keys"
            | "gpg_keys"
            | "interaction_limits"
            | "starring" => *access != Access::Admin,
            _ => false,
        };
        if !valid {
            return Err(S::UNPROCESSABLE_ENTITY);
        }
    }
    Ok(())
}

fn allowed(installed: &Permissions, requested: &Permissions) -> bool {
    requested
        .iter()
        .all(|(name, level)| installed.get(name).is_some_and(|max| max >= level))
}

pub const REPOSITORY_LIMIT: usize = 500;

pub fn oversized_request() -> Reply {
    Ok((S::UNPROCESSABLE_ENTITY,Json(json!({"message":"Token request too large. Select at most 500 repositories.","status":"422"}))).into_response())
}

pub async fn issue(app: &Forge, installation: u64, body: &[u8]) -> Reply {
    let body = match body.trim_ascii() {
        b"" | b"null" => b"{}".as_slice(),
        other => other,
    };
    let req: Request = serde_json::from_slice(body).map_err(|_| S::UNPROCESSABLE_ENTITY)?;
    if req
        .repositories
        .as_ref()
        .is_some_and(|r| r.len() > REPOSITORY_LIMIT)
        || req
            .repository_ids
            .as_ref()
            .is_some_and(|r| r.len() > REPOSITORY_LIMIT)
    {
        return oversized_request();
    }
    let installed = app
        .repos
        .directory
        .installations
        .get(&installation)
        .ok_or(S::NOT_FOUND)?;
    let repos = match (req.repositories, req.repository_ids) {
        (None, None) => installed.numbers.clone(),
        (Some(names), None) if !names.is_empty() => names
            .iter()
            .map(|name| {
                installed
                    .names
                    .get(&name.to_ascii_lowercase())
                    .copied()
                    .ok_or(S::FORBIDDEN)
            })
            .collect::<Result<_, _>>()?,
        (None, Some(ids)) if !ids.is_empty() => ids
            .into_iter()
            .map(|id| {
                let n = match id {
                    Id::Number(n) => n,
                    Id::Text(s) if s.bytes().all(|b| b.is_ascii_digit()) => {
                        s.parse().map_err(|_| S::UNPROCESSABLE_ENTITY)?
                    }
                    _ => return Err(S::UNPROCESSABLE_ENTITY),
                };
                installed
                    .numbers
                    .contains(&n)
                    .then_some(n)
                    .ok_or(S::FORBIDDEN)
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(S::UNPROCESSABLE_ENTITY),
    };
    let mut permissions = req
        .permissions
        .unwrap_or_else(|| installed.permissions.clone());
    validate(&mut permissions)?;
    if !allowed(&installed.permissions, &permissions) {
        return Err(S::UNPROCESSABLE_ENTITY);
    }
    let now = OffsetDateTime::from(app.clock.now());
    let token = uuid::Uuid::new_v4().to_string();
    let expires = (now + Duration::seconds(app.ttl.into()))
        .replace_nanosecond(0)
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let expires_at = expires
        .format(&Rfc3339)
        .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
    let key: Arc<str> = crate::pages::fingerprint(token.as_bytes()).into();
    let grant = Arc::new(Grant {
        repos,
        installation,
        issuer: identity(&app.app_keys, installation),
        permissions: permissions.clone(),
        expires: expires.unix_timestamp(),
    });
    {
        let mut tokens = app.tokens.write().await;
        tokens.grants.insert(key.clone(), grant.clone());
        tokens.unsaved.push(Change::Issue(key.clone(), grant));
    }
    persist(app, Some(key)).await?;
    let grant = json!({
        "token":token, "expires_at":expires_at,
        "permissions":permissions
    });
    Ok((S::CREATED, [("cache-control", "no-store")], Json(grant)).into_response())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        extract::Request,
    };
    use azuniverse_clock::TestClock;
    use std::sync::Arc;

    #[allow(
        clippy::unwrap_used,
        reason = "Fixture setup failures should fail this test"
    )]
    pub(crate) async fn fixture(root: &tempfile::TempDir, clock: Arc<TestClock>) -> Arc<Forge> {
        Arc::new(Forge {
            stop: azuniverse_runtime::Shutdown::new(),
            identity: None,
            app_keys: Default::default(),
            token_file: None,
            clock: clock.clone(),
            ttl: 1,
            max_push_size: None,
            hosts: Default::default(),
            git: "http://127.0.0.1".into(),
            github_public_url: "http://127.0.0.1".into(),
            github_api_public_url: "http://127.0.0.1".into(),
            azure_public_url: "http://127.0.0.1".into(),
            repos: crate::git::seed(
                root.path(),
                crate::catalog::samples(),
                crate::catalog::Catalog::index(&crate::catalog::samples()).unwrap(),
                true,
            )
            .await
            .unwrap()
            .0,
            tokens: Default::default(),
            token_writer: Default::default(),
        })
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn reads_and_revocation_do_not_wait_for_a_pending_save() {
        let root = tempfile::tempdir_in(".").unwrap();
        let app = fixture(&root, Arc::new(TestClock::frozen(std::time::UNIX_EPOCH))).await;
        let mut tokens = Vec::new();
        for _ in 0..2 {
            let grant = issue(&app, 42, b"{}").await.unwrap();
            let bytes = to_bytes(grant.into_body(), 1024).await.unwrap();
            let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            tokens.push(data["token"].as_str().unwrap().to_owned());
        }
        let busy = app.token_writer.lock().await;
        let revoke = revoke(&app, &tokens[0]);
        tokio::pin!(revoke);
        assert!(futures_util::poll!(&mut revoke).is_pending());
        assert!(matches!(
            installation(&app, &tokens[0], None).await,
            Err(S::UNAUTHORIZED)
        ));
        assert!(installation(&app, &tokens[1], None).await.is_ok());
        drop(busy);
        revoke.await.unwrap();
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn a_revocation_whose_write_never_ran_is_saved_later() {
        let root = tempfile::tempdir_in(".").unwrap();
        let clock = Arc::new(TestClock::frozen(std::time::UNIX_EPOCH));
        let mut app = fixture(&root, clock).await;
        let path = root.path().join(".azforge-grants");
        let state = Arc::get_mut(&mut app).unwrap();
        (state.token_file, state.ttl) = (Some(path.clone()), 60);
        let mut tokens = Vec::new();
        for _ in 0..4 {
            tokens.push(grant(&app).await);
        }
        close(&app).await;
        {
            let key = crate::pages::fingerprint(tokens[0].as_bytes());
            let mut state = app.tokens.write().await;
            let (key, _) = state.grants.remove_entry(key.as_str()).unwrap();
            state.unsaved.push(Change::Revoke(key));
            // The job was dropped, for example because no thread could start.
            assert!(matches!(start_write(&mut state), Some(Work::Append(..))));
        }
        // The next change doesn't mention that one, but has to save it.
        revoke(&app, &tokens[1]).await.unwrap();
        let app = &app;
        let copy = tempfile::tempdir_in(".").unwrap();
        for name in [".azforge-grants", ".azforge-grants.next"] {
            if root.path().join(name).is_file() {
                std::fs::copy(root.path().join(name), copy.path().join(name)).unwrap();
            }
        }
        let file = copy.path().join(".azforge-grants");
        let loaded = load(Some(&file), &app.repos.directory, &app.app_keys, 0, false)
            .await
            .unwrap();
        assert_eq!(loaded.grants.len(), 2);
        // A clean stop alone is enough as well.
        start_write(&mut *app.tokens.write().await);
        app.tokens.write().await.writing = true;
        app.tokens.write().await.grants.clear();
        close(app).await;
        let loaded = load(Some(&path), &app.repos.directory, &app.app_keys, 0, false).await;
        assert!(loaded.unwrap().grants.is_empty());
    }

    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn grant(app: &Arc<Forge>) -> String {
        let reply = issue(app, 42, b"{}").await.unwrap();
        let bytes = to_bytes(reply.into_body(), 4096).await.unwrap();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        data["token"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn journal_survives_crashes_and_failures_and_stops_older_versions() {
        let root = tempfile::tempdir_in(".").unwrap();
        let clock = Arc::new(TestClock::frozen(std::time::UNIX_EPOCH));
        let mut app = fixture(&root, clock).await;
        let path = root.path().join(".azforge-grants");
        let pending = path.with_extension("next");
        let state = Arc::get_mut(&mut app).unwrap();
        (state.token_file, state.ttl) = (Some(path.clone()), 60);
        // What a new process would find after this one was killed.
        let restart = async || {
            let copy = tempfile::tempdir_in(".").unwrap();
            for file in [&path, &pending] {
                if file.is_file() {
                    std::fs::copy(file, copy.path().join(file.file_name().unwrap())).unwrap();
                }
            }
            let file = copy.path().join(".azforge-grants");
            let app = &app;
            let loaded = load(Some(&file), &app.repos.directory, &app.app_keys, 0, false).await;
            assert!(!file.with_extension("next").exists() || loaded.is_err());
            loaded.map(|tokens| tokens.grants)
        };
        let key = |token: &str| Arc::<str>::from(crate::pages::fingerprint(token.as_bytes()));
        let mut tokens = Vec::new();
        for _ in 0..8 {
            tokens.push(grant(&app).await);
        }
        close(&app).await;
        let snapshot = std::fs::read(&path).unwrap();
        revoke(&app, &tokens[0]).await.unwrap();
        let journal = std::fs::read(&pending).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), snapshot);
        assert!(journal.starts_with(JOURNAL));
        // Version 0.1.0 parses the pending file as a snapshot.
        assert!(serde_json::from_slice::<HashMap<String, Grant>>(&journal).is_err());
        let found = restart().await.unwrap();
        assert_eq!(found.len(), 7);
        assert!(!found.contains_key(&key(&tokens[0])));
        // The last write was cut off, or its blocks never reached the disk.
        for torn in [&b"{\"issue\":[\"x"[..], b"{\"rev\0\0\0\n", b"\0\0"] {
            std::fs::write(&pending, [&journal, torn].concat()).unwrap();
            assert_eq!(restart().await.unwrap().len(), 7);
        }
        // Zeros with saved changes after them are real damage.
        let header = JOURNAL.len();
        let later = &journal[header..];
        for hole in [&b"\0\0\0"[..], b"{\"rev\0\0\n", b"\0\0..\"]}\n"] {
            std::fs::write(&pending, [JOURNAL, hole, later].concat()).unwrap();
            let error = restart().await.err().unwrap().to_string();
            assert!(error.contains("grants.next at line 2"), "{error}");
            assert!(error.contains("later ones follow"), "{error}");
        }
        std::fs::write(&pending, [&journal, &b"{\"revoke\":4}\n"[..]].concat()).unwrap();
        let line = journal.iter().filter(|b| **b == b'\n').count() + 1;
        let error = restart().await.err().unwrap().to_string();
        assert!(
            error.contains(&format!("grants.next at line {line}")),
            "{error}"
        );
        std::fs::write(&pending, &journal).unwrap();
        // A failed write keeps the token revoked, and the next one repairs it.
        std::fs::remove_file(&pending).unwrap();
        std::fs::create_dir(&pending).unwrap();
        assert!(revoke(&app, &tokens[1]).await.is_err());
        assert!(issue(&app, 42, b"{}").await.is_err());
        assert!(installation(&app, &tokens[1], None).await.is_err());
        assert_eq!(app.tokens.read().await.grants.len(), 6);
        std::fs::remove_dir(&pending).unwrap();
        revoke(&app, &tokens[2]).await.unwrap();
        assert_eq!(restart().await.unwrap().len(), 5);
        // Many changes at once, then a clean stop.
        let changes = tokens[3..6].iter().map(|token| revoke(&app, token));
        for result in futures_util::future::join_all(changes).await {
            result.unwrap();
        }
        let last = grant(&app).await;
        close(&app).await;
        assert!(!pending.exists());
        let kept = [&tokens[6], &tokens[7], &last].map(|token| key(token));
        let found: HashMap<Arc<str>, Grant> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(found.len(), 3);
        assert!(kept.iter().all(|key| found.contains_key(key)));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn journal_waits_for_a_brief_handle_but_not_a_permanent_one() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir_in(".").unwrap();
        let clock = Arc::new(TestClock::frozen(std::time::UNIX_EPOCH));
        let mut app = fixture(&root, clock).await;
        let path = root.path().join(".azforge-grants");
        let pending = path.with_extension("next");
        let state = Arc::get_mut(&mut app).unwrap();
        (state.token_file, state.ttl) = (Some(path), 60);
        let mut tokens = Vec::new();
        for _ in 0..6 {
            tokens.push(grant(&app).await);
        }
        close(&app).await;
        revoke(&app, &tokens[0]).await.unwrap();
        // Others may read, but not write, replace or delete.
        let hold = || {
            std::fs::File::options()
                .read(true)
                .share_mode(1)
                .open(&pending)
                .unwrap()
        };
        let journal = std::fs::metadata(&pending).unwrap().len();
        let held = hold();
        let release = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(held);
        };
        let (saved, ()) = tokio::join!(revoke(&app, &tokens[1]), release);
        saved.unwrap();
        assert!(std::fs::metadata(&pending).unwrap().len() > journal);
        // A full save has to replace the held file as well.
        app.tokens.write().await.dirty = true;
        let held = hold();
        let release = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(held);
        };
        let (saved, ()) = tokio::join!(revoke(&app, &tokens[2]), release);
        saved.unwrap();
        assert!(!pending.exists());
        grant(&app).await;
        let held = hold();
        assert!(revoke(&app, &tokens[3]).await.is_err());
        assert!(installation(&app, &tokens[3], None).await.is_err());
        drop(held);
        revoke(&app, &tokens[4]).await.unwrap();
        assert!(!pending.exists());
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, reason = "Fixture errors fail the test")]
    async fn cached_token_expires_at_exact_boundary() {
        let root = tempfile::tempdir_in(".").unwrap();
        let clock = Arc::new(TestClock::frozen(std::time::UNIX_EPOCH));
        let app = fixture(&root, clock.clone()).await;
        let grant = issue(&app, 42, br#"{"repositories":["docs"]}"#)
            .await
            .unwrap();
        let bytes = to_bytes(grant.into_body(), 1024).await.unwrap();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let request = |path: &str| {
            Request::builder()
                .header("host", "localhost")
                .uri(path)
                .header(
                    "authorization",
                    format!("Bearer {}", data["token"].as_str().unwrap()),
                )
                .body(Body::empty())
                .unwrap()
        };
        clock.advance(std::time::Duration::from_millis(999));
        let current = crate::api::handle(&app, request("/repos/octo/docs")).await;
        assert_eq!(current.unwrap().status(), S::OK);
        clock.advance(std::time::Duration::from_millis(1));
        for path in [
            "/repos/octo/docs",
            "/octo/docs.git/info/refs?service=git-upload-pack",
        ] {
            assert_eq!(
                crate::api::handle(&app, request(path)).await.unwrap_err(),
                S::UNAUTHORIZED
            );
        }
    }
}
