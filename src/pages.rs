use crate::{
    Reply,
    api::{Params, json_response},
};
use axum::http::{HeaderValue, StatusCode as S};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::digest::{SHA256, digest};
use serde_json::Value;

pub struct Github {
    pub size: u32,
    pub skip: u32,
    number: u32,
}

impl Github {
    pub fn new(q: &Params, default: u32) -> Result<Self, S> {
        // GitHub's paged collections accept up to 100 entries per request.
        let size = q
            .get("per_page")
            .map_or(Some(default), |v| {
                v.parse().ok().filter(|n| (1..=100).contains(n))
            })
            .ok_or(S::BAD_REQUEST)?;
        let number = q
            .get("page")
            .map_or("1", String::as_str)
            .parse::<u32>()
            .map_err(|_| S::BAD_REQUEST)?;
        let skip = number
            .checked_sub(1)
            .and_then(|n| n.checked_mul(size))
            .ok_or(S::BAD_REQUEST)?;
        Ok(Self { size, number, skip })
    }

    pub fn more(&self, total: usize) -> bool {
        total > self.skip as usize + self.size as usize
    }

    pub fn reply(&self, base: &str, q: &Params, value: Value, total: usize) -> Reply {
        self.links(base, q, value, self.more(total), Some(total))
    }

    pub fn links(
        &self,
        base: &str,
        q: &Params,
        value: Value,
        more: bool,
        total: Option<usize>,
    ) -> Reply {
        let mut response = json_response(value)?;
        let mut links = Vec::new();
        let mut add = |page: u32, relation: &str| -> Result<(), S> {
            let mut url = reqwest::Url::parse(base).map_err(|_| S::BAD_REQUEST)?;
            url.query_pairs_mut()
                .extend_pairs(q.iter().filter(|(k, _)| k.as_str() != "page"))
                .append_pair("page", &page.to_string());
            links.push(format!("<{url}>; rel=\"{relation}\""));
            Ok(())
        };
        if self.number > 1 {
            add(1, "first")?;
            add(self.number - 1, "prev")?;
        }
        if more {
            add(self.number.checked_add(1).ok_or(S::BAD_REQUEST)?, "next")?;
        }
        if more && let Some(total) = total {
            add(
                total
                    .div_ceil(self.size as usize)
                    .try_into()
                    .map_err(|_| S::BAD_REQUEST)?,
                "last",
            )?;
        }
        if !links.is_empty() {
            response.headers_mut().insert(
                "link",
                HeaderValue::from_str(&links.join(", ")).map_err(|_| S::BAD_REQUEST)?,
            );
        }
        Ok(response)
    }
}

pub fn fingerprint(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, data).as_ref())
}

pub fn cursor(q: &Params, key: &str, snapshot: &str) -> Result<usize, S> {
    let Some(raw) = q.get(key) else { return Ok(0) };
    let (tag, offset) = raw.split_once('.').ok_or(S::BAD_REQUEST)?;
    if tag != snapshot {
        return Err(S::CONFLICT);
    }
    offset.parse().map_err(|_| S::BAD_REQUEST)
}

pub async fn ref_page(
    repo: &crate::git::Repo,
    prefix: &str,
    q: &Params,
    key: &str,
    size: usize,
) -> Result<(crate::objects::RefPage, usize), S> {
    let start = q
        .get(key)
        .map(|s| {
            s.split_once('.')
                .and_then(|(_, n)| n.parse().ok())
                .ok_or(S::BAD_REQUEST)
        })
        .transpose()?
        .unwrap_or(0);
    let page = crate::objects::refs(repo, prefix, start, size).await?;
    cursor(q, key, &page.snapshot)?;
    Ok((page, start.checked_add(size).ok_or(S::BAD_REQUEST)?))
}
pub fn explorer(mut value: Value, snapshot: &str, next: Option<usize>) -> Reply {
    if let Some(n) = next {
        value["nextCursor"] = format!("{snapshot}.{n}").into();
    }
    json_response(value)
}

pub async fn text(body: axum::body::Body, snapshot: &str, start: usize, key: &str) -> Reply {
    use futures_util::StreamExt;
    // Preserve the explorer's existing text page size, not a file size ceiling.
    const PAGE: usize = 256 * 1024;
    let mut input = body.into_data_stream();
    let mut skip = start;
    let mut bytes = Vec::new();
    while let Some(chunk) = input.next().await {
        let chunk = chunk.map_err(|_| S::INTERNAL_SERVER_ERROR)?;
        let dropped = skip.min(chunk.len());
        skip -= dropped;
        let n = (chunk.len() - dropped).min(PAGE + 1 - bytes.len());
        bytes.extend_from_slice(&chunk[dropped..dropped + n]);
        if bytes.len() > PAGE {
            break;
        }
    }
    if skip != 0 {
        return Err(S::BAD_REQUEST);
    }
    let more = bytes.len() > PAGE;
    bytes.truncate(PAGE);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(e) if more && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| S::UNSUPPORTED_MEDIA_TYPE)?
        }
        Err(_) if key == "diff" => {
            let text = String::from_utf8_lossy(&bytes);
            return explorer(
                serde_json::json!({(key):text}),
                snapshot,
                more.then_some(start + bytes.len()),
            );
        }
        Err(_) => return Err(S::UNSUPPORTED_MEDIA_TYPE),
    };
    if text.contains('\0') {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    explorer(
        serde_json::json!({(key):text}),
        snapshot,
        more.then_some(start + text.len()),
    )
}
