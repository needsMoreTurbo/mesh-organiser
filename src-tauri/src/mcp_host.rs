use std::{
    io::{self, ErrorKind},
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use mcp::{HostCapabilities, McpHost, RouterOptions};
use serde::Serialize;
use service::{AppState, Configuration};
use tauri::{AppHandle, Emitter, Manager, async_runtime};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
    time,
};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::tauri_app_state::TauriAppState;

/// How long running tool calls get to finish when the app closes
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// How long to keep trying a port that is in use, before telling the user
const PORT_TIMEOUT: Duration = Duration::from_millis(500);

pub struct TauriMcpHost {
    pub app_handle: AppHandle,
}

impl McpHost for TauriMcpHost {
    fn app_state(&self) -> AppState {
        self.app_handle.state::<TauriAppState>().app_state.clone()
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            local_files: true,
            one_time_links: false,
        }
    }

    fn library_changed(&self, user_id: i64) {
        let _ = self.app_handle.emit("library-changed", user_id);
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct McpStatus {
    pub enabled: bool,
    /// Only set while listening.
    pub url: Option<String>,
    pub error: Option<String>,
}

/// The part of the configuration that decides whether to restart.
#[derive(Clone, Copy, PartialEq)]
struct Settings {
    enabled: bool,
    port: u16,
}

const OFF: Settings = Settings {
    enabled: false,
    port: 0,
};

struct State {
    requested: Settings,
    /// None while starting or stopping
    applied: Option<Settings>,
    /// Why the applied settings don't work
    error: Option<String>,
}

/// Runs the MCP server on this computer only, for as long as the configuration says so.
///
/// A single task starts and stops the server. It always works towards the last requested settings,
/// so changes can't overtake each other and nobody has to wait for them.
pub struct McpController {
    state: watch::Sender<State>,
    stopping: CancellationToken,
    stopped: CancellationToken,
}

impl McpController {
    pub fn new(host: Arc<dyn McpHost>) -> Self {
        let (state, changes) = watch::channel(State {
            requested: OFF,
            applied: Some(OFF),
            error: None,
        });
        let stopping = CancellationToken::new();
        let stopped = CancellationToken::new();

        async_runtime::spawn(run(
            host,
            state.clone(),
            changes,
            stopping.clone(),
            stopped.clone().drop_guard(),
        ));

        Self {
            state,
            stopping,
            stopped,
        }
    }

    /// Returns immediately. Does nothing if the settings for MCP are the same as before.
    pub fn apply(&self, configuration: &Configuration) {
        let requested = Settings {
            enabled: configuration.mcp_enabled,
            port: configuration.mcp_port,
        };

        self.state.send_if_modified(|state| {
            let changed = state.requested != requested;
            state.requested = requested;
            changed
        });
    }

    pub fn status(&self) -> McpStatus {
        let state = self.state.borrow();
        let Settings { enabled, port } = state.requested;
        let applied = Some(state.requested) == state.applied;

        McpStatus {
            enabled,
            url: (enabled && applied && state.error.is_none())
                .then(|| format!("http://127.0.0.1:{}/mcp", port)),
            error: state.error.clone().filter(|_| applied),
        }
    }

    /// Stops for good. Waits for running tool calls, but no longer than a few seconds.
    pub async fn stop(&self) {
        self.stopping.cancel();

        // The servers have their own time limit, so this one should never be needed
        let limit = SHUTDOWN_TIMEOUT + Duration::from_secs(1);

        if time::timeout(limit, self.stopped.cancelled()).await.is_err() {
            println!("The MCP server did not stop in time");
        }
    }
}

struct Server {
    cancel: CancellationToken,
    /// Cancelled once the port is free again, which is before running tool calls have finished
    released: CancellationToken,
}

async fn run(
    host: Arc<dyn McpHost>,
    state: watch::Sender<State>,
    mut changes: watch::Receiver<State>,
    stopping: CancellationToken,
    _stopped: DropGuard,
) {
    // Includes servers that only finish their last tool calls
    let mut tasks = JoinSet::new();
    let mut server: Option<Server> = None;
    let mut applied = OFF;

    loop {
        tokio::select! {
            biased;
            _ = stopping.cancelled() => break,
            _ = changes.changed() => {}
        }

        let requested = changes.borrow_and_update().requested;

        if requested == applied {
            continue;
        }

        // The settings may be changed back before this is done
        state.send_modify(|state| state.applied = None);

        if let Some(old) = server.take() {
            old.cancel.cancel();
            old.released.cancelled().await;
        }

        while tasks.try_join_next().is_some() {}

        let mut error = None;

        if requested.enabled {
            match start(host.clone(), requested.port, &mut tasks).await {
                Ok(started) => server = Some(started),
                Err(e) => {
                    println!("Failed to start the MCP server: {}", e);
                    error = Some(e);
                }
            }
        }

        applied = requested;
        state.send_modify(|state| {
            state.applied = Some(applied);
            state.error = error;
        });
    }

    if let Some(server) = server {
        server.cancel.cancel();
    }

    while tasks.join_next().await.is_some() {}

    state.send_modify(|state| {
        state.requested = OFF;
        state.applied = Some(OFF);
        state.error = None;
    });
}

/// After a restart the system may need a moment before the port that was just closed can be used again.
async fn bind(port: u16) -> io::Result<TcpListener> {
    let started = time::Instant::now();

    loop {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Err(e) if e.kind() == ErrorKind::AddrInUse && started.elapsed() < PORT_TIMEOUT => {
                time::sleep(Duration::from_millis(5)).await;
            }
            result => return result,
        }
    }
}

