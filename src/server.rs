use crate::git::delivery;
use crate::git::{self, Diff, Inspect};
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
struct Args {
    /// Trusted checkout or parent directory. Repeat for additional roots.
    #[arg(long, required = true)]
    root: Vec<PathBuf>,
    /// Allow exact roots only, or all checkouts at or below a configured root.
    #[arg(long, value_name = "DIRECTORY", num_args = 0..=1, default_missing_value = "__exact_roots__", action = clap::ArgAction::Append)]
    allow_write: Vec<PathBuf>,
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
        description = "Compare tracked files. Defaults to unstaged stats. Only mode 'base' accepts base and requires a ref or commit ID. Omit base for staged and unstaged. Paths are literal and relative.",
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
        description = "Stage literal relative paths including deletions.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn git_stage(
        &self,
        Parameters(Checked(input)): Parameters<Checked<delivery::Paths>>,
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
        description = "Create a signed commit from the staged changes and verify it.",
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
        description = "Push a verified signed HEAD to the same branch on the expected GitHub origin.",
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
        info.server_info.icons = Some(vec![
            rmcp::model::Icon::new(format!("data:image/svg+xml;base64,{icon}"))
                .with_mime_type("image/svg+xml")
                .with_sizes(vec!["any".into()]),
        ]);
        info
    }
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let roots = args
        .root
        .into_iter()
        .map(std::fs::canonicalize)
        .collect::<Result<Vec<_>, _>>()?;
    if roots.iter().any(|p| !p.is_dir()) {
        return Err("Expected directory roots".into());
    }
    let mut router = Server::tool_router();
    let writes = delivery::Scope::new(&roots, &args.allow_write)?;
    if !args.allow_write.is_empty() {
        router += Server::delivery_router();
    }
    Server {
        roots,
        writes,
        router,
        lock: Default::default(),
    }
    .serve(rmcp::transport::stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}
