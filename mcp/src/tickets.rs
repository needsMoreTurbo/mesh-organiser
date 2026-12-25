//! One-time links that work without an access token, and the route for uploads through them. Downloads are in `download`.

use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    mem::discriminant,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Poll, ready},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{self, DefaultBodyLimit, FromRequest, Multipart, Request, State, multipart::MultipartError},
    http::{StatusCode, header::CONTENT_LENGTH},
    response::{IntoResponse, Response},
    routing::post,
};
use db::{
    DbError, mcp_token_db,
    model::{McpAccess, User},
    random_hex_32, user_db,
};
use futures::StreamExt;
use serde_json::json;
use service::safe_download::{MODEL_FILE_TYPES, model_file_name};
use sha2::{Digest, Sha256};
use tokio::{fs::File, io::AsyncWriteExt, time::Instant};

use crate::{
    Shared,
    import_flow::{ImportError, ImportOptions, import_paths, temp_folder},
};

pub(crate) const UPLOAD_PATH: &str = "/mcp/upload";
pub(crate) const TICKET_LIFETIME: Duration = Duration::from_secs(10 * 60);
pub(crate) const MAX_UPLOAD_GIB: usize = 2;

const MAX_UPLOAD_BYTES: usize = MAX_UPLOAD_GIB * 1024 * 1024 * 1024;
const MAX_UPLOAD_FILES: usize = 100;
/// How long an upload may send nothing at all
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Longer than for the tools, because the uploaded files are lost when this runs out
const BUSY_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// For the names and headers around the files, which are kept in memory
const MAX_UNSAVED_BYTES: usize = 1024 * 1024;
/// For uploads and downloads each, so that a token which can only read doesn't end the links for uploads
const MAX_TICKETS_PER_USER: usize = 20;

// The same for every reason, so that it doesn't reveal which links have existed
pub(crate) const LINK_IS_GONE: &str =
    "This link doesn't exist, was already used, has expired, or ended because an access token was revoked";

/// What a link can be used for.
#[derive(Clone)]
pub(crate) enum Purpose {
    Upload {
        /// Saved as the link of the uploaded models
        link: Option<String>,
    },
    Download {
        model_ids: Vec<i64>,
        /// The `unique_global_id` of these models, because the id of a deleted model can be given to a new one
        global_ids: HashSet<String>,
    },
}

