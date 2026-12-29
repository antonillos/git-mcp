use super::{Repo, Result, ToolError, output_limit};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

const INVENTORY_LIMIT: usize = 4 * 1024 * 1024;
const PAGE_ITEMS: usize = 64;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    directory: PathBuf,
    /// Continue with the next_cursor returned from this checkout.
    cursor: Option<String>,
    /// Maximum bytes used by paths and separators (default 16384).
    #[schemars(range(min = 1, max = 65536))]
    max_bytes: Option<usize>,
}

pub async fn list(roots: &[PathBuf], input: Request) -> Result<Value> {
    let limit = output_limit(
        input.max_bytes,
        &[],
        "; continue with next_cursor when a page is truncated",
    )?;
    let repo = Repo::open(roots, &input.directory).await?;
    let (raw, truncated) = repo
        .run(
            &["ls-files", "--others", "--exclude-standard", "-z"],
            &[],
            INVENTORY_LIMIT,
        )
        .await?;
    if truncated {
        return Err(ToolError::InvalidParams(
            "Untracked path inventory exceeds the 4 MiB limit",
        ));
    }
    let raw = std::str::from_utf8(&raw)
        .map_err(|_| ToolError::InvalidParams("Untracked path contains non-UTF-8 bytes"))?;
    let token = inventory_token(&repo, raw);
    let offset = cursor_offset(input.cursor.as_deref(), &token)?;
    page(raw, &token, offset, limit)
}

fn inventory_token(repo: &Repo, raw: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(repo.0.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(raw.as_bytes());
    URL_SAFE_NO_PAD.encode(hash.finalize())
}

fn stale() -> ToolError {
    ToolError::InvalidParams("Untracked cursor is stale; start a new repo_untracked listing")
}

fn cursor_offset(cursor: Option<&str>, token: &str) -> Result<usize> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    let (actual, offset) = cursor.split_once(':').ok_or_else(stale)?;
    if actual != token {
        return Err(stale());
    }
    offset.parse().map_err(|_| stale())
}

fn page(raw: &str, token: &str, offset: usize, limit: usize) -> Result<Value> {
    let total = raw.bytes().filter(|byte| *byte == 0).count();
    if offset > total {
        return Err(stale());
    }
    let mut entries = Vec::new();
    let mut bytes = 0;
    for path in raw.split_terminator('\0').skip(offset).take(PAGE_ITEMS) {
        let path = json!(path);
        let size = path.to_string().len() + usize::from(!entries.is_empty());
        if bytes + size > limit {
            break;
        }
        bytes += size;
        entries.push(path);
    }
    let position = offset + entries.len();
    let truncated = position < total;
    if entries.is_empty() && truncated {
        return Err(ToolError::InvalidParams(
            "max_bytes is too small for an untracked path; increase it",
        ));
    }
    let next = truncated.then(|| format!("{token}:{position}"));
    Ok(
        json!({"paths":entries,"bytes":bytes,"truncated":truncated,"next_cursor":next,"total":total}),
    )
}
