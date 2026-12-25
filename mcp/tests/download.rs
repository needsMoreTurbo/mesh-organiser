mod common;

use std::{path::PathBuf, time::Duration};

use async_zip::base::read::mem::ZipFileReader;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
    response::Response,
};
use common::{SERVER, TestLibrary, TestServer, stl};
use db::{mcp_token_db, model::Model, model_db};
use futures::StreamExt;
use mcp::RouterOptions;
use serde_json::{Value, json};
use service::export_service::get_model_path_for_blob;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tower::ServiceExt;

async fn create_command(server: &TestServer, token: &str, ids: &[i64]) -> String
{
    let link = server.tool_output(token, "create_download_link", json!({ "model_ids": ids })).await;
    link["command"].as_str().unwrap().to_string()
}

/// Returns the path of a new download link.
async fn create_link(server: &TestServer, token: &str, ids: &[i64]) -> String
{
    let command = create_command(server, token, ids).await;
    command[command.find("/mcp/download/").unwrap()..].trim_end_matches('"').to_string()
}

/// The body is still being made, unlike with `TestServer::send`.
async fn start(server: &TestServer, method: Method, link: &str) -> Response
{
    let request = Request::builder().method(method).uri(link).body(Body::empty()).unwrap();
    server.router.clone().oneshot(request).await.unwrap()
}

async fn get(server: &TestServer, link: &str) -> Response
{
    start(server, Method::GET, link).await
}

async fn bytes(response: Response) -> Vec<u8>
{
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec()
}

/// The names and contents of the files in a zip.
async fn unzip(bytes: Vec<u8>) -> Vec<(String, String)>
{
    let zip = ZipFileReader::new(bytes).await.unwrap();
    let mut files = Vec::new();

    for index in 0..zip.file().entries().len() {
        let mut entry = zip.reader_with_entry(index).await.unwrap();
        let name = entry.entry().filename().as_str().unwrap().to_string();
        let mut contents = Vec::new();
        entry.read_to_end_checked(&mut contents).await.unwrap();
        files.push((name, String::from_utf8_lossy(&contents).into_owned()));
    }

    files
}

async fn add_model(library: &TestLibrary, name: &str, size: f32) -> i64
{
    library.import(&library.alice.user, &library.write_stl(name, size)).await[0]
}

async fn alice_model(library: &TestLibrary, id: i64) -> Model
{
    library.model(&library.alice.user, id).await.unwrap()
}

async fn rename(library: &TestLibrary, id: i64, name: &str)
{
    let model = alice_model(library, id).await;
    model_db::edit_model(&library.state.db, &library.alice.user, id, name, None, None, model.flags, None).await.unwrap();
}

async fn delete(library: &TestLibrary, id: i64)
{
    model_db::delete_models(&library.state.db, &library.alice.user, &[id]).await.unwrap();
}

async fn stored_file(library: &TestLibrary, id: i64) -> PathBuf
{
    get_model_path_for_blob(&alice_model(library, id).await.blob, &library.state)
}

/// The file can still be opened and read, but it turns out to be wrong at the very end.
async fn damage(library: &TestLibrary, id: i64)
{
    let path = stored_file(library, id).await;
    let mut contents = std::fs::read(&path).unwrap();
    let directory = contents.windows(4).rposition(|bytes| bytes == b"PK\x01\x02").unwrap();
    contents[directory + 16] ^= 1;
    std::fs::write(path, contents).unwrap();
}

/// Too large for the buffers between the server and a client that doesn't read.
fn large_stl() -> String
{
    let line = "facet normal 0 0 0\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\n";
    format!("solid large\n{}endsolid large\n", line.repeat(400_000))
}

async fn add_large_model(library: &TestLibrary) -> i64
{
    let path = library.file_path("large.stl");
    std::fs::write(&path, large_stl()).unwrap();
    library.import(&library.alice.user, &path).await[0]
}

/// Listens on a real port, and returns its address.
async fn listen(server: &TestServer) -> String
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let router = server.router.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    address
}

async fn connect(address: &str, link: &str) -> TcpStream
{
    let mut connection = TcpStream::connect(address).await.unwrap();
    let request = format!("GET {link} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    connection.write_all(request.as_bytes()).await.unwrap();
    connection
}

#[tokio::test]
async fn single_model_downloads_unzipped()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.read_token, &[library.cube_id, library.cube_id]).await;

    // The library keeps it in a zip file
    assert!(stored_file(&library, library.cube_id).await.to_str().unwrap().ends_with(".stl.zip"));

    let response = get(&server, &link).await;
    let header = |name: &str| response.headers()[name].to_str().unwrap().to_string();
    assert_eq!(header("content-disposition"), format!("attachment; filename=\"model-{}.stl\"", library.cube_id));
    assert_eq!(header("content-type"), "application/octet-stream");
    assert_eq!(header("cache-control"), "no-store");
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(header("content-length"), stl(10.0).len().to_string());
    assert_eq!(bytes(response).await, stl(10.0).as_bytes());

    // A 3MF file is a zip itself and stays as it is
    let link = create_link(&server, &library.alice.read_token, &[library.plate_id]).await;
    let original = std::fs::read(library.file_path("plate.3mf")).unwrap();
    assert_eq!(bytes(get(&server, &link).await).await, original);
}

