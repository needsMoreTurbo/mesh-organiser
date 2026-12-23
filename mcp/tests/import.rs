mod common;

use std::{
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header::{CONTENT_DISPOSITION, CONTENT_TYPE, LOCATION}},
    routing::get,
};
use common::{DESKTOP, SERVER, TestLibrary, TestResponse, TestServer, stl, write_zip};
use db::{group_db, label_db, label_keyword_db, mcp_token_db, model::User, model_db, user_db};
use futures::StreamExt;
use mcp::RouterOptions;
use serde_json::{Value, json};
use service::{
    ServiceError,
    download_file_service::download_file,
    safe_download::{download_file_from, is_public_address, model_file_name},
};

const HTML: &str = "<!DOCTYPE html><html><body>Log in to download</body></html>";

/// Websites to download from. Listens on all addresses of this computer, so that 127.0.0.2 leads here too.
struct Website {
    port: u16,
    /// How often /private.stl was requested
    private_hits: Arc<AtomicUsize>,
}

impl Website {
    async fn start(library: &TestLibrary) -> Self
    {
        let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let private_hits = Arc::new(AtomicUsize::new(0));
        let hits = private_hits.clone();

        let zip_path = library.file_path("website.zip");
        write_zip(&zip_path, &[("a.stl", stl(1.0)), ("folder/b.stl", stl(2.0)), ("readme.txt", "hi".into())]).await;
        let zip = std::fs::read(&zip_path).unwrap();

        let redirect = |to: String| get(move || async move { (StatusCode::FOUND, [(LOCATION, to)]) });

        let router = Router::new()
            .route("/My%20Model.stl", get(async || stl(3.0)))
            .route("/thingiverse/Knob%20v2.stl", get(async || stl(4.0)))
            .route("/files/set_of-two.zip", get(async move || zip))
            .route("/download", get(async || ([(CONTENT_DISPOSITION, "attachment; filename=\"../../Named.stl\"")], stl(5.0))))
            .route("/page", get(async || ([(CONTENT_TYPE, "text/html; charset=utf-8")], HTML)))
            .route("/page.stl", get(async || ([(CONTENT_TYPE, "text/html; charset=utf-8")], "<!-- cached -->")))
            .route("/login.stl", get(async || ([(CONTENT_TYPE, "application/octet-stream")], HTML)))
            .route("/manual.pdf", get(async || "%PDF"))
            .route("/empty.stl", get(async || ""))
            .route("/private.stl", get(async move || { hits.fetch_add(1, Ordering::SeqCst); stl(6.0) }))
            .route("/one-hop", redirect(String::from("/My%20Model.stl")))
            .route("/two-hops", redirect(String::from("/one-hop")))
            .route("/to-private", redirect(format!("http://127.0.0.2:{port}/private.stl")))
            .route("/two-hops-to-private", redirect(String::from("/to-private")))
            .route("/to-mapped", redirect(format!("http://[::ffff:127.0.0.2]:{port}/private.stl")))
            .route("/to-credentials", redirect(format!("http://user:pass@127.0.0.1:{port}/My%20Model.stl")))
            .route("/to-file", redirect(String::from("file:///etc/hosts.stl")))
            .route("/loop", redirect(String::from("/loop")));

        tokio::spawn(async move { axum::serve(listener, router).await });
        Website { port, private_hits }
    }

    fn url(&self, path: &str) -> String
    {
        format!("http://127.0.0.1:{}/{}", self.port, path)
    }
}

/// A server that may download from `Website`.
fn server_with_private_urls(library: &TestLibrary) -> TestServer
{
    library.start(SERVER, RouterOptions { allow_private_urls: true, ..Default::default() })
}

fn only_this_address(address: IpAddr) -> bool
{
    address == IpAddr::V4(Ipv4Addr::LOCALHOST)
}

fn message(error: ServiceError) -> String
{
    match error {
        ServiceError::InternalError(message) => message,
        error => panic!("not a message for the user: {error:?}"),
    }
}

async fn model_count(library: &TestLibrary, user: &User) -> usize
{
    model_db::get_model_count(&library.state.db, user, None).await.unwrap()
}

fn names(list: &Value) -> Vec<&str>
{
    let mut names: Vec<&str> =
        list["items"].as_array().unwrap().iter().map(|item| item["name"].as_str().or(item.as_str()).unwrap()).collect();
    names.sort();
    names
}

fn first_id(list: &Value) -> i64
{
    list["items"][0]["id"].as_i64().unwrap()
}

/// Finds a file in the temporary folders of the server.
fn find_temp_file(name: &str) -> Option<PathBuf>
{
    fn find(folder: &Path, name: &str) -> Option<PathBuf>
    {
        std::fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path()).find_map(|path| {
            if path.is_dir() { find(&path, name) } else { path.to_string_lossy().contains(name).then_some(path) }
        })
    }

    std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("mesh-organiser-mcp-"))
        .find_map(|path| find(&path, name))
}

// ---- Uploads ----

/// Returns the path of a new upload link.
async fn create_link(server: &TestServer, token: &str) -> String
{
    let link = server.tool_output(token, "create_upload_link", json!({})).await;
    let command = link["command"].as_str().unwrap();
    let start = command.find("/mcp/upload/").unwrap();
    command[start..].trim_end_matches('"').to_string()
}

