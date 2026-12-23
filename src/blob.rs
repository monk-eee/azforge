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

const INLINE: usize = 1024 * 1024;

pub async fn open(repo: &Repo, sha: &str) -> Result<(u64, Body), S> {
    let oid = gix::ObjectId::from_hex(sha.as_bytes()).map_err(|_| S::BAD_REQUEST)?;
    let (size, bytes) = repo
        .read(move |db| {
            let h = db
                .try_find_header(oid)?
                .ok_or(crate::objects::ReadError::ObjectMissing)?;
            if h.kind() != gix::object::Kind::Blob {
                return Err(S::NOT_FOUND.into());
            }
            // GitHub's ordinary contents tier ends at 1 MiB. Above it avoid
            // gix's whole-object allocation; cat-file streams the same immutable id.
            let data = if h.size() <= INLINE as u64 {
                match db.find_object(oid) {
                    Ok(object) => Some(crate::objects::keep(object)),
                    Err(e) if crate::objects::over_limit(&e) => None,
                    Err(e) => return Err(e.into()),
                }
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
    let (size, mut body) = open(repo, sha).await?;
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
    } else if size <= INLINE as u64 {
        let bytes = axum::body::to_bytes(body, INLINE)
            .await
            .map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)?;
        if text.contains('\0') {
            return Err(S::UNSUPPORTED_MEDIA_TYPE);
        }
        metadata["content"] = text.into();
        return crate::api::json_response(metadata);
    } else {
        // Once headers have gone out, a late invalid byte cannot become a
        // 415. Check the immutable object first, keeping only a UTF-8 suffix.
        let mut chunks = body.into_data_stream();
        let mut pending = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let bytes = chunk.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
            if bytes.contains(&0) {
                return Err(S::UNSUPPORTED_MEDIA_TYPE);
            }
            pending.extend_from_slice(&bytes);
            match std::str::from_utf8(&pending) {
                Ok(_) => pending.clear(),
                Err(e) if e.error_len().is_none() => {
                    pending.drain(..e.valid_up_to());
                }
                Err(_) => return Err(S::UNSUPPORTED_MEDIA_TYPE),
            }
        }
        if !pending.is_empty() {
            return Err(S::UNSUPPORTED_MEDIA_TYPE);
        }
        body = open(repo, sha).await?.1;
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
