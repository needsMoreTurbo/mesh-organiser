use std::sync::Arc;

use axum::{Router, middleware};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

mod access;
mod auth;
mod download;
mod dto;
mod error;
mod export_flow;
mod host;
mod import_flow;
mod server;
mod tickets;
mod tools;

pub use access::McpCaller;
pub use auth::check_public_url;
pub use host::{HostCapabilities, McpHost};

use download::DownloadSlots;
use server::MeshServer;
use tickets::TicketStore;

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
    pub tickets: TicketStore,
    pub downloads: DownloadSlots,
    /// Held by the edit and delete tools from their last look at the library until they are done writing, so that calls at
    /// the same time don't undo each other's changes. A tool that also needs `AppState::import_mutex` has to lock that
    /// first, because waiting for an import can take long.
    pub edit_lock: Mutex<()>,
}

/// Serves `/mcp`, where every request needs a valid access token. Hosts with one-time links also get
/// `/mcp/upload/{ticket}`, which has its own limit for the size of uploads, and `/mcp/download/{ticket}`.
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

    let shared = Arc::new(Shared {
        host,
        options,
        tickets: TicketStore::default(),
        downloads: DownloadSlots::default(),
        edit_lock: Mutex::default(),
    });
    let server = MeshServer::new(shared.clone());

    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    );

    // route_layer leaves requests to other paths alone, so this router can be merged into another
    let mut router = Router::new()
        .route_service("/mcp", service)
        .route_layer(middleware::from_fn_with_state(shared.clone(), auth::require_token));

    // Routes that need no token go here, so that the layer below still covers them
    if shared.host.capabilities().one_time_links {
        router = router
            .merge(tickets::upload_router(shared.clone()))
            .merge(download::download_router(shared.clone()));
    }

    router.route_layer(middleware::from_fn_with_state(shared, auth::refuse_after_cancel))
}
