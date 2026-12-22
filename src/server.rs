use crate::git::{self, Diff, Inspect};
use clap::Parser;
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

fn failure(message: String) -> CallToolResult {
    let code = match message.split(':').next().unwrap_or_default() {
        "git_failed" | "checkout_probe" | "git_spawn_failed" | "git_wait_failed" => "git_error",
        "root_not_allowed" => "root_not_allowed",
        "invalid_checkout" | "Invalid directory" | "Checkout mismatch" => "invalid_checkout",
        "Git timed out" => "timeout",
        "Metadata exceeds 4 MiB"
        | "Expected UTF-8 metadata"
        | "Git read failed"
        | "Missing stdout" => "internal_error",
        _ => "invalid_params",
    };
    let mut result =
        CallToolResult::structured(serde_json::json!({"error":{"code":code,"message":message}}));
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
            return failure(
                "invalid_params: check required fields, types and allowed values".into(),
            );
        };
        let path = input.directory;
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return failure("invalid_params: Expected an absolute path without traversal".into());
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
            return failure(
                "invalid_params: check required fields, types and allowed values".into(),
            );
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
            return failure(
                "invalid_params: check required fields, types and allowed values".into(),
            );
        };
        git::diff(&self.roots, input)
            .await
            .map(CallToolResult::structured)
            .unwrap_or_else(failure)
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
