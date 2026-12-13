//! Axum HTTP routes, HTMX partial handlers, and Askama template definitions.

use std::path::Path;
use std::sync::Arc;

use askama::Template;
use axum::{
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post},
    Form, Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tower_http::services::ServeDir;
use tracing::{error, info};

use crate::auth;
use crate::config::Config;
use crate::db::Database;
use crate::models::{
    ApiToken, AppSettings, Correspondent, CustomField, Document, DocumentCustomField, DocumentNote,
    DocumentType, EmailAccount, MatchingRule, QueueStats, SavedView, StoragePath, Tag, User,
    Workflow,
};
use crate::ops;
use crate::worker::{compute_sha256, derive_title_from_filename};

/// Shared application state injected into every Axum handler.
#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub config: Config,
    pub queue_notify: Arc<Notify>,
}

// --- Askama Templates ---

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    error: String,
}

#[derive(Template)]
#[template(path = "register.html")]
struct RegisterTemplate {
    error: String,
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
    username: String,
    documents: Vec<Document>,
    tags: Vec<Tag>,
    saved_views: Vec<SavedView>,
    total_docs: i64,
    non_webp_count: usize,
    page: i64,
    total_pages: i64,
    query: String,
    active_tag: String,
    view: String,
    sort: String,
    flash: String,
}

#[derive(Template)]
#[template(path = "analytics.html")]
struct AnalyticsTemplate {
    username: String,
    stats: QueueStats,
    tag_labels_json: String,
    tag_counts_json: String,
}

#[derive(Template)]
#[template(path = "trash.html")]
struct TrashTemplate {
    username: String,
    documents: Vec<Document>,
}

#[derive(Template)]
#[template(path = "partials/document_list.html")]
struct DocumentListPartial {
    documents: Vec<Document>,
    page: i64,
    total_pages: i64,
    query: String,
    active_tag: String,
    view: String,
    sort: String,
}

#[derive(Template)]
#[template(path = "partials/document_append.html")]
struct DocumentAppendPartial {
    documents: Vec<Document>,
    page: i64,
    total_pages: i64,
    query: String,
    active_tag: String,
    view: String,
    sort: String,
}

#[derive(Template)]
#[template(path = "document.html")]
struct DocumentTemplate {
    username: String,
    doc: Document,
    doc_id: i64,
    next_asn: i64,
    is_encrypted: bool,
    tags: Vec<Tag>,
    notes: Vec<DocumentNote>,
    correspondents: Vec<Correspondent>,
    document_types: Vec<DocumentType>,
    custom_fields: Vec<CustomField>,
    doc_custom_fields: Vec<DocumentCustomField>,
}

#[derive(Template)]
#[template(path = "partials/quick_edit.html")]
struct QuickEditPartial {
    doc: Document,
    next_asn: i64,
    saved: bool,
}

#[derive(Template)]
#[template(path = "partials/note_list.html")]
struct NoteListPartial {
    doc_id: i64,
    notes: Vec<DocumentNote>,
}

#[derive(Template)]
#[template(path = "partials/tag_list.html")]
struct TagListPartial {
    doc_id: i64,
    tags: Vec<Tag>,
}

#[derive(Template)]
#[template(path = "queue.html")]
struct QueueTemplate {
    username: String,
    stats: QueueStats,
    documents: Vec<Document>,
}

#[derive(Template)]
#[template(path = "partials/queue_body.html")]
struct QueueBodyPartial {
    stats: QueueStats,
    documents: Vec<Document>,
}

#[derive(Template)]
#[template(path = "verify_totp.html")]
struct VerifyTotpTemplate {
    error: String,
}

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsTemplate {
    username: String,
    user_role: String,
    is_admin: bool,
    totp_enabled: bool,
    totp_qr_base64: String,
    totp_pending_secret: String,
    users: Vec<User>,
    api_tokens: Vec<ApiToken>,
    new_token: String,
    storage_paths: Vec<StoragePath>,
    custom_fields: Vec<CustomField>,
    matching_rules: Vec<MatchingRule>,
    workflows: Vec<Workflow>,
    email_accounts: Vec<EmailAccount>,
    settings: AppSettings,
    consume_dir: String,
    ocr_language: String,
    notice: String,
    error: String,
}

fn render_template<T: Template>(tmpl: T) -> Response {
    match tmpl.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            error!("Template rendering error: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Template rendering error").into_response()
        }
    }
}

