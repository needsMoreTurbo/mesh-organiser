use std::fmt::{Debug, Display};

use db::{DbError, print_queue_db::QueueError};
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock, IntoContents};
use service::ServiceError;

/// An error that is shown to the client as the result of a tool call.
/// The message is visible to the user, so it must not contain internal details.
#[derive(Debug)]
pub(crate) struct ToolError(String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self
    {
        ToolError(message.into())
    }

    /// For example `ToolError::not_found("Model 12")`
    pub fn not_found(what: impl Display) -> Self
    {
        ToolError(format!("{} was not found", what))
    }

    /// Logs the detail and only tells the client that something went wrong.
    pub fn internal(detail: impl Debug) -> Self
    {
        eprintln!("MCP tool failed: {:?}", detail);
        ToolError(String::from("Something went wrong in Mesh Organiser. Its log has the details"))
    }
}

impl From<DbError> for ToolError {
    fn from(error: DbError) -> Self
    {
        match error {
            DbError::RowNotFound => ToolError::not_found("The requested item"),
            error => ToolError::internal(error),
        }
    }
}

impl From<QueueError> for ToolError {
    fn from(error: QueueError) -> Self
    {
        match error {
            // These texts are meant for users, unlike the one of a database error
            QueueError::NotFound | QueueError::Invalid(_) => ToolError::new(error.to_string()),
            QueueError::Database(error) => ToolError::internal(error),
        }
    }
}

impl From<ServiceError> for ToolError {
    fn from(error: ServiceError) -> Self
    {
        match error {
            ServiceError::DatabaseError(error) => error.into(),
            error => ToolError::internal(error),
        }
    }
}

// Lets tools return Result<_, ToolError>. The result is marked as an error
impl IntoContents for ToolError {
    fn into_contents(self) -> Vec<ContentBlock>
    {
        vec![ContentBlock::text(self.0)]
    }
}

impl From<ToolError> for CallToolResponse {
    fn from(error: ToolError) -> Self
    {
        CallToolResult::error(error.into_contents()).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_are_not_shown_to_the_client()
    {
        let path = "/data/models/abc.stl";

        for error in [
            ToolError::from(DbError::InvalidArgument(path.into())),
            ToolError::from(ServiceError::InternalError(path.into())),
            ToolError::from(ServiceError::FileSystemFault(std::io::Error::other(path))),
            ToolError::from(ServiceError::DatabaseError(DbError::Protocol(path.into()))),
            ToolError::from(QueueError::Database(DbError::Protocol(path.into()))),
        ] {
            assert!(!error.0.contains(path), "{}", error.0);
        }
    }

    #[test]
    fn missing_rows_are_reported_as_not_found()
    {
        assert!(ToolError::from(DbError::RowNotFound).0.contains("not found"));
        assert!(ToolError::from(ServiceError::DatabaseError(DbError::RowNotFound)).0.contains("not found"));
    }
}
