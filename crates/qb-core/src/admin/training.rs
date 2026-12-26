use super::*;
use crate::quota::TrainingError;
use axum::extract::Path;
use qb_proto::training::{SetTraining, Training};

/// The status alone tells the cases apart. The provider's words are never shown.
fn answer(result: Result<Training, TrainingError>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(TrainingError::NotFound) => error(StatusCode::NOT_FOUND, "Account not found"),
        Err(TrainingError::Excluded) => {
            error(StatusCode::CONFLICT, "Account needs a Claude sign-in")
        }
        Err(TrainingError::Refused) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The provider refused the training setting",
        ),
        Err(TrainingError::Unknown) => error(
            StatusCode::BAD_GATEWAY,
            "The training setting may have changed",
        ),
        Err(TrainingError::Unavailable) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The training setting is unavailable",
        ),
    }
}

pub(super) async fn read(State(state): State<RuntimeAdmin>, Path(id): Path<String>) -> Response {
    answer(state.relay.quota.training(&id).await)
}

pub(super) async fn set(
    State(state): State<RuntimeAdmin>,
    Path(id): Path<String>,
    request: Result<Json<SetTraining>, JsonRejection>,
) -> Response {
    if state.relay.is_draining() {
        return answer(Err(TrainingError::Unavailable));
    }
    let Ok(Json(request)) = request else {
        return error(StatusCode::BAD_REQUEST, "Invalid training setting");
    };
    answer(state.relay.quota.set_training(&id, request.allowed).await)
}
