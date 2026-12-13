//! Core domain models for Dokeep.

use serde::{Deserialize, Serialize};

/// Authenticated user account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub totp_enabled: bool,
    pub created_at: String,
}

impl User {
    /// Returns true if the user has administrator privileges.
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// Returns true if the user is allowed to modify or upload documents.
    pub fn can_write(&self) -> bool {
        self.role != "viewer"
    }
}

/// Tag attached to one or more documents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub document_count: i64,
}

/// Sender or recipient entity associated with documents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Correspondent {
    pub id: i64,
    pub name: String,
    pub document_count: i64,
}

/// Classification category for documents (for example, invoice or contract).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentType {
    pub id: i64,
    pub name: String,
    pub document_count: i64,
}

/// User note attached to a document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentNote {
    pub id: i64,
    pub document_id: i64,
    pub note: String,
    pub created_at: String,
}

/// Saved search and tag filter preset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedView {
    pub id: i64,
    pub name: String,
    pub query: String,
    pub tag_filter: String,
}

/// Templated storage path definition (for example, `archive/{year}/{correspondent}/{title}`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePath {
    pub id: i64,
    pub name: String,
    pub path_template: String,
}

/// Custom metadata field definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomField {
    pub id: i64,
    pub name: String,
    pub field_type: String,
}

/// Custom metadata field value attached to a document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentCustomField {
    pub field_id: i64,
    pub field_name: String,
    pub field_type: String,
    pub value: String,
}

/// Automatic matching rule applied during ingestion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchingRule {
    pub id: i64,
    pub name: String,
    pub pattern: String,
    pub match_type: String,
    pub assign_tag: String,
    pub assign_correspondent: String,
    pub assign_document_type: String,
}

/// Automated workflow triggered on consume or update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workflow {
    pub id: i64,
    pub name: String,
    pub trigger_event: String,
    pub filter_pattern: String,
    pub action_add_tag: String,
    pub action_set_correspondent: String,
    pub action_set_document_type: String,
    pub enabled: bool,
}

/// IMAP email ingestion account configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailAccount {
    pub id: i64,
    pub name: String,
    pub host: String,
    pub port: i64,
    pub username: String,
    pub folder: String,
    pub enabled: bool,
}

/// API token metadata (plaintext token is shown only once at creation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiToken {
    pub id: i64,
    pub name: String,
    pub prefix: String,
    pub created_at: String,
}

/// Stored document metadata and extracted content.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub original_filename: String,
    pub stored_filename: String,
    pub mime_type: String,
    pub file_size: i64,
    pub file_hash: String,
    pub thumbnail_filename: Option<String>,
    pub content: String,
    pub summary: String,
    pub status: String,
    pub status_message: String,
    pub document_date: Option<String>,
    pub asn: Option<i64>,
    pub deleted_at: Option<String>,
    pub correspondent_id: Option<i64>,
    pub correspondent_name: Option<String>,
    pub document_type_id: Option<i64>,
    pub document_type_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub tags: Vec<Tag>,
}

/// Aggregate counts for the ingestion queue view.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueStats {
    pub queued: i64,
    pub processing: i64,
    pub completed: i64,
    pub failed: i64,
}

/// Runtime application settings persisted in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub ai_enabled: bool,
    pub ai_provider: String,
    pub ollama_host: String,
    pub ollama_model: String,
    pub openai_base_url: String,
    pub openai_model: String,
}
