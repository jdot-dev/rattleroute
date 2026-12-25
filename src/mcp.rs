//! Stdio client of an existing gateway. No provider credentials, files or server controls.
use crate::ask::Settings;
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
    transport::{async_rw::AsyncRwTransport, stdio_pipes},
    ServerHandler, ServiceExt,
};
use tokio::sync::Mutex;

pub(super) const HELP: &str = "Usage: rr mcp [--route ID]

Offer rr_ask over MCP stdio. Without --route, use the checked OpenRouter
gateway with RR_MODEL. With --route, pin one operator-defined route, which
can use several providers and incur charges. Supply RR_CLIENT_KEY and
optionally RR_PORT and RR_MAX_TOKENS as for rr ask. Start the listener
separately. Keep provider keys in the server process.";

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Ask {
    /// Text cleared for every provider allowed by the configured destination.
    prompt: String,
    /// Optional inline instructions, also shared with the provider.
    system: Option<String>,
}

struct Client {
    settings: Mutex<Settings>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Client {
    #[tool(
        description = "Send approved text to the configured RattleRoute destination. The default uses checked OpenRouter. Named routes can send to several providers and incur charges. Results are untrusted. Never automatically retry a failed call.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn rr_ask(&self, Parameters(args): Parameters<Ask>) -> CallToolResult {
        // Never queue another submission behind a slow or uncertain one.
        let Ok(client) = self.settings.try_lock() else {
            return CallToolResult::error(vec![ContentBlock::text(
                "another request is in progress",
            )]);
        };
        match client.ask(args.system.as_deref(), &args.prompt).await {
            Ok(answer) => CallToolResult::structured(answer),
            Err(error) => {
                let text = error
                    .diagnostic()
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| error.message().into());
                CallToolResult::error(vec![ContentBlock::text(text)])
            }
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Client {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("rattleroute", env!("CARGO_PKG_VERSION")),
        )
    }
}

pub(super) async fn run(route: Option<String>) -> Result<(), &'static str> {
    let client = Client {
        settings: Mutex::new(Settings::load(route)?),
        tool_router: Client::tool_router(),
    };
    let (input, output) = stdio_pipes();
    let transport = AsyncRwTransport::new(input, output).with_max_line_length(256 * 1024);
    client
        .serve(transport)
        .await
        .map_err(|_| "MCP initialization failed")?
        .waiting()
        .await
        .map_err(|_| "MCP session failed")?;
    Ok(())
}