async fn start(
    host: Arc<dyn McpHost>,
    port: u16,
    tasks: &mut JoinSet<()>,
) -> Result<Server, String> {
    if port < 1024 {
        return Err(format!(
            "Port {} can't be used. Choose a port between 1024 and 65535.",
            port
        ));
    }

    let listener = bind(port).await.map_err(|e| match e.kind() {
            ErrorKind::AddrInUse => format!(
                "Port {} is already in use by another program. Choose another port.",
                port
            ),
            ErrorKind::PermissionDenied => format!(
                "This computer doesn't allow using port {}. Choose another port.",
                port
            ),
            _ => format!("Port {} can't be used: {}", port, e),
        })?;

    let cancel = CancellationToken::new();
    let released = CancellationToken::new();

    let router = mcp::router(
        host,
        RouterOptions {
            public_url: None,
            loopback_only: true,
            allow_private_urls: false,
            cancel: cancel.clone(),
        },
    );

    let listener = ReleasingListener {
        listener,
        _released: released.clone().drop_guard(),
    };
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(cancel.clone().cancelled_owned());
    let cancelled = cancel.clone();

    tasks.spawn(async move {
        tokio::select! {
            _ = server => {}
            _ = async {
                cancelled.cancelled().await;
                time::sleep(SHUTDOWN_TIMEOUT).await;
            } => println!("Stopping the MCP server without waiting for the remaining requests"),
        }
    });

    Ok(Server { cancel, released })
}

/// Tells when the socket is closed. The fields are dropped in this order.
struct ReleasingListener {
    listener: TcpListener,
    _released: DropGuard,
}