#[tokio::test]
async fn several_models_come_as_zip()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.read_token, &[library.plate_id, library.cube_id]).await;

    let response = get(&server, &link).await;
    assert_eq!(response.headers()["content-disposition"], "attachment; filename=\"models.zip\"");
    assert_eq!(response.headers()["content-type"], "application/octet-stream");

    let files = unzip(bytes(response).await).await;
    assert_eq!(files.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["plate.3mf", "cube.stl"]);
    assert_eq!(files[1].1, stl(10.0));
}

#[tokio::test]
async fn same_names_in_zip_are_kept_apart()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let mut ids = Vec::new();

    for (name, size) in [("a", 1.0), ("b", 2.0), ("c", 3.0), ("d", 4.0)] {
        ids.push(add_model(&library, name, size).await);
    }

    rename(&library, ids[1], "A").await;
    rename(&library, ids[2], "../../a").await;
    rename(&library, ids[3], "häns\n<ü>").await;

    let link = create_link(&server, &library.alice.read_token, &ids).await;
    let files = unzip(bytes(get(&server, &link).await).await).await;

    assert_eq!(files, [
        ("a.stl".into(), stl(1.0)),
        ("A_1.stl".into(), stl(2.0)),
        ("a_2.stl".into(), stl(3.0)),
        ("häns ü.stl".into(), stl(4.0)),
    ]);
}

#[tokio::test]
async fn link_works_once()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.read_token, &[library.cube_id]).await;
    bytes(get(&server, &link).await).await;

    let request = |link: &str| Request::get(link).body(Body::empty()).unwrap();
    let again = server.send(request(&link)).await;
    let unknown = server.send(request("/mcp/download/unknown")).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    assert_eq!((unknown.status, unknown.text), (again.status, again.text));
}

#[tokio::test]
async fn simultaneous_requests_download_once()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.read_token, &[library.cube_id]).await;

    // Ending the bodies only later, so that no request can go first and be done before the others start
    let responses = futures::future::join_all((0..8).map(|_| get(&server, &link))).await;

    assert_eq!(responses.iter().filter(|response| response.status() == StatusCode::OK).count(), 1);
    assert!(responses.iter().all(|response| {
        [StatusCode::OK, StatusCode::NOT_FOUND, StatusCode::TOO_MANY_REQUESTS].contains(&response.status())
    }));
}

#[tokio::test]
async fn expired_link_404()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.read_token, &[library.cube_id]).await;

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(10 * 60 + 1)).await;
    tokio::time::resume();

    assert_eq!(get(&server, &link).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn head_does_not_use_up_link()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = create_link(&server, &library.alice.read_token, &[library.cube_id]).await;

    for method in [Method::HEAD, Method::POST, Method::OPTIONS] {
        let response = start(&server, method, &link).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert!(response.headers()["allow"].to_str().unwrap().contains("GET"));
    }

    assert_eq!(bytes(get(&server, &link).await).await, stl(10.0).as_bytes());
}

#[tokio::test]
async fn revoked_read_token_ends_link()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let db = &library.state.db;

    // Leaves only the read-only one, which comes first
    let tokens = mcp_token_db::get_tokens(db, &library.alice.user).await.unwrap();
    for token in &tokens[1..] {
        mcp_token_db::delete_token(db, &library.alice.user, token.id).await.unwrap();
    }

    let links = [
        create_link(&server, &library.alice.read_token, &[library.cube_id]).await,
        create_link(&server, &library.alice.read_token, &[library.cube_id]).await,
    ];
    assert_eq!(get(&server, &links[0]).await.status(), StatusCode::OK);

    mcp_token_db::delete_token(db, &library.alice.user, tokens[0].id).await.unwrap();
    assert_eq!(get(&server, &links[1]).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn upload_link_cannot_download()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let link = server.tool_output(&library.alice.edit_token, "create_upload_link", json!({})).await;
    let command = link["command"].as_str().unwrap();
    let upload = command[command.find("/mcp/upload/").unwrap()..].trim_end_matches('"').to_string();
    let download = create_link(&server, &library.alice.edit_token, &[library.cube_id]).await;

    let as_download = get(&server, &upload.replace("upload", "download")).await;
    assert_eq!(as_download.status(), StatusCode::NOT_FOUND);

    let send_file = async |link: &str| {
        let body = format!(
            "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"new.stl\"\r\n\r\n{}\r\n--x--\r\n",
            stl(99.0)
        );
        let request = Request::post(link).header("content-type", "multipart/form-data; boundary=x").body(Body::from(body));
        server.send(request.unwrap()).await.status
    };

    assert_eq!(send_file(&download.replace("download", "upload")).await, StatusCode::NOT_FOUND);

    // Neither attempt used up the link
    assert_eq!(get(&server, &download).await.status(), StatusCode::OK);
    assert_eq!(send_file(&upload).await, StatusCode::OK);
}

