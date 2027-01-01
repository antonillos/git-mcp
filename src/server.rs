use crate::git::{self, Diff, Inspect};
use crate::git::{delivery, history, pre_push, prepare, snapshot};
use clap::Parser;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::CallToolResult,
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version)]
pub(crate) struct Args {
    /// Trusted checkout or parent directory. Repeat for additional roots.
    #[arg(long, required = true)]
    root: Vec<PathBuf>,
    /// Allow exact roots only, or all checkouts at or below a configured root.
    #[arg(long, value_name = "DIRECTORY", num_args = 0..=1, default_missing_value = "__exact_roots__", action = clap::ArgAction::Append)]
    allow_write: Vec<PathBuf>,
    /// Trusted OpenSSH Ed25519 public key file for pre-push checks. Repeat as needed.
    #[arg(long)]
    pre_push_signer: Vec<PathBuf>,
}

#[derive(serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
struct RootRequest {
    directory: PathBuf,
}

#[derive(Clone)]
struct Server {
    roots: Vec<PathBuf>,
    writes: delivery::Scope,
    pre_push_signers: std::sync::Arc<Vec<ssh_key::PublicKey>>,
    router: ToolRouter<Self>,
    lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

// Keep argument errors inside the structured tool result, including unknown fields.
struct Checked<T>(Option<T>);

impl<T: rmcp::schemars::JsonSchema> rmcp::schemars::JsonSchema for Checked<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }

    fn json_schema(generator: &mut rmcp::schemars::SchemaGenerator) -> rmcp::schemars::Schema {
        T::json_schema(generator)
    }
}

impl<'de, T: serde::de::DeserializeOwned> serde::Deserialize<'de> for Checked<T> {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(decoder)?;
        Ok(Self(serde_json::from_value(value).ok()))
    }
}

fn failure(error: git::ToolError) -> CallToolResult {
    let mut result = CallToolResult::structured(serde_json::json!({"error": error}));
    result.is_error = Some(true);
    result
}

