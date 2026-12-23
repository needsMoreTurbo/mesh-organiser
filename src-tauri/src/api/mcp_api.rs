use db::{
    mcp_token_db,
    model::{McpAccess, McpToken},
};
use serde::Serialize;
use tauri::State;

use crate::{
    error::ApplicationError,
    mcp_host::{McpController, McpStatus},
    tauri_app_state::TauriAppState,
};

#[derive(Serialize)]
pub struct CreatedMcpToken {
    pub token: McpToken,
    pub raw_token: String,
}

#[tauri::command]
pub async fn get_mcp_status(
    controller: State<'_, McpController>,
) -> Result<McpStatus, ApplicationError> {
    Ok(controller.status())
}

#[tauri::command]
pub async fn get_mcp_tokens(
    state: State<'_, TauriAppState>,
) -> Result<Vec<McpToken>, ApplicationError> {
    let tokens = mcp_token_db::get_tokens(&state.app_state.db, &state.get_current_user()).await?;

    Ok(tokens)
}

#[tauri::command]
pub async fn add_mcp_token(
    name: &str,
    access: McpAccess,
    state: State<'_, TauriAppState>,
) -> Result<CreatedMcpToken, ApplicationError> {
    let (token, raw_token) = mcp_token_db::create_token(
        &state.app_state.db,
        &state.get_current_user(),
        name,
        access,
    )
    .await?;

    Ok(CreatedMcpToken { token, raw_token })
}

#[tauri::command]
pub async fn delete_mcp_token(
    token_id: i64,
    state: State<'_, TauriAppState>,
) -> Result<(), ApplicationError> {
    mcp_token_db::delete_token(&state.app_state.db, &state.get_current_user(), token_id).await?;

    Ok(())
}
