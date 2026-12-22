use crate::git::{self, Diff, Inspect};
use clap::Parser;
use rmcp::{
    Json, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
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
        Parameters(input): Parameters<RootRequest>,
    ) -> Result<Json<serde_json::Value>, String> {
        let path = input.directory;
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err("Expected an absolute path without traversal".into());
        }
        Ok(Json(serde_json::json!({
            "status":"approval_required",
            "clients":["codex","opencode"],
            "argv":["./install.sh","--root",path],
            "reload_required":true
        })))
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
        Parameters(input): Parameters<Inspect>,
    ) -> Result<Json<serde_json::Value>, String> {
        git::inspect(&self.roots, input).await.map(Json)
    }

    #[tool(
        description = "Compare tracked files. Defaults to unstaged stats. Base mode compares a commit to the working tree. Paths are literal and relative.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn repo_diff(
        &self,
        Parameters(input): Parameters<Diff>,
    ) -> Result<Json<serde_json::Value>, String> {
        git::diff(&self.roots, input).await.map(Json)
    }
}

#[tool_handler]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

pub async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let roots = Args::parse()
        .root
        .into_iter()
        .map(std::fs::canonicalize)
        .collect::<Result<Vec<_>, _>>()?;
    if roots.iter().any(|p| !p.is_dir()) {
        return Err("Expected directory roots".into());
    }
    Server { roots }
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
