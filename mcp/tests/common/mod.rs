//! A temporary library with two users, and an MCP server to call without a network.
#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_zip::{Compression, ZipEntryBuilder, tokio::write::ZipFileWriter};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use db::{
    db_context::setup_db,
    mcp_token_db, model_db,
    model::{McpAccess, Model, User},
    user_db,
};
use mcp::{HostCapabilities, McpHost, RouterOptions};
use serde_json::{Value, json};
use service::{
    AppState, Configuration, ServiceError, import_service, import_state::ImportState, slicer_service::Slicer,
    thumbnail_service,
};
use tempfile::TempDir;
use tower::ServiceExt;

pub const SERVER: HostCapabilities = HostCapabilities { local_files: false, one_time_links: true };
pub const DESKTOP: HostCapabilities = HostCapabilities { local_files: true, one_time_links: false };

/// Sent by clients from before 2026-07-28
pub const LEGACY_VERSION: &str = "2025-06-18";
pub const CURRENT_VERSION: &str = "2026-07-28";

pub struct TestUser {
    pub user: User,
    pub read_token: String,
    pub edit_token: String,
    pub delete_token: String,
}

/// Everything is deleted when this is dropped.
pub struct TestLibrary {
    pub dir: TempDir,
    pub state: AppState,
    /// Has the models `cube` (STL) and `plate` (3MF), without thumbnails
    pub alice: TestUser,
    /// Has the model `secret` (STL), without a thumbnail
    pub bob: TestUser,
    pub cube_id: i64,
    pub plate_id: i64,
    pub secret_id: i64,
}

impl TestLibrary {
    pub async fn new() -> Self
    {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("library");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(dir.path().join("files")).unwrap();

        let db = setup_db(&data.join("db.sqlite"), &data.join("backups")).await;

        let state = AppState {
            configuration: Mutex::new(Configuration {
                data_path: data.to_str().unwrap().to_string(),
                ..Default::default()
            }),
            app_data_path: data.to_str().unwrap().to_string(),
            import_mutex: Default::default(),
            db: Arc::new(db),
        };

        let alice = add_user(&state, "alice").await;
        let bob = add_user(&state, "bob").await;

        let mut library = TestLibrary { dir, state, alice, bob, cube_id: 0, plate_id: 0, secret_id: 0 };
        library.cube_id = library.import(&library.alice.user, &library.write_stl("cube", 10.0)).await[0];
        library.plate_id = library.import(&library.alice.user, &library.write_3mf("plate", 20.0).await).await[0];
        library.secret_id = library.import(&library.bob.user, &library.write_stl("secret", 30.0)).await[0];
        library
    }

    /// The MCP server as the Docker server runs it.
    pub fn server(&self) -> TestServer
    {
        self.start(SERVER, RouterOptions::default())
    }

    /// The MCP server as the desktop app runs it.
    pub fn desktop(&self) -> TestServer
    {
        self.start(DESKTOP, RouterOptions { loopback_only: true, ..Default::default() })
    }

    pub fn start(&self, capabilities: HostCapabilities, options: RouterOptions) -> TestServer
    {
        let changes = Arc::new(Mutex::new(Vec::new()));
        let launches = Arc::new(Mutex::new(Vec::new()));
        let broken_launcher = Arc::new(AtomicBool::new(false));
        let host = TestHost {
            state: self.state.clone(),
            capabilities,
            changes: changes.clone(),
            launches: launches.clone(),
            broken_launcher: broken_launcher.clone(),
        };

        TestServer { router: mcp::router(Arc::new(host), options), changes, launches, broken_launcher }
    }

    /// Path for a file outside of the library, as if on the user's computer.
    pub fn file_path(&self, name: &str) -> PathBuf
    {
        self.dir.path().join("files").join(name)
    }

    /// Files with different sizes have different contents, and are thus different models.
    pub fn write_stl(&self, name: &str, size: f32) -> PathBuf
    {
        let path = self.file_path(&format!("{name}.stl"));
        std::fs::write(&path, stl(size)).unwrap();
        path
    }

    pub async fn write_3mf(&self, name: &str, size: f32) -> PathBuf
    {
        let path = self.file_path(&format!("{name}.3mf"));
        write_zip(&path, &threemf_entries(size)).await;
        path
    }