#[tool_router]
impl Server {
    #[tool(
        description = "Report the identity of this Git MCP runtime and its bundled skill.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn runtime_identity(&self) -> CallToolResult {
        use sha2::{Digest, Sha256};
        let skill = include_bytes!("../skills/git-mcp/SKILL.md");
        let digest = gix::ObjectId::Sha256(Sha256::digest(skill).into());
        CallToolResult::structured(serde_json::json!({"runtimeIdentity":{
            "version":env!("CARGO_PKG_VERSION"),
            "revision":option_env!("GIT_MCP_BUILD_REVISION"),
            "skillsFingerprint":digest.to_string(),
            "capabilitiesVersion":1,
        }}))
    }

    #[tool(
        description = "Prepare a bounded complete local delivery manifest and validate supplied snapshots. This is read-only and grants no authorization.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn git_prepare_delivery(
        &self,
        Parameters(Checked(input)): Parameters<Checked<prepare::Request>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "Invalid delivery preparation arguments",
            ));
        };
        let _guard = self.lock.lock().await;
        prepare::prepare(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Capture a deterministic fingerprint of HEAD, the index and working files. Scoped snapshots are review-only. For git_commit expected_snapshot capture a new scope all snapshot with no paths after staging and comparing the staged manifest. Tokens validate across processes; advisory manifests are process-local.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_snapshot(
        &self,
        Parameters(Checked(input)): Parameters<Checked<snapshot::Request>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        snapshot::snapshot(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Check a checkout against an earlier snapshot token.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_validate_snapshot(
        &self,
        Parameters(Checked(input)): Parameters<Checked<snapshot::Validate>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        snapshot::validate(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "List bounded commit history.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_log(
        &self,
        Parameters(Checked(input)): Parameters<Checked<history::Log>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        history::log(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Show a commit or its bounded tracked-file changes.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_show(
        &self,
        Parameters(Checked(input)): Parameters<Checked<history::Show>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        history::show(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Attribute bounded lines of a tracked file to commits.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_blame(
        &self,
        Parameters(Checked(input)): Parameters<Checked<history::Blame>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        history::blame(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "List worktrees covered by the configured roots.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_worktrees(
        &self,
        Parameters(Checked(input)): Parameters<Checked<history::Worktrees>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        history::worktrees(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Check outgoing signatures and fingerprint the committed tree. For a different target_branch supply its exact remote tip as base_commit. Detached HEAD additionally requires target_branch and exact commit.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn git_pre_push_check(
        &self,
        Parameters(Checked(input)): Parameters<Checked<pre_push::Request>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid pre-push arguments"));
        };
        let roots = self.roots.clone();
        let keys = self.pre_push_signers.clone();
        tokio::task::spawn_blocking(move || pre_push::check(&roots, &keys, input))
            .await
            .unwrap_or(Err(git::ToolError::InternalError("Pre-push check failed")))
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Plan a root addition for Codex and OpenCode. Requires user approval and local installation. Never grants access.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_root_plan(
        &self,
        Parameters(Checked(input)): Parameters<Checked<RootRequest>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        let path = input.directory;
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return failure(git::ToolError::InvalidParams(
                "Expected an absolute path without traversal",
            ));
        }
        CallToolResult::structured(serde_json::json!({
            "status":"approval_required",
            "clients":["codex","opencode"],
            "argv":["./install.sh","--root",path],
            "reload_required":true
        }))
    }

    #[tool(
        description = "Inspect an absolute checkout root, HEAD, optional base and status. Set summary for tracked diff stats.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_inspect(
        &self,
        Parameters(Checked(input)): Parameters<Checked<Inspect>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        git::inspect(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Compare tracked files only. Use repo_untracked to list untracked paths without staging. Defaults to unstaged stats. Only base mode accepts and requires base. Paths are literal and relative. Paginate patch or manifest; continue with only directory, cursor and optional max_bytes (1..65536).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_diff(
        &self,
        Parameters(Checked(input)): Parameters<Checked<Diff>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        git::diff(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "List untracked, non-ignored UTF-8 paths without staging. Use next_cursor with the same checkout to get the next page. Changes to path inventory invalidate cursors.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_untracked(
        &self,
        Parameters(Checked(input)): Parameters<Checked<git::untracked::Request>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        git::untracked::list(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Check tracked changes for whitespace errors and conflict markers. Defaults to unstaged.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn git_diff_check(
        &self,
        Parameters(Checked(input)): Parameters<Checked<git::Check>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams(
                "check required fields, types and allowed values",
            ));
        };
        git::check(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }
}

#[tool_router(router = delivery_router)]
impl Server {
    #[tool(
        description = "Read an exact branch or tag from the verified origin push destination.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn git_ls_remote(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::LsRemote>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::ls_remote(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Create a detached worktree at a full local commit ID or supply new_branch to create a branch.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn git_worktree_add(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::WorktreeAdd>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::worktree_add(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Stage literal relative paths including deletions.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn git_stage(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Stage>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::stage(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Remove paths from the index without modifying working files.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn git_unstage(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Paths>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::unstage(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Create a signed commit from the staged changes and verify it. For expected_snapshot, after staging and comparing the complete staged manifest to reviewed evidence, capture a new repo_snapshot with scope all and no paths. Scoped review snapshots cannot be used.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn git_commit(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Commit>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::commit(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Verify the signature of a full commit ID.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn git_verify_commit(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Revision>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::verify_commit(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Check the origin push destination and authenticated GitHub SSH login.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn git_remote_info(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Remote>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::remote_info(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }

    #[tool(
        description = "Push a verified signed HEAD to the expected GitHub origin. Detached HEAD requires exact commit and an explicit existing target_branch. A different target branch must permit a fast-forward update.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn git_push(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Push>>,
    ) -> CallToolResult {
        let Some(input) = input else {
            return failure(git::ToolError::InvalidParams("Invalid delivery arguments"));
        };
        let _guard = self.lock.lock().await;
        delivery::push(&self.writes, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
    }
}

#[tool_handler(router = self.router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        use base64::prelude::*;

        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        let icon = BASE64_STANDARD.encode(include_bytes!("../mcp-icon.svg"));
        info.server_info.name = env!("CARGO_PKG_NAME").into();
        info.server_info.version = env!("CARGO_PKG_VERSION").into();
        info.server_info.icons = Some(vec![
            rmcp::model::Icon::new(format!("data:image/svg+xml;base64,{icon}"))
                .with_mime_type("image/svg+xml")
                .with_sizes(vec!["any".into()]),
        ]);
        info
    }
}

fn load_signers(paths: &[PathBuf]) -> Result<Vec<ssh_key::PublicKey>, &'static str> {
    let keys = paths
        .iter()
        .map(ssh_key::PublicKey::read_openssh_file)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Invalid pre-push signer public key")?;
    if keys
        .iter()
        .any(|key| key.algorithm() != ssh_key::Algorithm::Ed25519)
    {
        return Err("Expected Ed25519 pre-push signer public keys");
    }
    Ok(keys)
}

fn load_roots(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let roots = paths
        .into_iter()
        .map(std::fs::canonicalize)
        .collect::<Result<Vec<_>, _>>()?;
    if roots.iter().any(|path| !path.is_dir()) {
        return Err("Expected directory roots".into());
    }
    Ok(roots)
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let roots = load_roots(args.root)?;
    let mut router = Server::tool_router();
    let writes = delivery::Scope::new(&roots, &args.allow_write)?;
    if !args.allow_write.is_empty() {
        router += Server::delivery_router();
    }
    let pre_push_signers = load_signers(&args.pre_push_signer)?;
    Server {
        roots,
        writes,
        pre_push_signers: pre_push_signers.into(),
        router,
        lock: Default::default(),
    }
    .serve(rmcp::transport::stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}