/// Builds the complete Axum router for Dokeep.
pub fn build_router(state: AppState) -> Router {
    let max_body = state.config.max_upload_bytes;
    let uploads_service = ServeDir::new(&state.config.uploads_dir);
    let thumbnails_service = ServeDir::new(&state.config.thumbnails_dir);
    let static_service = ServeDir::new("static");

    Router::new()
        .route("/health", get(health))
        .route("/", get(index))
        .route("/login", get(login_page).post(login_submit))
        .route("/verify-totp", get(verify_totp_page).post(verify_totp_submit))
        .route("/register", get(register_page).post(register_submit))
        .route("/logout", post(logout))
        .route("/dashboard", get(dashboard))
        .route("/analytics", get(analytics_page))
        .route("/documents/list", get(documents_list_partial))
        .route("/documents/bulk", post(bulk_action))
        .route("/images/convert-webp", post(convert_non_webp_background))
        .route("/upload", post(upload_document))
        .route("/api/upload", post(api_upload_document))
        .route("/views", post(create_saved_view))
        .route("/views/{id}/delete", post(delete_saved_view))
        .route("/trash", get(trash_page))
        .route("/trash/{id}/restore", post(restore_trash_document))
        .route("/trash/{id}/purge", post(purge_trash_document))
        .route("/trash/empty", post(empty_trash))
        .route("/document/{id}", get(document_detail))
        .route("/document/{id}/download", get(download_document))
        .route("/document/{id}/details", post(update_document_details))
        .route("/document/{id}/tags", post(add_document_tag))
        .route("/document/{id}/tags/{tag_id}", delete(remove_document_tag))
        .route("/document/{id}/notes", post(add_document_note))
        .route("/document/{id}/notes/{note_id}", delete(remove_document_note))
        .route("/document/{id}/reprocess", post(reprocess_document))
        .route("/document/{id}/split", post(split_document))
        .route("/document/{id}/pdf/crop", post(crop_document_pdf))
        .route("/document/{id}/image/edit", post(edit_document_image))
        .route("/document/{id}/pdfa", post(convert_document_pdfa))
        .route("/document/{id}/decrypt", post(decrypt_document_pdf))
        .route("/document/{id}/custom-fields", post(save_document_custom_field))
        .route("/document/{id}/quick-edit", get(quick_edit_get).post(quick_edit_post))
        .route("/document/{id}/delete", post(delete_document))
        .route("/queue", get(queue_page))
        .route("/queue/partial", get(queue_partial))
        .route("/settings", get(settings_page))
        .route("/settings/ai", post(update_ai_settings))
        .route("/settings/password", post(update_password))
        .route("/settings/totp/enable", post(enable_totp))
        .route("/settings/totp/disable", post(disable_totp))
        .route("/settings/users/{id}/role", post(update_user_role))
        .route("/settings/tokens", post(create_api_token_handler))
        .route("/settings/tokens/{id}/delete", post(delete_api_token_handler))
        .route("/settings/storage-paths", post(create_storage_path_handler))
        .route("/settings/custom-fields", post(create_custom_field_handler))
        .route("/settings/matching-rules", post(create_matching_rule_handler))
        .route("/settings/workflows", post(create_workflow_handler))
        .route("/settings/email-accounts", post(create_email_account_handler))
        .route("/settings/export", get(export_backup))
        .route("/settings/backup/s3", post(backup_to_s3_handler))
        .merge(crate::api::api_router())
        .nest_service("/uploads", uploads_service)
        .nest_service("/thumbnails", thumbnails_service)
        .nest_service("/static", static_service)
        .layer(DefaultBodyLimit::max(max_body))
        .with_state(state)
}

// --- Helper: Resolve Authenticated User ---

fn current_user(state: &AppState, headers: &HeaderMap) -> Option<User> {
    let token = auth::extract_session_token(headers)?;
    state.db.get_user_by_session(&token).ok().flatten()
}

// --- Handlers ---

async fn health() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if current_user(&state, &headers).is_some() {
        return Redirect::to("/dashboard").into_response();
    }
    if state.db.count_users().unwrap_or(0) == 0 {
        return Redirect::to("/register").into_response();
    }
    Redirect::to("/login").into_response()
}

async fn login_page() -> Response {
    render_template(LoginTemplate {
        error: String::new(),
    })
}

#[derive(Deserialize)]
struct AuthForm {
    username: String,
    password: String,
}

async fn login_submit(
    State(state): State<AppState>,
    Form(form): Form<AuthForm>,
) -> Response {
    let username = form.username.trim();
    match state.db.find_user_for_login(username) {
        Ok(Some((user, hash))) if auth::verify_password(&form.password, &hash) => {
            let needs_totp = user.totp_enabled;
            match state.db.create_session_with_totp(
                user.id,
                state.config.session_lifetime_hours,
                !needs_totp,
            ) {
                Ok(token) => {
                    let cookie = auth::build_session_cookie(
                        &token,
                        state.config.session_lifetime_hours * 3600,
                    );
                    let target = if needs_totp {
                        "/verify-totp"
                    } else {
                        "/dashboard"
                    };
                    (
                        StatusCode::SEE_OTHER,
                        [(header::SET_COOKIE, cookie), (header::LOCATION, target.into())],
                    )
                        .into_response()
                }
                Err(e) => {
                    error!("Session creation failed: {e}");
                    render_template(LoginTemplate {
                        error: "Failed to create session.".into(),
                    })
                }
            }
        }
        _ => render_template(LoginTemplate {
            error: "Invalid username or password.".into(),
        }),
    }
}

async fn verify_totp_page() -> Response {
    render_template(VerifyTotpTemplate {
        error: String::new(),
    })
}

#[derive(Deserialize)]
struct TotpVerifyForm {
    code: String,
}

async fn verify_totp_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<TotpVerifyForm>,
) -> Response {
    let Some(token) = auth::extract_session_token(&headers) else {
        return Redirect::to("/login").into_response();
    };
    let Ok(Some(user)) = state.db.get_pending_totp_user_by_session(&token) else {
        return Redirect::to("/login").into_response();
    };
    let Ok(Some(secret)) = state.db.get_totp_secret(user.id) else {
        return Redirect::to("/login").into_response();
    };

    if auth::verify_totp_code(&secret, &form.code) {
        let _ = state.db.mark_session_totp_verified(&token);
        return Redirect::to("/dashboard").into_response();
    }

    render_template(VerifyTotpTemplate {
        error: "Invalid 6-digit authentication code.".into(),
    })
}

async fn register_page() -> Response {
    render_template(RegisterTemplate {
        error: String::new(),
    })
}

async fn register_submit(
    State(state): State<AppState>,
    Form(form): Form<AuthForm>,
) -> Response {
    let username = form.username.trim();
    if username.len() < 3 || form.password.len() < 8 {
        return render_template(RegisterTemplate {
            error: "Username must be at least 3 characters and password at least 8 characters."
                .into(),
        });
    }

    let Ok(hash) = auth::hash_password(&form.password) else {
        return render_template(RegisterTemplate {
            error: "Could not hash password.".into(),
        });
    };

    match state.db.create_user(username, &hash) {
        Ok(_) => Redirect::to("/login").into_response(),
        Err(_) => render_template(RegisterTemplate {
            error: "Username is already registered.".into(),
        }),
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = auth::extract_session_token(&headers) {
        let _ = state.db.delete_session(&token);
    }
    (
        StatusCode::SEE_OTHER,
        [
            (header::SET_COOKIE, auth::clear_session_cookie()),
            (header::LOCATION, "/login".into()),
        ],
    )
        .into_response()
}

#[derive(Deserialize)]
struct SearchParams {
    #[serde(default)]
    q: String,
    #[serde(default)]
    tag: String,
    #[serde(default = "default_view")]
    view: String,
    #[serde(default = "default_sort")]
    sort: String,
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default)]
    append: bool,
    #[serde(default)]
    flash: String,
}