impl Purpose {
    /// What a token needs to be able to create a ticket for this.
    fn access(&self) -> McpAccess
    {
        match self {
            Purpose::Upload { .. } => McpAccess::Edit,
            Purpose::Download { .. } => McpAccess::ReadOnly,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Ticket {
    user_id: i64,
    /// The access tokens of the user that could have created this ticket
    token_ids: Vec<i64>,
    expires: Instant,
    pub purpose: Purpose,
}

/// Tickets are only kept in memory, so none survive a restart.
#[derive(Default)]
pub(crate) struct TicketStore(Mutex<HashMap<[u8; 32], Ticket>>);

impl TicketStore {
    /// Returns the secret that goes into the link. Only its hash is kept.
    pub fn add(&self, user_id: i64, token_ids: Vec<i64>, purpose: Purpose) -> String
    {
        let secret = format!("{}{}", random_hex_32(), random_hex_32());
        let now = Instant::now();
        let mut tickets = self.0.lock().unwrap();

        tickets.retain(|_, ticket| ticket.expires > now);

        let kind = discriminant(&purpose);
        let is_same_kind = |ticket: &Ticket| ticket.user_id == user_id && discriminant(&ticket.purpose) == kind;

        while tickets.values().filter(|ticket| is_same_kind(ticket)).count() >= MAX_TICKETS_PER_USER {
            let oldest = tickets
                .iter()
                .filter(|(_, ticket)| is_same_kind(ticket))
                .min_by_key(|(_, ticket)| ticket.expires)
                .map(|(hash, _)| *hash);

            if let Some(hash) = oldest {
                tickets.remove(&hash);
            }
        }

        tickets.insert(hash(&secret), Ticket { user_id, token_ids, expires: now + TICKET_LIFETIME, purpose });
        secret
    }

    pub fn find(&self, secret: &str) -> Option<Ticket>
    {
        self.0.lock().unwrap().get(&hash(secret)).filter(|ticket| ticket.expires > Instant::now()).cloned()
    }

    /// Returns whether the ticket could still be used. This is true for only one caller.
    pub fn use_up(&self, secret: &str) -> bool
    {
        self.0.lock().unwrap().remove(&hash(secret)).is_some_and(|ticket| ticket.expires > Instant::now())
    }
}

fn hash(secret: &str) -> [u8; 32]
{
    Sha256::digest(secret.as_bytes()).into()
}

/// The tokens that a ticket made now depends on, which are those with at least the given access.
///
/// Tools don't know which token they were called with. Revoking any of these thus ends the ticket, which can be sooner
/// than needed but never too late.
pub(crate) async fn get_token_ids(shared: &Shared, user: &User, access: McpAccess) -> Result<Vec<i64>, DbError>
{
    let tokens = mcp_token_db::get_tokens(&shared.host.app_state().db, user).await?;
    Ok(tokens.into_iter().filter(|token| token.access >= access).map(|token| token.id).collect())
}

/// Returns None if the user is gone, or has revoked the token the ticket was made with.
pub(crate) async fn get_owner(shared: &Shared, ticket: &Ticket) -> Result<Option<User>, DbError>
{
    let Some(user) = user_db::get_user_by_id(&shared.host.app_state().db, ticket.user_id).await? else {
        return Ok(None);
    };

    let token_ids = get_token_ids(shared, &user, ticket.purpose.access()).await?;
    let valid = !ticket.token_ids.is_empty() && ticket.token_ids.iter().all(|id| token_ids.contains(id));

    Ok(valid.then_some(user))
}

/// Needs no access token, as the ticket in the link decides whose library the files go to.
pub(crate) fn upload_router(shared: Arc<Shared>) -> Router
{
    Router::new()
        .route(&format!("{UPLOAD_PATH}/{{ticket}}"), post(upload))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .with_state(shared)
}

struct UploadError {
    status: StatusCode,
    message: String,
}

impl UploadError {
    fn new(status: StatusCode, message: impl Display) -> Self
    {
        UploadError { status, message: message.to_string() }
    }

    fn bad_request(message: impl Display) -> Self
    {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found() -> Self
    {
        Self::new(StatusCode::NOT_FOUND, LINK_IS_GONE)
    }

    fn too_large() -> Self
    {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, format!("The upload is too large. The limit is {MAX_UPLOAD_GIB} GiB"))
    }
}

impl From<ImportError> for UploadError {
    fn from(error: ImportError) -> Self
    {
        let status = match error {
            ImportError::Refused(_) => StatusCode::BAD_REQUEST,
            ImportError::Busy => StatusCode::SERVICE_UNAVAILABLE,
            ImportError::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        };

        UploadError::new(status, error)
    }
}

impl From<MultipartError> for UploadError {
    fn from(error: MultipartError) -> Self
    {
        match error.status() {
            StatusCode::PAYLOAD_TOO_LARGE => UploadError::too_large(),
            _ => UploadError::bad_request("The upload was cut off or is not valid form data"),
        }
    }
}

async fn upload(
    State(shared): State<Arc<Shared>>,
    extract::Path(secret): extract::Path<String>,
    request: Request,
) -> Response
{
    match receive_and_import(&shared, &secret, request).await {
        Ok(response) => response,
        Err(mut error) => {
            if error.status != StatusCode::NOT_FOUND {
                error.message += match shared.tickets.find(&secret) {
                    Some(_) => ". The link was not used up, so you can try again with it",
                    None => ". The link is used up, so create a new one to try again",
                };
            }

            (error.status, Json(json!({ "error": error.message }))).into_response()
        }
    }
}

async fn receive_and_import(shared: &Arc<Shared>, secret: &str, request: Request) -> Result<Response, UploadError>
{
    let ticket = shared.tickets.find(secret).ok_or_else(UploadError::not_found)?;

    let Purpose::Upload { link } = ticket.purpose.clone() else {
        return Err(UploadError::not_found());
    };

    let owner = async || {
        get_owner(shared, &ticket).await.map_err(ImportError::failed)?.ok_or_else(UploadError::not_found)
    };
    owner().await?;

    let length = request.headers().get(CONTENT_LENGTH).and_then(|length| length.to_str().ok()?.parse::<u64>().ok());

    if length.is_some_and(|length| length > MAX_UPLOAD_BYTES as u64) {
        return Err(UploadError::too_large());
    }

    let folder = temp_folder()?;
    let paths = tokio::time::timeout(TOTAL_TIMEOUT, receive_files(request, folder.path(), || shared.tickets.use_up(secret)))
        .await
        .map_err(|_| UploadError::new(StatusCode::REQUEST_TIMEOUT, "The upload took longer than 30 minutes"))??;

    // The upload may have taken long enough for this to change
    let user = owner().await?;
    let shared = shared.clone();

    // In a task of its own, because the request is dropped halfway when the client disconnects
    let import = tokio::spawn(async move {
        // The folder is deleted when this ends
        let _folder = folder;
        let options = ImportOptions { link, recursive: false, use_original_files: false, busy_timeout: BUSY_TIMEOUT };
        import_paths(&shared, &user, &paths, options).await
    });

    let summary = import.await.map_err(ImportError::failed)??;
    Ok(Json(summary).into_response())
}

/// Saves all files in the request. `use_up` is called when the first file with a usable name comes in,
/// and nothing is saved if it returns false.
async fn receive_files(
    request: Request,
    folder: &Path,
    use_up: impl FnOnce() -> bool,
) -> Result<Vec<PathBuf>, UploadError>
{
    // Bytes that came in since the parser last found the start of a file or gave a part of one
    let unsaved = Arc::new(AtomicUsize::new(0));
    let request = request.map(|body| limit_unsaved(body, unsaved.clone()));

    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| UploadError::bad_request("Send files as form data, like curl does with -F \"file=@model.stl\""))?;

    let mut use_up = Some(use_up);
    let mut paths = Vec::new();

    while let Some(mut field) = or_idle(multipart.next_field()).await?? {
        let Some(name) = field.file_name() else {
            return Err(UploadError::bad_request("This is text and not a file. Put an @ before the path, like -F \"file=@model.stl\""));
        };

        let name = model_file_name(name).ok_or_else(|| {
            UploadError::bad_request(format!(
                "Nothing was imported, as a file has no name or is not a model file. These can be uploaded: {}",
                MODEL_FILE_TYPES.join(", ")
            ))
        })?;

        if paths.len() >= MAX_UPLOAD_FILES {
            return Err(UploadError::bad_request(format!(
                "Nothing was imported, as there are more than {MAX_UPLOAD_FILES} files. Upload a zip file instead"
            )));
        }

        if let Some(use_up) = use_up.take()
            && !use_up()
        {
            return Err(UploadError::not_found());
        }

        // Files can have the same name when they come from different folders
        let subfolder = folder.join(paths.len().to_string());
        tokio::fs::create_dir(&subfolder).await.map_err(ImportError::failed)?;

        let path = subfolder.join(name);
        let mut file = File::create(&path).await.map_err(ImportError::failed)?;

        unsaved.store(0, Ordering::Relaxed);

        while let Some(chunk) = or_idle(field.chunk()).await?? {
            file.write_all(&chunk).await.map_err(ImportError::failed)?;
            unsaved.store(0, Ordering::Relaxed);
        }

        file.flush().await.map_err(ImportError::failed)?;
        paths.push(path);
        unsaved.store(0, Ordering::Relaxed);
    }

    if paths.is_empty() {
        return Err(UploadError::bad_request("There is no file in this upload"));
    }

    Ok(paths)
}

/// The form parser keeps everything in memory until it finds a file, however much that is.
fn limit_unsaved(body: Body, unsaved: Arc<AtomicUsize>) -> Body
{
    let mut stream = body.into_data_stream();
    let mut gave_chunk = false;

    Body::from_stream(futures::stream::poll_fn(move |context| {
        // The parser first reads all there is and only then looks at it. A pause makes it look at every chunk
        if std::mem::take(&mut gave_chunk) {
            context.waker().wake_by_ref();
            return Poll::Pending;
        }

        if unsaved.load(Ordering::Relaxed) > MAX_UNSAVED_BYTES {
            return Poll::Ready(Some(Err(axum::Error::new("too much data outside of files"))));
        }

        let next = ready!(stream.poll_next_unpin(context));

        if let Some(Ok(chunk)) = &next {
            unsaved.fetch_add(chunk.len(), Ordering::Relaxed);
            gave_chunk = true;
        }

        Poll::Ready(next)
    }))
}

async fn or_idle<T>(step: impl Future<Output = T>) -> Result<T, UploadError>
{
    tokio::time::timeout(IDLE_TIMEOUT, step)
        .await
        .map_err(|_| UploadError::new(StatusCode::REQUEST_TIMEOUT, "The upload stopped halfway"))
}

#[cfg(test)]
mod tests {
    use axum::http::header::CONTENT_TYPE;
    use tower::ServiceExt;

    use super::*;

    fn upload() -> Purpose
    {
        Purpose::Upload { link: None }
    }

    #[test]
    fn secrets_are_long_unique_and_not_stored()
    {
        let store = TicketStore::default();
        let [a, b] = [store.add(1, vec![1], upload()), store.add(1, vec![1], upload())];

        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(store.0.lock().unwrap().keys().all(|key| key != a.as_bytes() && *key == hash(&a) || *key == hash(&b)));
    }

    #[test]
    fn only_the_oldest_tickets_of_the_same_user_are_dropped()
    {
        let store = TicketStore::default();
        let other = store.add(2, vec![2], upload());
        let secrets: Vec<String> = (0..MAX_TICKETS_PER_USER + 2).map(|_| store.add(1, vec![1], upload())).collect();

        assert!(store.find(&other).is_some());
        assert!(secrets[..2].iter().all(|secret| store.find(secret).is_none()));
        assert!(secrets[2..].iter().all(|secret| store.find(secret).is_some()));
    }

    #[test]
    fn download_tickets_do_not_push_out_upload_tickets()
    {
        let store = TicketStore::default();
        let secret = store.add(1, vec![1], upload());

        for _ in 0..MAX_TICKETS_PER_USER * 2 {
            store.add(1, vec![1], Purpose::Download { model_ids: vec![1], global_ids: HashSet::new() });
        }

        assert!(store.find(&secret).is_some());
        assert_eq!(store.0.lock().unwrap().len(), MAX_TICKETS_PER_USER + 1);
    }

    #[tokio::test(start_paused = true)]
    async fn expired_tickets_are_useless_and_purged()
    {
        let store = TicketStore::default();
        let [a, b] = [store.add(1, vec![1], upload()), store.add(2, vec![2], upload())];

        tokio::time::advance(TICKET_LIFETIME - Duration::from_secs(1)).await;
        assert!(store.find(&a).is_some());

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(store.find(&a).is_none());
        assert!(!store.use_up(&a));
        assert!(store.find(&b).is_none());

        store.add(1, vec![1], upload());
        assert_eq!(store.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_ticket_can_be_used_up_once()
    {
        let store = TicketStore::default();
        let secret = store.add(1, vec![1], upload());

        assert!(!store.use_up("something else"));
        assert!(store.use_up(&secret));
        assert!(!store.use_up(&secret));
        assert!(store.find(&secret).is_none());
    }

    // The same as the real route, but with a limit that is quick to reach
    #[tokio::test]
    async fn uploads_over_the_limit_are_stopped()
    {
        async fn receive(request: Request) -> StatusCode
        {
            let folder = temp_folder().ok().unwrap();
            receive_files(request, folder.path(), || true).await.map_or_else(|error| error.status, |_| StatusCode::OK)
        }

        let router = Router::new().route("/", post(receive)).layer(DefaultBodyLimit::max(1000));

        for (size, expected) in [(500, StatusCode::OK), (1000, StatusCode::PAYLOAD_TOO_LARGE)] {
            let contents = "a".repeat(size);
            let body = format!(
                "--x\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.stl\"\r\n\r\n{contents}\r\n--x--\r\n"
            );
            // In parts, so that the size isn't known in advance
            let parts = body.into_bytes().chunks(100).map(|part| Ok::<_, std::io::Error>(part.to_vec())).collect::<Vec<_>>();
            let request = Request::post("/")
                .header(CONTENT_TYPE, "multipart/form-data; boundary=x")
                .body(Body::from_stream(futures::stream::iter(parts)))
                .unwrap();

            assert_eq!(router.clone().oneshot(request).await.unwrap().status(), expected, "{size}");
        }
    }
}
