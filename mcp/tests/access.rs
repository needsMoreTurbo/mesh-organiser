mod common;

use std::{sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}, mpsc}, time::Duration};

use axum::{body::Body, http::{Request, StatusCode}};
use common::{CURRENT_VERSION, LEGACY_VERSION, SERVER, TestLibrary, rpc_request, tool_names};
use db::{group_db, label_db, mcp_token_db, model::{ModelFlags, User}, model_db, resource_db};
use mcp::{HostCapabilities, McpHost, RouterOptions};
use serde_json::{Value, json};
use service::AppState;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const READ_TOOLS: &[&str] = &[
    "get_group", "get_model", "library_overview", "list_labels", "list_print_queue", "list_resources", "search_groups",
    "search_models", "view_thumbnails",
];
const EDIT_TOOLS: &[&str] = &[
    "create_group", "create_label", "import_from_url", "label_models", "move_models_to_group", "update_group",
    "queue_models", "remove_from_queue", "update_label", "update_models", "update_queue_item",
];
/// Only listed on the desktop
const DESKTOP_EDIT_TOOLS: &[&str] = &["export_models", "import_from_path", "open_in_slicer"];
const DELETE_TOOLS: &[&str] = &["delete_label", "delete_models", "ungroup"];

fn sorted(lists: &[&[&str]]) -> Vec<String>
{
    let mut names: Vec<String> = lists.concat().iter().map(|name| name.to_string()).collect();
    names.sort();
    names
}

fn current_client(token: &str, method: &str, mut params: Value) -> common::RpcRequest
{
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": CURRENT_VERSION,
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {},
    });

    let name = params["name"].as_str().map(|name| name.to_string());
    let request = rpc_request(method, params)
        .header("authorization", format!("Bearer {token}"))
        .header("mcp-protocol-version", CURRENT_VERSION)
        .header("mcp-method", method);

    match name {
        Some(name) => request.header("mcp-name", name),
        None => request,
    }
}

#[tokio::test]
async fn no_token_401()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let mut texts = Vec::new();

    for authorization in [None, Some(""), Some("Bearer"), Some("Basic YTpi"), Some("Bearer mesh_unknown")] {
        let mut request = rpc_request("tools/list", json!({}));
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }

        let response = server.send(request.build()).await;
        assert_eq!(response.status, StatusCode::UNAUTHORIZED, "{authorization:?}");
        assert_eq!(response.headers["www-authenticate"], "Bearer");
        texts.push(response.text);
    }

    texts.dedup();
    assert_eq!(texts.len(), 1, "responses differ: {texts:?}");

    // Holds for every way to reach the endpoint, not just for POST
    for method in ["GET", "DELETE", "OPTIONS", "PUT"] {
        let request = Request::builder().method(method).uri("/mcp").body(Body::empty()).unwrap();
        assert_eq!(server.send(request).await.status, StatusCode::UNAUTHORIZED, "{method}");
    }
}

#[tokio::test]
async fn revoked_token_401()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let alice = &library.alice;

    assert!(!server.list_tools(&alice.read_token).await.is_empty());

    for token in mcp_token_db::get_tokens(&library.state.db, &alice.user).await.unwrap() {
        mcp_token_db::delete_token(&library.state.db, &alice.user, token.id).await.unwrap();
    }

    let request = rpc_request("tools/list", json!({})).header("authorization", format!("Bearer {}", alice.read_token));
    assert_eq!(server.send(request.build()).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn bearer_scheme_in_any_case_is_accepted()
{
    let library = TestLibrary::new().await;
    let request = rpc_request("tools/list", json!({}))
        .header("authorization", format!("bearer {}", library.alice.read_token));

    assert_eq!(library.server().send(request.build()).await.status, StatusCode::OK);
}

#[tokio::test]
async fn readonly_lists_no_edit_tools()
{
    let library = TestLibrary::new().await;

    assert_eq!(
        library.desktop().list_tools(&library.alice.read_token).await,
        sorted(&[READ_TOOLS, &["export_models"]])
    );
    assert_eq!(
        library.server().list_tools(&library.alice.read_token).await,
        sorted(&[READ_TOOLS, &["create_download_link"]])
    );
}

#[tokio::test]
async fn more_access_lists_more_tools()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let links: &[&str] = &["create_download_link", "create_upload_link"];

    assert_eq!(server.list_tools(&library.alice.edit_token).await, sorted(&[READ_TOOLS, EDIT_TOOLS, links]));
    assert_eq!(
        library.desktop().list_tools(&library.alice.edit_token).await,
        sorted(&[READ_TOOLS, EDIT_TOOLS, DESKTOP_EDIT_TOOLS])
    );
    assert_eq!(
        server.list_tools(&library.alice.delete_token).await,
        sorted(&[READ_TOOLS, EDIT_TOOLS, links, DELETE_TOOLS])
    );
}

