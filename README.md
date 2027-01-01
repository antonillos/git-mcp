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
| `repo_diff` | Compare tracked files with stat, patch, manifest or triage hunks. |
| `repo_snapshot`, `repo_validate_snapshot` | Capture and validate checkout state. |
| `git_prepare_delivery` | Validate supplied snapshots and report a complete local delivery manifest. |
| `runtime_identity` | Report the binary version, build revision, bundled skill fingerprint and capabilities version. |
| `repo_untracked` | Page through untracked, non-ignored paths. |
| `repo_log`, `repo_show`, `repo_blame`, `repo_worktrees` | Inspect bounded history and worktree inventory. |
| `git_diff_check` | Find whitespace errors and leftover conflict markers. |
| `git_pre_push_check` | Check outgoing signatures and fingerprint the committed tree with SHA-256. |
| `repo_root_plan` | Preview how to register another directory. |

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
staged and unstaged shortstats. Base resolution does not change those views. Set `compact: true` to omit the directory, null base and empty requested shortstats while retaining branch, HEAD, status counts and populated fields.

### Compare changes

```json
{"directory":"/absolute/checkout","mode":"base","base":"main","paths":["src"],"format":"patch","max_bytes":8192}
```

`repo_diff` defaults to unstaged (index to working tree) and stat.
Staged compares HEAD to index. Base compares a specific commit to the
working tree, including staged changes. Only base mode accepts and requires
a base. Use a simple ASCII ref or commit ID. Up to 64 literal relative paths
are allowed. Untracked files are excluded from diffs, even when the diff is empty. Identify them with the snapshot inventory and review their contents with an authorized file reader without staging; check inventory truncation. Renames appear as
deletion and addition. Submodules are ignored throughout.

Output includes text, raw byte count and `truncated`. The default cap is
16 KiB, configurable from 1 to 65536 bytes before UTF-8 conversion. Stat
output is capped and may be truncated; invalid UTF-8 bytes are replaced. Narrow
paths if it is incomplete. Patch output requires UTF-8. Pages end on UTF-8 character boundaries; a cap too small
for the next character is rejected. Non-UTF-8 patches are rejected; narrow
paths or use stat. Metadata must be UTF-8 and fit 4 MiB. Each Git process has
a 15 second timeout. Multiple commands do not form an atomic snapshot.

### Snapshots, manifests and history

`repo_snapshot` captures checkout state; `token_only: true` omits status inventory. Optionally select `scope: "all"` (the default) or `scope: "staged"`, and `paths` containing 1–64 normalized literal relative file or directory paths. Directory paths include descendants. Omit `paths` for the whole checkout. Pass the same scope and paths to `repo_validate_snapshot` after review and before staging. Tokens can be validated across server processes. Advisory `changed_paths` depend on the same-process cache and may be absent or truncated. `since_snapshot` filters the current diff to paths changed since the earlier cached snapshot and intersects any requested path scope. It does not generate reverse deltas or review unchanged paths.

`repo_diff` manifest returns `columns` and `entries` rows `[path,status,old_mode,new_mode,old_oid,new_oid]`; missing OIDs are null. Worktree OIDs hash raw bytes and may differ from staged Git blobs after filters. `hunks` retains changed lines and headers for triage only; review the complete patch and relevant files. For cached pagination set `format: "patch"` or `"manifest"` and `paginate: true`, then pass `next_cursor` as `cursor` with only `directory` and optional `max_bytes`. Manifest pages contain complete rows. Increase `max_bytes` if a row does not fit. The cursor cache accepts up to 4 MiB per diff. Narrow `paths` if the diff exceeds that limit. Cursors expire and reject changed source, replacement refs or scope. For patches on older servers, use `next_offset` as `offset_bytes` while the diff remains unchanged.

`repo_untracked` lists non-ignored UTF-8 paths, including files inside untracked directories. It returns up to 64 paths per page and honors `max_bytes` from 1 to 65536. Continue with the same `directory`, `next_cursor` as `cursor`, and optional `max_bytes`. The inventory is limited to 4 MiB of Git path data. Cursors are tied to the checkout and path inventory. After an addition, removal, or ignore change alters the inventory, start a new list. Use an authorized file reader and snapshot validation to review contents.

`repo_log` returns up to 100 commits. `repo_show` reads a bounded commit patch or UTF-8 file; file content is limited to 4 MiB. `repo_show` and `repo_blame` support ranges of at most 1000 lines. `repo_worktrees` lists worktrees. Check truncation; paginate commit patches with `next_offset` as `offset_bytes`.

