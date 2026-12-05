use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct ExternalExportPolicy {
    enabled: bool,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateExternalExportPolicy {
    enabled: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/organizations/{organization}/external-ai-export-policy",
        get(read).put(update),
    )
}

#[utoipa::path(get,path="/api/v1/organizations/{organization}/external-ai-export-policy",operation_id="getExternalAiExportPolicy",security(("sessionCookie"=[])),params(("organization"=Uuid,Path),("X-Expected-Actor"=Uuid,Header)),responses((status=200,body=ExternalExportPolicy),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=503,body=ErrorBody)))]
async fn read(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::verify_actor(&headers, &actor) {
        return error.into_response();
    }
    let Ok(Path(organization)) = path else {
        return proposals::invalid_query();
    };
    let enabled: Option<bool> = match sqlx::query_scalar("SELECT o.external_ai_export_enabled FROM organizations o JOIN memberships m ON m.organization_id=o.id JOIN users u ON u.id=m.user_id WHERE o.id=$1 AND m.user_id=$2 AND u.status='ACTIVE'").bind(organization).bind(actor.user_id).fetch_optional(&state.database).await { Ok(value) => value, Err(_) => return unavailable() };
    match enabled {
        Some(enabled) => Json(ExternalExportPolicy { enabled }).into_response(),
        None => forbidden(),
    }
}

#[utoipa::path(put,path="/api/v1/organizations/{organization}/external-ai-export-policy",operation_id="updateExternalAiExportPolicy",security(("sessionCookie"=[])),params(("organization"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=UpdateExternalExportPolicy,responses((status=200,body=ExternalExportPolicy),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=503,body=ErrorBody)))]
async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<UpdateExternalExportPolicy>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::verify_actor(&headers, &actor) {
        return error.into_response();
    }
    if let Err(error) = auth::verify_write(&state, &headers, &actor) {
        return error.into_response();
    }
    let Ok(Path(organization)) = path else {
        return proposals::invalid_query();
    };
    let Ok(Json(body)) = body else {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_EXPORT_POLICY",
            "מדיניות הייצוא אינה תקינה.",
            false,
            None,
        );
    };
    let mut tx = match state.database.begin().await {
        Ok(tx) => tx,
        Err(_) => return unavailable(),
    };
    let current: Option<(bool, String)> = match sqlx::query_as("SELECT o.external_ai_export_enabled,m.role FROM organizations o JOIN memberships m ON m.organization_id=o.id JOIN users u ON u.id=m.user_id WHERE o.id=$1 AND m.user_id=$2 AND u.status='ACTIVE' FOR UPDATE OF o").bind(organization).bind(actor.user_id).fetch_optional(&mut *tx).await { Ok(value) => value, Err(_) => return unavailable() };
    let Some((enabled, role)) = current else {
        return forbidden();
    };
    if role != "ADMIN" {
        return forbidden();
    }
    if enabled != body.enabled {
        if sqlx::query("UPDATE organizations SET external_ai_export_enabled=$2 WHERE id=$1")
            .bind(organization)
            .bind(body.enabled)
            .execute(&mut *tx)
            .await
            .is_err()
        {
            return unavailable();
        }
        if sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'EXTERNAL_AI_EXPORT_POLICY_CHANGED',$2,$4,NULL,'SUCCEEDED')").bind(Uuid::new_v4()).bind(organization).bind(actor.user_id).bind(if body.enabled { "enabled" } else { "disabled" }).execute(&mut *tx).await.is_err() { return unavailable(); }
    }
    if tx.commit().await.is_err() {
        return unavailable();
    }
    Json(ExternalExportPolicy {
        enabled: body.enabled,
    })
    .into_response()
}

fn forbidden() -> Response {
    proposals::problem(
        StatusCode::FORBIDDEN,
        "ORGANIZATION_ADMIN_REQUIRED",
        "נדרשת הרשאת מנהל בארגון.",
        false,
        None,
    )
}
fn unavailable() -> Response {
    proposals::problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "UNAVAILABLE",
        "לא ניתן לקרוא או לעדכן את מדיניות הייצוא.",
        true,
        None,
    )
}

#[cfg(all(test, feature = "postgres-tests"))]
mod tests {
    use super::*;
    use sqlx::PgPool;

    #[sqlx::test(migrations = "../../migrations")]
    async fn external_export_setting_is_enabled_by_default_and_bumps_policy_version(pool: PgPool) {
        let organization = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Export policy')")
            .bind(organization)
            .execute(&pool)
            .await
            .unwrap();
        let initial: (bool, i64) = sqlx::query_as(
            "SELECT external_ai_export_enabled,policy_version FROM organizations WHERE id=$1",
        )
        .bind(organization)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(initial, (true, 1));
        sqlx::query("UPDATE organizations SET external_ai_export_enabled=false WHERE id=$1")
            .bind(organization)
            .execute(&pool)
            .await
            .unwrap();
        let disabled: (bool, i64) = sqlx::query_as(
            "SELECT external_ai_export_enabled,policy_version FROM organizations WHERE id=$1",
        )
        .bind(organization)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(disabled, (false, 2));
        sqlx::query("UPDATE organizations SET external_ai_export_enabled=false WHERE id=$1")
            .bind(organization)
            .execute(&pool)
            .await
            .unwrap();
        let unchanged: i64 =
            sqlx::query_scalar("SELECT policy_version FROM organizations WHERE id=$1")
                .bind(organization)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(unchanged, 2);
    }
}
