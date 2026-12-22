use crate::git::Repo;
use axum::http::StatusCode as S;
use azuniverse_runtime::exec;
use gix::{ObjectId, Repository, object::Kind};
use serde_json::{Value, json};

fn missing<T>(_: T) -> S {
    S::NOT_FOUND
}
fn invalid<T>(_: T) -> S {
    S::UNPROCESSABLE_ENTITY
}

impl Repo {
    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Repository) -> Result<T, S> + Send + 'static,
    ) -> Result<T, S> {
        let repo = self.objects.clone();
        exec::spawn_blocking(move || f(&repo.to_thread_local()))
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?
    }
}

fn id(hex: &str) -> Result<ObjectId, S> {
    ObjectId::from_hex(hex.as_bytes()).map_err(missing)
}

pub async fn resolve(
    repo: &Repo,
    name: &str,
    namespace: Option<&'static str>,
) -> Result<String, S> {
    let name = name.to_owned();
    repo.read(move |db| {
        let oid = if namespace.is_none() && crate::browse::is_sha(&name) {
            id(&name)?
        } else {
            if name.contains(['\\', '\0']) {
                return Err(S::NOT_FOUND);
            }
            ["heads", "tags"]
                .into_iter()
                .filter(|k| namespace.is_none_or(|ns| ns == *k))
                .find_map(|k| {
                    let exact = format!("refs/{k}/{name}");
                    let r = db.find_reference(exact.as_str()).ok()?;
                    if r.name().as_bstr() != exact.as_str() {
                        return None;
                    }
                    r.try_id().map(|v| v.detach())
                })
                .ok_or(S::NOT_FOUND)?
        };
        let header = db.find_header(oid).map_err(missing)?;
        match header.kind() {
            Kind::Commit => Ok(oid.to_string()),
            Kind::Tag => Ok(db
                .find_object(oid)
                .map_err(missing)?
                .peel_to_commit()
                .map_err(missing)?
                .id
                .to_string()),
            _ => Err(S::NOT_FOUND),
        }
    })
    .await
}

pub async fn refs(repo: &Repo) -> Result<(Vec<Value>, Vec<Value>), S> {
    repo.read(|db| {
        let mut branches = Vec::new();
        let mut tags = Vec::new();
        let platform = db.references().map_err(invalid)?;
        for row in platform.all().map_err(invalid)? {
            let mut row = row.map_err(invalid)?;
            let name = row.name().as_bstr().to_string();
            if let Some(name) = name.strip_prefix("refs/heads/") {
                let oid = row.try_id().ok_or(S::UNPROCESSABLE_ENTITY)?;
                branches.push(json!({"name":name,"sha":oid.to_string()}));
            } else if let Some(name) = name.strip_prefix("refs/tags/") {
                let oid = row.peel_to_id().map_err(invalid)?;
                tags.push(json!({"name":name,"sha":oid.to_string()}));
            }
        }
        Ok((branches, tags))
    })
    .await
}

pub async fn object(repo: &Repo, sha: &str, path: &str, kind: &'static str) -> Result<String, S> {
    let oid = id(sha)?;
    let path = path.to_owned();
    repo.read(move |db| {
        let tree = db
            .find_object(oid)
            .map_err(missing)?
            .peel_to_tree()
            .map_err(missing)?;
        let entry = tree
            .lookup_entry_by_path(path)
            .map_err(missing)?
            .ok_or(S::NOT_FOUND)?;
        let mode = entry.mode();
        if mode.is_commit() || (kind == "tree") != mode.is_tree() {
            return Err(S::UNSUPPORTED_MEDIA_TYPE);
        }
        Ok(entry.id().to_string())
    })
    .await
}

pub async fn commit(repo: &Repo, sha: &str) -> Result<Value, S> {
    let oid = id(sha)?;
    repo.read(move |db|{
        let commit=db.find_object(oid).map_err(missing)?.peel_to_commit().map_err(missing)?;
        let message=commit.message_raw().map_err(invalid)?;
        let tree=commit.tree_id().map_err(invalid)?;
        Ok(json!({"sha":oid.to_string(),"commit":{"message":message.to_string().trim_end(),"tree":{"sha":tree.to_string()}}}))
    }).await
}

pub async fn tree(repo: &Repo, root: &str, path: &str, recursive: bool) -> Result<Vec<Value>, S> {
    let oid = id(root)?;
    let path = path.to_owned();
    repo.read(move |db|{
        let mut items=Vec::new();
        let mut pending=vec![(String::new(),oid)];
        while let Some((prefix,oid))=pending.pop() {
            let tree=db.find_object(oid).map_err(missing)?.peel_to_tree().map_err(missing)?;
            let mut children=Vec::new();
            for entry in tree.iter(){
                let entry=entry.map_err(invalid)?;
                let mode=entry.mode();
                if mode.is_commit(){return Err(S::UNSUPPORTED_MEDIA_TYPE)}
                let name=format!("{prefix}{}",entry.filename());
                let full=if path.is_empty(){name.clone()}else{format!("{path}/{name}")};
                let dir=mode.is_tree();
                if recursive && dir {children.push((format!("{name}/"),entry.object_id()));}
                let mode=format!("{:0>6}",mode.as_bytes(&mut [0;6]).to_string());
                items.push(json!({"path":full,"name":name,"kind":if dir{"dir"}else{"file"},"type":if dir{"tree"}else{"blob"},"mode":mode,"sha":entry.id().to_string()}));
            }
            pending.extend(children.into_iter().rev());
        }
        Ok(items)
    }).await
}