fn default_view() -> String {
    "list".to_string()
}

fn default_sort() -> String {
    "date_desc".to_string()
}

fn default_page() -> i64 {
    1
}

async fn dashboard(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SearchParams>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let per_page = 20;
    let tag_filter = if params.tag.trim().is_empty() {
        None
    } else {
        Some(params.tag.trim())
    };
    let view = if params.view == "gallery" {
        "gallery".to_string()
    } else {
        "list".to_string()
    };

    let (documents, total_docs) = state
        .db
        .search_documents_sorted(user.id, &params.q, tag_filter, &params.sort, params.page, per_page)
        .unwrap_or_default();
    let tags = state.db.list_tags(user.id).unwrap_or_default();
    let saved_views = state.db.list_saved_views(user.id).unwrap_or_default();
    let non_webp_count = state.db.list_non_webp_images(user.id).map(|v| v.len()).unwrap_or(0);
    let total_pages = ((total_docs + per_page - 1) / per_page).max(1);

    render_template(DashboardTemplate {
        username: user.username,
        documents,
        tags,
        saved_views,
        total_docs,
        non_webp_count,
        page: params.page.max(1),
        total_pages,
        query: params.q,
        active_tag: params.tag,
        view,
        sort: params.sort,
        flash: params.flash,
    })
}

async fn analytics_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let (stats, _) = state.db.get_queue(user.id).unwrap_or_default();
    let tags = state.db.list_tags(user.id).unwrap_or_default();
    let top_tags: Vec<_> = tags.into_iter().take(10).collect();
    let labels: Vec<String> = top_tags.iter().map(|t| t.name.clone()).collect();
    let counts: Vec<i64> = top_tags.iter().map(|t| t.document_count).collect();

    render_template(AnalyticsTemplate {
        username: user.username,
        stats,
        tag_labels_json: serde_json::to_string(&labels).unwrap_or_else(|_| "[]".into()),
        tag_counts_json: serde_json::to_string(&counts).unwrap_or_else(|_| "[]".into()),
    })
}

async fn documents_list_partial(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SearchParams>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };

    let per_page = 20;
    let tag_filter = if params.tag.trim().is_empty() {
        None
    } else {
        Some(params.tag.trim())
    };
    let view = if params.view == "gallery" {
        "gallery".to_string()
    } else {
        "list".to_string()
    };

    let (documents, total_docs) = state
        .db
        .search_documents_sorted(user.id, &params.q, tag_filter, &params.sort, params.page, per_page)
        .unwrap_or_default();
    let total_pages = ((total_docs + per_page - 1) / per_page).max(1);

    if params.append {
        return render_template(DocumentAppendPartial {
            documents,
            page: params.page.max(1),
            total_pages,
            query: params.q,
            active_tag: params.tag,
            view,
            sort: params.sort,
        });
    }

    render_template(DocumentListPartial {
        documents,
        page: params.page.max(1),
        total_pages,
        query: params.q,
        active_tag: params.tag,
        view,
        sort: params.sort,
    })
}

async fn upload_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let mut custom_title = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name() {
            Some("title") => {
                if let Ok(val) = field.text().await {
                    custom_title = val.trim().to_string();
                }
            }
            Some("file") | Some("files") => {
                let name = field.file_name().unwrap_or("").to_string();
                if let Ok(bytes) = field.bytes().await {
                    if !name.is_empty() && !bytes.is_empty() {
                        files.push((name, bytes.to_vec()));
                    }
                }
            }
            _ => {}
        }
    }

    if files.is_empty() {
        return Redirect::to("/dashboard?flash=No+files+provided").into_response();
    }

    let multiple = files.len() > 1;
    let mut queued_count = 0usize;
    let mut duplicate_count = 0usize;

    for (filename, file_bytes) in files {
        let file_hash = compute_sha256(&file_bytes);
        if state
            .db
            .document_hash_exists(user.id, &file_hash)
            .unwrap_or(false)
        {
            duplicate_count += 1;
            continue;
        }

        let ext = Path::new(&filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        let stored_filename = format!("{}{}", uuid::Uuid::new_v4(), ext);
        let dest_path = state.config.uploads_dir.join(&stored_filename);

        if let Err(e) = std::fs::write(&dest_path, &file_bytes) {
            error!("Failed to save uploaded file {filename}: {e}");
            continue;
        }

        let mime = mime_guess::from_path(&filename)
            .first_or_octet_stream()
            .to_string();
        // Auto-derive title from filename for multi-file uploads or when title is blank.
        let final_title = if multiple || custom_title.is_empty() {
            derive_title_from_filename(&filename)
        } else {
            custom_title.clone()
        };

        match state.db.insert_queued_document(
            user.id,
            &final_title,
            &filename,
            &stored_filename,
            &mime,
            file_bytes.len() as i64,
            &file_hash,
        ) {
            Ok(doc_id) => {
                if let Some(d) = crate::extract::extract_english_date(&filename) {
                    let _ = state.db.update_document_details(doc_id, user.id, &final_title, "", Some(&d));
                }
                info!("Queued uploaded document {doc_id} ({filename})");
                queued_count += 1;
                state.queue_notify.notify_one();
            }
            Err(e) => {
                error!("Failed to insert document record for {filename}: {e}");
                let _ = std::fs::remove_file(&dest_path);
            }
        }
    }

    if queued_count > 0 {
        let msg = if duplicate_count > 0 {
            format!("Queued+{queued_count}+file(s),+skipped+{duplicate_count}+duplicate(s)")
        } else {
            format!("Queued+{queued_count}+file(s)+for+indexing")
        };
        Redirect::to(&format!("/dashboard?flash={msg}")).into_response()
    } else if duplicate_count > 0 {
        Redirect::to("/dashboard?flash=All+uploaded+files+were+duplicates").into_response()
    } else {
        Redirect::to("/dashboard?flash=Failed+to+queue+uploaded+files").into_response()
    }
}

