use super::{Format, Repo, Result, ToolError, snapshot};
use gix::{hash, objs as object};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

const RAW_LIMIT: usize = 4 * 1024 * 1024;

struct Change<'a> {
    path: &'a str,
    status: &'a str,
    old_mode: &'a str,
    new_mode: &'a str,
    old_oid: Option<&'a str>,
    new_oid: Option<String>,
    oid_width: usize,
}

impl Change<'_> {
    fn row(&self) -> Value {
        json!([
            self.path,
            self.status,
            self.old_mode,
            self.new_mode,
            self.old_oid,
            self.new_oid
        ])
    }
}

pub(super) fn manifest_result(entries: &[Value], bytes: usize, truncated: bool) -> Value {
    json!({
        "columns":["path","status","old_mode","new_mode","old_oid","new_oid"],
        "entries":entries,
        "bytes":bytes,
        "truncated":truncated,
    })
}

pub(super) fn empty(format: Format) -> Value {
    match format {
        Format::Manifest => manifest_result(&[], 0, false),
        Format::Patch => json!({"output":"","bytes":0,"truncated":false,"next_offset":null}),
        Format::Stat | Format::Hunks => json!({"output":"","bytes":0,"truncated":false}),
    }
}

pub(super) async fn manifest(
    repo: &Repo,
    args: &[&str],
    paths: &[PathBuf],
    limit: usize,
) -> Result<Value> {
    let (entries, bytes, truncated) = manifest_rows(repo, args, paths, limit).await?;
    Ok(manifest_result(&entries, bytes, truncated))
}

pub(super) async fn manifest_rows(
    repo: &Repo,
    args: &[&str],
    paths: &[PathBuf],
    limit: usize,
) -> Result<(Vec<Value>, usize, bool)> {
    let (raw, truncated) = repo.run(args, paths, RAW_LIMIT).await?;
    let records = complete_records(&raw);
    tokio::time::timeout(
        Duration::from_secs(15),
        manifest_entries(repo, records, truncated, limit),
    )
    .await
    .map_err(|_| ToolError::Timeout("Diff manifest timed out; narrow paths and retry repo_diff"))?
}

fn complete_records(raw: &[u8]) -> impl Iterator<Item = &[u8]> {
    let complete = raw.iter().rposition(|byte| *byte == 0).unwrap_or_default();
    raw[..complete]
        .split(|byte| *byte == 0)
        .take_while(|field| !field.is_empty())
}

async fn manifest_entries<'a>(
    repo: &Repo,
    mut records: impl Iterator<Item = &'a [u8]>,
    truncated: bool,
    limit: usize,
) -> Result<(Vec<Value>, usize, bool)> {
    let mut entries = Vec::new();
    let mut bytes = 0;
    while let Some(header) = records.next() {
        let Some(path) = records.next() else {
            return Ok((entries, bytes, true));
        };
        let mut change = parse_entry(header, path)?;
        complete_oid(repo, &mut change).await?;
        let row = change.row();
        let size = row.to_string().len() + usize::from(!entries.is_empty());
        if bytes + size > limit {
            return Ok((entries, bytes, true));
        }
        bytes += size;
        entries.push(row);
    }
    Ok((entries, bytes, truncated))
}

fn parse_entry<'a>(header: &'a [u8], path: &'a [u8]) -> Result<Change<'a>> {
    let malformed = || ToolError::InternalError("Unexpected Git raw diff");
    let header = std::str::from_utf8(header)
        .ok()
        .and_then(|header| header.strip_prefix(':'))
        .ok_or_else(malformed)?;
    let fields = header.split(' ').collect::<Vec<_>>();
    let &[old_mode, new_mode, old, new, status] = fields.as_slice() else {
        return Err(malformed());
    };
    let path = std::str::from_utf8(path)
        .map_err(|_| ToolError::InvalidParams("Diff path contains non-UTF-8 bytes"))?;
    Ok(Change {
        path,
        status,
        old_mode,
        new_mode,
        old_oid: present_oid(old),
        new_oid: present_oid(new).map(str::to_owned),
        oid_width: new.len(),
    })
}

fn present_oid(value: &str) -> Option<&str> {
    value.bytes().any(|byte| byte != b'0').then_some(value)
}

async fn complete_oid(repo: &Repo, change: &mut Change<'_>) -> Result<()> {
    if change.new_oid.is_none() && matches!(change.new_mode, "100644" | "100755" | "120000") {
        change.new_oid = Some(hash_worktree(repo, change.path, change.oid_width).await?);
    }
    Ok(())
}

async fn hash_worktree(repo: &Repo, path: &str, width: usize) -> Result<String> {
    let root = repo.0.clone();
    let path = PathBuf::from(path);
    let kind = match width {
        40 => hash::Kind::Sha1,
        64 => hash::Kind::Sha256,
        _ => return Err(ToolError::InternalError("Unexpected Git object ID width")),
    };
    tokio::task::spawn_blocking(move || hash_blob(&root, &path, kind))
        .await
        .map_err(|_| ToolError::InternalError("Worktree hash reader failed"))?
}

fn hash_blob(root: &std::path::Path, path: &std::path::Path, kind: hash::Kind) -> Result<String> {
    let bytes = snapshot::worktree_blob(root, path, 16 * 1024 * 1024)?
        .ok_or(ToolError::InvalidParams("Diff file disappeared; retry"))?;
    let oid = object::compute_hash(kind, object::Kind::Blob, &bytes)
        .map_err(|_| ToolError::InternalError("Git blob hashing failed"))?;
    Ok(oid.to_string())
}

pub(super) async fn hunks(
    repo: &Repo,
    args: &[&str],
    paths: &[PathBuf],
    limit: usize,
) -> Result<Value> {
    let (raw, truncated) = repo.run(args, paths, RAW_LIMIT).await?;
    let output = String::from_utf8_lossy(&raw);
    let mut filter = HunkFilter::default();
    let mut compact = String::new();
    for line in output
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
    {
        if !filter.keep(line) {
            continue;
        }
        if compact.len() + line.len() > limit {
            return Ok(json!({"output":compact,"bytes":compact.len(),"truncated":true}));
        }
        compact.push_str(line);
    }
    Ok(json!({"output":compact,"bytes":compact.len(),"truncated":truncated}))
}

#[derive(Default)]
struct HunkFilter {
    inside: bool,
}

impl HunkFilter {
    fn keep(&mut self, line: &str) -> bool {
        if line.starts_with("diff --git ") {
            self.inside = false;
            return true;
        }
        if line.starts_with("@@ ") {
            self.inside = true;
            return true;
        }
        line.starts_with("Binary files ") || self.changed_line(line)
    }

    fn changed_line(&self, line: &str) -> bool {
        self.inside && line.starts_with(['+', '-', '\\'])
    }
}
