use crate::error::ApplicationError;
use crate::user::Backend;
use crate::{user::AuthSession, web_app_state::WebAppState};
use axum::extract::{Path, Query};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use axum_login::login_required;
use db::model::{NewQueueItem, QueueItemUpdate, QueuePlace};
use db::print_queue_db;
use serde::Deserialize;

pub fn router() -> Router<WebAppState> {
    Router::new().nest(
        "/api/v1",
        Router::new()
            .route("/queue", get(get::get_queue))
            .route("/queue", post(post::add_to_queue))
            .route("/queue", delete(delete::remove_from_queue))
            .route("/queue/count", get(get::get_queue_counts))
            .route("/queue/finished", delete(delete::clear_finished_queue))
            .route("/queue/{item_id}", put(put::update_queue_item))
            .route("/queue/{item_id}/position", put(put::move_queue_item))
            .route_layer(login_required!(Backend)),
    )
}

mod get {
    use super::*;

    #[derive(Deserialize)]
    pub struct GetQueueParams {
        pub include_finished: Option<bool>,
    }

    pub async fn get_queue(
        auth_session: AuthSession,
        Query(params): Query<GetQueueParams>,
        State(app_state): State<WebAppState>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        let items = print_queue_db::get_queue(
            &app_state.app_state.db,
            &user,
            params.include_finished.unwrap_or(false),
        )
        .await?;

        Ok(Json(items).into_response())
    }

    pub async fn get_queue_counts(
        auth_session: AuthSession,
        State(app_state): State<WebAppState>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        let counts = print_queue_db::get_queue_counts(&app_state.app_state.db, &user).await?;

        Ok(Json(counts).into_response())
    }
}

mod post {
    use super::*;

    #[derive(Deserialize)]
    pub struct PostQueueParams {
        pub items: Vec<NewQueueItem>,
        pub place: QueuePlace,
    }

    pub async fn add_to_queue(
        auth_session: AuthSession,
        State(app_state): State<WebAppState>,
        Json(params): Json<PostQueueParams>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        let added = print_queue_db::add_to_queue(
            &app_state.app_state.db,
            &user,
            &params.items,
            params.place,
        )
        .await?;

        Ok(Json(added).into_response())
    }
}

mod put {
    use super::*;

    #[derive(Deserialize)]
    pub struct PutPositionParams {
        pub place: QueuePlace,
    }

    pub async fn update_queue_item(
        auth_session: AuthSession,
        Path(item_id): Path<i64>,
        State(app_state): State<WebAppState>,
        Json(params): Json<QueueItemUpdate>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        let item =
            print_queue_db::update_queue_item(&app_state.app_state.db, &user, item_id, params)
                .await?;

        Ok(Json(item).into_response())
    }

    pub async fn move_queue_item(
        auth_session: AuthSession,
        Path(item_id): Path<i64>,
        State(app_state): State<WebAppState>,
        Json(params): Json<PutPositionParams>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        print_queue_db::move_queue_item(&app_state.app_state.db, &user, item_id, params.place)
            .await?;

        Ok(StatusCode::NO_CONTENT.into_response())
    }
}

mod delete {
    use super::*;

    #[derive(Deserialize)]
    pub struct DeleteQueueParams {
        pub ids: Vec<i64>,
    }

    pub async fn remove_from_queue(
        auth_session: AuthSession,
        State(app_state): State<WebAppState>,
        Json(params): Json<DeleteQueueParams>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        print_queue_db::remove_from_queue(&app_state.app_state.db, &user, &params.ids).await?;

        Ok(StatusCode::NO_CONTENT.into_response())
    }

    pub async fn clear_finished_queue(
        auth_session: AuthSession,
        State(app_state): State<WebAppState>,
    ) -> Result<Response, ApplicationError> {
        let user = auth_session.user.unwrap().to_user();
        let removed = print_queue_db::clear_finished(&app_state.app_state.db, &user).await?;

        Ok(Json(removed).into_response())
    }
}