#[derive(Serialize)]
struct ApiUploadResult {
    queued: usize,
    duplicates: usize,
    errors: usize,
}

async fn api_upload_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({"error": "Unauthorized"})))
            .into_response();
    };

    let mut queued = 0usize;
    let mut duplicates = 0usize;
    let mut errors = 0usize;

    while let Ok(Some(field)) = multipart.next_field().await {
        if !matches!(field.name(), Some("file") | Some("files")) {
            continue;
        }
        let filename = field.file_name().unwrap_or("").to_string();
        let Ok(bytes) = field.bytes().await else {
            errors += 1;
            continue;
        };
        if filename.is_empty() || bytes.is_empty() {
            continue;
        }

        let file_hash = compute_sha256(&bytes);
        if state
            .db
            .document_hash_exists(user.id, &file_hash)
            .unwrap_or(false)
        {
            duplicates += 1;
            continue;
        }

        let ext = Path::new(&filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        let stored_filename = format!("{}{}", uuid::Uuid::new_v4(), ext);
        let dest_path = state.config.uploads_dir.join(&stored_filename);

        if let Err(e) = tokio::fs::write(&dest_path, &bytes).await {
            error!("Async upload write failed for {filename}: {e}");
            errors += 1;
            continue;
        }

        let mime = mime_guess::from_path(&filename)
            .first_or_octet_stream()
            .to_string();
        let title = derive_title_from_filename(&filename);

        match state.db.insert_queued_document(
            user.id,
            &title,
            &filename,
            &stored_filename,
            &mime,
            bytes.len() as i64,
            &file_hash,
        ) {
            Ok(doc_id) => {
                if let Some(d) = crate::extract::extract_english_date(&filename) {
                    let _ = state.db.update_document_details(doc_id, user.id, &title, "", Some(&d));
                }
                info!("Background upload queued document {doc_id} ({filename})");
                queued += 1;
                state.queue_notify.notify_one();
            }
            Err(e) => {
                error!("Failed to insert document record for {filename}: {e}");
                let _ = tokio::fs::remove_file(&dest_path).await;
                errors += 1;
            }
        }
    }

    (
        StatusCode::OK,
        Json(ApiUploadResult {
            queued,
            duplicates,
            errors,
        }),
    )
        .into_response()
}

/// Formats a download filename as `"{date} {title}.{ext}"` (or `"{title}.{ext}"` if no date).
pub fn format_download_filename(
    document_date: Option<&str>,
    title: &str,
    original_filename: &str,
) -> String {
    let ext = Path::new(original_filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default();
    let clean_title: String = title
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect();
    let base = match document_date.map(str::trim).filter(|d| !d.is_empty()) {
        Some(date) => format!("{date} {clean_title}"),
        None => clean_title,
    };
    format!("{base}{ext}")
}

async fn download_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let Ok(Some(doc)) = state.db.get_document(id, user.id) else {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    };
    let path = state.config.uploads_dir.join(&doc.stored_filename);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return (StatusCode::NOT_FOUND, "Stored file missing").into_response();
    };
    let download_name = format_download_filename(
        doc.document_date.as_deref(),
        &doc.title,
        &doc.original_filename,
    );
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, doc.mime_type),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{download_name}\""),
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn document_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let Ok(Some(doc)) = state.db.get_document(id, user.id) else {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    };
    let tags = doc.tags.clone();
    let notes = state.db.list_notes(id, user.id).unwrap_or_default();
    let correspondents = state.db.list_correspondents(user.id).unwrap_or_default();
    let document_types = state.db.list_document_types(user.id).unwrap_or_default();
    let custom_fields = state.db.list_custom_fields().unwrap_or_default();
    let doc_custom_fields = state.db.list_document_custom_fields(id).unwrap_or_default();
    let next_asn = state.db.next_asn(user.id).unwrap_or(1);
    let is_encrypted = doc.mime_type == "application/pdf"
        && ops::is_pdf_encrypted(&state.config.uploads_dir.join(&doc.stored_filename));

    render_template(DocumentTemplate {
        username: user.username,
        doc,
        doc_id: id,
        next_asn,
        is_encrypted,
        tags,
        notes,
        correspondents,
        document_types,
        custom_fields,
        doc_custom_fields,
    })
}

#[derive(Deserialize)]
struct UpdateDetailsForm {
    title: String,
    summary: String,
    document_date: String,
    #[serde(default)]
    correspondent: String,
    #[serde(default)]
    document_type: String,
    #[serde(default)]
    asn: String,
}

async fn update_document_details(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<UpdateDetailsForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let date_opt = if form.document_date.trim().is_empty() {
        None
    } else {
        Some(form.document_date.trim())
    };
    let _ = state.db.update_document_details(
        id,
        user.id,
        form.title.trim(),
        form.summary.trim(),
        date_opt,
    );
    let _ = state.db.set_document_classification(
        id,
        user.id,
        Some(form.correspondent.trim()),
        Some(form.document_type.trim()),
    );
    let asn_opt = form.asn.trim().parse::<i64>().ok().filter(|&n| n > 0);
    let _ = state.db.set_document_asn(id, user.id, asn_opt);
    Redirect::to(&format!("/document/{id}")).into_response()
}

#[derive(Deserialize)]
struct AddNoteForm {
    note: String,
}

async fn add_document_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<AddNoteForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };
    if state.db.get_document(id, user.id).ok().flatten().is_none() {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    }
    if !form.note.trim().is_empty() {
        let _ = state.db.add_note(id, user.id, &form.note);
    }
    let notes = state.db.list_notes(id, user.id).unwrap_or_default();
    render_template(NoteListPartial { doc_id: id, notes })
}

async fn remove_document_note(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((id, note_id)): AxumPath<(i64, i64)>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };
    let _ = state.db.delete_note(note_id, user.id);
    let notes = state.db.list_notes(id, user.id).unwrap_or_default();
    render_template(NoteListPartial { doc_id: id, notes })
}