#[tokio::test]
async fn foreign_id_gets_no_link()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;

    let ids = json!({ "model_ids": [library.cube_id, library.secret_id, 9999] });
    let error = server.tool_error(token, "create_download_link", ids).await;
    assert!(error.contains(&format!("{}, 9999", library.secret_id)), "{error}");
    assert!(!error.contains("/mcp/download/"));

    for ids in [Vec::new(), (0..101).collect::<Vec<i64>>()] {
        server.tool_error(token, "create_download_link", json!({ "model_ids": ids })).await;
    }
}

#[tokio::test]
async fn deleted_model_is_left_out()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    let newest = add_model(&library, "newest", 1.0).await;

    let single = create_link(&server, token, &[newest]).await;
    let several = create_link(&server, token, &[library.cube_id, newest]).await;

    delete(&library, newest).await;
    // Gets the id of the deleted model, which must not make the links lead to this one
    assert_eq!(add_model(&library, "other", 2.0).await, newest);

    assert_eq!(get(&server, &single).await.status(), StatusCode::NOT_FOUND);

    // Still a zip file, because that is what the command saves it as
    let files = unzip(bytes(get(&server, &several).await).await).await;
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].0, "not_included.txt");
    assert!(files[0].1.contains(&format!("Model {newest}: it is no longer in the library")), "{}", files[0].1);
    assert_eq!(files[1], ("cube.stl".into(), stl(10.0)));
}

#[tokio::test]
async fn missing_files_are_listed()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    std::fs::remove_file(stored_file(&library, library.plate_id).await).unwrap();

    let link = create_link(&server, token, &[library.plate_id]).await;
    assert_eq!(get(&server, &link).await.status(), StatusCode::NOT_FOUND);

    let link = create_link(&server, token, &[library.plate_id, library.cube_id]).await;
    let files = unzip(bytes(get(&server, &link).await).await).await;
    assert_eq!(files[0].0, "not_included.txt");
    assert!(files[0].1.contains(&format!("Model {} (plate.3mf): its file is missing", library.plate_id)), "{}", files[0].1);
    assert!(!files[0].1.contains(library.dir.path().to_str().unwrap()));
    assert_eq!(files[1], ("cube.stl".into(), stl(10.0)));
}

#[tokio::test]
async fn failure_midway_breaks_the_connection()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let address = listen(&server).await;
    let large_id = add_large_model(&library).await;
    let good = create_link(&server, &library.alice.read_token, &[library.cube_id, library.plate_id]).await;

    let receive = async |link: String| {
        let mut response = Vec::new();
        let mut connection = connect(&address, &link).await;

        // The connection can also be reset, in which case everything until then is kept
        tokio::time::timeout(Duration::from_secs(60), async {
            let mut buffer = vec![0; 64 * 1024];
            while let Ok(length) = connection.read(&mut buffer).await && length > 0 {
                response.extend_from_slice(&buffer[..length]);
                if response.ends_with(b"\r\n0\r\n\r\n") {
                    break;
                }
            }
        })
        .await
        .expect("the connection stayed open");

        assert!(response.starts_with(b"HTTP/1.1 200 OK"));
        response
    };

    // This is how a complete response ends
    assert!(receive(good).await.ends_with(b"\r\n0\r\n\r\n"));

    for ids in [vec![large_id], vec![library.cube_id, large_id, library.plate_id]] {
        let link = create_link(&server, &library.alice.read_token, &ids).await;
        if ids.len() == 1 {
            damage(&library, large_id).await;
        }

        let response = receive(link).await;
        // What was still in a buffer is lost, which can be all of the zip file as it is small
        assert!(response.len() > 10_000 || ids.len() > 1, "{}", response.len());
        assert!(!response.ends_with(b"0\r\n\r\n"));

        // Also visible when a proxy doesn't pass on that the connection broke off
        if ids.len() == 1 {
            let headers_end = response.windows(4).position(|bytes| bytes == b"\r\n\r\n").unwrap() + 4;
            let headers = String::from_utf8_lossy(&response[..headers_end]).to_lowercase();
            assert!(headers.contains(&format!("content-length: {}\r\n", large_stl().len())), "{headers}");
            assert!(response.len() - headers_end < large_stl().len());
        }
    }
}

