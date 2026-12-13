//! Background ingestion worker pool and consume-folder watcher.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tracing::{error, info, warn};

use crate::ai;
use crate::config::Config;
use crate::db::Database;
use crate::extract;

/// Spawns the configured number of background processing workers and the consume-folder scanner.
pub fn spawn_background_services(
    db: Database,
    config: Config,
    queue_notify: std::sync::Arc<Notify>,
) {
    for worker_idx in 0..config.worker_concurrency {
        let db_clone = db.clone();
        let cfg_clone = config.clone();
        let notify_clone = queue_notify.clone();

        tokio::spawn(async move {
            info!("Document worker #{worker_idx} started");
            loop {
                match db_clone.claim_next_queued_document() {
                    Ok(Some(doc)) => {
                        process_single_document(&db_clone, &cfg_clone, doc).await;
                    }
                    Ok(None) => {
                        tokio::select! {
                            _ = notify_clone.notified() => {}
                            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                        }
                    }
                    Err(e) => {
                        error!("Worker #{worker_idx} failed to claim queued document: {e}");
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                }
            }
        });
    }

    // Consume folder scanner (Paperless-ngx style automatic ingestion).
    let consume_db = db;
    let consume_cfg = config;
    let consume_notify = queue_notify;
    tokio::spawn(async move {
        info!(
            "Consume folder monitor started on {:?}",
            consume_cfg.consume_dir
        );
        loop {
            scan_consume_dir(&consume_db, &consume_cfg, &consume_notify).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

async fn process_single_document(db: &Database, config: &Config, doc: crate::models::Document) {
    let file_path = config.uploads_dir.join(&doc.stored_filename);
    let thumbnails_dir = config.thumbnails_dir.clone();
    let original_filename = doc.original_filename.clone();
    let ocr_lang = config.ocr_language.clone();
    let doc_id = doc.id;

    let extraction = tokio::task::spawn_blocking(move || {
        extract::extract_document(&file_path, &original_filename, &thumbnails_dir, doc_id, &ocr_lang)
    })
    .await;

    let extracted = match extraction {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            error!("Extraction failed for document {doc_id}: {e}");
            let _ = db.set_document_status(doc_id, "failed", &format!("Extraction error: {e}"));
            return;
        }
        Err(e) => {
            error!("Extraction task panicked for document {doc_id}: {e}");
            let _ = db.set_document_status(doc_id, "failed", "Internal worker error");
            return;
        }
    };

    let settings = db.get_settings().unwrap_or_else(|_| crate::models::AppSettings {
        ai_enabled: config.ai_enabled_default,
        ai_provider: config.ai_provider.clone(),
        ollama_host: config.ollama_host.clone(),
        ollama_model: config.ollama_model.clone(),
        openai_base_url: config.openai_base_url.clone(),
        openai_model: config.openai_model.clone(),
    });

    let needs_title = doc.title == derive_title_from_filename(&doc.original_filename);
    let ai_result = ai::analyze_document(
        config,
        &settings,
        &extracted.text,
        &doc.original_filename,
        needs_title,
    )
    .await;

    let final_date = ai_result
        .document_date
        .or(extracted.extracted_date)
        .or_else(|| extract::extract_english_date(&doc.original_filename))
        .or(doc.document_date.clone());
    let ai_title = if needs_title {
        ai_result.title.filter(|t| !t.trim().is_empty())
    } else {
        None
    };

    // Run local lightweight tag classifier and merge with any AI tags.
    let classifier_path = config.models_dir.join("tag_classifier.json");
    let classifier = crate::classifier::LocalTagClassifier::load_or_init(&classifier_path);
    let mut combined_tags = ai_result.tags;
    for t in classifier.predict(&extracted.text, 3) {
        if !combined_tags.contains(&t) {
            combined_tags.push(t);
        }
    }

    if let Err(e) = db.complete_document_processing(
        doc_id,
        &extracted.text,
        extracted.thumbnail_filename.as_deref(),
        final_date.as_deref(),
        &ai_result.summary,
        ai_title.as_deref(),
        &combined_tags,
    ) {
        error!("Failed to save processing results for document {doc_id}: {e}");
        let _ = db.set_document_status(doc_id, "failed", &format!("Database save error: {e}"));
    } else {
        // Auto-convert non-WebP images (including HEIC/HEIF) to WebP for universal browser preview.
        let stored_path = config.uploads_dir.join(&doc.stored_filename);
        let lower_name = doc.stored_filename.to_lowercase();
        let is_convertible_image = (doc.mime_type.starts_with("image/")
            || lower_name.ends_with(".heic")
            || lower_name.ends_with(".heif"))
            && doc.mime_type != "image/webp"
            && !lower_name.ends_with(".svg");

        if is_convertible_image {
            let webp_name = format!("{}.webp", uuid::Uuid::new_v4());
            let webp_path = config.uploads_dir.join(&webp_name);
            let src_clone = stored_path.clone();
            let dst_clone = webp_path.clone();
            if let Ok(Ok(())) = tokio::task::spawn_blocking(move || {
                extract::convert_image_to_webp(&src_clone, &dst_clone)
            })
            .await
            {
                let new_size = std::fs::metadata(&webp_path).map(|m| m.len() as i64).unwrap_or(doc.file_size);
                if db
                    .update_document_file_format(
                        doc_id,
                        &webp_name,
                        "image/webp",
                        new_size,
                        extracted.thumbnail_filename.as_deref(),
                    )
                    .is_ok()
                {
                    let _ = std::fs::remove_file(&stored_path);
                }
            }
        }

        // Detect ASN barcode from file or OCR text and apply matching rules + consume workflows.
        let final_path = config.uploads_dir.join(&doc.stored_filename);
        if let Some(detected_asn) = crate::ops::detect_asn_barcode(&final_path, &extracted.text) {
            let _ = db.set_document_asn(doc_id, doc.user_id, Some(detected_asn));
        }
        let haystack = format!("{} {} {}", doc.title, doc.original_filename, extracted.text);
        let _ = crate::ops::apply_rules_and_workflows(db, doc.user_id, doc_id, "consume", &haystack);
        info!("Completed processing document {doc_id}");
    }
}

/// Scans the consume directory for newly added files and ingests them for the primary user.
async fn scan_consume_dir(db: &Database, config: &Config, notify: &Notify) {
    let Ok(Some(user_id)) = db.first_user_id() else {
        return;
    };

    let Ok(entries) = std::fs::read_dir(&config.consume_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path: PathBuf = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(filename) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Skip hidden/temp files.
        if filename.starts_with('.') || filename.ends_with(".tmp") || filename.ends_with(".part") {
            continue;
        }

        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }

        let file_hash = compute_sha256(&bytes);
        match db.document_hash_exists(user_id, &file_hash) {
            Ok(true) => {
                warn!("Consume folder skipped duplicate file: {filename}");
                let _ = std::fs::remove_file(&path);
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                error!("Consume folder hash check failed: {e}");
                continue;
            }
        }

        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_lowercase()))
            .unwrap_or_default();
        let stored_filename = format!("{}{}", uuid::Uuid::new_v4(), ext);
        let dest_path = config.uploads_dir.join(&stored_filename);

        if let Err(e) = std::fs::write(&dest_path, &bytes) {
            error!("Consume folder failed to store {filename}: {e}");
            continue;
        }

        let mime = mime_guess::from_path(filename)
            .first_or_octet_stream()
            .to_string();
        let title = derive_title_from_filename(filename);

        match db.insert_queued_document(
            user_id,
            &title,
            filename,
            &stored_filename,
            &mime,
            bytes.len() as i64,
            &file_hash,
        ) {
            Ok(doc_id) => {
                info!("Consumed file '{filename}' as document {doc_id}");
                let _ = std::fs::remove_file(&path);
                notify.notify_one();
            }
            Err(e) => {
                error!("Failed to insert consumed document '{filename}': {e}");
                let _ = std::fs::remove_file(&dest_path);
            }
        }
    }
}

/// Computes a lowercase hexadecimal SHA-256 hash of `bytes`.
pub fn compute_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Derives a clean default document title from an original filename.
pub fn derive_title_from_filename(filename: &str) -> String {
    Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename)
        .replace(['_', '-'], " ")
        .trim()
        .to_string()
}