async fn bulk_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let mut action = String::new();
    let mut tag = String::new();
    let mut doc_ids: Vec<i64> = Vec::new();

    for pair in body.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let decoded_v = urlencoding::decode(v).unwrap_or_default().replace('+', " ");
            match k {
                "action" => action = decoded_v,
                "tag" => tag = decoded_v,
                "doc_ids" => {
                    if let Ok(id) = decoded_v.parse::<i64>() {
                        doc_ids.push(id);
                    }
                }
                _ => {}
            }
        }
    }

    if doc_ids.is_empty() {
        return Redirect::to("/dashboard?flash=No+documents+selected").into_response();
    }

    match action.as_str() {
        "delete" => {
            if let Ok(count) = state.db.bulk_soft_delete_documents(user.id, &doc_ids) {
                return Redirect::to(&format!(
                    "/dashboard?flash=Moved+{count}+document(s)+to+trash"
                ))
                .into_response();
            }
        }
        "tag" if !tag.trim().is_empty() => {
            if let Ok(count) = state.db.bulk_add_tag(user.id, &doc_ids, tag.trim()) {
                let model_path = state.config.models_dir.join("tag_classifier.json");
                let mut clf = crate::classifier::LocalTagClassifier::load_or_init(&model_path);
                for &did in &doc_ids {
                    if let Ok(Some(doc)) = state.db.get_document(did, user.id) {
                        let text = format!("{} {} {}", doc.title, doc.original_filename, doc.content);
                        clf.learn(&text, &[tag.trim().to_string()]);
                    }
                }
                let _ = clf.save(&model_path);
                return Redirect::to(&format!(
                    "/dashboard?flash=Tagged+{count}+document(s)"
                ))
                .into_response();
            }
        }
        "merge" => {
            if !user.can_write() {
                return Redirect::to("/dashboard?flash=Viewer+role+is+read-only").into_response();
            }
            match ops::merge_documents(&state.db, &state.config, user.id, &doc_ids, "") {
                Ok(new_id) => {
                    state.queue_notify.notify_one();
                    return Redirect::to(&format!("/document/{new_id}")).into_response();
                }
                Err(e) => {
                    error!("Merge failed: {e}");
                    return Redirect::to("/dashboard?flash=Merge+failed+(select+at+least+2+documents)")
                        .into_response();
                }
            }
        }
        _ => {}
    }

    Redirect::to("/dashboard").into_response()
}

#[derive(Deserialize)]
struct SavedViewForm {
    name: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    tag_filter: String,
}

async fn create_saved_view(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SavedViewForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if !form.name.trim().is_empty() {
        let _ = state
            .db
            .create_saved_view(user.id, &form.name, &form.query, &form.tag_filter);
    }
    Redirect::to("/dashboard?flash=Saved+view+created").into_response()
}

async fn delete_saved_view(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let _ = state.db.delete_saved_view(id, user.id);
    Redirect::to("/dashboard").into_response()
}

async fn trash_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let documents = state.db.list_trash(user.id).unwrap_or_default();
    render_template(TrashTemplate {
        username: user.username,
        documents,
    })
}

async fn restore_trash_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let _ = state.db.restore_document(id, user.id);
    Redirect::to("/trash").into_response()
}

async fn purge_trash_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if let Ok(Some((stored, thumb))) = state.db.delete_document(id, user.id) {
        let _ = std::fs::remove_file(state.config.uploads_dir.join(stored));
        if let Some(t) = thumb {
            let _ = std::fs::remove_file(state.config.thumbnails_dir.join(t));
        }
    }
    Redirect::to("/trash").into_response()
}

async fn empty_trash(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if let Ok(removed) = state.db.empty_trash(user.id) {
        for (stored, thumb) in removed {
            let _ = std::fs::remove_file(state.config.uploads_dir.join(stored));
            if let Some(t) = thumb {
                let _ = std::fs::remove_file(state.config.thumbnails_dir.join(t));
            }
        }
    }
    Redirect::to("/trash").into_response()
}

#[derive(Deserialize)]
struct AddTagForm {
    tag: String,
}

async fn add_document_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<AddTagForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };

    let Ok(Some(doc)) = state.db.get_document(id, user.id) else {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    };

    let _ = state.db.add_tag_to_document(id, &form.tag);

    // Online learning: associate the new tag with this document's tokens and persist.
    let model_path = state.config.models_dir.join("tag_classifier.json");
    let mut clf = crate::classifier::LocalTagClassifier::load_or_init(&model_path);
    let text = format!("{} {} {}", doc.title, doc.original_filename, doc.content);
    clf.learn(&text, &[form.tag.clone()]);
    let _ = clf.save(&model_path);

    let tags = state.db.get_document_tags(id).unwrap_or_default();
    render_template(TagListPartial { doc_id: id, tags })
}

async fn remove_document_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((id, tag_id)): AxumPath<(i64, i64)>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };

    if state.db.get_document(id, user.id).ok().flatten().is_none() {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    }

    let _ = state.db.remove_tag_from_document(id, tag_id);
    let tags = state.db.get_document_tags(id).unwrap_or_default();
    render_template(TagListPartial { doc_id: id, tags })
}

async fn reprocess_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let _ = state.db.requeue_document(id, user.id);
    state.queue_notify.notify_one();
    Redirect::to("/queue").into_response()
}

#[derive(Deserialize)]
struct SplitForm {
    start_page: u32,
    end_page: u32,
}

async fn split_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<SplitForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if !user.can_write() {
        return Redirect::to(&format!("/document/{id}")).into_response();
    }

    match ops::split_pdf_document(
        &state.db,
        &state.config,
        user.id,
        id,
        form.start_page,
        form.end_page,
    ) {
        Ok(new_id) => {
            state.queue_notify.notify_one();
            Redirect::to(&format!("/document/{new_id}")).into_response()
        }
        Err(e) => {
            error!("Split failed for document {id}: {e}");
            Redirect::to(&format!("/document/{id}")).into_response()
        }
    }
}