A snapshot is evidence, not authorization. Scoped tokens are for review only: never use them for `since_snapshot` or `git_commit` `expected_snapshot`. Any staged, unstaged or untracked change invalidates affected review evidence. Validate a fresh full snapshot before staging; stage only approved scope, compare the complete staged manifest to reviewed evidence, accounting for filters, and capture a new `repo_snapshot` with `scope: "all"` and no `paths` for `git_commit` `expected_snapshot`. Older servers require equivalent complete review and state checks.

### Operational limits and benchmarking

Use a manifest to inventory changed tracked paths and compare their modes and
object IDs; it does not replace patch review. Use a snapshot to validate the
checkout state across a review. Capture and validation hash tracked and
untracked working files across the checkout, so revalidation can increase
latency. Neither operation provides an atomic snapshot against concurrent
edits; avoid concurrent changes and repeat affected review if state changes.

Snapshots require Unix file access and UTF-8 paths, with up to 4 MiB per
metadata read and 512 MiB of regular-file content in total. Status inventory
is limited to 64 paths and 12 KiB. The same-process snapshot cache holds eight
entries; `since_snapshot` requires the earlier cached state only when the token
differs from the current state. If that manifest is unavailable, omit `since_snapshot` and review the current diff, then capture a new full snapshot as a baseline for future changes; it cannot recover earlier changes. It accepts at most 64 changed paths after
intersection with the requested path scope. Manifest worktree blob hashing is limited to 16 MiB per file;
raw manifest input is limited to 4 MiB. Check `truncated` and narrow the scope
when necessary. Cached patches are limited to 4 MiB, eight entries, and two
concurrent generations; cursors expire after 120 seconds or cache eviction.
Each continuation revalidates the full checkout source, Git configuration and comparison target, even for a scoped patch, which can add latency. The same-process immutable HEAD tree cache holds eight entries and is bypassed when replacement refs exist. Mutable working files are read and hashed again; file metadata alone is not used as a content cache.

To reproduce a review-session comparison, provide representative Rust and Java
seed files, two server binaries and a `session_payload` tokenizer executable
using `o200k_base`:

```sh
python3 tools/benchmark_git.py --fixtures /tmp/git-fixtures --prepare \
  --rust-seed /path/seed.rs --java-seed /path/Seed.java
python3 tools/benchmark_git.py --fixtures /tmp/git-fixtures \
  --baseline /path/baseline --candidate /path/candidate \
  --tokenizer /path/session_payload --trial 1 --order baseline,candidate
```

The fixture directory must not already contain `rust` or `java`. The script
copies fixtures into temporary checkouts, verifies identical review patches,
and reports calls, elapsed time, bytes and tokens. It checks cursor pagination,
manifest and hunks separately from the timed review. Repeat trials with both
orders and interpret results for the chosen fixtures and environment. Add `--performance` to compare full, staged and path-scoped snapshot capture and validation and paginated patches over two rounds. It checks equal-size mutations with restored timestamps; the fixtures must be local checkouts without symlinks. `--fixture rust` or `--fixture java` selects fixtures (repeat for both), and `--temp-parent` selects the temporary directory parent.

### Check a diff

Use `git_diff_check` for whitespace errors and leftover conflict markers.
Pass `directory`, optional literal `paths`, and `mode` set to `unstaged`
(default) or `staged`. The same `max_bytes` cap applies to raw Git output,
including source lines that are discarded. The result contains `clean`,
`truncated` and `diagnostics` with Git-formatted `path`, one-based `line`
and `message`. Narrow paths if truncated, even if diagnostics is empty.

### Prepare delivery

`git_prepare_delivery` takes `directory`, a full `expected_snapshot`, a
single-line `subject` of up to 69 characters and the expected `repository`
as `owner/repo`. Pass up to eight `review_snapshots` as objects containing a
`snapshot` token and its original optional `scope` and `paths`. The tool
validates each provided token and revalidates the full token after preparing
the manifest. Validation confirms checkout state and scope. Review completion
and authorization still require the caller's independent evidence.

The reply contains staged, unstaged and non-ignored untracked rows with
`[path,status,old_mode,new_mode,old_oid,new_oid]` columns. Untracked rows
include the raw Git blob OID and mode. Raw worktree OIDs can differ from
filtered index blobs. Use optional `paths` and `exclude_paths` for literal file
or directory scopes. The reply lists selected paths and exclusions, and
diagnoses excluded staged entries and conflicts. The whole manifest remains
visible. Oversized plans fail as a whole. Snapshot limits also apply.

