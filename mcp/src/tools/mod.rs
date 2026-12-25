//! One router per file. Tools return `Result<Json<T>, ToolError>` and get the user from `caller`.
//! A new tool also needs an entry in `access::TOOL_ACCESS`.

mod delete;
mod download;
mod edit;
mod export;
mod import;
mod queue;
mod read;
mod read_types;