async fn quick_edit_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };
    let Ok(Some(doc)) = state.db.get_document(id, user.id) else {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    };
    let next_asn = state.db.next_asn(user.id).unwrap_or(1);
    render_template(QuickEditPartial {
        doc,
        next_asn,
        saved: false,
    })
}

async fn quick_edit_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<UpdateDetailsForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };
    if !user.can_write() {
        return (StatusCode::FORBIDDEN, "Viewer role is read-only").into_response();
    }
    let date_opt = (!form.document_date.trim().is_empty()).then_some(form.document_date.trim());
    let _ = state.db.update_document_details(
        id,
        user.id,
        form.title.trim(),
        form.summary.trim(),
        date_opt,
    );
    let _ = state.db.set_document_classification(
        id,
        user.id,
        Some(form.correspondent.trim()),
        Some(form.document_type.trim()),
    );
    let asn_opt = form.asn.trim().parse::<i64>().ok().filter(|&n| n > 0);
    let _ = state.db.set_document_asn(id, user.id, asn_opt);
    let haystack = format!("{} {}", form.title, form.summary);
    let _ = ops::apply_rules_and_workflows(&state.db, user.id, id, "update", &haystack);

    let Ok(Some(doc)) = state.db.get_document(id, user.id) else {
        return (StatusCode::NOT_FOUND, "Document not found").into_response();
    };
    let next_asn = state.db.next_asn(user.id).unwrap_or(1);
    render_template(QuickEditPartial {
        doc,
        next_asn,
        saved: true,
    })
}

async fn convert_non_webp_background(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let docs = state.db.list_non_webp_images(user.id).unwrap_or_default();
    let count = docs.len();
    if count == 0 {
        return Redirect::to("/dashboard?flash=All+images+are+already+WebP").into_response();
    }

    let db = state.db.clone();
    let uploads_dir = state.config.uploads_dir.clone();
    let thumbs_dir = state.config.thumbnails_dir.clone();

    tokio::spawn(async move {
        for doc in docs {
            let src = uploads_dir.join(&doc.stored_filename);
            let webp_name = format!("{}.webp", uuid::Uuid::new_v4());
            let dst = uploads_dir.join(&webp_name);
            let thumb_dir = thumbs_dir.clone();
            let doc_id = doc.id;

            let res = tokio::task::spawn_blocking(move || -> anyhow::Result<Option<String>> {
                crate::extract::convert_image_to_webp(&src, &dst)?;
                let thumb_name = format!("doc_{doc_id}.jpg");
                let mut saved_thumb = None;
                if let Ok(img) = image::open(&dst) {
                    if img.thumbnail(480, 480).to_rgb8().save(thumb_dir.join(&thumb_name)).is_ok() {
                        saved_thumb = Some(thumb_name);
                    }
                }
                Ok(saved_thumb)
            })
            .await;

            if let Ok(Ok(thumb)) = res {
                let webp_path = uploads_dir.join(&webp_name);
                let new_size = std::fs::metadata(&webp_path).map(|m| m.len() as i64).unwrap_or(doc.file_size);
                if db
                    .update_document_file_format(doc.id, &webp_name, "image/webp", new_size, thumb.as_deref())
                    .is_ok()
                {
                    let _ = std::fs::remove_file(uploads_dir.join(&doc.stored_filename));
                }
            }
        }
        info!("Background WebP conversion completed for {count} image(s)");
    });

    Redirect::to(&format!(
        "/dashboard?flash=Converting+{count}+image(s)+to+WebP+in+the+background"
    ))
    .into_response()
}

#[derive(Deserialize)]
struct ImageEditForm {
    action: String,
    #[serde(default)]
    crop_x: u32,
    #[serde(default)]
    crop_y: u32,
    #[serde(default = "default_hundred")]
    crop_w: u32,
    #[serde(default = "default_hundred")]
    crop_h: u32,
}

fn default_hundred() -> u32 {
    100
}

async fn edit_document_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<ImageEditForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if !user.can_write() {
        return Redirect::to(&format!("/document/{id}")).into_response();
    }
    if let Ok(Some(doc)) = state.db.get_document(id, user.id) {
        let src = state.config.uploads_dir.join(&doc.stored_filename);
        let new_name = format!("{}.webp", uuid::Uuid::new_v4());
        let dst = state.config.uploads_dir.join(&new_name);
        if let Ok(thumb) = ops::edit_image_document(
            &src,
            &dst,
            &state.config.thumbnails_dir,
            id,
            &form.action,
            form.crop_x,
            form.crop_y,
            form.crop_w,
            form.crop_h,
        ) {
            let new_size = std::fs::metadata(&dst).map(|m| m.len() as i64).unwrap_or(doc.file_size);
            if state
                .db
                .update_document_file_format(id, &new_name, "image/webp", new_size, Some(&thumb))
                .is_ok()
            {
                let _ = std::fs::remove_file(&src);
            }
        }
    }
    Redirect::to(&format!("/document/{id}")).into_response()
}

#[derive(Deserialize)]
struct PdfCropForm {
    #[serde(default)]
    top: i32,
    #[serde(default)]
    right: i32,
    #[serde(default)]
    bottom: i32,
    #[serde(default)]
    left: i32,
}

async fn crop_document_pdf(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<PdfCropForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if !user.can_write() {
        return Redirect::to(&format!("/document/{id}")).into_response();
    }
    if let Ok(Some(doc)) = state.db.get_document(id, user.id) {
        let src = state.config.uploads_dir.join(&doc.stored_filename);
        let tmp = state.config.uploads_dir.join(format!("crop_{}", doc.stored_filename));
        if ops::crop_pdf_margins(&src, &tmp, form.top, form.right, form.bottom, form.left).is_ok() {
            let _ = std::fs::rename(&tmp, &src);
        }
    }
    Redirect::to(&format!("/document/{id}")).into_response()
}