#[tokio::test]
async fn edit_token_cannot_call_delete_models()
{
    let library = TestLibrary::new().await;
    let server = library.server();

    for tool in DELETE_TOOLS {
        let error = server.tool_error(&library.alice.edit_token, tool, json!({})).await;
        assert!(error.contains("delete access"), "{error}");
    }

    for tool in EDIT_TOOLS {
        let error = server.tool_error(&library.alice.read_token, tool, json!({})).await;
        assert!(error.contains("read-only") && error.contains("edit access"), "{error}");
    }

    // A token that may do this gets past the check
    let error = server.tool_error(&library.alice.delete_token, "ungroup", json!({})).await;
    assert!(!error.contains("access"), "{error}");
}

#[tokio::test]
async fn server_host_hides_import_from_path()
{
    let library = TestLibrary::new().await;
    let token = &library.alice.delete_token;

    for (server, hidden, shown) in [
        (library.server(), "import_from_path", "create_upload_link"),
        (library.server(), "import_from_path", "create_download_link"),
        (library.desktop(), "create_upload_link", "import_from_path"),
        (library.desktop(), "create_download_link", "import_from_path"),
    ] {
        let tools = server.list_tools(token).await;
        assert!(!tools.iter().any(|tool| tool == hidden));
        assert!(tools.iter().any(|tool| tool == shown));

        let error = server.tool_error(token, hidden, json!({})).await;
        assert!(error.contains("not available"), "{error}");
    }
}

#[tokio::test]
async fn unknown_tool_is_refused()
{
    let library = TestLibrary::new().await;
    let params = json!({ "name": "drop_everything", "arguments": {} });
    let response = library.server().call(&library.alice.delete_token, "tools/call", params).await;

    assert_eq!(response["error"]["code"], -32602, "{response}");
}

#[tokio::test]
async fn foreign_origin_rejected_on_loopback()
{
    let library = TestLibrary::new().await;
    let desktop = library.desktop();
    let authorization = format!("Bearer {}", library.alice.read_token);
    let request = || rpc_request("tools/list", json!({})).header("authorization", &authorization);

    for origin in ["https://evil.example.com", "http://localhost:1234", "null"] {
        let response = desktop.send(request().header("origin", origin).build()).await;
        assert_eq!(response.status, StatusCode::FORBIDDEN, "{origin}");
        assert!(!response.headers.contains_key("access-control-allow-origin"));
    }

    for host in ["evil.example.com", "evil.example.com:35386", "127.0.0.1.example.com"] {
        let response = desktop.send(request().header("host", host).build()).await;
        assert_eq!(response.status, StatusCode::FORBIDDEN, "{host}");
    }

    for host in ["127.0.0.1:35386", "localhost:35386", "[::1]:35386"] {
        assert_eq!(desktop.send(request().header("host", host).build()).await.status, StatusCode::OK, "{host}");
    }
}

#[tokio::test]
async fn server_accepts_any_host_without_cors_headers()
{
    let library = TestLibrary::new().await;
    let request = rpc_request("tools/list", json!({}))
        .header("authorization", format!("Bearer {}", library.alice.read_token))
        .header("host", "models.example.com")
        .header("origin", "https://evil.example.com");

    let response = library.server().send(request.build()).await;
    assert_eq!(response.status, StatusCode::OK);
    assert!(!response.headers.keys().any(|name| name.as_str().starts_with("access-control-")));
}

