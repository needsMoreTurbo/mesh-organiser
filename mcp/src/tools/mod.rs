//! One router per file. Tools return `Result<Json<T>, ToolError>` and get the user from `caller`.
//! A new tool also needs an entry in `access::TOOL_ACCESS`.

mod delete;
mod edit;
mod import;
mod read;
mod read_types;

use crate::error::ToolError;

fn not_implemented() -> Result<String, ToolError>
{
    Err(ToolError::new("This tool is not implemented yet"))
}