async fn convert_document_pdfa(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if let Ok(Some(doc)) = state.db.get_document(id, user.id) {
        let src = state.config.uploads_dir.join(&doc.stored_filename);
        let tmp = state.config.uploads_dir.join(format!("pdfa_{}", doc.stored_filename));
        if ops::convert_to_pdfa_with_ocr(&src, &tmp, &state.config.ocr_language).is_ok() {
            let _ = std::fs::rename(&tmp, &src);
        }
    }
    Redirect::to(&format!("/document/{id}")).into_response()
}

#[derive(Deserialize)]
struct DecryptForm {
    password: String,
}

async fn decrypt_document_pdf(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<DecryptForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if let Ok(Some(doc)) = state.db.get_document(id, user.id) {
        let src = state.config.uploads_dir.join(&doc.stored_filename);
        let tmp = state.config.uploads_dir.join(format!("dec_{}", doc.stored_filename));
        if ops::decrypt_pdf(&src, &tmp, &form.password).is_ok() {
            let _ = std::fs::rename(&tmp, &src);
            let _ = state.db.requeue_document(id, user.id);
            state.queue_notify.notify_one();
        }
    }
    Redirect::to(&format!("/document/{id}")).into_response()
}

#[derive(Deserialize)]
struct DocCustomFieldForm {
    field_id: i64,
    value: String,
}

async fn save_document_custom_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Form(form): Form<DocCustomFieldForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if state.db.get_document(id, user.id).ok().flatten().is_some() {
        let _ = state
            .db
            .set_document_custom_field(id, form.field_id, &form.value);
    }
    Redirect::to(&format!("/document/{id}")).into_response()
}

async fn delete_document(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let _ = state.db.soft_delete_document(id, user.id);
    Redirect::to("/dashboard?flash=Document+moved+to+trash").into_response()
}

async fn queue_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let (stats, documents) = state.db.get_queue(user.id).unwrap_or_default();
    render_template(QueueTemplate {
        username: user.username,
        stats,
        documents,
    })
}

async fn queue_partial(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };

    let (stats, documents) = state.db.get_queue(user.id).unwrap_or_default();
    render_template(QueueBodyPartial { stats, documents })
}

#[derive(Deserialize)]
struct SettingsQuery {
    #[serde(default)]
    notice: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    new_token: String,
}

async fn settings_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SettingsQuery>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    let settings = state.db.get_settings().unwrap_or_else(|_| AppSettings {
        ai_enabled: state.config.ai_enabled_default,
        ai_provider: state.config.ai_provider.clone(),
        ollama_host: state.config.ollama_host.clone(),
        ollama_model: state.config.ollama_model.clone(),
        openai_base_url: state.config.openai_base_url.clone(),
        openai_model: state.config.openai_model.clone(),
    });

    let (totp_pending_secret, totp_qr_base64) = if !user.totp_enabled {
        let sec = auth::generate_totp_secret();
        let qr = auth::totp_qr_base64(&user.username, &sec).unwrap_or_default();
        (sec, qr)
    } else {
        (String::new(), String::new())
    };

    let users = if user.is_admin() {
        state.db.list_users().unwrap_or_default()
    } else {
        Vec::new()
    };
    let api_tokens = state.db.list_api_tokens(user.id).unwrap_or_default();
    let storage_paths = state.db.list_storage_paths().unwrap_or_default();
    let custom_fields = state.db.list_custom_fields().unwrap_or_default();
    let matching_rules = state.db.list_matching_rules().unwrap_or_default();
    let workflows = state.db.list_workflows().unwrap_or_default();
    let email_accounts = state.db.list_email_accounts().unwrap_or_default();

    render_template(SettingsTemplate {
        username: user.username.clone(),
        user_role: user.role.clone(),
        is_admin: user.is_admin(),
        totp_enabled: user.totp_enabled,
        totp_qr_base64,
        totp_pending_secret,
        users,
        api_tokens,
        new_token: q.new_token,
        storage_paths,
        custom_fields,
        matching_rules,
        workflows,
        email_accounts,
        settings,
        consume_dir: state.config.consume_dir.display().to_string(),
        ocr_language: state.config.ocr_language.clone(),
        notice: q.notice,
        error: q.error,
    })
}

#[derive(Deserialize)]
struct NameForm {
    name: String,
}

async fn create_api_token_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<NameForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if let Ok((_, raw)) = state.db.create_api_token(user.id, &form.name) {
        return Redirect::to(&format!("/settings?notice=API+token+created&new_token={raw}"))
            .into_response();
    }
    Redirect::to("/settings?error=Failed+to+create+token").into_response()
}

async fn delete_api_token_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let _ = state.db.delete_api_token(id, user.id);
    Redirect::to("/settings?notice=API+token+revoked").into_response()
}

#[derive(Deserialize)]
struct StoragePathForm {
    name: String,
    path_template: String,
}

