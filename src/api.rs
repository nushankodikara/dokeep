//! REST API v1 with Bearer/Token authentication and OpenAPI 3.0.3 documentation.

use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;

use crate::auth;
use crate::models::User;
use crate::routes::AppState;

/// Mounts all `/api/v1/*` REST endpoints and `/api/docs`.
pub fn api_router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/openapi.json", get(openapi_spec))
        .route("/api/docs", get(api_docs_page))
        .route("/api/v1/documents", get(list_documents))
        .route(
            "/api/v1/documents/{id}",
            get(get_document).patch(patch_document).delete(delete_document),
        )
        .route("/api/v1/tags", get(list_tags))
        .route("/api/v1/correspondents", get(list_correspondents))
        .route("/api/v1/document-types", get(list_document_types))
        .route("/api/v1/custom-fields", get(list_custom_fields))
        .route("/api/v1/storage-paths", get(list_storage_paths))
        .route("/api/v1/matching-rules", get(list_matching_rules))
        .route("/api/v1/workflows", get(list_workflows))
}

/// Resolves a user from `Authorization: Token <tok>` / `Bearer <tok>` or session cookie.
fn resolve_api_user(state: &AppState, headers: &HeaderMap) -> Option<User> {
    if let Some(auth_hdr) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let token = auth_hdr
            .strip_prefix("Bearer ")
            .or_else(|| auth_hdr.strip_prefix("Token "))
            .map(str::trim);
        if let Some(tok) = token {
            if let Ok(Some(u)) = state.db.get_user_by_api_token(tok) {
                return Some(u);
            }
        }
    }
    let cookie_tok = auth::extract_session_token(headers)?;
    state.db.get_user_by_session(&cookie_tok).ok().flatten()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "Authentication required. Provide Authorization: Bearer <token>." })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ApiSearchParams {
    #[serde(default)]
    q: String,
    #[serde(default)]
    tag: String,
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
}

fn default_page() -> i64 {
    1
}
fn default_per_page() -> i64 {
    25
}

async fn list_documents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(p): Query<ApiSearchParams>,
) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    let tag_filter = (!p.tag.trim().is_empty()).then_some(p.tag.trim());
    match state
        .db
        .search_documents(user.id, &p.q, tag_filter, p.page, p.per_page.clamp(1, 200))
    {
        Ok((docs, total)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "total": total,
                "page": p.page,
                "results": docs
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn get_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    match state.db.get_document(id, user.id) {
        Ok(Some(doc)) => (StatusCode::OK, Json(doc)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Document not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct PatchDocumentPayload {
    title: Option<String>,
    summary: Option<String>,
    document_date: Option<String>,
    correspondent: Option<String>,
    document_type: Option<String>,
    asn: Option<i64>,
}

async fn patch_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(payload): Json<PatchDocumentPayload>,
) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    if !user.can_write() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "Viewer role is read-only" })),
        )
            .into_response();
    }
    let Ok(Some(existing)) = state.db.get_document(id, user.id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Document not found" })),
        )
            .into_response();
    };

    let title = payload.title.unwrap_or(existing.title);
    let summary = payload.summary.unwrap_or(existing.summary);
    let date = payload.document_date.or(existing.document_date);

    let _ = state
        .db
        .update_document_details(id, user.id, &title, &summary, date.as_deref());
    if payload.correspondent.is_some() || payload.document_type.is_some() {
        let _ = state.db.set_document_classification(
            id,
            user.id,
            payload.correspondent.as_deref(),
            payload.document_type.as_deref(),
        );
    }
    if let Some(asn) = payload.asn {
        let _ = state.db.set_document_asn(id, user.id, Some(asn));
    }

    match state.db.get_document(id, user.id) {
        Ok(Some(updated)) => (StatusCode::OK, Json(updated)).into_response(),
        _ => (StatusCode::OK, Json(serde_json::json!({ "status": "updated" }))).into_response(),
    }
}

async fn delete_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    if !user.can_write() {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "Viewer role is read-only" })),
        )
            .into_response();
    }
    let _ = state.db.soft_delete_document(id, user.id);
    (StatusCode::NO_CONTENT, "").into_response()
}

async fn list_tags(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    Json(state.db.list_tags(user.id).unwrap_or_default()).into_response()
}

async fn list_correspondents(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    Json(state.db.list_correspondents(user.id).unwrap_or_default()).into_response()
}

