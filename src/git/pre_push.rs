use super::{Result, ToolError, checkout_path};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ssh_key::{Algorithm, PublicKey, SshSig, encoding::Encode};
use std::path::{Path, PathBuf};

const MAX_COMMITS: usize = 512;
const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: usize = 512 * 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    directory: PathBuf,
    /// Full destination tip for a new branch or a different remote target.
    base_commit: Option<String>,
    /// Existing remote branch to check when it differs from the local branch.
    target_branch: Option<String>,
}

fn unreadable() -> ToolError {
    ToolError::GitError("Unable to read complete local Git data".into())
}

pub fn check(roots: &[PathBuf], keys: &[PublicKey], input: Request) -> Result<Value> {
    let repo = open_checkout(roots, &input.directory)?;
    let (branch, head) = current_commit(&repo)?;
    let target = input.target_branch.as_deref().unwrap_or(&branch);
    let (base, source) = destination_base(&repo, &branch, target, input.base_commit.as_deref())?;
    repo.find_commit(base).map_err(|_| unreadable())?;
    let commits = outgoing(&repo, head.id, base, keys)?;
    let tree_sha256 = fingerprint(&head)?;
    let ok = commits
        .iter()
        .all(|commit| commit["signature"] == "valid_trusted");

    let mut result = json!({
        "ok": ok,
        "head": head.id.to_string(),
        "branch": branch,
        "remote": "origin",
        "base_commit": base.to_string(),
        "base_source": source,
        "tree_sha256": tree_sha256,
        "tree_hash_format": "git-mcp-tree-sha256-v1",
        "commits": commits,
    });
    if target != branch {
        result["target_branch"] = json!(target);
    }
    Ok(result)
}

pub(super) fn branch_ref(branch: &str) -> Result<String> {
    let invalid = || ToolError::InvalidParams("Expected a valid branch name");
    if branch.starts_with('-') || branch == "HEAD" {
        return Err(invalid());
    }
    let reference = format!("refs/heads/{branch}");
    gix::refs::FullName::try_from(gix::bstr::BString::from(reference.as_str()))
        .map_err(|_| invalid())?;
    Ok(reference)
}

fn destination_base(
    repo: &gix::Repository,
    branch: &str,
    target: &str,
    explicit: Option<&str>,
) -> Result<(gix::ObjectId, &'static str)> {
    if target == branch {
        return base_commit(repo, branch, explicit);
    }
    branch_ref(target)?;
    let id = explicit.ok_or(ToolError::InvalidParams(
        "Supply the full remote tip as base_commit when target_branch differs from the local branch",
    ))?;
    Ok((parse_base(id)?, "explicit_target_tip"))
}

fn open_checkout(roots: &[PathBuf], directory: &Path) -> Result<gix::Repository> {
    let path = checkout_path(roots, directory)?;
    let options = gix::open::Options::isolated().config_overrides(["core.useReplaceRefs=false"]);
    let repo = gix::open_opts(&path, options).map_err(|_| unreadable())?;
    if repo
        .workdir()
        .and_then(|dir| dir.canonicalize().ok())
        .as_ref()
        != Some(&path)
    {
        return Err(ToolError::InvalidCheckout("Expected checkout root"));
    }
    if repo.is_shallow().map_err(|_| unreadable())? {
        return Err(ToolError::InvalidCheckout("Shallow history is incomplete"));
    }
    Ok(repo)
}

fn current_commit(repo: &gix::Repository) -> Result<(String, gix::Commit<'_>)> {
    let snapshot = repo.head().map_err(|_| unreadable())?;
    let branch = snapshot
        .referent_name()
        .ok_or(ToolError::InvalidCheckout("Expected an attached HEAD"))?;
    let branch = std::str::from_utf8(branch.as_bstr()).map_err(|_| unreadable())?;
    let branch = branch.strip_prefix("refs/heads/").ok_or_else(unreadable)?;
    let id = snapshot
        .id()
        .ok_or(ToolError::InvalidCheckout("Expected a commit at HEAD"))?;
    Ok((
        branch.to_owned(),
        repo.find_commit(id).map_err(|_| unreadable())?,
    ))
}

fn base_commit(
    repo: &gix::Repository,
    branch: &str,
    explicit: Option<&str>,
) -> Result<(gix::ObjectId, &'static str)> {
    let expected = explicit.map(parse_base).transpose()?;
    let tracking_ref = format!("refs/remotes/origin/{branch}");
    if let Some(reference) = repo
        .try_find_reference(tracking_ref.as_str())
        .map_err(|_| unreadable())?
    {
        let id = reference.try_id().ok_or_else(unreadable)?.detach();
        if expected.unwrap_or(id) != id {
            return Err(ToolError::InvalidParams(
                "Base commit does not match the tracking ref",
            ));
        }
        return Ok((id, "local_tracking_ref"));
    }
    let id = expected.ok_or(ToolError::InvalidParams(
        "Tracking ref unavailable; supply a full base commit for the new branch",
    ))?;
    Ok((id, "explicit_commit"))
}

fn parse_base(value: &str) -> Result<gix::ObjectId> {
    gix::ObjectId::from_hex(value.as_bytes())
        .map_err(|_| ToolError::InvalidParams("Expected a full base commit ID"))
}

fn outgoing(
    repo: &gix::Repository,
    head: gix::ObjectId,
    base: gix::ObjectId,
    keys: &[PublicKey],
) -> Result<Vec<Value>> {
    let walk = repo
        .rev_walk([head])
        .with_hidden([base])
        .all()
        .map_err(|_| unreadable())?;
    let mut commits = Vec::new();
    for info in walk {
        if commits.len() == MAX_COMMITS {
            return Err(ToolError::InvalidParams("Outgoing commit limit exceeded"));
        }
        let id = info.map_err(|_| unreadable())?.id;
        let commit = repo.find_commit(id).map_err(|_| unreadable())?;
        commits.push(json!({"commit": id.to_string(), "signature": signature(&commit, keys)?}));
    }
    Ok(commits)
}