fn part(name: &str, contents: &[u8]) -> Vec<u8>
{
    let head = format!(
        "--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    [head.as_bytes(), contents, b"\r\n"].concat()
}

fn upload_body(link: &str, body: Body) -> Request<Body>
{
    Request::post(link).header(CONTENT_TYPE, "multipart/form-data; boundary=boundary").body(body).unwrap()
}

fn upload(link: &str, files: &[(&str, &[u8])]) -> Request<Body>
{
    let mut body: Vec<u8> = files.iter().flat_map(|(name, contents)| part(name, contents)).collect();
    body.extend(b"--boundary--\r\n");
    upload_body(link, Body::from(body))
}

fn error_of(response: &TestResponse) -> String
{
    response.json()["error"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn upload_link_has_a_ready_command()
{
    let library = TestLibrary::new().await;
    let options = RouterOptions { public_url: Some("https://models.example.com/mesh/".into()), ..Default::default() };
    let server = library.start(SERVER, options);

    let link = server.tool_output(&library.alice.edit_token, "create_upload_link", json!({})).await;
    let command = link["command"].as_str().unwrap();

    assert!(command.starts_with("curl -F \"file=@/path/to/model.stl\" \"https://models.example.com/mesh/mcp/upload/"), "{command}");
    assert_eq!(link["valid_for_minutes"], 10);
    assert!(link["accepted_file_types"].as_array().unwrap().contains(&json!("3mf")));
}

#[tokio::test]
async fn upload_goes_to_ticket_owner()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let alice = model_count(&library, &library.alice.user).await;
    let link = create_link(&server, &library.bob.edit_token).await;

    // The token of someone else makes no difference
    let mut request = upload(&link, &[("my_new-part.stl", stl(7.0).as_bytes())]);
    request.headers_mut().insert("authorization", format!("Bearer {}", library.alice.edit_token).parse().unwrap());
    let response = server.send(request).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text);

    let summary = response.json();
    assert_eq!(names(&summary["imported"]), ["my new part"]);

    let model = library.model(&library.bob.user, first_id(&summary["imported"])).await.unwrap();
    assert_eq!(model.name, "my new part");
    assert_eq!(model_count(&library, &library.alice.user).await, alice);
    assert_eq!(server.changes(), [library.bob.user.id]);
    assert_eq!(find_temp_file("my_new-part"), None);
}

#[tokio::test]
async fn several_files_can_be_uploaded_together()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let zip_path = library.file_path("set.zip");
    write_zip(&zip_path, &[("a.stl", stl(1.0)), ("b.stl", stl(2.0))]).await;

    let link = create_link(&server, &library.alice.edit_token).await;
    let response = server
        .send(upload(&link, &[
            ("part.stl", stl(3.0).as_bytes()),
            ("part.stl", stl(4.0).as_bytes()),
            ("SET.ZIP", &std::fs::read(&zip_path).unwrap()),
            ("broken.zip", b"not a zip"),
        ]))
        .await;

    let summary = response.json();
    assert_eq!(names(&summary["imported"]), ["a", "b", "part", "part"]);
    assert_eq!(names(&summary["groups_created"]), ["SET"]);

    // What went well isn't lost because of the last file
    let failures = names(&summary["failures"]);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].starts_with("broken.zip: This file is damaged"), "{failures:?}");
}

#[tokio::test]
async fn upload_ticket_single_use()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;

    assert_eq!(server.send(upload(&link, &[("a.stl", stl(1.0).as_bytes())])).await.status, StatusCode::OK);

    let count = model_count(&library, &library.alice.user).await;
    let again = server.send(upload(&link, &[("b.stl", stl(2.0).as_bytes())])).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!(model_count(&library, &library.alice.user).await, count);

    let unknown = server.send(upload("/mcp/upload/unknown", &[("b.stl", stl(2.0).as_bytes())])).await;
    assert_eq!((unknown.status, unknown.text), (again.status, again.text));
}

#[tokio::test]
async fn concurrent_uploads_with_one_ticket_import_once()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;
    let count = model_count(&library, &library.alice.user).await;

    let uploads = (1..=8).map(|size| server.send(upload(&link, &[("a.stl", stl(size as f32).as_bytes())])));
    let responses = futures::future::join_all(uploads).await;

    assert_eq!(responses.iter().filter(|response| response.status == StatusCode::OK).count(), 1);
    assert_eq!(responses.iter().filter(|response| response.status == StatusCode::NOT_FOUND).count(), 7);
    assert_eq!(model_count(&library, &library.alice.user).await, count + 1);
}

#[tokio::test]
async fn expired_ticket_404()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(10 * 60 + 1)).await;
    tokio::time::resume();

    let response = server.send(upload(&link, &[("a.stl", stl(1.0).as_bytes())])).await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ticket_ends_with_the_token_or_the_user()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let db = &library.state.db;

    let alice = create_link(&server, &library.alice.edit_token).await;
    let bob = create_link(&server, &library.bob.edit_token).await;

    // Alice has a token for each access level, in that order
    let tokens = mcp_token_db::get_tokens(db, &library.alice.user).await.unwrap();
    mcp_token_db::delete_token(db, &library.alice.user, tokens[1].id).await.unwrap();
    user_db::delete_user(db, library.bob.user.id).await.unwrap();

    for link in [alice, bob] {
        let response = server.send(upload(&link, &[("a.stl", stl(1.0).as_bytes())])).await;
        assert_eq!(response.status, StatusCode::NOT_FOUND);
    }

    // The other tokens still work
    let link = create_link(&server, &library.alice.delete_token).await;
    assert_eq!(server.send(upload(&link, &[("a.stl", stl(1.0).as_bytes())])).await.status, StatusCode::OK);
}

