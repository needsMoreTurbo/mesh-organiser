use async_zip::error::ZipError;
use db::print_queue_db::QueueError;
use serde::{Serialize, Serializer, ser::SerializeStruct};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ApplicationError {
    #[error("Failed to open or read file")]
    FileSystemFault(#[from] std::io::Error),
    #[error("Internal error")]
    InternalError(String),
    #[error("Failed to process JSON")]
    JsonError(#[from] serde_json::Error),
    #[error("Framework error")]
    FrameworkError(#[from] tauri::Error),
    #[error("Database error")]
    DatabaseError(#[from] db::DbError),
    #[error("Service error")]
    ServiceError(#[from] service::ServiceError),
    #[error("Web request error")]
    WebRequestError(#[from] tauri_plugin_http::reqwest::Error),
    #[error("Zip operation error")]
    AsyncZipOperationError(#[from] ZipError),
    #[error("Not found")]
    NotFound(String),
    #[error("Invalid request")]
    InvalidRequest(String),
}

impl From<QueueError> for ApplicationError {
    fn from(value: QueueError) -> Self {
        match value {
            QueueError::NotFound => {
                ApplicationError::NotFound("Queue item or model not found".to_string())
            }
            QueueError::Invalid(text) => ApplicationError::InvalidRequest(text),
            QueueError::Database(e) => ApplicationError::DatabaseError(e),
        }
    }
}

impl Serialize for ApplicationError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if let ApplicationError::ServiceError(inner) = self {
            return inner.serialize(serializer);
        }

        let mut state = serializer.serialize_struct("ApplicationError", 3)?;
        match self {
            ApplicationError::FileSystemFault(inner) => {
                state.serialize_field("error_type", "FileSystemFault")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", &inner.to_string())?;
            }
            ApplicationError::InternalError(s) => {
                state.serialize_field("error_type", "InternalError")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", s)?;
            }
            ApplicationError::JsonError(inner) => {
                state.serialize_field("error_type", "JsonError")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", &inner.to_string())?;
            }
            ApplicationError::FrameworkError(inner) => {
                state.serialize_field("error_type", "FrameworkError")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", &inner.to_string())?;
            }
            ApplicationError::DatabaseError(inner) => {
                state.serialize_field("error_type", "DatabaseError")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", &inner.to_string())?;
            }
            ApplicationError::WebRequestError(inner) => {
                state.serialize_field("error_type", "WebRequestError")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", &inner.to_string())?;
            }
            ApplicationError::AsyncZipOperationError(inner) => {
                state.serialize_field("error_type", "AsyncZipOperationError")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", &inner.to_string())?;
            }
            ApplicationError::NotFound(text) => {
                state.serialize_field("error_type", "NotFound")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", text)?;
            }
            ApplicationError::InvalidRequest(text) => {
                state.serialize_field("error_type", "InvalidRequest")?;
                state.serialize_field("error_message", &self.to_string())?;
                state.serialize_field("error_inner_message", text)?;
            }
            _ => {}
        }
        state.end()
    }
}
