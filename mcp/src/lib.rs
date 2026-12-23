use std::sync::Arc;

use axum::{Router, middleware};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio_util::sync::CancellationToken;

mod access;
mod auth;
mod dto;
mod error;
mod host;
mod server;
mod tools;

pub use access::McpCaller;
pub use auth::check_public_url;
pub use host::{HostCapabilities, McpHost};

use server::MeshServer;

const MAX_REQUEST_BODY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Default)]
pub struct RouterOptions {
    /// Address users reach this server at. Worked out from the request headers when not set or not valid.
    pub public_url: Option<String>,
    /// Makes `/mcp` only accept requests addressed to localhost, and none sent by web pages.
    /// This doesn't cover other routes, and doesn't choose the address the host listens on.
    pub loopback_only: bool,
    /// Allow importing from URLs that lead to private networks.
    pub allow_private_urls: bool,
    /// New requests get a 503 once this is cancelled, while running tool calls still finish and return their result.
    /// To stop without losing work, the host should do this in order:
    /// 1. Cancel this.
    /// 2. Shut its HTTP server down gracefully, which waits for running calls. Put a time limit on that.
    /// 3. Close the database.
    ///
    /// A tool whose client disconnected keeps running too, but the graceful shutdown doesn't wait for it.
    pub cancel: CancellationToken,
}

/// State shared by the token check, the tools and any extra routes.
pub(crate) struct Shared {
    pub host: Arc<dyn McpHost>,
    pub options: RouterOptions,
}

/// Serves `/mcp`. Every request to it needs a valid access token.
pub fn router(host: Arc<dyn McpHost>, mut options: RouterOptions) -> Router
{
    options.public_url = options.public_url.and_then(|url| auth::check_public_url(&url));

    // The cancel token isn't given to rmcp, which would answer running calls with an error but let the tools carry on
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MAX_REQUEST_BODY_BYTES);

    let config = if options.loopback_only {
        // Keeps the default of only accepting localhost as Host
        config.enforce_origin_validation()
    } else {
        // The hostname varies behind a proxy. The access token is what protects the server
        config.disable_allowed_hosts()
    };

    let shared = Arc::new(Shared { host, options });
    let server = MeshServer::new(shared.clone());

    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );

    // route_layer leaves requests to other paths alone, so this router can be merged into another
    Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(shared.clone(), auth::require_token))
        // Routes that need no token go here, so that the layer below still covers them
        .route_layer(middleware::from_fn_with_state(shared, auth::refuse_after_cancel))
}