#[tokio::test]
async fn upload_without_extension_400()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let count = model_count(&library, &library.alice.user).await;
    let link = create_link(&server, &library.alice.edit_token).await;

    for name in ["model", "", ".stl", "..", "photo.png", "model.stl.exe"] {
        let response = server.send(upload(&link, &[(name, stl(1.0).as_bytes())])).await;
        assert_eq!(response.status, StatusCode::BAD_REQUEST, "{name}");

        let error = error_of(&response);
        assert!(error.contains("stl, obj") && error.contains("not used up"), "{error}");
    }

    let no_file = "--boundary\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\nmodel.stl\r\n--boundary--\r\n";
    let response = server.send(upload_body(&link, Body::from(no_file))).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(error_of(&response).contains("Put an @"));

    let response = server.send(Request::post(&link).body(Body::from(stl(1.0))).unwrap()).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);

    // The first file is fine, so this uses up the link
    let response = server.send(upload(&link, &[("fine_file.stl", stl(1.0).as_bytes()), ("photo.png", b"png")])).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(error_of(&response).contains("used up, so create a new one"));

    assert_eq!(model_count(&library, &library.alice.user).await, count);
    assert_eq!(find_temp_file("fine_file"), None);
    assert!(server.changes().is_empty());
}

#[tokio::test]
async fn too_large_upload_is_refused_at_once()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;

    let mut request = upload(&link, &[("a.stl", stl(1.0).as_bytes())]);
    request.headers_mut().insert("content-length", (3u64 << 30).into());
    let response = server.send(request).await;

    assert_eq!(response.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(error_of(&response).contains("2 GiB"));
}

#[tokio::test]
async fn headers_without_an_end_are_refused_before_they_fill_the_memory()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;
    let head = b"--boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.stl\"\r\nX-Long: ".to_vec();

    for start in [head, b"no boundary at all".to_vec()] {
        let sent = Arc::new(AtomicUsize::new(0));
        let count = sent.clone();
        let filler = futures::stream::iter(0..512).map(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(vec![b'a'; 16 * 1024])
        });
        let body = futures::stream::iter([Ok::<_, std::io::Error>(start)]).chain(filler);

        let response = server.send(upload_body(&link, Body::from_stream(body))).await;
        assert_eq!(response.status, StatusCode::BAD_REQUEST);
        assert!(error_of(&response).contains("not used up"));

        // Out of 8 MiB
        assert!(sent.load(Ordering::SeqCst) <= 66, "{sent:?}");
    }

    // Files themselves can be larger than that, both in many parts and at once
    let mut contents = stl(1.0).into_bytes();
    contents.resize(5 * 1024 * 1024, b' ');
    let mut bytes = part("large.stl", &contents);
    bytes.extend(b"--boundary--\r\n");
    let parts: Vec<_> = bytes.chunks(16 * 1024).map(|part| Ok::<_, std::io::Error>(part.to_vec())).collect();

    let response = server.send(upload_body(&link, Body::from_stream(futures::stream::iter(parts)))).await;
    let id = first_id(&response.json()["imported"]);
    assert_eq!(library.model(&library.alice.user, id).await.unwrap().blob.size, contents.len() as i64);

    let link = create_link(&server, &library.alice.edit_token).await;
    let response = server.send(upload_body(&link, Body::from(bytes))).await;
    assert_eq!(first_id(&response.json()["already_in_library"]), id);
}

#[tokio::test]
async fn slow_uploads_end_after_half_an_hour()
{
    let library = TestLibrary::new().await;
    let server = Arc::new(library.server());
    let link = create_link(&server, &library.alice.edit_token).await;

    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let body = futures::stream::unfold(receiver, async |mut receiver| {
        receiver.recv().await.map(|chunk: Vec<u8>| (Ok::<_, std::io::Error>(chunk), receiver))
    });
    sender.send(part("slow_file.stl", b"solid")).unwrap();
    let response = tokio::spawn(async move { server.send(upload_body(&link, Body::from_stream(body))).await });

    // Never idle for a whole minute
    for seconds in (0..31 * 60).step_by(50) {
        assert!(!response.is_finished(), "{seconds}");
        let _ = sender.send(b"facet".to_vec());
        tokio::time::sleep(Duration::from_millis(50)).await;

        if seconds >= 30 * 60 {
            break;
        }

        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(50)).await;
        tokio::time::resume();
    }

    let response = response.await.unwrap();
    assert_eq!(response.status, StatusCode::REQUEST_TIMEOUT);
    assert!(error_of(&response).contains("30 minutes"));
    assert_eq!(find_temp_file("slow_file"), None);
}

