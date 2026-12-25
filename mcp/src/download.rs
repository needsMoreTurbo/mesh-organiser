//! The route for downloads through one-time links.
//!
//! Files go from the disk into the response in small pieces, which are only made when the client takes them. Everything
//! happens inside the response body, so nothing is left running once the client disconnects.

use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_zip::{
    Compression, ZipEntryBuilder,
    base::read::WithoutEntry,
    tokio::{read::ZipEntryReader, write::ZipFileWriter},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{self, State},
    http::{
        StatusCode,
        header::{ALLOW, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
    },
    response::{IntoResponse, Response},
    routing::get,
};
use db::{
    model::{FileType, Model, User},
    model_db,
};
use futures::{FutureExt, StreamExt, stream};
use serde_json::json;
use service::{AppState, ServiceError, export_service::get_model_path_for_blob, open_zip};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream},
};
use tokio_util::{
    compat::{Compat, FuturesAsyncReadCompatExt, FuturesAsyncWriteCompatExt},
    io::ReaderStream,
};

use crate::{
    Shared,
    export_flow::unique_names,
    tickets::{LINK_IS_GONE, Purpose, get_owner},
};

pub(crate) const DOWNLOAD_PATH: &str = "/mcp/download";
pub(crate) const ZIP_NAME: &str = "models.zip";

const MAX_DOWNLOADS_PER_USER: usize = 2;
/// How much of a download is kept in memory while the client isn't ready for it
const BUFFER_BYTES: usize = 64 * 1024;
/// Never the name of a model in the zip, as those end in the type of a model
const NOT_INCLUDED_NAME: &str = "not_included.txt";

/// None for a type of file that can't be downloaded. The model's own name isn't used, because this ends up in a command.
pub(crate) fn single_file_name(model: &Model) -> Option<String>
{
    let file_type = model.blob.to_file_type().from_zip();

    (file_type != FileType::Unknown).then(|| format!("model-{}.{}", model.id, file_type.to_extension()))
}

/// How many downloads are running for each user.
#[derive(Default)]
pub(crate) struct DownloadSlots(Arc<Mutex<HashMap<i64, usize>>>);

impl DownloadSlots {
    fn take(&self, user_id: i64) -> Option<DownloadSlot>
    {
        let mut running = self.0.lock().unwrap();
        let count = running.entry(user_id).or_default();

        if *count >= MAX_DOWNLOADS_PER_USER {
            return None;
        }

        *count += 1;
        Some(DownloadSlot { running: self.0.clone(), user_id })
    }
}

/// Free again when this is dropped.
struct DownloadSlot {
    running: Arc<Mutex<HashMap<i64, usize>>>,
    user_id: i64,
}

impl Drop for DownloadSlot {
    fn drop(&mut self)
    {
        let mut running = self.running.lock().unwrap();

        if let Some(count) = running.get_mut(&self.user_id) {
            *count -= 1;

            if *count == 0 {
                running.remove(&self.user_id);
            }
        }
    }
}

struct DownloadError {
    status: StatusCode,
    message: &'static str,
}

impl DownloadError {
    // The same for every reason, so that it doesn't reveal which links have existed
    fn link_is_gone() -> Self
    {
        DownloadError { status: StatusCode::NOT_FOUND, message: LINK_IS_GONE }
    }

    fn files_missing() -> Self
    {
        DownloadError {
            status: StatusCode::NOT_FOUND,
            message: "The files of these models are missing from the library, or are of a type that can't be downloaded",
        }
    }

    fn too_many() -> Self
    {
        DownloadError {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: "Two downloads are already running. The link was not used up, so try again when one is done",
        }
    }

    fn internal(detail: impl Debug) -> Self
    {
        eprintln!("Download from MCP failed: {:?}", detail);
        DownloadError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "Something went wrong in Mesh Organiser. Its log has the details",
        }
    }
}

impl IntoResponse for DownloadError {
    fn into_response(self) -> Response
    {
        (self.status, [(CACHE_CONTROL, "no-store")], Json(json!({ "error": self.message }))).into_response()
    }
}

/// Needs no access token, as the ticket in the link decides whose models these are.
pub(crate) fn download_router(shared: Arc<Shared>) -> Router
{
    // Without its own handler, HEAD would run the one of GET and use up the link
    let head = async || (StatusCode::METHOD_NOT_ALLOWED, [(ALLOW, "GET")]);

    Router::new().route(&format!("{DOWNLOAD_PATH}/{{ticket}}"), get(download).head(head)).with_state(shared)
}