    /// Imports a file the way the app does, and returns the ids of the models.
    pub async fn import(&self, user: &User, path: &Path) -> Vec<i64>
    {
        let import = ImportState::new(None, false, false, false, user.clone());
        let import = import_service::import_path(path.to_str().unwrap(), &self.state, import).await.unwrap();

        import.imported_models.into_iter().flat_map(|set| set.model_ids).collect()
    }

    pub async fn generate_thumbnail(&self, user: &User, model_id: i64)
    {
        let model = self.model(user, model_id).await.unwrap();
        let mut import = ImportState::new(None, false, false, false, user.clone());
        thumbnail_service::generate_thumbnails(&[&model.blob], &self.state, false, &mut import).await.unwrap();
    }

    /// None if the model doesn't exist or belongs to someone else.
    pub async fn model(&self, user: &User, model_id: i64) -> Option<Model>
    {
        model_db::get_models_via_ids(&self.state.db, user, vec![model_id]).await.unwrap().pop()
    }
}

struct TestHost {
    state: AppState,
    capabilities: HostCapabilities,
    changes: Arc<Mutex<Vec<i64>>>,
    launches: Arc<Mutex<Vec<Launch>>>,
    broken_launcher: Arc<AtomicBool>,
}

/// A slicer that would have been started
#[derive(Clone, Debug)]
pub struct Launch {
    pub slicer: String,
    pub paths: Vec<PathBuf>,
}

impl McpHost for TestHost {
    fn app_state(&self) -> AppState
    {
        self.state.clone()
    }

    fn capabilities(&self) -> HostCapabilities
    {
        self.capabilities
    }

    fn library_changed(&self, user_id: i64)
    {
        self.changes.lock().unwrap().push(user_id);
    }

    // Records the call, so that tests start no programs
    fn open_in_slicer(&self, slicer: Slicer, paths: Vec<PathBuf>) -> Result<(), ServiceError>
    {
        assert!(!self.broken_launcher.load(Ordering::SeqCst), "the launcher broke");
        let slicer = serde_json::to_value(slicer).unwrap().as_str().unwrap().to_string();
        self.launches.lock().unwrap().push(Launch { slicer, paths });
        Ok(())
    }
}

pub struct TestServer {
    pub router: Router,
    changes: Arc<Mutex<Vec<i64>>>,
    launches: Arc<Mutex<Vec<Launch>>>,
    broken_launcher: Arc<AtomicBool>,
}

pub struct TestResponse {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub text: String,
}

impl TestResponse {
    pub fn json(&self) -> Value
    {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("{} {}", self.status, self.text))
    }
}

impl TestServer {
    pub async fn send(&self, request: Request<Body>) -> TestResponse
    {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();

        TestResponse {
            status: parts.status,
            headers: parts.headers,
            text: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    /// Sends a JSON-RPC request the way older clients do, and returns the whole response message.
    pub async fn call(&self, token: &str, method: &str, params: Value) -> Value
    {
        let request = rpc_request(method, params)
            .header("authorization", format!("Bearer {token}"))
            .header("mcp-protocol-version", LEGACY_VERSION);

        let response = self.send(request.build()).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text);
        response.json()
    }

    /// The names of the tools this token can see, in alphabetical order.
    pub async fn list_tools(&self, token: &str) -> Vec<String>
    {
        tool_names(&self.call(token, "tools/list", json!({})).await)
    }

    /// Calls a tool and returns its result, which has `content` and maybe `isError`.
    pub async fn call_tool(&self, token: &str, name: &str, arguments: Value) -> Value
    {
        let response = self.call(token, "tools/call", json!({ "name": name, "arguments": arguments })).await;
        response.get("result").unwrap_or_else(|| panic!("{response}")).clone()
    }

    /// Calls a tool that should succeed and returns its structured output.
    pub async fn tool_output(&self, token: &str, name: &str, arguments: Value) -> Value
    {
        let result = self.call_tool(token, name, arguments).await;
        assert_ne!(result["isError"], true, "{result}");
        result["structuredContent"].clone()
    }

    /// Calls a tool that should fail and returns the message.
    pub async fn tool_error(&self, token: &str, name: &str, arguments: Value) -> String
    {
        let result = self.call_tool(token, name, arguments).await;
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    /// The slicers that would have been started so far.
    pub fn launches(&self) -> Vec<Launch>
    {
        self.launches.lock().unwrap().clone()
    }

    /// Makes the next starts of a slicer panic.
    pub fn break_launcher(&self)
    {
        self.broken_launcher.store(true, Ordering::SeqCst);
    }

    /// The user ids `library_changed` was called with so far.
    pub fn changes(&self) -> Vec<i64>
    {
        self.changes.lock().unwrap().clone()
    }
}

pub fn tool_names(response: &Value) -> Vec<String>
{
    let tools = response["result"]["tools"].as_array().unwrap_or_else(|| panic!("{response}"));
    tools.iter().map(|tool| tool["name"].as_str().unwrap().to_string()).collect()
}

/// A request without a token.
pub fn rpc_request(method: &str, params: Value) -> RpcRequest
{
    RpcRequest {
        builder: Request::post("/mcp")
            .header("host", "127.0.0.1:35386")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream"),
        body: json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }),
    }
}