#[tokio::test]
async fn upload_stays_in_its_folder_which_is_deleted_after_a_disconnect()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;

    // Sends the start of a file, and then nothing
    let start = part("../../../../../../tmp/escaped_file.stl", stl(1.0).as_bytes());
    let body = futures::stream::iter([Ok::<_, std::io::Error>(start)]).chain(futures::stream::pending());
    let request = upload_body(&link, Body::from_stream(body));

    let router = server.router.clone();
    let connection = tokio::spawn(async move { tower::ServiceExt::oneshot(router, request).await });

    let path = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match find_temp_file("escaped_file") {
                Some(path) => break path,
                None => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap();

    assert!(path.ends_with("0/escaped_file.stl"), "{path:?}");
    assert!(!Path::new("/tmp/escaped_file.stl").exists());
    // The web server deletes these when they are 5 minutes old
    assert!(!path.to_string_lossy().contains("meshorganiser_"));

    connection.abort();
    assert!(connection.await.unwrap_err().is_cancelled());
    assert_eq!(find_temp_file("escaped_file"), None);
}

#[tokio::test]
async fn no_upload_route_without_upload_links()
{
    let library = TestLibrary::new().await;
    let response = library.desktop().send(upload("/mcp/upload/unknown", &[("a.stl", b"")])).await;

    assert_eq!(response.status, StatusCode::NOT_FOUND);
    assert_eq!(response.text, "");
}

#[test]
fn names_of_uploads_are_made_safe()
{
    let long = format!("{}.stl", "é".repeat(500));

    for (name, expected) in [
        ("Boat.STL", Some("Boat.stl")),
        ("../../etc/boat.stl", Some("boat.stl")),
        ("C:\\models\\boat.3mf", Some("boat.3mf")),
        ("..\\..\\boat.stl", Some("boat.stl")),
        ("a:b*?\"<>|.stl", Some("a b.stl")),
        ("...hidden.stl", Some("hidden.stl")),
        ("boat .stl", Some("boat.stl")),
        ("bo\0a\nt.stl", Some("boat.stl")),
        ("NUL.stl", Some("_NUL.stl")),
        ("com1.old.stl", Some("_com1.old.stl")),
        ("nullable.stl", Some("nullable.stl")),
        ("🚀.stl", Some("🚀.stl")),
        ("", None),
        (".", None),
        ("..", None),
        ("boat", None),
        (".stl", None),
        ("/.stl", None),
        ("-_-.stl", None),
        ("boat.stl/", None),
        ("boat.stl.png", None),
    ] {
        assert_eq!(model_file_name(name).as_deref(), expected, "{name:?}");
    }

    assert!(model_file_name(&long).unwrap().len() <= 154);
}

// ---- URLs ----

#[tokio::test]
async fn url_import_adds_the_model()
{
    let library = TestLibrary::new().await;
    let website = Website::start(&library).await;
    let server = server_with_private_urls(&library);
    let token = &library.alice.edit_token;

    for (path, name, link) in [
        ("My%20Model.stl", "My Model", Some(website.url("My%20Model.stl"))),
        ("thingiverse/Knob%20v2.stl", "Knob v2", Some("https://www.thingiverse.com/".into())),
        ("download?token=secret", "Named", None),
    ] {
        let summary = server.tool_output(token, "import_from_url", json!({ "url": website.url(path) })).await;
        assert_eq!(names(&summary["imported"]), [name]);
        assert_eq!(summary["without_thumbnail"]["total"], 0);

        let model = library.model(&library.alice.user, first_id(&summary["imported"])).await.unwrap();
        assert_eq!((model.name.as_str(), model.link), (name, link));
    }

    assert_eq!(server.changes().len(), 3);
    assert_eq!(find_temp_file("Knob v2"), None);

    let page = "https://example.com/my-model";
    let arguments = json!({ "url": website.url("private.stl"), "link": page });
    let summary = server.tool_output(token, "import_from_url", arguments).await;
    let model = library.model(&library.alice.user, first_id(&summary["imported"])).await.unwrap();
    assert_eq!(model.link.as_deref(), Some(page));

    let arguments = json!({ "url": website.url("private.stl"), "link": "javascript:alert(1)" });
    assert!(server.tool_error(token, "import_from_url", arguments).await.contains("http://"));
}

#[tokio::test]
async fn private_literal_ip_refused()
{
    let library = TestLibrary::new().await;
    let website = Website::start(&library).await;
    let server = library.server();
    let token = &library.alice.edit_token;
    let count = model_count(&library, &library.alice.user).await;
    let port = website.port;

    for host in [
        "127.0.0.1", "127.0.0.1.", "127.1", "2130706433", "0x7f000001", "0177.0.0.1", "0.0.0.0", "localhost",
        "[::1]", "[::]", "[::ffff:127.0.0.1]", "[::ffff:7f00:1]", "[64:ff9b::127.0.0.1]", "[2002:7f00:1::]",
        "169.254.169.254", "10.0.0.1", "192.168.1.1", "[fd00:ec2::254]",
    ] {
        let url = format!("http://{host}:{port}/private.stl");
        let error = server.tool_error(token, "import_from_url", json!({ "url": url })).await;
        assert!(error.contains("private network"), "{host}: {error}");
    }

    for (url, expected) in [
        ("ftp://example.com/a.stl", "Only http"),
        ("file:///etc/a.stl", "Only http"),
        ("example.com/a.stl", "valid URL"),
        ("", "valid URL"),
        ("https://user:pass@example.com/a.stl", "username or password"),
    ] {
        let error = server.tool_error(token, "import_from_url", json!({ "url": url })).await;
        assert!(error.contains(expected), "{url}: {error}");
    }

    assert_eq!(website.private_hits.load(Ordering::SeqCst), 0);
    assert_eq!(model_count(&library, &library.alice.user).await, count);
}