fn signature(commit: &gix::Commit<'_>, keys: &[PublicKey]) -> Result<&'static str> {
    let Some((armor, payload)) = commit.signature().map_err(|_| unreadable())? else {
        return Ok("unsigned");
    };
    if !armor.starts_with(b"-----BEGIN SSH SIGNATURE-----") {
        return Ok("unsupported");
    }
    let Ok(sig) = SshSig::from_pem(&*armor) else {
        return Ok("invalid");
    };
    if !keys.iter().any(|key| key.key_data() == sig.public_key()) {
        return Ok("untrusted");
    }
    let data = payload.to_bstring();
    Ok(if verify_signature(&sig, &data).is_some() {
        "valid_trusted"
    } else {
        "invalid"
    })
}

fn verify_signature(sig: &SshSig, data: &[u8]) -> Option<()> {
    if sig.namespace() != "git" || sig.algorithm() != Algorithm::Ed25519 {
        return None;
    }
    if sig.hash_alg() != ssh_key::HashAlg::Sha512 {
        return None;
    }
    let public_key = sig.public_key().ed25519()?;
    let public_key = ed25519_compact::PublicKey::from_slice(public_key.as_ref()).ok()?;
    let signature = ed25519_compact::Signature::from_slice(sig.signature_bytes()).ok()?;
    public_key
        .verify(signed_data(sig, data).ok()?, &signature)
        .ok()
}

fn signed_data(sig: &SshSig, data: &[u8]) -> ssh_key::encoding::Result<Vec<u8>> {
    // OpenSSH signs the namespace, reserved bytes and digest using SSH wire encoding.
    let mut message = b"SSHSIG".to_vec();
    sig.namespace().encode(&mut message)?;
    sig.reserved().encode(&mut message)?;
    sig.hash_alg().encode(&mut message)?;
    sig.hash_alg().digest(data).encode(&mut message)?;
    Ok(message)
}

fn fingerprint(commit: &gix::Commit<'_>) -> Result<String> {
    let mut budget = TreeBudget {
        entries: MAX_ENTRIES,
        bytes: MAX_BYTES,
    };
    let digest = tree_hash(commit.tree().map_err(|_| unreadable())?, 0, &mut budget)?;
    Ok(gix::ObjectId::Sha256(digest.into()).to_string())
}

struct TreeBudget {
    entries: usize,
    bytes: usize,
}

type TreeDigest = sha2::digest::Output<Sha256>;

fn tree_limit() -> ToolError {
    ToolError::InvalidParams("Tree hashing limit exceeded")
}

fn tree_hash(tree: gix::Tree<'_>, depth: usize, budget: &mut TreeBudget) -> Result<TreeDigest> {
    if depth == 128 {
        return Err(tree_limit());
    }
    let mut hash = Sha256::new();
    hash.update(b"git-mcp-tree-sha256-v1\0");
    for entry in tree.iter() {
        budget.entries = budget.entries.checked_sub(1).ok_or_else(tree_limit)?;
        let entry = entry.map_err(|_| unreadable())?;
        let name = entry.filename();
        hash.update(entry.mode().value().to_be_bytes());
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name);
        hash.update(entry_hash(entry, depth, budget)?);
    }
    Ok(hash.finalize())
}

fn entry_hash(
    entry: gix::object::tree::EntryRef<'_, '_>,
    depth: usize,
    budget: &mut TreeBudget,
) -> Result<TreeDigest> {
    let id = entry.id();
    let mode = entry.mode();
    if mode.is_commit() {
        return Ok(Sha256::digest(id.as_bytes()));
    }
    let object = id.object().map_err(|_| unreadable())?;
    if mode.is_tree() {
        let tree = object.try_into_tree().map_err(|_| unreadable())?;
        return tree_hash(tree, depth + 1, budget);
    }
    let blob = object.try_into_blob().map_err(|_| unreadable())?;
    budget.bytes = budget
        .bytes
        .checked_sub(blob.data.len())
        .ok_or_else(tree_limit)?;
    Ok(Sha256::digest(&blob.data))
}

#[cfg(test)]
mod tests {
    use super::{signed_data, verify_signature};
    use ssh_key::{Algorithm, HashAlg, SshSig};

    fn signature(hash: HashAlg, namespace: &str, data: &[u8]) -> SshSig {
        let key = ed25519_compact::KeyPair::from_seed(ed25519_compact::Seed::new([7; 32]));
        let public = ssh_key::public::Ed25519PublicKey(*key.pk);
        let make = |bytes: Vec<u8>| {
            SshSig::new(
                public.into(),
                namespace,
                hash,
                ssh_key::Signature::new(Algorithm::Ed25519, bytes).unwrap(),
            )
            .unwrap()
        };
        let placeholder = make(vec![0; 64]);
        let message = signed_data(&placeholder, data).unwrap();
        make(key.sk.sign(message, None).as_ref().to_vec())
    }

    #[test]
    fn rejects_sha256_signature() {
        let data = b"payload";
        assert!(verify_signature(&signature(HashAlg::Sha256, "git", data), data).is_none());
    }

    #[test]
    fn rejects_wrong_namespace() {
        let data = b"payload";
        assert!(verify_signature(&signature(HashAlg::Sha512, "other", data), data).is_none());
    }

    #[test]
    fn accepts_sha512_signature() {
        let data = b"payload";
        assert!(verify_signature(&signature(HashAlg::Sha512, "git", data), data).is_some());
    }
}