The checkout fields identify HEAD and the proposed commit parents, including
recorded `MERGE_HEAD` parents. Snapshots bind recorded merge parents to review
state. Optional `target_branch` supplies the exact destination branch. The
reply diagnoses detached HEAD and reports the intended destination with
`verified: false`. Use the live remote checks before an authorized push. The
tool is read-only and always reports `authorized: false`.

`runtime_identity` returns the `runtimeIdentity` object with
`version`, `revision`, `skillsFingerprint` and `capabilitiesVersion`.
`revision` identifies build-time HEAD when available. `skillsFingerprint`
is lowercase SHA-256 hex of the exact bundled skill bytes.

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

To deliver to an existing branch with a different name, query
`git_ls_remote` with its exact `refs/heads/<target>` reference and use the
returned full OID as `base_commit` with `target_branch`. The check uses
that tip as the base and returns `base_source: "explicit_target_tip"`
and `target_branch`. The tip must already be available locally. For detached
HEAD also pass the exact reviewed `commit`. Detached preflight requires
the explicit local base to be an ancestor of that commit and checks HEAD's
signature even when the outgoing set is empty.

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
| `git_commit` | `message`, optional `expected_snapshot` | Check the snapshot when supplied, sign the entire index and verify the resulting commit. Limit 8192 bytes. |
| `git_verify_commit` | `commit` | Verify a full commit ID using Git's configured trust policy. |
| `git_remote_info` | `repository` | Check the effective origin push URL and return the authenticated SSH login. |
| `git_ls_remote` | `repository`, `login`, `reference` | Query one exact branch or tag at the verified origin push URL. |
| `git_worktree_add` | `path`, `commit`, optional `new_branch` | Create a detached worktree or a new branch at a full local commit ID. |
| `git_push` | `repository`, `login`, `commit`, `branch` for attached HEAD or `target_branch` and `expected_remote_oid` for detached HEAD | Verify the signed HEAD and expected identity, then push its full OID to one branch. |

Both new tools require `--allow-write`. For example, call `git_ls_remote`
with `directory`, `repository`, `login` and `"reference": "refs/heads/main"`.
Compare `oid` to the expected SHA. An absent branch or tag returns null.
Annotated tags return the tag object ID. The query never fetches objects.

To review a commit already present locally, call `git_worktree_add` with
`directory`, `"path": "/trusted/reviews/pr-42"` and the full SHA as `commit`.
The source must be writable and the destination must be a new canonical
absolute path with an existing parent under an explicit write subtree
such as `--allow-write /trusted/reviews`. Bare `--allow-write` alone cannot
authorize a new path. Omit `new_branch` for detached HEAD or supply a fresh
branch name. Existing paths and branches are never overwritten.

Use `owner/repo` for `repository`. Only one effective origin destination
matching `git@github.com:owner/repo.git` is supported. SSH uses batch mode,
strict host key checking and the user's SSH configuration. SSH aliases must
resolve to GitHub. HTTPS and custom Git SSH commands are unsupported. Configure
signing and verification first, including an allowed signers file for SSH
signatures. Delivery honors Git hooks and user configuration. Trust both
before enabling it. A failed verification can leave a local commit.
For attached HEAD, pass the checked-out local branch as `branch`. The
destination defaults to that branch. Use `target_branch` for an authorized
different remote branch. For detached HEAD omit `branch`, and pass
`target_branch` and the checked `base_commit` as `expected_remote_oid`.
Both targeted paths require the branch to exist and its live tip to be an
ancestor of the reviewed commit. After independently proving ancestry, the
tool uses a lease tied to the exact ref and observed tip. The compare-and-swap
rejects concurrent branch deletion or replacement and permits only the
proven fast-forward update. The tool queries the origin push URL directly.
Use `dry_run: true` to check the plan without invoking Git push. Compare
`preflight.branch` and `preflight.expected_remote_oid` with the destination
used for `git_pre_push_check`. If the tip changes, repeat the pre-push check
against the new tip.

Optionally set `verify_remote: true` on `git_push` to verify the exact destination ref after pushing. After a timeout (60 seconds per delivery command, 15 for remote checks), cancellation or uncertain result, inspect local and remote state before retrying; never retry a push blindly.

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