async fn download(
    State(shared): State<Arc<Shared>>,
    extract::Path(secret): extract::Path<String>,
) -> Result<Response, DownloadError>
{
    let ticket = shared.tickets.find(&secret).ok_or_else(DownloadError::link_is_gone)?;

    let Purpose::Download { model_ids, global_ids } = &ticket.purpose else {
        return Err(DownloadError::link_is_gone());
    };

    let user = get_owner(&shared, &ticket)
        .await
        .map_err(DownloadError::internal)?
        .ok_or_else(DownloadError::link_is_gone)?;

    let slot = shared.downloads.take(user.id).ok_or_else(DownloadError::too_many)?;
    let app_state = shared.host.app_state();
    let models = remaining_models(&app_state, &user, model_ids, global_ids).await?;

    // Decided by what the link was made for, as the command to run already says what the file is called
    let (name, content) = if let [id] = model_ids[..] {
        let model = models.first().ok_or_else(DownloadError::link_is_gone)?;
        let name = single_file_name(model).ok_or_else(DownloadError::files_missing)?;

        if !has_file(&app_state, model).await {
            return Err(DownloadError::files_missing());
        }

        // Opened first, so that a damaged file gives a clear error instead of a broken download
        let source = Source::open(&SourcePath::new(&app_state, model)).await.map_err(DownloadError::internal)?;
        (name, Content::Single { id, source })
    } else {
        let content = zip_content(&app_state, models, model_ids).await?;
        (String::from(ZIP_NAME), content)
    };

    // Used up as late as possible, so that nothing above costs the user the link, but before anything is sent.
    // Of several requests at the same time only one gets past this
    if !shared.tickets.use_up(&secret) {
        return Err(DownloadError::link_is_gone());
    }

    let headers = [
        (CONTENT_TYPE, String::from("application/octet-stream")),
        (CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        (CACHE_CONTROL, String::from("no-store")),
        (X_CONTENT_TYPE_OPTIONS, String::from("nosniff")),
    ];

    // There is no Content-Length: a damaged file is only noticed at its end, when the client would already be satisfied
    Ok((headers, into_body(content, slot)).into_response())
}

/// The models of the link that still exist, in the order of the link. Never empty.
async fn remaining_models(
    app_state: &AppState,
    user: &User,
    model_ids: &[i64],
    global_ids: &HashSet<String>,
) -> Result<Vec<Model>, DownloadError>
{
    let mut models = model_db::get_models_via_ids(&app_state.db, user, model_ids.to_vec())
        .await
        .map_err(DownloadError::internal)?;

    models.retain(|model| global_ids.contains(&model.unique_global_id));
    models.sort_by_key(|model| model_ids.iter().position(|id| *id == model.id));

    if models.is_empty() {
        return Err(DownloadError::link_is_gone());
    }

    Ok(models)
}

async fn has_file(app_state: &AppState, model: &Model) -> bool
{
    let path = get_model_path_for_blob(&model.blob, app_state);
    tokio::fs::metadata(path).await.is_ok_and(|metadata| metadata.is_file())
}

/// Everything that is needed to make the response, without access to the database.
enum Content {
    Single { id: i64, source: Source },
    Zip { files: Vec<ZippedFile>, not_included: Vec<String> },
}

struct ZippedFile {
    id: i64,
    name: String,
    path: SourcePath,
}

async fn zip_content(app_state: &AppState, models: Vec<Model>, model_ids: &[i64]) -> Result<Content, DownloadError>
{
    let mut files = Vec::new();
    let mut not_included: Vec<String> = model_ids
        .iter()
        .filter(|id| !models.iter().any(|model| model.id == **id))
        .map(|id| format!("Model {id}: it is no longer in the library"))
        .collect();

    for (model, name) in models.iter().zip(unique_names(&models)) {
        if single_file_name(model).is_none() {
            not_included.push(format!("Model {} ({name}): this type of file can't be downloaded", model.id));
        } else if !has_file(app_state, model).await {
            not_included.push(format!("Model {} ({name}): its file is missing", model.id));
        } else {
            files.push(ZippedFile { id: model.id, name, path: SourcePath::new(app_state, model) });
        }
    }

    if files.is_empty() {
        return Err(DownloadError::files_missing());
    }

    Ok(Content::Zip { files, not_included })
}

fn into_body(content: Content, slot: DownloadSlot) -> Body
{
    let (writer, reader) = tokio::io::duplex(BUFFER_BYTES);
    let written = write_content(content, writer).into_stream().filter_map(async |result| result.err().map(Err));

    // This only ends after both parts have, so an error always gets through. It makes the server close the connection
    // without the normal end of the response, by which the client knows that something is missing
    let stream = stream::select(ReaderStream::with_capacity(reader, BUFFER_BYTES), written.boxed());

    Body::from_stream(stream.inspect(move |_| {
        let _until_the_body_is_dropped = &slot;
    }))
}

async fn write_content(content: Content, mut writer: DuplexStream) -> io::Result<()>
{
    match content {
        Content::Single { id, source } => source.copy_to(&mut writer).await.map_err(|error| failed(id, error)),
        Content::Zip { files, not_included } => write_zip(files, not_included, writer).await,
    }
}

async fn write_zip(files: Vec<ZippedFile>, not_included: Vec<String>, writer: DuplexStream) -> io::Result<()>
{
    let mut zip = ZipFileWriter::with_tokio(writer);
    let entry = |name: String| ZipEntryBuilder::new(name.into(), Compression::Deflate).unix_permissions(0o644);

    if !not_included.is_empty() {
        let text = format!("These models are not in this zip file:\r\n{}\r\n", not_included.join("\r\n"));
        zip.write_entry_whole(entry(NOT_INCLUDED_NAME.into()), text.as_bytes()).await.map_err(io::Error::other)?;
    }

    for file in files {
        let copy = async {
            let source = Source::open(&file.path).await?;
            let mut target = zip.write_entry_stream(entry(file.name)).await?.compat_write();
            source.copy_to(&mut target).await?;
            target.into_inner().close().await?;
            Ok::<_, ServiceError>(())
        };

        copy.await.map_err(|error| failed(file.id, error))?;
    }

    zip.close().await.map_err(io::Error::other)?;
    Ok(())
}

/// Nobody but the log gets to see the details, as the client only notices that the connection is closed.
fn failed(model_id: i64, error: impl Debug) -> io::Error
{
    eprintln!("Download of model {model_id} from MCP broke off: {error:?}");
    io::Error::other("a file could not be read")
}

struct SourcePath {
    path: PathBuf,
    is_zipped: bool,
}

impl SourcePath {
    fn new(app_state: &AppState, model: &Model) -> Self
    {
        SourcePath {
            path: get_model_path_for_blob(&model.blob, app_state),
            is_zipped: model.blob.to_file_type().is_zipped(),
        }
    }
}

/// An open file of a model. The library keeps some types in a zip file of their own, which users never see.
enum Source {
    Plain(File),
    Zipped { entry: Compat<ZipEntryReader<'static, BufReader<File>, WithoutEntry>>, crc32: u32 },
}

impl Source {
    async fn open(source: &SourcePath) -> Result<Self, ServiceError>
    {
        if !source.is_zipped {
            return Ok(Source::Plain(File::open(&source.path).await?));
        }

        let zip = open_zip(&source.path).await?;
        let crc32 = zip.file().entries().first().map(|entry| entry.crc32()).unwrap_or_default();

        Ok(Source::Zipped { entry: zip.into_entry(0).await?.compat(), crc32 })
    }

    async fn copy_to(self, writer: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>
    {
        match self {
            Source::Plain(mut file) => copy(&mut file, writer).await?,
            Source::Zipped { mut entry, crc32 } => {
                copy(&mut entry, writer).await?;

                if entry.get_mut().compute_hash() != crc32 {
                    return Err(io::Error::other("the stored file is damaged"));
                }
            }
        }

        Ok(())
    }
}

/// Unlike the one of tokio, this doesn't flush whenever it waits for the disk, which would make zip files larger.
async fn copy(reader: &mut (impl AsyncRead + Unpin), writer: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>
{
    let mut buffer = vec![0; BUFFER_BYTES];

    loop {
        match reader.read(&mut buffer).await? {
            0 => return Ok(()),
            length => writer.write_all(&buffer[..length]).await?,
        }
    }
}