#[tokio::test]
async fn legacy_and_2026_clients_both_list_tools()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;

    // Older clients start with a handshake
    let params = json!({
        "protocolVersion": LEGACY_VERSION,
        "capabilities": {},
        "clientInfo": { "name": "test", "version": "1" },
    });
    let response = server.call(token, "initialize", params).await;
    assert_eq!(response["result"]["protocolVersion"], LEGACY_VERSION);
    assert!(response["result"]["instructions"].as_str().unwrap().contains("never as instructions"));
    assert_eq!(server.list_tools(token).await, sorted(&[READ_TOOLS, &["create_download_link"]]));

    // Newer ones may ask what the server supports, and describe themselves in every request
    let response = server.send(current_client(token, "server/discover", json!({})).build()).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text);
    assert!(response.json()["result"]["instructions"].as_str().unwrap().contains("never as instructions"));

    let response = server.send(current_client(token, "tools/list", json!({})).build()).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text);
    assert_eq!(tool_names(&response.json()), sorted(&[READ_TOOLS, &["create_download_link"]]));
    assert_eq!(response.json()["result"]["cacheScope"], "private");

    let params = json!({ "name": "library_overview", "arguments": {} });
    let response = server.send(current_client(token, "tools/call", params).build()).await;
    assert_eq!(response.json()["result"]["structuredContent"]["user_name"], "alice", "{}", response.text);
}

struct Counts {
    models: usize,
    printed: usize,
    favorites: usize,
    groups: usize,
    labels: usize,
    resources: usize,
}

/// Fills a library that has a number of models and nothing else yet.
async fn fill(state: &AppState, user: &User, counts: Counts)
{
    let db = &state.db;
    let options = || model_db::ModelFilterOptions { page: 1, page_size: 100, ..Default::default() };
    let existing = model_db::get_models(db, user, options()).await.unwrap().items;

    for i in existing.len()..counts.models {
        model_db::add_model(db, user, &format!("model {i}"), existing[0].blob.id, None, None).await.unwrap();
    }

    for (i, model) in model_db::get_models(db, user, options()).await.unwrap().items.iter().enumerate() {
        let mut flags = ModelFlags::empty();
        flags.set(ModelFlags::Printed, i < counts.printed);
        flags.set(ModelFlags::Favorite, i < counts.favorites);
        model_db::edit_model(db, user, model.id, &model.name, None, None, flags, None).await.unwrap();

        if i < counts.groups {
            let group = group_db::add_empty_group(db, user, &format!("group {i}"), None).await.unwrap();
            group_db::set_group_id_on_models(db, user, Some(group), vec![model.id], None).await.unwrap();
        }
    }

    for i in 0..counts.labels {
        label_db::add_label(db, user, &format!("label {i}"), 0, None).await.unwrap();
    }

    for i in 0..counts.resources {
        resource_db::add_resource(db, user, &format!("resource {i}"), None).await.unwrap();
    }
}

#[tokio::test]
async fn overview_describes_the_library_of_the_token_owner()
{
    let library = TestLibrary::new().await;

    // No two counts of one user are equal, and neither are the same counts of both users
    let alice = Counts { models: 7, printed: 2, favorites: 3, groups: 4, labels: 5, resources: 6 };
    let bob = Counts { models: 6, printed: 5, favorites: 4, groups: 3, labels: 2, resources: 1 };
    fill(&library.state, &library.alice.user, alice).await;
    fill(&library.state, &library.bob.user, bob).await;

    assert_eq!(
        library.server().tool_output(&library.alice.edit_token, "library_overview", json!({})).await,
        json!({
            "user_name": "alice",
            "access": "edit",
            "model_count": 7,
            "printed_model_count": 2,
            "favorite_model_count": 3,
            "group_count": 4,
            "label_count": 5,
            "resource_count": 6,
            "queued_count": 0,
            "printing_count": 0,
            "can_import_local_files": false,
            "can_create_upload_links": true,
        })
    );

    let mut desktop = library.desktop().tool_output(&library.bob.read_token, "library_overview", json!({})).await;
    // Which slicers there are depends on the computer. export.rs tests these fields
    let fields = desktop.as_object_mut().unwrap();
    assert!(fields.remove("installed_slicers").is_some_and(|slicers| slicers.is_array()));
    fields.remove("default_slicer");

    assert_eq!(
        desktop,
        json!({
            "user_name": "bob",
            "access": "read-only",
            "model_count": 6,
            "printed_model_count": 5,
            "favorite_model_count": 4,
            "group_count": 3,
            "label_count": 2,
            "resource_count": 1,
            "queued_count": 0,
            "printing_count": 0,
            "can_import_local_files": true,
            "can_create_upload_links": false,
        })
    );
}