#[tokio::test]
async fn a_file_that_cannot_be_opened_does_not_use_up_the_link()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let path = stored_file(&library, library.cube_id).await;
    let contents = std::fs::read(&path).unwrap();
    let link = create_link(&server, &library.alice.read_token, &[library.cube_id]).await;

    std::fs::write(&path, "not a zip").unwrap();
    assert_eq!(get(&server, &link).await.status(), StatusCode::INTERNAL_SERVER_ERROR);

    std::fs::write(&path, contents).unwrap();
    assert_eq!(bytes(get(&server, &link).await).await, stl(10.0).as_bytes());
}

#[tokio::test]
async fn third_download_has_to_wait()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    let large_id = add_large_model(&library).await;
    let link = async || create_link(&server, token, &[large_id]).await;

    let first = get(&server, &link().await).await;
    let second = get(&server, &link().await).await;
    let third = link().await;
    assert_eq!((first.status(), second.status()), (StatusCode::OK, StatusCode::OK));
    assert_eq!(get(&server, &third).await.status(), StatusCode::TOO_MANY_REQUESTS);

    // Everyone has their own limit
    let bob = create_link(&server, &library.bob.read_token, &[library.secret_id]).await;
    assert_eq!(get(&server, &bob).await.status(), StatusCode::OK);

    // Unfinished downloads don't keep others from using the library
    server.tool_output(&library.alice.edit_token, "update_models", json!({
        "models": [{ "id": library.cube_id, "name": "renamed" }]
    }))
    .await;

    drop(first);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);

    let third = loop {
        let response = get(&server, &third).await;

        if response.status() != StatusCode::TOO_MANY_REQUESTS || std::time::Instant::now() > deadline {
            break response;
        }

        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(third.status(), StatusCode::OK);

    // One that ends normally counts no longer either
    bytes(second).await;
    assert_eq!(get(&server, &link().await).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn disconnected_clients_free_their_place()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let address = listen(&server).await;
    let large_id = add_large_model(&library).await;
    let link = async || create_link(&server, &library.alice.read_token, &[large_id]).await;

    let mut connections = Vec::new();
    for _ in 0..2 {
        let mut connection = connect(&address, &link().await).await;
        connection.read_exact(&mut [0; 1000]).await.unwrap();
        connections.push(connection);
    }

    let third = link().await;
    assert_eq!(get(&server, &third).await.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(connections);

    let mut status = StatusCode::TOO_MANY_REQUESTS;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        status = get(&server, &third).await.status();
        if status != StatusCode::TOO_MANY_REQUESTS {
            break;
        }
    }
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn large_files_arrive_in_small_parts()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let id = add_large_model(&library).await;
    let link = create_link(&server, &library.alice.read_token, &[id]).await;

    let mut stream = get(&server, &link).await.into_body().into_data_stream();
    let mut contents = Vec::new();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        assert!(chunk.len() <= 64 * 1024);
        contents.extend_from_slice(&chunk);
    }

    assert!(contents == large_stl().as_bytes());
}

#[tokio::test]
async fn command_never_contains_model_name()
{
    let library = TestLibrary::new().await;
    let options = RouterOptions { public_url: Some("https://models.example.com/mesh/".into()), ..Default::default() };
    let server = library.start(SERVER, options);
    let token = &library.alice.read_token;
    rename(&library, library.cube_id, "evil\"; $(touch pwned) #").await;

    let single = create_command(&server, token, &[library.cube_id]).await;
    let several = create_command(&server, token, &[library.cube_id, library.plate_id]).await;

    for (command, name) in [(single, format!("model-{}.stl", library.cube_id)), (several, "models.zip".into())] {
        let start = format!("curl -f -o \"{name}\" \"https://models.example.com/mesh/mcp/download/");
        let secret = command.strip_prefix(&start).unwrap_or_else(|| panic!("{command}")).strip_suffix('"').unwrap();
        assert_eq!(secret.len(), 64);
        assert!(secret.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    let output: Value =
        server.tool_output(token, "create_download_link", json!({ "model_ids": [library.cube_id] })).await;
    assert!(!output.to_string().contains("evil"));
    assert_eq!(output["valid_for_minutes"], 10);
}

#[tokio::test]
async fn desktop_has_no_download_route()
{
    let library = TestLibrary::new().await;
    let server = library.desktop();
    let response = get(&server, "/mcp/download/unknown").await;

    // Not the answer of the route itself, which explains what happened
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(to_bytes(response.into_body(), usize::MAX).await.unwrap().is_empty());

    let ids = json!({ "model_ids": [library.cube_id] });
    let error = server.tool_error(&library.alice.delete_token, "create_download_link", ids).await;
    assert!(error.contains("not available"), "{error}");
}
