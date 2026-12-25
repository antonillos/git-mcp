<p align="center">
  <img src="logo.svg" width="128" height="128" alt="Git MCP branch mark">
</p>
<h1 align="center">git-mcp</h1>

**Inspect a checkout, review a diff and check staged changes from Codex or OpenCode.**

Git MCP runs locally over stdio on macOS and Linux. Inspection works offline.
Enable writes for selected directories to stage changes, sign commits and
push a verified commit to GitHub over SSH.

[Install](#install) · [Codex](#codex) · [OpenCode](#opencode) · [Tools](#tools) · [Write access](#optional-delivery-tools)

## Install

You need a recent Git on PATH and stable Rust with edition 2024 support.
Run the installer from this checkout, then restart
your clients. To launch the server directly, use the second command.

```sh
./install.sh
"$HOME/.local/libexec/git-mcp/git-mcp" --root /absolute/checkout --root /absolute/worktree
```

The installer builds a locked release, installs the binary under
`~/.local/libexec/git-mcp`, links it in `~/.local/bin` when available,
and installs one shared skill for Codex and OpenCode under
`~/.agents/skills/git-mcp`. The installed binary registers both clients, preserving existing roots.
Use `--no-build` to reuse a release binary or
`--force` to back up and replace a modified skill. See `./install.sh --help`
for directory overrides.

When both OpenCode files exist, the installer updates the file containing
`git-mcp`. New registrations use `opencode.json` when both files exist.
If both declare `git-mcp`, keep a single registration before retrying.

By default the installer trusts this checkout. Repeat `--root /absolute/path`
to select specific directories instead. Restart both clients after installation.
The read-only `repo_root_plan` tool accepts an absolute directory and returns
installer arguments for review. Obtain explicit approval, then run those
arguments from this trusted checkout. The installer resolves symlinks before
persisting roots. An authorized parent includes all nested repositories.

## Client configuration

For manual registration, use one server entry with the absolute binary path.
Replace the example paths with existing directories.

### Codex

Add this entry to `~/.codex/config.toml`.

```toml
[mcp_servers.git-mcp]
command = "/absolute/home/.local/libexec/git-mcp/git-mcp"
args = ["--allow-write=/absolute/home/Projects/worktrees","--allow-write=/absolute/home/.codex/worktrees/git-mcp","--root","/absolute/home/Projects","--root","/absolute/home/.codex/worktrees"]
```

### OpenCode

Merge this fragment into `~/.config/opencode/opencode.jsonc` or the active
OpenCode configuration. The example uses the OpenCode V2 `mcp.servers`
layout. In V1, put the `git-mcp` entry directly under `mcp`.

```json
{
  "mcp": {
    "servers": {
      "git-mcp": {
        "type": "local",
        "command": [
          "/absolute/home/.local/libexec/git-mcp/git-mcp",
          "--allow-write=/absolute/home/Projects/worktrees",
          "--allow-write=/absolute/home/.codex/worktrees/git-mcp",
          "--root",
          "/absolute/home/Projects",
          "--root",
          "/absolute/home/.codex/worktrees"
        ]
      }
    }
  }
}
```

Both examples grant read access under two roots and write access under two
subdirectories. New worktrees within those subdirectories inherit write
access. Restart the client after editing its configuration.

## Tools

| Read-only tool | Purpose |
| --- | --- |
| `repo_inspect` | Check the branch, HEAD, status and optional diff stats. |
| `repo_diff` | Compare tracked files and request a patch or summary. |
| `git_diff_check` | Find whitespace errors and leftover conflict markers. |
| `git_pre_push_check` | Check outgoing signatures and fingerprint the committed tree with SHA-256. |
| `repo_root_plan` | Preview how to register another directory. |
| `repo_remote_list` | List configured remotes with credential-free URLs and the current upstream. |
| `repo_fetch` | Fetch from a remote or an HTTPS/SSH URL into remote-tracking refs only. |
| `repo_merge_preview` | Preview merging a commit into HEAD and report conflicts by path and hunk count. |
### Inspect a checkout

Pass the absolute checkout or worktree root as `directory` for Git operations.
A configured parent grants access to all trusted checkouts beneath it.
A linked worktree may share Git metadata outside that directory.

```json
{"directory":"/absolute/checkout","summary":true,"base":"main"}
```

`repo_inspect` returns the canonical directory, branch (null when detached),
HEAD (null before the first commit), optional resolved base and status counts.
A tracked path can be staged and unstaged but counts once in changed.
Conflicts and individual untracked files count separately. Summary adds
staged and unstaged shortstats. Base resolution does not change those views.

### Compare changes

```json
{"directory":"/absolute/checkout","mode":"base","base":"main","paths":["src"],"format":"patch","max_bytes":8192}
```

`repo_diff` defaults to unstaged (index to working tree) and stat.
Staged compares HEAD to index. Base compares a specific commit to the
working tree, including staged changes. Only base mode accepts and requires
a base. Use a simple ASCII ref or commit ID. Up to 64 literal relative paths
are allowed. Untracked files are excluded from diffs. Renames appear as
deletion and addition. Submodules are ignored throughout.

Output includes text, raw byte count and `truncated`. The default cap is
16 KiB, configurable from 1 to 65536 bytes before UTF-8 conversion. Stat
output is capped and may be truncated; invalid UTF-8 bytes are replaced. Narrow
paths if it is incomplete. Patch output requires UTF-8. For a truncated patch,
pass `next_offset` as `offset_bytes` to retrieve the next page while the diff
remains unchanged. Pages end on UTF-8 character boundaries; a cap too small
for the next character is rejected. Non-UTF-8 patches are rejected; narrow
paths or use stat. Metadata must be UTF-8 and fit 4 MiB. Each Git process has
a 15 second timeout. Multiple commands do not form an atomic snapshot.

### Check a diff

Use `git_diff_check` for whitespace errors and leftover conflict markers.
Pass `directory`, optional literal `paths`, and `mode` set to `unstaged`
(default) or `staged`. The same `max_bytes` cap applies to raw Git output,
including source lines that are discarded. The result contains `clean`,
`truncated` and `diagnostics` with Git-formatted `path`, one-based `line`
and `message`. Narrow paths if truncated, even if diagnostics is empty.

### Check before pushing

Add `--pre-push-signer /absolute/path/signing-key.pub` to the server's
arguments once per trusted SSH Ed25519 public key. Configure trusted keys
in the server registration. The checkout and tool caller cannot add signers.

```json
{"directory":"/absolute/worktree"}
```

`git_pre_push_check` checks the current branch against the local
`refs/remotes/origin/<branch>`. For a new branch without a tracking ref,
supply a full `base_commit` from the intended destination history. Use a
fresh destination snapshot. The response identifies the checked HEAD,
base and source of the base. This check is offline and read-only.

Every commit reachable from HEAD and excluded by neither the base nor its
ancestors gets a signature result. `ok` requires all outgoing signatures
to match trusted keys and verify. Unsigned commits, untrusted keys,
invalid signatures and unsupported formats fail the check. OpenPGP and
X.509 are unsupported. An empty outgoing set passes the signature check.

The tool calculates `tree_sha256` from committed data in Rust. Format
`git-mcp-tree-sha256-v1` hashes each tree in Git entry order, starting with
the ASCII format name and a NUL byte. Each entry contributes its mode as
a big-endian u16, its raw name prefixed by a big-endian u64 length, and a
32-byte digest. The digest covers blob bytes, a nested tree, or the raw
Git object ID for a submodule. The index and working files are outside
the fingerprint. The check rejects shallow history and enforces limits
of 512 outgoing commits, 100,000 tree entries, 512 MiB of blob data and
128 tree levels.

Use the returned HEAD when calling `git_push` and inspect the worktree
separately with `repo_inspect` if you require a clean checkout.

### Sync a fork with upstream

The three fetch-and-merge tools are read-only and never require write
access. `repo_remote_list` lists configured remotes with fetch and push
URLs stripped of embedded credentials, the current branch and its
upstream tracking ref. `repo_fetch` updates remote-tracking refs and
`FETCH_HEAD` only; the worktree and index stay untouched. It accepts a
remote name from `repo_remote_list` or an HTTPS or SSH URL argument,
refuses `file://` and other local schemes, and rejects refspecs whose
destination lies outside `refs/remotes/`. Refspecs are optional: a bare
`remote` or `url` fetch uses the configured refspec, and an explicit
`refspec` must be `src:dst` with `dst` below `refs/remotes/`.
`repo_merge_preview` runs `git merge-tree --write-tree` of HEAD against
a commit without touching the worktree or index and reports a clean
flag, the merged tree ID and, on conflict, the conflicted paths with
per-conflict hunk counts. Patch content is never emitted.

Resolving conflicts stays agent-side by design: read the conflicted
paths, edit the working files, and stage real content with `git_stage`.
A typical fork-sync sequence:

`repo_inspect` (clean tree required) → `repo_remote_list` →
`repo_fetch` upstream → `repo_merge_preview` `<upstream/main>` →
[agent resolves conflicts if any] → `git_stage` → `git_commit`
(signed) → `git_pre_push_check` → `git_push`. Re-run
`repo_merge_preview` after fetching to confirm the merge is clean
before staging.

### Results and errors

The `detached` flag is true only for detached HEAD. A new branch without
commits has a null HEAD and `detached: false`. In `repo_diff`, base mode
requires a non-empty reference. Other modes accept omission or null.
Invalid combinations return an MCP tool error with an `invalid_params`
message and a correction. Client cancellation can end a request before a
tool result arrives.

All tool results expose JSON in `structuredContent`. Tool failures set
`isError: true` and provide `error.code` and `error.message`. Invalid RPC
requests may instead produce a JSON-RPC error before tool dispatch.

## Syncing a fork

Read-only tools let an agent preview and plan an upstream sync; the checkout
stays untouched until the usual delivery tools run.

Use `repo_remote_list` to list configured remotes with credential-free fetch
and push URLs, the current branch and its configured upstream tracking ref:
`{"directory":"/absolute/checkout"}`.

Use `repo_fetch` to update remote-tracking refs without touching the worktree
or index. Pass a remote name from `repo_remote_list` or an HTTPS or SSH
repository URL as `url`; pass an optional `refspec` of the form
`src:refs/remotes/<name>/<branch>`. Destinations outside `refs/remotes`
are refused. A plain fetch applies the remote's configured refspecs. The
response reports new or updated tracking refs and the FETCH_HEAD commit.
Fetching writes only refs under `refs/remotes` and `.git/FETCH_HEAD`; the
tool needs no write scope.

Use `repo_merge_preview` to test a merge of a commit into HEAD offline:
`{"directory":"/absolute/checkout","commit":"upstream/main"}`. It runs
`git merge-tree --write-tree` and returns `clean`, the merged `tree` ID
and, on conflict, conflicted paths with completed hunk counts. Patch content
is never emitted. Neither the worktree nor the index changes.

The documented fork-sync sequence keeps conflict resolution agent-side by
design: repo_inspect (clean tree required) -> repo_remote_list ->
repo_fetch upstream -> repo_merge_preview upstream/main -> resolve any
conflicts yourself -> git_stage -> git_commit (signed) -> git_pre_push_check
-> git_push.

## Optional delivery tools

For temporary worktrees, create a shared directory once and grant access
to its subtree. For example, with an existing `$HOME/Projects/worktrees`:

```sh
./install.sh --root "$HOME/Projects" --root "$HOME/OtherProjects" \
  --allow-write "$HOME/Projects/worktrees" \
  --allow-write "$HOME/OtherProjects/worktrees"
```

The same options work with the standalone binary. After reloading both
clients once, any checkout under `worktrees`, including worktrees created
later, can use delivery tools. Removing a worktree requires no configuration
cleanup. Sibling directories remain read-only. Only grant this scope if you
trust every current and future repository in it.

The write directory must exist and resolve to or below a configured
read root. Parent and unrelated paths are rejected. Symlinks are
resolved before checking containment. Each call still takes the absolute
checkout top level as `directory`. A linked worktree shares Git metadata
with its main repository.

Without a directory, `--allow-write` retains the original exact-root mode.
For example, `git-mcp --root /absolute/checkout --allow-write` permits that
checkout alone. Repeat all existing roots when enabling exact-root mode.
Repeat both options to configure multiple read roots and write directories.
Installing with write directories replaces the previous write scopes.
Reinstalling without the option preserves it. To disable delivery, remove
the option and its value from both clients and restart them. The flag
enables operations for any connected client. It does not collect approvals.

All six tools require `directory`. Calls are serialized within one server.
Avoid concurrent edits from other processes. Inspect the staged diff and
obtain authorization before committing or publishing.

| Tool | Additional fields | Effect |
| --- | --- | --- |
| `git_stage` | `paths` | Stage 1–64 literal relative paths including deletions. Directories include descendants. |
| `git_unstage` | `paths` | Reset selected index entries to HEAD, keeping working files. |
| `git_commit` | `message` | Sign the entire index and verify the resulting commit. Limit 8192 bytes. |
| `git_verify_commit` | `commit` | Verify a full commit ID using Git's configured trust policy. |
| `git_remote_info` | `repository` | Check the effective origin push URL and return the authenticated SSH login. |
| `git_push` | `repository`, `login`, `branch`, `commit` | Verify the signed HEAD and expected identity, then push its SHA to the same branch without force. |

Use `owner/repo` for `repository`. Only one effective origin destination
matching `git@github.com:owner/repo.git` is supported. SSH uses batch mode,
strict host key checking and the user's SSH configuration. HTTPS, host
aliases in the URL and custom Git SSH commands are unsupported. Configure
signing and verification first, including an allowed signers file for SSH
signatures. Delivery honors Git hooks and user configuration. Trust both
before enabling it. A failed verification can leave a local commit.
After a timeout (60 seconds per delivery command, 15 for remote checks)
or cancellation, inspect local and remote state before retrying.

## Trust boundary

Register only trusted repositories, including their Git configuration,
metadata, attributes and filters. Root checks restrict checkout selection.
They do not sandbox Git. Local clean filters can execute programs and
patches may contain secrets. Review output before sharing. The inspection runner
disables optional locks, external diffs, textconv, fsmonitor, hooks, lazy
fetches and global/system configuration. Results can differ from an
interactive shell. There is no generic command tool.

## Quality

See [project policy](AGENTS.md), [CI](.github/workflows/verify.yml) and
[agent instructions](skills/git-mcp/SKILL.md). The integration suite creates
temporary Git repositories and exercises the server over stdio.