#[test]
fn only_addresses_on_the_internet_are_public()
{
    for address in [
        "0.0.0.0", "0.1.2.3", "10.0.0.1", "100.64.0.1", "100.127.255.255", "127.0.0.1", "127.255.255.255", "169.254.169.254",
        "172.16.0.1", "172.31.255.255", "192.0.0.8", "192.0.2.1", "192.88.99.1", "192.168.0.1", "198.18.0.1", "198.19.255.255",
        "198.51.100.1", "203.0.113.1", "224.0.0.1", "239.255.255.255", "240.0.0.1", "255.255.255.255", "168.63.129.16",
        "::", "::1", "::127.0.0.1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "::ffff:169.254.169.254", "::ffff:0:127.0.0.1",
        "64:ff9b::10.0.0.1", "64:ff9b::169.254.169.254", "64:ff9b:1::8.8.8.8", "100::1", "2001::1", "2001:db8::1",
        "2002:7f00:1::", "2002:a00:1::", "3fff::1", "5f00::1", "fc00::1", "fd00:ec2::254", "fe80::1", "fec0::1", "ff02::1",
    ] {
        assert!(!is_public_address(address.parse().unwrap()), "{address}");
    }

    for address in [
        "1.1.1.1", "100.63.255.255", "100.128.0.1", "172.15.0.1", "172.32.0.1", "192.0.1.1", "198.17.0.1", "198.20.0.1",
        "223.255.255.255", "::ffff:8.8.8.8", "64:ff9b::8.8.8.8", "2001:4860:4860::8888", "2606:4700::1111", "2a00:1450::1",
    ] {
        assert!(is_public_address(address.parse().unwrap()), "{address}");
    }
}