async fn create_storage_path_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<StoragePathForm>,
) -> Response {
    if current_user(&state, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    let _ = state.db.create_storage_path(&form.name, &form.path_template);
    Redirect::to("/settings?notice=Storage+path+created").into_response()
}

#[derive(Deserialize)]
struct CustomFieldForm {
    name: String,
    field_type: String,
}

async fn create_custom_field_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CustomFieldForm>,
) -> Response {
    if current_user(&state, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    let _ = state.db.create_custom_field(&form.name, &form.field_type);
    Redirect::to("/settings?notice=Custom+field+created").into_response()
}

#[derive(Deserialize)]
struct MatchingRuleForm {
    name: String,
    pattern: String,
    match_type: String,
    #[serde(default)]
    assign_tag: String,
    #[serde(default)]
    assign_correspondent: String,
    #[serde(default)]
    assign_document_type: String,
}

async fn create_matching_rule_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<MatchingRuleForm>,
) -> Response {
    if current_user(&state, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    let _ = state.db.create_matching_rule(
        &form.name,
        &form.pattern,
        &form.match_type,
        &form.assign_tag,
        &form.assign_correspondent,
        &form.assign_document_type,
    );
    Redirect::to("/settings?notice=Matching+rule+created").into_response()
}

#[derive(Deserialize)]
struct WorkflowForm {
    name: String,
    trigger_event: String,
    #[serde(default)]
    filter_pattern: String,
    #[serde(default)]
    action_add_tag: String,
    #[serde(default)]
    action_set_correspondent: String,
    #[serde(default)]
    action_set_document_type: String,
}

async fn create_workflow_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<WorkflowForm>,
) -> Response {
    if current_user(&state, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    let _ = state.db.create_workflow(
        &form.name,
        &form.trigger_event,
        &form.filter_pattern,
        &form.action_add_tag,
        &form.action_set_correspondent,
        &form.action_set_document_type,
    );
    Redirect::to("/settings?notice=Workflow+created").into_response()
}

#[derive(Deserialize)]
struct EmailAccountForm {
    name: String,
    host: String,
    port: i64,
    username: String,
    password: String,
    folder: String,
}

async fn create_email_account_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<EmailAccountForm>,
) -> Response {
    if current_user(&state, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    let _ = state.db.create_email_account(
        &form.name,
        &form.host,
        form.port,
        &form.username,
        &form.password,
        &form.folder,
    );
    Redirect::to("/settings?notice=Email+account+saved").into_response()
}

#[derive(Deserialize)]
struct EnableTotpForm {
    secret: String,
    code: String,
}

async fn enable_totp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<EnableTotpForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if !auth::verify_totp_code(&form.secret, &form.code) {
        return Redirect::to("/settings?error=Invalid+TOTP+code.+Try+again.").into_response();
    }
    let _ = state.db.set_totp(user.id, Some(form.secret.trim()), true);
    Redirect::to("/settings?notice=Two-factor+authentication+enabled").into_response()
}

async fn disable_totp(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let _ = state.db.set_totp(user.id, None, false);
    Redirect::to("/settings?notice=Two-factor+authentication+disabled").into_response()
}

#[derive(Deserialize)]
struct RoleForm {
    role: String,
}

async fn update_user_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(target_id): AxumPath<i64>,
    Form(form): Form<RoleForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    if !user.is_admin() {
        return Redirect::to("/settings?error=Admin+role+required").into_response();
    }
    let _ = state.db.update_user_role(target_id, &form.role);
    Redirect::to("/settings?notice=User+role+updated").into_response()
}

#[derive(Deserialize)]
struct S3BackupForm {
    bucket: String,
    region: String,
    #[serde(default)]
    endpoint: String,
    access_key_id: String,
    secret_access_key: String,
    #[serde(default)]
    prefix: String,
    storage_class: String,
}

async fn backup_to_s3_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<S3BackupForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    let s3_cfg = crate::s3::S3BackupConfig {
        bucket: form.bucket.trim().to_string(),
        region: form.region.trim().to_string(),
        endpoint: (!form.endpoint.trim().is_empty()).then(|| form.endpoint.trim().to_string()),
        access_key_id: form.access_key_id.trim().to_string(),
        secret_access_key: form.secret_access_key.trim().to_string(),
        prefix: form.prefix.trim().to_string(),
        storage_class: form.storage_class.trim().to_string(),
    };

    let Ok(zip_bytes) = ops::build_backup_zip_bytes(&state.db, &state.config, user.id) else {
        return Redirect::to("/settings?error=Failed+to+build+backup+archive").into_response();
    };

    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let filename = format!("dokeep-backup-{ts}.zip");
    match crate::s3::upload_backup_to_s3(&s3_cfg, &filename, zip_bytes).await {
        Ok(_) => Redirect::to("/settings?notice=Backup+uploaded+to+S3+archive").into_response(),
        Err(e) => {
            error!("S3 backup upload failed: {e}");
            Redirect::to("/settings?error=S3+backup+upload+failed.+Check+credentials+and+bucket.")
                .into_response()
        }
    }
}

async fn export_backup(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };
    match ops::build_backup_zip_bytes(&state.db, &state.config, user.id) {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/zip".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"dokeep-backup.zip\"".to_string(),
                ),
            ],
            bytes,
        )
            .into_response(),
        Err(e) => {
            error!("Backup export failed: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Backup export failed").into_response()
        }
    }
}

#[derive(Deserialize)]
struct AiSettingsForm {
    ai_enabled: Option<String>,
    ai_provider: String,
    ollama_host: String,
    ollama_model: String,
    openai_base_url: String,
    openai_model: String,
}

async fn update_ai_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<AiSettingsForm>,
) -> Response {
    if current_user(&state, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }

    let settings = AppSettings {
        ai_enabled: form.ai_enabled.is_some(),
        ai_provider: match form.ai_provider.as_str() {
            "openai" => "openai".into(),
            "ollama" => "ollama".into(),
            _ => "llamacpp".into(),
        },
        ollama_host: form.ollama_host.trim().to_string(),
        ollama_model: form.ollama_model.trim().to_string(),
        openai_base_url: form.openai_base_url.trim().to_string(),
        openai_model: form.openai_model.trim().to_string(),
    };

    let _ = state.db.update_settings(&settings);
    Redirect::to("/settings?notice=AI+settings+saved").into_response()
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
}

async fn update_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PasswordForm>,
) -> Response {
    let Some(user) = current_user(&state, &headers) else {
        return Redirect::to("/login").into_response();
    };

    if form.new_password.len() < 8 {
        return Redirect::to("/settings?error=New+password+must+be+at+least+8+characters")
            .into_response();
    }

    let Ok(Some((_, stored_hash))) = state.db.find_user_for_login(&user.username) else {
        return Redirect::to("/settings?error=User+record+not+found").into_response();
    };

    if !auth::verify_password(&form.current_password, &stored_hash) {
        return Redirect::to("/settings?error=Current+password+is+incorrect").into_response();
    }

    if let Ok(new_hash) = auth::hash_password(&form.new_password) {
        let _ = state.db.update_password(user.id, &new_hash);
        return Redirect::to("/settings?notice=Password+updated").into_response();
    }

    Redirect::to("/settings?error=Failed+to+update+password").into_response()
}
