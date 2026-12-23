use crate::error::ApplicationError;
use crate::mcp_host::McpSettings;
use crate::user::Backend;
use crate::{user::AuthSession, web_app_state::WebAppState};
use axum::extract::Path;
use axum::{
    Extension, Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use axum_login::login_required;
use db::model::{McpAccess, McpToken, User};
use db::{DbError, mcp_token_db};
use serde::{Deserialize, Serialize};

pub fn router(settings: McpSettings) -> Router<WebAppState> {
    Router::new().nest(
        "/api/v1",
        Router::new()
            .route("/mcp/status", get(get::get_status))
            .route("/mcp/tokens", get(get::get_tokens))
            .route("/mcp/tokens", post(post::add_token))
            .route("/mcp/tokens/{token_id}", delete(delete::delete_token))
            .route_layer(login_required!(Backend))
            .layer(Extension(settings)),
    )
}

// The error body used by the other controllers, with a status other than 500
fn error_response(status: StatusCode, error: ApplicationError) -> Response {
    (status, Json(error)).into_response()
}

/// Returns the logged in user, if they may manage tokens.
fn token_owner(auth_session: AuthSession, settings: &McpSettings) -> Result<User, Response> {
    if !settings.enabled {
        return Err(StatusCode::NOT_FOUND.into_response());
    }

    let user = auth_session.user.unwrap().to_user();

    // The local account manages users and holds no models
    if user.id == 1 {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            ApplicationError::InternalError("The local account cannot use access tokens.".into()),
        ));
    }

    Ok(user)
}

mod get {
    use super::*;

    #[derive(Serialize)]
    pub struct McpStatus {
        pub enabled: bool,
        pub url: Option<String>,
        pub error: Option<String>,
    }

    pub async fn get_status(Extension(settings): Extension<McpSettings>) -> Json<McpStatus> {
        Json(McpStatus {
            enabled: settings.enabled,
            url: settings
                .public_url
                .filter(|_| settings.enabled)
                .map(|url| format!("{}/mcp", url)),
            error: None,
        })
    }

    pub async fn get_tokens(
        auth_session: AuthSession,
        Extension(settings): Extension<McpSettings>,
        State(app_state): State<WebAppState>,
    ) -> Result<Response, ApplicationError> {
        let user = match token_owner(auth_session, &settings) {
            Ok(user) => user,
            Err(response) => return Ok(response),
        };

        let tokens = mcp_token_db::get_tokens(&app_state.app_state.db, &user).await?;

        Ok(Json(tokens).into_response())
    }
}

mod post {
    use super::*;

    #[derive(Deserialize)]
    pub struct PostTokenParams {
        pub name: String,
        pub access: McpAccess,
    }

    #[derive(Serialize)]
    pub struct PostTokenResponse {
        pub token: McpToken,
        pub raw_token: String,
    }

    pub async fn add_token(
        auth_session: AuthSession,
        Extension(settings): Extension<McpSettings>,
        State(app_state): State<WebAppState>,
        Json(params): Json<PostTokenParams>,
    ) -> Result<Response, ApplicationError> {
        let user = match token_owner(auth_session, &settings) {
            Ok(user) => user,
            Err(response) => return Ok(response),
        };

        let db = &app_state.app_state.db;

        match mcp_token_db::create_token(db, &user, &params.name, params.access).await {
            Ok((token, raw_token)) => {
                Ok(Json(PostTokenResponse { token, raw_token }).into_response())
            }
            Err(e @ DbError::InvalidArgument(_)) => {
                Ok(error_response(StatusCode::BAD_REQUEST, e.into()))
            }
            Err(e) => Err(e.into()),
        }
    }
}

mod delete {
    use super::*;

    pub async fn delete_token(
        auth_session: AuthSession,
        Path(token_id): Path<i64>,
        Extension(settings): Extension<McpSettings>,
        State(app_state): State<WebAppState>,
    ) -> Result<Response, ApplicationError> {
        let user = match token_owner(auth_session, &settings) {
            Ok(user) => user,
            Err(response) => return Ok(response),
        };

        match mcp_token_db::delete_token(&app_state.app_state.db, &user, token_id).await {
            Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
            Err(e @ DbError::RowNotFound) => Ok(error_response(StatusCode::NOT_FOUND, e.into())),
            Err(e) => Err(e.into()),
        }
    }
}
