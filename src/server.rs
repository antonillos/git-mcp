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

#[derive(Clone)]
struct Server {
    roots: Vec<PathBuf>,
}

#[tool_router]
impl Server {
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
