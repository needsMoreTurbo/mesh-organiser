//! The route for downloads through one-time links.
//!
//! Files go from the disk into the response in small pieces, which are only made when the client takes them. This stops
//! when the client disconnects, or takes nothing for a while.

use std::{
    collections::{HashMap, HashSet},
    fmt::Debug,
    io,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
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
        header::{ALLOW, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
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
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream},
    time::{Sleep, sleep},
};
use tokio_util::{
    compat::{Compat, FuturesAsyncReadCompatExt, FuturesAsyncWriteCompatExt},
    io::ReaderStream,
};

use crate::{
    Shared,
    export_flow::unique_names,
    tickets::{IDLE_TIMEOUT, LINK_IS_GONE, Purpose, get_owner},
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

    // Lets the client see that a file is incomplete, also when a proxy hides that the connection broke off.
    // The size of a zip isn't known yet, but a zip that is cut off can't be opened
    let length = match &content {
        Content::Single { source, .. } => Some([(CONTENT_LENGTH, source.length())]),
        Content::Zip { .. } => None,
    };

    let body = into_body(content, slot);

    Ok(match length {
        Some(length) => (headers, length, body).into_response(),
        None => (headers, body).into_response(),
    })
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

    // Not a part of the body, because that is not asked for anything while the client takes nothing
    let task = tokio::spawn(async move {
        let _slot = slot;
        write_content(content, IdleLimit { writer, timer: None }).await
    });

    let result = task.map(|result| result.unwrap_or_else(|error| Err(io::Error::other(error))));
    let error = result.into_stream().filter_map(async |result| result.err().map(Err));

    // This only ends after both parts have, so an error always gets through. It makes the server close the connection
    // without the normal end of the response, by which the client knows that something is missing
    Body::from_stream(stream::select(ReaderStream::with_capacity(reader, BUFFER_BYTES), error.boxed()))
}

/// Fails when the client takes nothing for too long, so that it doesn't keep the file open and the slot taken.
struct IdleLimit {
    writer: DuplexStream,
    /// Runs while waiting for the client
    timer: Option<Pin<Box<Sleep>>>,
}

impl AsyncWrite for IdleLimit {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>>
    {
        if let Poll::Ready(result) = Pin::new(&mut self.writer).poll_write(context, bytes) {
            self.timer = None;
            return Poll::Ready(result);
        }

        ready!(self.timer.get_or_insert_with(|| Box::pin(sleep(IDLE_TIMEOUT))).as_mut().poll(context));
        Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "the client stopped downloading")))
    }

    // These never wait for the client
    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>>
    {
        Pin::new(&mut self.writer).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>>
    {
        Pin::new(&mut self.writer).poll_shutdown(context)
    }
}

async fn write_content(content: Content, mut writer: IdleLimit) -> io::Result<()>
{
    match content {
        Content::Single { id, source } => source.copy_to(&mut writer).await.map_err(|error| failed(id, error)),
        Content::Zip { files, not_included } => write_zip(files, not_included, writer).await,
    }
}

async fn write_zip(files: Vec<ZippedFile>, not_included: Vec<String>, writer: IdleLimit) -> io::Result<()>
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
    Plain { file: File, length: u64 },
    Zipped { entry: Compat<ZipEntryReader<'static, BufReader<File>, WithoutEntry>>, length: u64, crc32: u32 },
}

impl Source {
    async fn open(source: &SourcePath) -> Result<Self, ServiceError>
    {
        if !source.is_zipped {
            let file = File::open(&source.path).await?;
            let length = file.metadata().await?.len();
            return Ok(Source::Plain { file, length });
        }

        let zip = open_zip(&source.path).await?;
        let (length, crc32) =
            zip.file().entries().first().map(|entry| (entry.uncompressed_size(), entry.crc32())).unwrap_or_default();

        Ok(Source::Zipped { entry: zip.into_entry(0).await?.compat(), length, crc32 })
    }

    fn length(&self) -> u64
    {
        match self {
            Source::Plain { length, .. } | Source::Zipped { length, .. } => *length,
        }
    }

    /// Unlike `tokio::io::copy`, this doesn't flush whenever it waits for the disk, which would make zip files larger.
    /// The last piece is only written once the file turns out to be undamaged, so a damaged one is never complete.
    async fn copy_to(mut self, writer: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>
    {
        let mut buffer = vec![0; BUFFER_BYTES];
        let mut last = Vec::new();
        let mut total = 0;

        loop {
            let count = match &mut self {
                Source::Plain { file, .. } => file.read(&mut buffer).await?,
                Source::Zipped { entry, .. } => entry.read(&mut buffer).await?,
            };

            if count == 0 {
                break;
            }

            writer.write_all(&last).await?;
            last.clear();
            last.extend_from_slice(&buffer[..count]);
            total += count as u64;
        }

        let intact = total == self.length()
            && match &mut self {
                Source::Plain { .. } => true,
                Source::Zipped { entry, crc32, .. } => entry.get_mut().compute_hash() == *crc32,
            };

        if !intact {
            return Err(io::Error::other("the stored file is damaged"));
        }

        writer.write_all(&last).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stalled_download_ends_and_a_slow_one_does_not()
    {
        let (writer, mut reader) = tokio::io::duplex(4);
        let mut writer = IdleLimit { writer, timer: None };
        writer.write_all(b"full").await.unwrap();

        let slow = async {
            for _ in 0..5 {
                sleep(IDLE_TIMEOUT * 3 / 4).await;
                reader.read_exact(&mut [0; 4]).await.unwrap();
            }
        };
        let (_, result) = tokio::join!(slow, writer.write_all(&[0; 20]));
        result.unwrap();

        let error = writer.write_all(b"more").await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
