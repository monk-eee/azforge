use crate::{Reply, git::Repo};
use axum::{
    body::{Body, Bytes},
    http::StatusCode as S,
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{StreamExt, stream};
use serde_json::Value;
use std::io;

pub enum Format {
    Raw,
    Text(Value),
    Base64(Value),
}

pub async fn open(repo: &Repo, sha: &str) -> Result<(u64, Body), S> {
    let oid = gix::ObjectId::from_hex(sha.as_bytes()).map_err(|_| S::BAD_REQUEST)?;
    let (size, bytes) = repo
        .read(move |db| {
            let h = db
                .try_find_header(oid)
                .map_err(crate::objects::failure)?
                .ok_or(S::NOT_FOUND)?;
            if h.kind() != gix::object::Kind::Blob {
                return Err(S::NOT_FOUND);
            }
            // GitHub's ordinary contents tier ends at 1 MiB. Above it avoid
            // gix's whole-object allocation; cat-file streams the same immutable id.
            let data = if h.size() <= 1024 * 1024 {
                Some(
                    db.find_object(oid)
                        .map_err(crate::objects::failure)?
                        .detach()
                        .data,
                )
            } else {
                None
            };
            Ok((h.size(), data))
        })
        .await?;
    let body = match bytes {
        Some(bytes) => Body::from(bytes),
        None => repo.stream(&["cat-file", "blob", sha]).await?,
    };
    Ok((size, body))
}

pub async fn reply(repo: &Repo, sha: &str, format: Format) -> Reply {
    let (size, body) = open(repo, sha).await?;
    let (mut metadata, base64) = match format {
        Format::Raw => {
            return Ok((
                [
                    ("content-type", "application/octet-stream"),
                    ("content-length", &size.to_string()),
                ],
                body,
            )
                .into_response());
        }
        Format::Base64(meta) => (meta, true),
        Format::Text(meta) => (meta, false),
    };
    if base64 {
        metadata["size"] = size.into();
        metadata["encoding"] = "base64".into();
    }
    let mut prefix = metadata.to_string();
    prefix.pop();
    prefix.push_str(",\"content\":\"");
    let first = stream::once(async move { Ok::<_, io::Error>(Bytes::from(prefix)) });
    let chunks = stream::try_unfold(
        (body.into_data_stream(), Vec::new()),
        move |(mut data, mut pending)| async move {
            loop {
                let chunk = data.next().await.transpose().map_err(io::Error::other)?;
                if let Some(bytes) = &chunk {
                    pending.extend_from_slice(bytes);
                }
                if chunk.is_none() && pending.is_empty() {
                    return Ok::<_, io::Error>(None);
                }
                let n = if base64 {
                    if chunk.is_none() {
                        pending.len()
                    } else {
                        pending.len() / 3 * 3
                    }
                } else {
                    match std::str::from_utf8(&pending) {
                        Ok(_) => pending.len(),
                        Err(e) if chunk.is_some() && e.error_len().is_none() => e.valid_up_to(),
                        Err(e) => return Err(io::Error::other(e)),
                    }
                };
                if n == 0 {
                    continue;
                }
                let bytes = if base64 {
                    Bytes::from(STANDARD.encode(&pending[..n]))
                } else {
                    let text = std::str::from_utf8(&pending[..n]).map_err(io::Error::other)?;
                    let encoded = Bytes::from(serde_json::to_vec(text)?);
                    encoded.slice(1..encoded.len() - 1)
                };
                pending.drain(..n);
                return Ok(Some((bytes, (data, pending))));
            }
        },
    );
    let end = stream::once(async { Ok(Bytes::from_static(b"\"}")) });
    Ok((
        [("content-type", "application/json")],
        Body::from_stream(first.chain(chunks).chain(end)),
    )
        .into_response())
}