async fn list_document_types(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = resolve_api_user(&state, &headers) else {
        return unauthorized();
    };
    Json(state.db.list_document_types(user.id).unwrap_or_default()).into_response()
}

async fn list_custom_fields(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if resolve_api_user(&state, &headers).is_none() {
        return unauthorized();
    }
    Json(state.db.list_custom_fields().unwrap_or_default()).into_response()
}

async fn list_storage_paths(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if resolve_api_user(&state, &headers).is_none() {
        return unauthorized();
    }
    Json(state.db.list_storage_paths().unwrap_or_default()).into_response()
}

async fn list_matching_rules(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if resolve_api_user(&state, &headers).is_none() {
        return unauthorized();
    }
    Json(state.db.list_matching_rules().unwrap_or_default()).into_response()
}

async fn list_workflows(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if resolve_api_user(&state, &headers).is_none() {
        return unauthorized();
    }
    Json(state.db.list_workflows().unwrap_or_default()).into_response()
}

/// Returns the OpenAPI 3.0.3 JSON specification for Dokeep REST API v1.
async fn openapi_spec() -> impl IntoResponse {
    Json(serde_json::json!({
        "openapi": "3.0.3",
        "info": {
            "title": "Dokeep REST API",
            "version": "2.0.0",
            "description": "Self-hosted document management system REST API with Bearer/Token authentication."
        },
        "components": {
            "securitySchemes": {
                "BearerAuth": {
                    "type": "http",
                    "scheme": "bearer"
                }
            }
        },
        "security": [{ "BearerAuth": [] }],
        "paths": {
            "/api/v1/documents": {
                "get": { "summary": "Search and list documents", "responses": { "200": { "description": "Paginated document list" } } }
            },
            "/api/v1/documents/{id}": {
                "get": { "summary": "Get document metadata and extracted text", "responses": { "200": { "description": "Document object" } } },
                "patch": { "summary": "Update document metadata", "responses": { "200": { "description": "Updated document" } } },
                "delete": { "summary": "Soft-delete document to trash", "responses": { "204": { "description": "Deleted" } } }
            },
            "/api/v1/tags": { "get": { "summary": "List tags", "responses": { "200": { "description": "Tag array" } } } },
            "/api/v1/correspondents": { "get": { "summary": "List correspondents", "responses": { "200": { "description": "Correspondent array" } } } },
            "/api/v1/document-types": { "get": { "summary": "List document types", "responses": { "200": { "description": "DocumentType array" } } } },
            "/api/v1/custom-fields": { "get": { "summary": "List custom fields", "responses": { "200": { "description": "CustomField array" } } } },
            "/api/v1/storage-paths": { "get": { "summary": "List storage paths", "responses": { "200": { "description": "StoragePath array" } } } },
            "/api/v1/matching-rules": { "get": { "summary": "List automatic matching rules", "responses": { "200": { "description": "MatchingRule array" } } } },
            "/api/v1/workflows": { "get": { "summary": "List automated workflows", "responses": { "200": { "description": "Workflow array" } } } }
        }
    }))
}

/// Renders a lightweight Carbon-styled OpenAPI documentation page.
async fn api_docs_page() -> impl IntoResponse {
    Html(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <title>Dokeep OpenAPI Documentation</title>
  <link rel="stylesheet" href="/static/carbon.css" />
  <style>
    body { padding: 2rem; max-width: 960px; margin: 0 auto; }
    pre { background: #161616; color: #f4f4f4; padding: 1rem; overflow-x: auto; font-size: 12px; }
  </style>
</head>
<body>
  <p style="font-family:monospace;font-size:12px;color:#525252;">OPENAPI 3.0.3</p>
  <h1 style="font-size:24px;font-weight:400;margin:0.25rem 0 1rem;">Dokeep REST API v1</h1>
  <p style="margin-bottom:1rem;">Authenticate using <code>Authorization: Bearer &lt;token&gt;</code> or <code>Authorization: Token &lt;token&gt;</code>. Create tokens in <a href="/settings" style="color:#0f62fe;">Settings</a>.</p>
  <p style="margin-bottom:1rem;"><a href="/api/v1/openapi.json" style="color:#0f62fe;">Download openapi.json</a></p>
  <pre id="spec">Loading OpenAPI specification...</pre>
  <script>
    fetch("/api/v1/openapi.json").then(r => r.json()).then(d => {
      document.getElementById("spec").textContent = JSON.stringify(d, null, 2);
    });
  </script>
</body>
</html>"#,
    )
}