pub struct RpcRequest {
    builder: axum::http::request::Builder,
    body: Value,
}

impl RpcRequest {
    /// Replaces the header if it was already set.
    pub fn header(mut self, name: &'static str, value: impl AsRef<str>) -> Self
    {
        self.builder.headers_mut().unwrap().insert(name, value.as_ref().parse().unwrap());
        self
    }

    pub fn build(self) -> Request<Body>
    {
        self.builder.body(Body::from(self.body.to_string())).unwrap()
    }
}

async fn add_user(state: &AppState, name: &str) -> TestUser
{
    let id = user_db::add_user(&state.db, name, &format!("{name}@example.com"), "password").await.unwrap();
    user_db::set_user_sync_token(&state.db, id, &format!("sync-token-of-{name}"), "https://sync.example.com", false)
        .await
        .unwrap();
    let user = user_db::get_user_by_id(&state.db, id).await.unwrap().unwrap();

    TestUser {
        read_token: add_token(state, &user, McpAccess::ReadOnly).await,
        edit_token: add_token(state, &user, McpAccess::Edit).await,
        delete_token: add_token(state, &user, McpAccess::Delete).await,
        user,
    }
}

async fn add_token(state: &AppState, user: &User, access: McpAccess) -> String
{
    mcp_token_db::create_token(&state.db, user, "test", access).await.unwrap().1
}

/// A pyramid with a triangle as its base.
pub fn stl(size: f32) -> String
{
    let corners = [[0.0, 0.0, 0.0], [size, 0.0, 0.0], [0.0, size, 0.0], [0.0, 0.0, size]];
    let mut text = String::from("solid test\n");

    for face in FACES {
        text += "facet normal 0 0 0\nouter loop\n";
        for corner in face {
            let [x, y, z] = corners[corner];
            text += &format!("vertex {x} {y} {z}\n");
        }
        text += "endloop\nendfacet\n";
    }

    text + "endsolid test\n"
}

const FACES: [[usize; 3]; 4] = [[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];

/// The same shape, with print settings: 0.4 mm nozzle, 0.2 mm layers, PLA, supports on.
pub fn threemf_entries(size: f32) -> Vec<(&'static str, String)>
{
    let triangles: String =
        FACES.iter().map(|[a, b, c]| format!(r#"<triangle v1="{a}" v2="{b}" v3="{c}"/>"#)).collect();

    vec![
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>"#.into(),
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#.into(),
        ),
        (
            "3D/3dmodel.model",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter" xml:lang="en-US" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources><object id="1" type="model"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="{size}" y="0" z="0"/><vertex x="0" y="{size}" z="0"/><vertex x="0" y="0" z="{size}"/></vertices><triangles>{triangles}</triangles></mesh></object></resources><build><item objectid="1"/></build></model>"#
            ),
        ),
        (
            "Metadata/project_settings.config",
            json!({
                "nozzle_diameter": ["0.4"],
                "layer_height": "0.2",
                "filament_type": ["PLA"],
                "enable_support": "1",
            })
            .to_string(),
        ),
    ]
}

pub async fn write_zip(path: &Path, entries: &[(&str, String)])
{
    let mut file = tokio::fs::File::create(path).await.unwrap();
    let mut writer = ZipFileWriter::with_tokio(&mut file);

    for (name, contents) in entries {
        let entry = ZipEntryBuilder::new((*name).into(), Compression::Deflate);
        writer.write_entry_whole(entry, contents.as_bytes()).await.unwrap();
    }

    writer.close().await.unwrap();
    // Files are written in the background, so wait for that before anyone reads this one
    tokio::io::AsyncWriteExt::flush(&mut file).await.unwrap();
}