#[tokio::test]
async fn redirect_to_private_refused()
{
    let library = TestLibrary::new().await;
    let website = Website::start(&library).await;
    let folder = tempfile::tempdir().unwrap();

    // Redirects between public addresses are followed
    let download = download_file_from(&website.url("two-hops"), only_this_address, folder.path()).await.unwrap();
    assert!(download.path.ends_with("My Model.stl"));

    for (path, expected) in [
        ("to-private", "private network"),
        ("two-hops-to-private", "private network"),
        ("to-mapped", "private network"),
        ("to-credentials", "username or password"),
        ("to-file", "302"),
        ("loop", "too many times"),
    ] {
        let result = download_file_from(&website.url(path), only_this_address, folder.path()).await;
        let error = message(result.err().unwrap_or_else(|| panic!("{path} was downloaded")));
        assert!(error.contains(expected), "{path}: {error}");
    }

    // A name is checked by the addresses it leads to
    let by_name = format!("http://localhost:{}/private.stl", website.port);
    let result = download_file_from(&by_name, |_| false, folder.path()).await;
    assert!(message(result.err().unwrap()).contains("private network"));

    assert_eq!(website.private_hits.load(Ordering::SeqCst), 0);
    download_file_from(&by_name, only_this_address, folder.path()).await.unwrap();
    assert_eq!(website.private_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn web_page_url_refused()
{
    let library = TestLibrary::new().await;
    let website = Website::start(&library).await;
    let server = server_with_private_urls(&library);
    let count = model_count(&library, &library.alice.user).await;

    for path in ["page", "page.stl", "login.stl", "manual.pdf", "empty.stl", "missing.stl"] {
        let error = server.tool_error(&library.alice.edit_token, "import_from_url", json!({ "url": website.url(path) })).await;
        let expected = match path {
            "empty.stl" => "empty",
            "missing.stl" => "404",
            _ => "not a model file",
        };
        assert!(error.contains(expected), "{path}: {error}");
    }

    assert_eq!(model_count(&library, &library.alice.user).await, count);
    assert!(server.changes().is_empty());
    assert_eq!(find_temp_file("login.stl"), None);
}

// The app itself uses this for links from websites
#[tokio::test]
async fn download_file_still_knows_the_names_of_websites()
{
    let library = TestLibrary::new().await;
    let website = Website::start(&library).await;

    for (path, filename, name, source) in [
        ("My%20Model.stl", None, "My%20Model.stl", None),
        ("My%20Model.stl", Some("a/b.stl"), "a b.stl", None),
        ("My%20Model.stl?makerworld&name=Cube.3mf", None, "Cube.3mf", Some("https://makerworld.com")),
        ("thingiverse/Knob%20v2.stl", None, "Knob v2.stl", Some("https://www.thingiverse.com/")),
        ("My%20Model.stl?nexprint&filename=%22Gear.stl%22", None, "Gear.stl", Some("https://www.nexprint.com/")),
        ("download", None, ".. .. Named.stl", None),
    ] {
        let download = download_file(&website.url(path), filename).await.unwrap();
        let file = Path::new(&download.path);
        assert_eq!(file.file_name().unwrap(), name, "{path}");
        assert_eq!(download.source_uri.as_deref(), source, "{path}");
        assert!(std::fs::read_to_string(file).unwrap().starts_with("solid"));
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn zip_import_creates_group()
{
    let library = TestLibrary::new().await;
    let website = Website::start(&library).await;
    let server = server_with_private_urls(&library);
    let arguments = json!({ "url": website.url("files/set_of-two.zip") });

    let summary = server.tool_output(&library.alice.edit_token, "import_from_url", arguments).await;

    assert_eq!(names(&summary["imported"]), ["a", "b"]);
    assert_eq!(names(&summary["groups_created"]), ["set of two"]);
    assert_eq!(names(&summary["skipped_files"]), ["readme.txt"]);
    assert_eq!(summary["failures"]["total"], 0);

    let model = library.model(&library.alice.user, first_id(&summary["imported"])).await.unwrap();
    assert_eq!(model.group.unwrap().id, first_id(&summary["groups_created"]));
}

// ---- Paths ----

async fn import_path(library: &TestLibrary, arguments: Value) -> Value
{
    library.desktop().tool_output(&library.alice.edit_token, "import_from_path", arguments).await
}

async fn import_path_error(library: &TestLibrary, path: &Path) -> String
{
    library.desktop().tool_error(&library.alice.edit_token, "import_from_path", json!({ "path": path })).await
}

#[tokio::test]
async fn duplicate_reported()
{
    let library = TestLibrary::new().await;
    let zip_path = library.file_path("again.zip");
    write_zip(&zip_path, &[("cube copy.stl", stl(10.0)), ("new.stl", stl(1.0))]).await;

    let single = import_path(&library, json!({ "path": library.write_stl("other name", 10.0) })).await;
    assert_eq!(single["imported"]["total"], 0);
    assert_eq!(single["already_in_library"], json!({ "total": 1, "items": [{ "id": library.cube_id, "name": "cube" }] }));

    // Another user has this one, which must stay a secret
    let secret = import_path(&library, json!({ "path": library.write_stl("mine", 30.0) })).await;
    assert_eq!(names(&secret["imported"]), ["mine"]);
    assert_eq!(secret["already_in_library"]["total"], 0);

    let zip = import_path(&library, json!({ "path": zip_path })).await;
    assert_eq!((names(&zip["imported"]), names(&zip["already_in_library"])), (vec!["new"], vec!["cube"]));
    let group_id = first_id(&zip["groups_created"]);

    // Both models already are in a group now, and that one is kept
    let again = import_path(&library, json!({ "path": zip_path })).await;
    assert_eq!((names(&again["imported"]), names(&again["already_in_library"])), (vec![], vec!["cube", "new"]));
    assert_eq!(again["groups_created"]["total"], 0);
    let cube = library.model(&library.alice.user, library.cube_id).await.unwrap();
    assert_eq!(cube.group.unwrap().id, group_id);
    assert_eq!(group_db::get_group_count(&library.state.db, &library.alice.user, false).await.unwrap(), 1);
}

#[tokio::test]
async fn originals_survive_import_from_path()
{
    let library = TestLibrary::new().await;
    library.state.configuration.lock().unwrap().default_enabled_delete_after_import = true;

    let folder = library.file_path("folder");
    std::fs::create_dir(&folder).unwrap();
    let zip_path = library.file_path("set.zip");
    write_zip(&zip_path, &[("a.stl", stl(1.0))]).await;
    let stl_path = library.write_stl("single", 2.0);
    std::fs::write(folder.join("b.stl"), stl(3.0)).unwrap();

    for path in [&zip_path, &stl_path, &folder] {
        let summary = import_path(&library, json!({ "path": path })).await;
        assert_eq!(summary["imported"]["total"], 1);
        assert_eq!(summary["uses_original_files"], false);

        let id = first_id(&summary["imported"]);
        assert_eq!(library.model(&library.alice.user, id).await.unwrap().blob.disk_path, None);
    }

    assert!(zip_path.is_file() && stl_path.is_file() && folder.join("b.stl").is_file());
}

#[tokio::test]
async fn import_as_path_setting_is_followed_for_paths_only()
{
    let library = TestLibrary::new().await;
    {
        let mut configuration = library.state.configuration.lock().unwrap();
        configuration.default_enabled_import_as_path = true;
        configuration.default_enabled_delete_after_import = true;
    }

    let path = library.write_stl("linked", 1.0);
    let summary = import_path(&library, json!({ "path": path })).await;
    assert_eq!(summary["uses_original_files"], true);
    let model = library.model(&library.alice.user, first_id(&summary["imported"])).await.unwrap();
    assert_eq!(model.blob.disk_path.as_deref(), path.to_str());
    assert!(path.is_file());

    // There is no original file to use for these, or it is about to be deleted
    let zip_path = library.file_path("set.zip");
    write_zip(&zip_path, &[("a.stl", stl(2.0))]).await;
    let zip = import_path(&library, json!({ "path": zip_path })).await;

    let server = library.server();
    let link = create_link(&server, &library.alice.edit_token).await;
    let upload = server.send(upload(&link, &[("b.stl", stl(3.0).as_bytes())])).await.json();

    for summary in [zip, upload] {
        assert_eq!(summary["uses_original_files"], false);
        let model = library.model(&library.alice.user, first_id(&summary["imported"])).await.unwrap();
        assert_eq!(model.blob.disk_path, None);
    }
}

#[tokio::test]
async fn folders_inside_a_folder_are_optional()
{
    let library = TestLibrary::new().await;
    let folder = library.file_path("Printer parts");
    std::fs::create_dir_all(folder.join("Extra_parts")).unwrap();
    std::fs::write(folder.join("a.stl"), stl(1.0)).unwrap();
    std::fs::write(folder.join("notes.txt"), "hi").unwrap();
    std::fs::write(folder.join("Extra_parts/a copy.stl"), stl(1.0)).unwrap();
    std::fs::write(folder.join("Extra_parts/b.stl"), stl(2.0)).unwrap();

    let summary = import_path(&library, json!({ "path": folder })).await;
    assert_eq!(names(&summary["imported"]), ["a"]);
    assert_eq!(names(&summary["groups_created"]), ["Printer parts"]);
    assert_eq!(names(&summary["skipped_files"]), ["notes.txt"]);

    let summary = import_path(&library, json!({ "path": folder, "recursive": true })).await;
    assert_eq!(names(&summary["imported"]), ["b"]);
    assert_eq!(names(&summary["groups_created"]), ["Extra parts"]);

    // Models that were in a group stay there
    let a = library.model(&library.alice.user, first_id(&summary["already_in_library"])).await.unwrap();
    assert_eq!(a.group.unwrap().name, "Printer parts");
}

#[tokio::test]
async fn paths_that_cannot_be_imported()
{
    let library = TestLibrary::new().await;
    let count = model_count(&library, &library.alice.user).await;

    let text = library.file_path("text.txt");
    let empty = library.file_path("empty.stl");
    let folder = library.file_path("folder");
    let zip = library.file_path("photos.zip");
    let damaged = library.file_path("damaged.zip");
    std::fs::write(&text, "text").unwrap();
    std::fs::write(&empty, "").unwrap();
    std::fs::create_dir(&folder).unwrap();
    write_zip(&zip, &[("a.png", "png".into())]).await;
    std::fs::write(&damaged, "PK").unwrap();

    for (path, expected) in [
        (Path::new("models/a.stl"), "has to be absolute"),
        (Path::new("~/a.stl"), "has to be absolute"),
        (&library.file_path("missing.stl"), "no file or folder"),
        (&text, "not a model file"),
        (&empty, "empty"),
        (&folder, "no model files directly in this folder"),
        (&zip, "no model files in this zip"),
        (&damaged, "damaged"),
    ] {
        let error = import_path_error(&library, path).await;
        assert!(error.contains(expected), "{path:?}: {error}");
        assert!(!error.contains(library.dir.path().to_str().unwrap()), "{error}");
    }

    assert_eq!(model_count(&library, &library.alice.user).await, count);
}

#[tokio::test]
async fn files_over_1_gib_are_refused()
{
    let library = TestLibrary::new().await;
    let folder = library.file_path("folder");
    let path = folder.join("huge.stl");
    std::fs::create_dir(&folder).unwrap();
    // Takes no space on the disk
    std::fs::File::create(&path).unwrap().set_len(1024 * 1024 * 1024 + 1).unwrap();

    let error = import_path_error(&library, &path).await;
    assert_eq!(error, "This file is too large. The limit is 1 GiB for each file");

    let error = import_path_error(&library, &folder).await;
    assert_eq!(error, "The file \"huge.stl\" in this folder is too large. The limit is 1 GiB for each file");
}

/// Changes 8 or 4 bytes a number of bytes after the last place where `signature` is.
fn patch(path: &Path, signature: &[u8], offset: usize, value: &[u8])
{
    let mut bytes = std::fs::read(path).unwrap();
    let start = bytes.windows(4).rposition(|window| window == signature).unwrap() + offset;
    bytes[start..start + value.len()].copy_from_slice(value);
    std::fs::write(path, bytes).unwrap();
}

/// An empty zip64 file that says it has this many files.
fn zip_claiming(entry_count: u64) -> Vec<u8>
{
    let mut bytes = b"PK\x06\x06".to_vec();
    bytes.extend([0; 20]);
    bytes.extend(entry_count.to_le_bytes());
    bytes.extend(entry_count.to_le_bytes());
    bytes.extend([0; 16]);
    bytes.extend(b"PK\x06\x07\0\0\0\0");
    bytes.extend([0; 8]);
    bytes.extend([1, 0, 0, 0]);
    bytes.extend(b"PK\x05\x06\0\0\0\0");
    bytes.extend([255; 12]);
    bytes.extend([0; 2]);
    bytes
}

// Opening this one without checks ends the whole program
#[tokio::test]
async fn hostile_3mf_in_a_zip_or_folder_is_harmless()
{
    let library = TestLibrary::new().await;
    let folder = library.file_path("folder");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("entries.3mf"), zip_claiming(1 << 40)).unwrap();

    let zip = library.file_path("nested.zip");
    let mut file = tokio::fs::File::create(&zip).await.unwrap();
    let mut writer = async_zip::tokio::write::ZipFileWriter::with_tokio(&mut file);
    let entry = async_zip::ZipEntryBuilder::new("inside.3mf".into(), async_zip::Compression::Deflate);
    writer.write_entry_whole(entry, &zip_claiming(1 << 41)).await.unwrap();
    writer.close().await.unwrap();
    tokio::io::AsyncWriteExt::flush(&mut file).await.unwrap();

    for path in [folder, zip] {
        let summary = import_path(&library, json!({ "path": path })).await;
        assert_eq!(summary["imported"]["total"], 1);
        assert_eq!(summary["without_thumbnail"]["total"], 1);

        let arguments = json!({ "model_id": first_id(&summary["imported"]) });
        let model = library.desktop().tool_output(&library.alice.edit_token, "get_model", arguments).await;
        assert!(model.to_string().contains("No print settings could be read"), "{model}");
    }
}

#[tokio::test]
async fn zips_with_too_many_files_are_refused()
{
    let library = TestLibrary::new().await;
    let path = library.file_path("many.zip");
    let names: Vec<String> = (0..20_001).map(|i| format!("{i}.png")).collect();
    let entries: Vec<(&str, String)> = names.iter().map(|name| (name.as_str(), String::new())).collect();
    write_zip(&path, &entries).await;

    let error = import_path_error(&library, &path).await;
    assert!(error.contains("more than 20000 files"), "{error}");
}

#[tokio::test]
async fn zips_that_lie_about_their_size_are_refused()
{
    let library = TestLibrary::new().await;
    let count = model_count(&library, &library.alice.user).await;

    for name in ["entries.zip", "entries.3mf"] {
        let path = library.file_path(name);
        std::fs::write(&path, zip_claiming(1 << 40)).unwrap();
        let error = import_path_error(&library, &path).await;
        assert!(error.contains("damaged"), "{error}");
    }

    // The uncompressed size is 24 bytes into the last record about a file
    for (size, expected) in [(u32::MAX - 1, "too large"), (10, "damaged")] {
        let path = library.file_path("size.zip");
        write_zip(&path, &[("a.stl", stl(1.0))]).await;
        patch(&path, b"PK\x01\x02", 24, &size.to_le_bytes());
        let error = import_path_error(&library, &path).await;
        assert!(error.contains(expected), "{size}: {error}");
    }

    assert_eq!(model_count(&library, &library.alice.user).await, count);
}

#[tokio::test]
async fn model_without_thumbnail_is_still_imported()
{
    let library = TestLibrary::new().await;
    let path = library.file_path("garbage.stl");
    std::fs::write(&path, "this is not a model").unwrap();

    let summary = import_path(&library, json!({ "path": path })).await;
    assert_eq!(names(&summary["imported"]), ["garbage"]);
    assert_eq!(summary["without_thumbnail"], summary["imported"]);
}

#[tokio::test]
async fn long_lists_are_cut_off()
{
    let library = TestLibrary::new().await;
    let path = library.file_path("many.zip");
    let names: Vec<String> = (0..150).map(|i| format!("photo {i}.png")).collect();
    let mut entries: Vec<(&str, String)> = names.iter().map(|name| (name.as_str(), "png".into())).collect();
    entries.push(("a.stl", stl(1.0)));
    write_zip(&path, &entries).await;

    let summary = import_path(&library, json!({ "path": path })).await;
    assert_eq!(summary["skipped_files"]["total"], 150);
    assert_eq!(summary["skipped_files"]["items"].as_array().unwrap().len(), 100);
}

#[tokio::test]
async fn label_keywords_apply_to_imports()
{
    let library = TestLibrary::new().await;
    let user = &library.alice.user;
    let label_id = label_db::add_label(&library.state.db, user, "Boats", 0xFF0000, None).await.unwrap();
    label_keyword_db::set_keywords_for_label(&library.state.db, user, label_id, vec!["benchy".into()], None).await.unwrap();

    let summary = import_path(&library, json!({ "path": library.write_stl("small-benchy", 1.0) })).await;
    let model = library.model(user, first_id(&summary["imported"])).await.unwrap();
    assert_eq!(model.labels.iter().map(|label| label.id).collect::<Vec<_>>(), [label_id]);
}

#[tokio::test]
async fn waits_for_another_import_but_not_forever()
{
    let library = TestLibrary::new().await;
    let server = Arc::new(library.desktop());
    let path = library.write_stl("late", 1.0);
    let token = library.alice.edit_token.clone();
    let lock = library.state.import_mutex.clone().lock_owned().await;

    let call = |server: Arc<TestServer>, token: String, path: PathBuf| {
        tokio::spawn(async move { server.call_tool(&token, "import_from_path", json!({ "path": path })).await })
    };

    let refused = call(server.clone(), token.clone(), path.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!refused.is_finished());

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();

    let result = refused.await.unwrap();
    assert_eq!(result["isError"], true);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Another import is running"));

    // What is wrong with a file is told right away
    let error = import_path_error(&library, Path::new("/missing.stl")).await;
    assert!(error.contains("no file or folder"), "{error}");

    // Uploaded files would be lost, so an upload waits for longer
    let web = Arc::new(library.server());
    let link = create_link(&web, &token).await;
    let waiting = {
        let web = web.clone();
        tokio::spawn(async move { web.send(upload(&link, &[("b.stl", stl(2.0).as_bytes())])).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5 * 60)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());

    drop(lock);
    assert_eq!(waiting.await.unwrap().status, StatusCode::OK);
}

#[tokio::test]
async fn misspelt_parameters_are_errors()
{
    let library = TestLibrary::new().await;
    let server = library.start(DESKTOP, RouterOptions::default());
    let arguments = json!({ "path": library.write_stl("a", 1.0), "recursiv": true });

    let error = server.tool_error(&library.alice.edit_token, "import_from_path", arguments).await;
    assert!(error.contains("recursiv"), "{error}");
}