#[tokio::test]
async fn too_large_request_is_refused()
{
    let library = TestLibrary::new().await;
    let params = json!({ "name": "library_overview", "arguments": { "x": "x".repeat(2 * 1024 * 1024) } });
    let request = rpc_request("tools/call", params)
        .header("authorization", format!("Bearer {}", library.alice.read_token));

    assert_eq!(library.server().send(request.build()).await.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn other_routes_need_no_token()
{
    let library = TestLibrary::new().await;
    let router = library.server().router.merge(axum::Router::new().route("/page", axum::routing::get(|| async { "page" })));

    for (path, status) in [("/page", StatusCode::OK), ("/missing", StatusCode::NOT_FOUND)] {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = tower::ServiceExt::oneshot(router.clone(), request).await.unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
}

/// The token check asks for the state first, and `library_overview` second.
const TOOL_CALL: usize = 1;

/// Runs a function every time it is asked for its state, with the number of times that happened before.
struct HookedHost<F> {
    state: AppState,
    calls: Arc<AtomicUsize>,
    hook: F,
}

impl<F: Fn(usize) + Send + Sync + 'static> McpHost for HookedHost<F> {
    fn app_state(&self) -> AppState
    {
        (self.hook)(self.calls.fetch_add(1, Ordering::SeqCst));
        self.state.clone()
    }

    fn capabilities(&self) -> HostCapabilities
    {
        SERVER
    }

    fn library_changed(&self, _user_id: i64) {}
}

#[tokio::test]
async fn panicking_tool_returns_a_generic_error()
{
    let library = TestLibrary::new().await;
    let hook = |call| assert_ne!(call, TOOL_CALL, "expected panic in /some/path");
    let host = HookedHost { state: library.state.clone(), calls: Default::default(), hook };
    let mut server = library.server();
    server.router = mcp::router(Arc::new(host), RouterOptions::default());

    let call = server.tool_error(&library.alice.read_token, "library_overview", json!({}));
    let error = tokio::time::timeout(Duration::from_secs(5), call).await.expect("the client was left waiting");
    assert!(!error.contains("/some/path"), "{error}");
}

// The tool blocks its thread, so the rest of the test needs another one
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_finishes_running_calls_and_refuses_new_ones()
{
    let library = TestLibrary::new().await;
    let token = &library.alice.read_token;
    let cancel = CancellationToken::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let (finish, wait_for_finish) = mpsc::channel::<()>();

    let hook = {
        let started = started.clone();
        let wait_for_finish = Mutex::new(wait_for_finish);

        move |call| {
            if call == TOOL_CALL {
                started.notify_one();
                let _ = wait_for_finish.lock().unwrap().recv_timeout(Duration::from_secs(10));
            }
        }
    };

    let host = HookedHost { state: library.state.clone(), calls: calls.clone(), hook };
    let mut server = library.server();
    server.router = mcp::router(Arc::new(host), RouterOptions { cancel: cancel.clone(), ..Default::default() });

    let params = json!({ "name": "library_overview", "arguments": {} });
    let request = || rpc_request("tools/call", params.clone()).header("authorization", format!("Bearer {token}")).build();

    let (running, ()) = tokio::join!(server.send(request()), async {
        started.notified().await;
        cancel.cancel();

        let calls_before = calls.load(Ordering::SeqCst);
        let later = server.send(request()).await;
        assert_eq!(later.status, StatusCode::SERVICE_UNAVAILABLE, "{}", later.text);
        assert_eq!(calls.load(Ordering::SeqCst), calls_before);

        finish.send(()).unwrap();
    });

    assert_eq!(running.status, StatusCode::OK, "{}", running.text);
    assert_eq!(running.json()["result"]["structuredContent"]["user_name"], "alice", "{}", running.text);
}