impl axum::serve::Listener for ReleasingListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        axum::serve::Listener::accept(&mut self.listener).await
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::{
            Mutex,
            atomic::{AtomicU16, Ordering},
        },
        time::Instant,
    };

    use async_runtime::block_on;
    use db::{
        db_context::setup_db,
        mcp_token_db,
        model::{McpAccess, User},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const LIST_TOOLS: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;

    /// Without a library no request may get past the token check.
    struct TestHost(Option<AppState>);

    impl McpHost for TestHost {
        fn app_state(&self) -> AppState {
            self.0.as_ref().expect("this test has no library").clone()
        }

        fn capabilities(&self) -> HostCapabilities {
            HostCapabilities::default()
        }

        fn library_changed(&self, _user_id: i64) {}
    }

    fn controller() -> McpController {
        McpController::new(Arc::new(TestHost(None)))
    }

    fn configuration(enabled: bool, port: u16) -> Configuration {
        Configuration {
            mcp_enabled: enabled,
            mcp_port: port,
            ..Default::default()
        }
    }

    /// A port that only this test uses. Not one the system picks for port 0: it also hands those to
    /// other tests and to outgoing connections, which would take the port while the server is stopped.
    fn free_port() -> u16 {
        static NEXT: AtomicU16 = AtomicU16::new(0);
        let first = 20000 + (std::process::id() % 500) as u16 * 20;

        loop {
            let port = first + NEXT.fetch_add(1, Ordering::Relaxed);

            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
    }

    fn running(port: u16) -> McpStatus {
        McpStatus {
            enabled: true,
            url: Some(format!("http://127.0.0.1:{}/mcp", port)),
            error: None,
        }
    }

    const STOPPED: McpStatus = McpStatus {
        enabled: false,
        url: None,
        error: None,
    };

    /// Waits until the last requested settings are applied.
    async fn settle(controller: &McpController) -> McpStatus {
        let mut changes = controller.state.subscribe();
        time::timeout(
            Duration::from_secs(2),
            changes.wait_for(|state| Some(state.requested) == state.applied),
        )
        .await
        .expect("settings were not applied in time")
        .unwrap();

        controller.status()
    }

    async fn read_response(mut stream: TcpStream) -> String {
        let mut response = String::new();
        time::timeout(
            Duration::from_secs(5),
            stream.read_to_string(&mut response),
        )
        .await
        .expect("no complete response in time")
        .unwrap();
        response
    }

    fn head(host: &str, extra_headers: &str) -> String {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n{}\r\n",
            host,
            LIST_TOOLS.len(),
            extra_headers
        )
    }

    async fn post(port: u16, host: &str, extra_headers: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream
            .write_all(format!("{}{}", head(host, extra_headers), LIST_TOOLS).as_bytes())
            .await
            .unwrap();
        read_response(stream).await
    }

    async fn library(dir: &Path) -> (AppState, String) {
        let db = setup_db(&dir.join("db.sqlite"), &dir.join("backups")).await;
        let (_, token) = mcp_token_db::create_token(&db, &User::default(), "test", McpAccess::Edit)
            .await
            .unwrap();

        let state = AppState {
            db: Arc::new(db),
            configuration: Mutex::new(Configuration {
                data_path: dir.to_str().unwrap().to_string(),
                ..Default::default()
            }),
            import_mutex: Default::default(),
            app_data_path: dir.to_str().unwrap().to_string(),
        };

        (state, format!("Authorization: Bearer {}\r\n", token))
    }

    #[test]
    fn off_until_enabled() {
        block_on(async {
            let controller = controller();
            let port = free_port();
            assert_eq!(controller.status(), STOPPED);

            controller.apply(&configuration(false, port));
            assert_eq!(settle(&controller).await, STOPPED);
            assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());

            controller.apply(&configuration(true, port));
            assert_eq!(settle(&controller).await, running(port));
            controller.stop().await;
        });
    }

    #[test]
    fn port_in_use_sets_error_status() {
        block_on(async {
            let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = occupied.local_addr().unwrap().port();
            let controller = controller();
            controller.apply(&configuration(true, port));

            let status = settle(&controller).await;
            assert!(status.enabled);
            assert_eq!(status.url, None);
            assert!(
                status
                    .error
                    .unwrap()
                    .starts_with(&format!("Port {} is already in use", port))
            );

            // Works again after choosing another port
            let other_port = free_port();
            controller.apply(&configuration(true, other_port));
            assert_eq!(settle(&controller).await, running(other_port));
            controller.stop().await;
        });
    }

    #[test]
    fn invalid_port_sets_error_status() {
        block_on(async {
            let controller = controller();

            for port in [0, 80, 1023] {
                controller.apply(&configuration(true, port));
                let status = settle(&controller).await;
                assert_eq!(status.url, None);
                assert!(status.error.unwrap().contains("between 1024 and 65535"));
            }

            controller.apply(&configuration(false, 80));
            assert_eq!(settle(&controller).await, STOPPED);
            controller.stop().await;
        });
    }

    #[test]
    fn unrelated_config_change_does_not_restart() {
        block_on(async {
            let controller = controller();
            let port = free_port();
            controller.apply(&configuration(true, port));
            settle(&controller).await;

            // A restart would close this connection
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let changes = controller.state.subscribe();

            controller.apply(&Configuration {
                zoom_level: 150,
                theme: String::from("other"),
                ..configuration(true, port)
            });
            time::sleep(Duration::from_millis(100)).await;

            assert!(!changes.has_changed().unwrap());
            let request = format!("{}{}", head("127.0.0.1", ""), LIST_TOOLS);
            stream.write_all(request.as_bytes()).await.unwrap();
            assert!(read_response(stream).await.starts_with("HTTP/1.1 401"));
            controller.stop().await;
        });
    }

    #[test]
    fn requests_without_token_or_from_elsewhere_are_refused() {
        block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (state, authorization) = library(dir.path()).await;
            let controller = McpController::new(Arc::new(TestHost(Some(state))));
            let port = free_port();
            controller.apply(&configuration(true, port));
            settle(&controller).await;

            let host = format!("127.0.0.1:{}", port);
            let origin = format!("{}Origin: https://evil.example\r\n", authorization);

            for (host, headers, status) in [
                (host.as_str(), "", "401"),
                (host.as_str(), authorization.as_str(), "200"),
                ("evil.example", authorization.as_str(), "403"),
                (host.as_str(), origin.as_str(), "403"),
            ] {
                let response = post(port, host, headers).await;
                assert!(
                    response.starts_with(&format!("HTTP/1.1 {}", status)),
                    "expected {}: {}",
                    status,
                    response
                );
            }

            controller.stop().await;
        });
    }

    #[test]
    fn quick_toggles_end_in_last_requested_state() {
        block_on(async {
            let controller = controller();
            let port = free_port();
            let other_port = free_port();

            for i in 0..50 {
                controller.apply(&configuration(i % 2 == 0, port));

                if i % 5 == 0 {
                    tokio::task::yield_now().await;
                }
            }

            controller.apply(&configuration(true, port));
            assert_eq!(settle(&controller).await, running(port));
            assert!(post(port, "127.0.0.1", "").await.starts_with("HTTP/1.1 401"));

            // The old socket has to be closed before the same port is opened again
            for _ in 0..200 {
                controller.apply(&configuration(false, port));
                assert_eq!(settle(&controller).await, STOPPED);
                controller.apply(&configuration(true, port));
                assert_eq!(settle(&controller).await, running(port));
            }

            controller.apply(&configuration(true, other_port));
            controller.apply(&configuration(true, port));
            controller.apply(&configuration(false, port));
            assert_eq!(settle(&controller).await, STOPPED);
            assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
            assert!(TcpStream::connect(("127.0.0.1", other_port)).await.is_err());
            controller.stop().await;
        });
    }

    #[test]
    fn restart_on_same_port_does_not_wait_for_running_call() {
        block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (state, authorization) = library(dir.path()).await;
            let controller = McpController::new(Arc::new(TestHost(Some(state))));
            let port = free_port();
            controller.apply(&configuration(true, port));
            settle(&controller).await;

            let (first, second) = LIST_TOOLS.split_at(10);
            let mut call = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let request = format!("{}{}", head("127.0.0.1", &authorization), first);
            call.write_all(request.as_bytes()).await.unwrap();
            time::sleep(Duration::from_millis(200)).await;

            let started = Instant::now();
            controller.apply(&configuration(false, port));
            assert_eq!(settle(&controller).await, STOPPED);
            controller.apply(&configuration(true, port));
            assert_eq!(settle(&controller).await, running(port));
            assert!(started.elapsed() < Duration::from_secs(1));

            call.write_all(second.as_bytes()).await.unwrap();
            assert!(read_response(call).await.starts_with("HTTP/1.1 200"));
            controller.stop().await;
        });
    }

    #[test]
    fn stop_waits_for_running_call_and_releases_port() {
        block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (state, authorization) = library(dir.path()).await;
            let controller = Arc::new(McpController::new(Arc::new(TestHost(Some(state)))));
            let port = free_port();
            controller.apply(&configuration(true, port));
            settle(&controller).await;

            let (first, second) = LIST_TOOLS.split_at(10);
            let mut call = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let request = format!("{}{}", head("127.0.0.1", &authorization), first);
            call.write_all(request.as_bytes()).await.unwrap();
            time::sleep(Duration::from_millis(200)).await;

            let stopping = controller.clone();
            let stop = async_runtime::spawn(async move { stopping.stop().await });
            time::sleep(Duration::from_millis(200)).await;
            assert!(!stop.inner().is_finished());

            call.write_all(second.as_bytes()).await.unwrap();
            assert!(read_response(call).await.starts_with("HTTP/1.1 200"));
            stop.await.unwrap();

            std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            assert_eq!(controller.status(), STOPPED);

            // Stopping twice is harmless, and nothing starts afterwards
            controller.stop().await;
            controller.apply(&configuration(true, port));
            time::sleep(Duration::from_millis(100)).await;
            assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
        });
    }

    #[test]
    fn stop_does_not_wait_forever() {
        block_on(async {
            let controller = controller();
            let port = free_port();
            controller.apply(&configuration(true, port));
            settle(&controller).await;

            // A request that never gets completed
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            stream.write_all(b"POST /mcp HTTP/1.1\r\nHost: ").await.unwrap();
            time::sleep(Duration::from_millis(100)).await;

            let started = Instant::now();
            controller.stop().await;
            assert!(started.elapsed() < SHUTDOWN_TIMEOUT + Duration::from_millis(500));
            std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        });
    }
}
