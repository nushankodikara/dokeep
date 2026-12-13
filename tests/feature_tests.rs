//! Per-feature integration test suite for Dokeep.
//! Each test verifies one integrated feature independently.

use std::io::Write;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;

use dokeep::ai;
use dokeep::auth;
use dokeep::config::Config;
use dokeep::db::Database;
use dokeep::extract;
use dokeep::models::AppSettings;
use dokeep::routes::{build_router, AppState};
use dokeep::worker::{compute_sha256, derive_title_from_filename};

fn test_env() -> (TempDir, Config, Database) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::from_env();
    cfg.data_dir = dir.path().join("data");
    cfg.database_path = cfg.data_dir.join("dokeep.db");
    cfg.uploads_dir = cfg.data_dir.join("uploads");
    cfg.thumbnails_dir = cfg.data_dir.join("thumbnails");
    cfg.consume_dir = dir.path().join("consume");
    cfg.ensure_dirs().unwrap();
    let db = Database::open(&cfg.database_path, &cfg).unwrap();
    (dir, cfg, db)
}

#[test]
fn feature_auth_argon2_and_sessions() {
    let (_dir, _cfg, db) = test_env();
    let hash = auth::hash_password("secure-pass-123").unwrap();
    let uid = db.create_user("tester", &hash).unwrap();

    let (user, stored_hash) = db.find_user_for_login("tester").unwrap().unwrap();
    assert_eq!(user.id, uid);
    assert!(auth::verify_password("secure-pass-123", &stored_hash));
    assert!(!auth::verify_password("wrong-pass", &stored_hash));

    let token = db.create_session(uid, 24).unwrap();
    let resolved = db.get_user_by_session(&token).unwrap().unwrap();
    assert_eq!(resolved.username, "tester");

    db.delete_session(&token).unwrap();
    assert!(db.get_user_by_session(&token).unwrap().is_none());
}

#[test]
fn feature_sha256_deduplication() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("dedup_user", "hash").unwrap();
    let content = b"Duplicate detection sample bytes";
    let file_hash = compute_sha256(content);

    assert!(!db.document_hash_exists(uid, &file_hash).unwrap());
    db.insert_queued_document(
        uid,
        "Sample",
        "sample.txt",
        "sample.txt",
        "text/plain",
        content.len() as i64,
        &file_hash,
    )
    .unwrap();
    assert!(db.document_hash_exists(uid, &file_hash).unwrap());
}

#[test]
fn feature_fts5_global_search_and_metadata_edit() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("search_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(
            uid,
            "Quarterly Statement",
            "q1.pdf",
            "q1.pdf",
            "application/pdf",
            512,
            "hash_q1",
        )
        .unwrap();

    db.complete_document_processing(
        doc_id,
        "Invoice from Pacific Power for March 2026 electricity usage.",
        None,
        Some("2026-03-15"),
        "March power bill",
        None,
        &["utilities".into()],
    )
    .unwrap();

    let (hits, total) = db.search_documents(uid, "pacific electricity", None, 1, 20).unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits[0].id, doc_id);

    db.update_document_details(doc_id, uid, "Updated Power Bill", "Revised summary", Some("2026-03-20"))
        .unwrap();
    let (hits_after, _) = db.search_documents(uid, "Revised", None, 1, 20).unwrap();
    assert_eq!(hits_after.len(), 1);
    assert_eq!(hits_after[0].title, "Updated Power Bill");
    assert_eq!(hits_after[0].document_date.as_deref(), Some("2026-03-20"));
}

#[test]
fn feature_tag_management_and_filtering() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("tag_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Receipt", "r.txt", "r.txt", "text/plain", 10, "h_tag")
        .unwrap();

    db.add_tag_to_document(doc_id, "  Taxes ").unwrap();
    db.add_tag_to_document(doc_id, "finance").unwrap();

    let tags = db.get_document_tags(doc_id).unwrap();
    assert_eq!(tags.len(), 2);

    let (filtered, count) = db.search_documents(uid, "", Some("taxes"), 1, 20).unwrap();
    assert_eq!(count, 1);
    assert_eq!(filtered[0].id, doc_id);

    db.remove_tag_from_document(doc_id, tags[0].id).unwrap();
    assert_eq!(db.get_document_tags(doc_id).unwrap().len(), 1);
}

#[test]
fn feature_queue_lifecycle_and_reprocess() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("queue_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Scan", "scan.pdf", "scan.pdf", "application/pdf", 100, "h_q")
        .unwrap();

    let (stats, items) = db.get_queue(uid).unwrap();
    assert_eq!(stats.queued, 1);
    assert_eq!(items.len(), 1);

    let claimed = db.claim_next_queued_document().unwrap().unwrap();
    assert_eq!(claimed.id, doc_id);
    assert_eq!(claimed.status, "processing");

    db.set_document_status(doc_id, "failed", "Simulated error").unwrap();
    let (stats_failed, _) = db.get_queue(uid).unwrap();
    assert_eq!(stats_failed.failed, 1);

    db.requeue_document(doc_id, uid).unwrap();
    let (stats_requeued, _) = db.get_queue(uid).unwrap();
    assert_eq!(stats_requeued.queued, 1);
}

#[test]
fn feature_document_deletion() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("del_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Temp", "t.txt", "stored_t.txt", "text/plain", 5, "h_del")
        .unwrap();

    let removed = db.delete_document(doc_id, uid).unwrap().unwrap();
    assert_eq!(removed.0, "stored_t.txt");
    assert!(db.get_document(doc_id, uid).unwrap().is_none());
}

#[test]
fn feature_ai_toggle_settings_default_enabled() {
    let (_dir, _cfg, db) = test_env();
    let initial = db.get_settings().unwrap();
    assert!(initial.ai_enabled);

    let updated = AppSettings {
        ai_enabled: false,
        ..initial
    };
    db.update_settings(&updated).unwrap();
    assert!(!db.get_settings().unwrap().ai_enabled);
}

#[tokio::test]
async fn feature_ai_disabled_graceful_noop() {
    let (_dir, cfg, db) = test_env();
    let mut settings = db.get_settings().unwrap();
    settings.ai_enabled = false;
    let analysis = ai::analyze_document(&cfg, &settings, "Sample invoice text", "inv.pdf", true).await;
    assert!(analysis.title.is_none());
    assert!(analysis.tags.is_empty());
    assert!(analysis.summary.is_empty());
}

#[test]
fn feature_extract_plain_text_html_and_english_dates() {
    let (_dir, cfg, _db) = test_env();
    let txt_path = cfg.uploads_dir.join("note.txt");
    std::fs::write(&txt_path, "Meeting minutes recorded on February 14th, 2026.").unwrap();

    let out = extract::extract_document(&txt_path, "note.txt", &cfg.thumbnails_dir, 1, "eng").unwrap();
    assert!(out.text.contains("Meeting minutes"));
    assert_eq!(out.extracted_date.as_deref(), Some("2026-02-14"));

    let html_path = cfg.uploads_dir.join("page.html");
    std::fs::write(&html_path, "<html><body><h1>Contract</h1><p>Signed 2025-11-03</p></body></html>").unwrap();
    let html_out = extract::extract_document(&html_path, "page.html", &cfg.thumbnails_dir, 2, "eng").unwrap();
    assert!(html_out.text.contains("Contract"));
    assert_eq!(html_out.extracted_date.as_deref(), Some("2025-11-03"));
}

#[test]
fn feature_extract_docx_zip_xml() {
    let (_dir, cfg, _db) = test_env();
    let docx_path = cfg.uploads_dir.join("sample.docx");
    let file = std::fs::File::create(&docx_path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", options).unwrap();
    zip.write_all(b"<w:document><w:body><w:p><w:r><w:t>Annual Tax Report 2026-04-10</w:t></w:r></w:p></w:body></w:document>").unwrap();
    zip.finish().unwrap();

    let out = extract::extract_document(&docx_path, "sample.docx", &cfg.thumbnails_dir, 3, "eng").unwrap();
    assert!(out.text.contains("Annual Tax Report"));
    assert_eq!(out.extracted_date.as_deref(), Some("2026-04-10"));
}

#[test]
fn feature_derive_title_from_filename() {
    assert_eq!(derive_title_from_filename("2026_electric-bill.pdf"), "2026 electric bill");
}

#[tokio::test]
async fn feature_http_health_and_auth_redirect() {
    let (_dir, cfg, db) = test_env();
    let app = build_router(AppState {
        db,
        config: cfg,
        queue_notify: Arc::new(Notify::new()),
    });

    let health_resp = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);

    let dash_resp = app
        .oneshot(Request::builder().uri("/dashboard").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(dash_resp.status(), StatusCode::SEE_OTHER);
}

#[test]
fn feature_correspondents_and_document_types() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("meta_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Bill", "bill.pdf", "bill.pdf", "application/pdf", 50, "h_meta")
        .unwrap();

    db.set_document_classification(doc_id, uid, Some("City Water"), Some("Invoice"))
        .unwrap();

    let doc = db.get_document(doc_id, uid).unwrap().unwrap();
    assert_eq!(doc.correspondent_name.as_deref(), Some("City Water"));
    assert_eq!(doc.document_type_name.as_deref(), Some("Invoice"));

    let corrs = db.list_correspondents(uid).unwrap();
    assert_eq!(corrs.len(), 1);
    assert_eq!(corrs[0].document_count, 1);

    let types = db.list_document_types(uid).unwrap();
    assert_eq!(types.len(), 1);
    assert_eq!(types[0].name, "Invoice");
}

#[test]
fn feature_document_notes() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("note_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Lease", "lease.pdf", "lease.pdf", "application/pdf", 50, "h_note")
        .unwrap();

    let note_id = db.add_note(doc_id, uid, "Renew before September 2026.").unwrap();
    let notes = db.list_notes(doc_id, uid).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].note, "Renew before September 2026.");

    db.delete_note(note_id, uid).unwrap();
    assert!(db.list_notes(doc_id, uid).unwrap().is_empty());
}

#[test]
fn feature_bulk_tag_and_bulk_delete() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("bulk_user", "hash").unwrap();
    let d1 = db
        .insert_queued_document(uid, "Doc 1", "d1.txt", "d1.txt", "text/plain", 10, "h_b1")
        .unwrap();
    let d2 = db
        .insert_queued_document(uid, "Doc 2", "d2.txt", "d2.txt", "text/plain", 10, "h_b2")
        .unwrap();

    let tagged = db.bulk_add_tag(uid, &[d1, d2], "archive").unwrap();
    assert_eq!(tagged, 2);
    assert_eq!(db.get_document_tags(d1).unwrap().len(), 1);
    assert_eq!(db.get_document_tags(d2).unwrap().len(), 1);

    let removed = db.bulk_delete_documents(uid, &[d1, d2]).unwrap();
    assert_eq!(removed.len(), 2);
    assert!(db.get_document(d1, uid).unwrap().is_none());
    assert!(db.get_document(d2, uid).unwrap().is_none());
}

#[tokio::test]
async fn feature_multi_file_upload_with_auto_title() {
    let (_dir, cfg, db) = test_env();
    let hash = auth::hash_password("password123").unwrap();
    let uid = db.create_user("uploader", &hash).unwrap();
    let token = db.create_session(uid, 24).unwrap();

    let app = build_router(AppState {
        db: db.clone(),
        config: cfg,
        queue_notify: Arc::new(Notify::new()),
    });

    let boundary = "----DokeepBoundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"2026_gas-bill.txt\"\r\nContent-Type: text/plain\r\n\r\nGas bill content\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"tax_receipt.txt\"\r\nContent-Type: text/plain\r\n\r\nTax receipt content\r\n\
         --{boundary}--\r\n"
    );

    let req = Request::builder()
        .method("POST")
        .uri("/upload")
        .header("cookie", format!("{}={token}", auth::SESSION_COOKIE_NAME))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(Body::from(body))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    let (docs, total) = db.search_documents(uid, "", None, 1, 20).unwrap();
    assert_eq!(total, 2);
    let titles: Vec<String> = docs.into_iter().map(|d| d.title).collect();
    assert!(titles.contains(&"2026 gas bill".to_string()));
    assert!(titles.contains(&"tax receipt".to_string()));
}

#[tokio::test]
async fn feature_background_api_upload() {
    let (_dir, cfg, db) = test_env();
    let hash = auth::hash_password("password123").unwrap();
    let uid = db.create_user("bg_uploader", &hash).unwrap();
    let token = db.create_session(uid, 24).unwrap();

    let app = build_router(AppState {
        db: db.clone(),
        config: cfg,
        queue_notify: Arc::new(Notify::new()),
    });

    let boundary = "----BgBoundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"folder_doc.txt\"\r\nContent-Type: text/plain\r\n\r\nBackground upload payload\r\n\
         --{boundary}--\r\n"
    );

    let req = Request::builder()
        .method("POST")
        .uri("/api/upload")
        .header("cookie", format!("{}={token}", auth::SESSION_COOKIE_NAME))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(Body::from(body))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (_docs, total) = db.search_documents(uid, "", None, 1, 20).unwrap();
    assert_eq!(total, 1);
}

#[test]
fn feature_asn_assignment_and_next_asn() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("asn_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Deed", "deed.pdf", "deed.pdf", "application/pdf", 10, "h_asn")
        .unwrap();

    assert_eq!(db.next_asn(uid).unwrap(), 1);
    db.set_document_asn(doc_id, uid, Some(10)).unwrap();
    assert_eq!(db.get_document(doc_id, uid).unwrap().unwrap().asn, Some(10));
    assert_eq!(db.next_asn(uid).unwrap(), 11);
}

#[test]
fn feature_soft_delete_trash_restore_and_empty() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("trash_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Old Bill", "old.pdf", "old.pdf", "application/pdf", 10, "h_tr")
        .unwrap();

    db.soft_delete_document(doc_id, uid).unwrap();
    let (_active, active_count) = db.search_documents(uid, "", None, 1, 20).unwrap();
    assert_eq!(active_count, 0);
    assert_eq!(db.list_trash(uid).unwrap().len(), 1);

    db.restore_document(doc_id, uid).unwrap();
    let (_restored, restored_count) = db.search_documents(uid, "", None, 1, 20).unwrap();
    assert_eq!(restored_count, 1);

    db.soft_delete_document(doc_id, uid).unwrap();
    let purged = db.empty_trash(uid).unwrap();
    assert_eq!(purged.len(), 1);
    assert!(db.list_trash(uid).unwrap().is_empty());
}

#[test]
fn feature_saved_views_crud() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("view_user", "hash").unwrap();

    let view_id = db.create_saved_view(uid, "2026 Taxes", "tax 2026", "finance").unwrap();
    let views = db.list_saved_views(uid).unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].name, "2026 Taxes");
    assert_eq!(views[0].tag_filter, "finance");

    db.delete_saved_view(view_id, uid).unwrap();
    assert!(db.list_saved_views(uid).unwrap().is_empty());
}

#[test]
fn feature_totp_secret_qr_and_session_gate() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("totp_user", "hash").unwrap();
    let secret = auth::generate_totp_secret();
    let qr = auth::totp_qr_base64("totp_user", &secret).unwrap();
    assert!(!qr.is_empty());

    db.set_totp(uid, Some(&secret), true).unwrap();
    assert_eq!(db.get_totp_secret(uid).unwrap().as_deref(), Some(secret.as_str()));

    let token = db.create_session_with_totp(uid, 24, false).unwrap();
    assert!(db.get_user_by_session(&token).unwrap().is_none());
    assert!(db.get_pending_totp_user_by_session(&token).unwrap().is_some());

    db.mark_session_totp_verified(&token).unwrap();
    assert!(db.get_user_by_session(&token).unwrap().is_some());
}

#[test]
fn feature_rbac_roles_and_admin_assignment() {
    let (_dir, _cfg, db) = test_env();
    let admin_id = db.create_user("first_admin", "hash").unwrap();
    let second_id = db.create_user("second_user", "hash").unwrap();

    let users = db.list_users().unwrap();
    assert_eq!(users[0].id, admin_id);
    assert!(users[0].is_admin());
    assert_eq!(users[1].id, second_id);
    assert_eq!(users[1].role, "editor");

    db.update_user_role(second_id, "viewer").unwrap();
    let updated = db.list_users().unwrap();
    assert_eq!(updated[1].role, "viewer");
    assert!(!updated[1].can_write());
}

#[test]
fn feature_document_merge_text() {
    let (_dir, cfg, db) = test_env();
    let uid = db.create_user("merge_user", "hash").unwrap();
    std::fs::write(cfg.uploads_dir.join("m1.txt"), "Part one content").unwrap();
    std::fs::write(cfg.uploads_dir.join("m2.txt"), "Part two content").unwrap();

    let d1 = db
        .insert_queued_document(uid, "Part 1", "m1.txt", "m1.txt", "text/plain", 16, "h_m1")
        .unwrap();
    let d2 = db
        .insert_queued_document(uid, "Part 2", "m2.txt", "m2.txt", "text/plain", 16, "h_m2")
        .unwrap();

    let merged_id = dokeep::ops::merge_documents(&db, &cfg, uid, &[d1, d2], "Combined Doc").unwrap();
    let merged = db.get_document(merged_id, uid).unwrap().unwrap();
    assert_eq!(merged.title, "Combined Doc");
    let merged_text = std::fs::read_to_string(cfg.uploads_dir.join(&merged.stored_filename)).unwrap();
    assert!(merged_text.contains("Part one content"));
    assert!(merged_text.contains("Part two content"));
}

#[test]
fn feature_export_and_backup_zip() {
    let (_dir, cfg, db) = test_env();
    let uid = db.create_user("export_user", "hash").unwrap();
    std::fs::write(cfg.uploads_dir.join("e1.txt"), "Backup payload").unwrap();
    db.insert_queued_document(uid, "Backup Doc", "e1.txt", "e1.txt", "text/plain", 14, "h_exp")
        .unwrap();

    let zip_bytes = dokeep::ops::build_backup_zip_bytes(&db, &cfg, uid).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).unwrap();
    assert!(archive.by_name("metadata.json").is_ok());
    assert!(archive.by_name("files/1_e1.txt").is_ok());
}

#[test]
fn feature_storage_paths_template_rendering() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("sp_user", "hash").unwrap();
    db.create_storage_path("Yearly", "archive/{year}/{correspondent}/{title}")
        .unwrap();
    assert_eq!(db.list_storage_paths().unwrap().len(), 1);

    let doc_id = db
        .insert_queued_document(uid, "Water Bill", "w.pdf", "w.pdf", "application/pdf", 10, "h_sp")
        .unwrap();
    db.update_document_details(doc_id, uid, "Water Bill", "", Some("2026-05-01"))
        .unwrap();
    db.set_document_classification(doc_id, uid, Some("City Water"), Some("Invoice"))
        .unwrap();
    let doc = db.get_document(doc_id, uid).unwrap().unwrap();
    let rendered = dokeep::ops::render_storage_path("archive/{year}/{correspondent}/{title}", &doc);
    assert_eq!(rendered, "archive/2026/City_Water/Water_Bill");
}

#[test]
fn feature_custom_fields_and_values() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("cf_user", "hash").unwrap();
    let fid = db.create_custom_field("Invoice Total", "currency").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Inv", "i.pdf", "i.pdf", "application/pdf", 10, "h_cf")
        .unwrap();

    db.set_document_custom_field(doc_id, fid, "149.99").unwrap();
    let vals = db.list_document_custom_fields(doc_id).unwrap();
    assert_eq!(vals.len(), 1);
    assert_eq!(vals[0].field_name, "Invoice Total");
    assert_eq!(vals[0].value, "149.99");
}

#[test]
fn feature_matching_rules_and_workflows() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("wf_user", "hash").unwrap();
    let doc_id = db
        .insert_queued_document(uid, "Electric Bill", "e.pdf", "e.pdf", "application/pdf", 10, "h_wf")
        .unwrap();

    db.create_matching_rule("Power Rule", r"kilowatt|electric", "regex", "utilities", "PowerCo", "Invoice")
        .unwrap();
    db.create_workflow("Auto Archive", "consume", "electric", "auto-processed", "", "")
        .unwrap();

    let count = dokeep::ops::apply_rules_and_workflows(
        &db,
        uid,
        doc_id,
        "consume",
        "Monthly electric statement 420 kilowatt hours",
    )
    .unwrap();
    assert_eq!(count, 2);

    let doc = db.get_document(doc_id, uid).unwrap().unwrap();
    assert_eq!(doc.correspondent_name.as_deref(), Some("PowerCo"));
    let tag_names: Vec<String> = doc.tags.into_iter().map(|t| t.name).collect();
    assert!(tag_names.contains(&"utilities".to_string()));
    assert!(tag_names.contains(&"auto-processed".to_string()));
}

#[test]
fn feature_asn_barcode_and_eml_attachments() {
    let (_dir, cfg, _db) = test_env();
    let dummy = cfg.uploads_dir.join("dummy.txt");
    std::fs::write(&dummy, "Header ASN-000421 footer").unwrap();
    assert_eq!(
        dokeep::ops::detect_asn_barcode(&dummy, "Header ASN-000421 footer"),
        Some(421)
    );

    let eml = "Content-Disposition: attachment; filename=\"invoice_2026.pdf\"\r\n";
    let names = dokeep::ops::extract_eml_attachment_names(eml);
    assert_eq!(names, vec!["invoice_2026.pdf".to_string()]);
}

#[test]
fn feature_email_account_configuration() {
    let (_dir, _cfg, db) = test_env();
    db.create_email_account("Work IMAP", "imap.example.com", 993, "inbox@example.com", "secret", "INBOX")
        .unwrap();
    let accounts = db.list_email_accounts().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].host, "imap.example.com");
}

#[tokio::test]
async fn feature_rest_api_token_auth_and_openapi() {
    let (_dir, cfg, db) = test_env();
    let hash = auth::hash_password("password123").unwrap();
    let uid = db.create_user("api_user", &hash).unwrap();
    let (_, raw_token) = db.create_api_token(uid, "ci-token").unwrap();

    let app = build_router(AppState {
        db,
        config: cfg,
        queue_notify: Arc::new(Notify::new()),
    });

    // Unauthenticated request rejected
    let unauth = app
        .clone()
        .oneshot(Request::builder().uri("/api/v1/documents").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Bearer token accepted
    let auth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/documents")
                .header("authorization", format!("Bearer {raw_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(auth_resp.status(), StatusCode::OK);

    // OpenAPI spec available
    let spec_resp = app
        .oneshot(Request::builder().uri("/api/v1/openapi.json").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(spec_resp.status(), StatusCode::OK);
}

#[test]
fn feature_local_tag_classifier_seed_and_learning() {
    let dir = tempfile::tempdir().unwrap();
    let model_path = dir.path().join("tag_classifier.json");

    let mut clf = dokeep::classifier::LocalTagClassifier::load_or_init(&model_path);
    assert!(model_path.exists());

    let predicted = clf.predict("Monthly electric utility kilowatt meter statement", 3);
    assert!(predicted.contains(&"utilities".to_string()));

    clf.learn("Quantum computing hardware grant proposal", &["research".into()]);
    clf.save(&model_path).unwrap();

    let reloaded = dokeep::classifier::LocalTagClassifier::load_or_init(&model_path);
    let custom_pred = reloaded.predict("New quantum computing grant", 3);
    assert!(custom_pred.contains(&"research".to_string()));
}

#[test]
fn feature_document_sorting_orders() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("sort_user", "hash").unwrap();
    db.insert_queued_document(uid, "Zebra Report", "z.pdf", "z.pdf", "application/pdf", 500, "h_z")
        .unwrap();
    db.insert_queued_document(uid, "Alpha Invoice", "a.pdf", "a.pdf", "application/pdf", 100, "h_a")
        .unwrap();

    let (asc, _) = db.search_documents_sorted(uid, "", None, "title_asc", 1, 20).unwrap();
    assert_eq!(asc[0].title, "Alpha Invoice");
    assert_eq!(asc[1].title, "Zebra Report");

    let (desc, _) = db.search_documents_sorted(uid, "", None, "title_desc", 1, 20).unwrap();
    assert_eq!(desc[0].title, "Zebra Report");

    let (by_size, _) = db.search_documents_sorted(uid, "", None, "size_desc", 1, 20).unwrap();
    assert_eq!(by_size[0].file_size, 500);
}

#[test]
fn feature_download_filename_date_title_format() {
    assert_eq!(
        dokeep::routes::format_download_filename(Some("2026-03-15"), "Electric Bill", "scan.pdf"),
        "2026-03-15 Electric Bill.pdf"
    );
    assert_eq!(
        dokeep::routes::format_download_filename(None, "Tax: 2026/Q1", "doc.docx"),
        "Tax- 2026-Q1.docx"
    );
}

#[test]
fn feature_filename_date_extraction_variants() {
    assert_eq!(
        extract::extract_english_date("2026_07_19_water_bill.pdf"),
        Some("2026-07-19".into())
    );
    assert_eq!(
        extract::extract_english_date("2025.11.02_receipt.png"),
        Some("2025-11-02".into())
    );
}

#[test]
fn feature_s3_sigv4_deep_archive_signing() {
    let cfg = dokeep::s3::S3BackupConfig {
        bucket: "my-dokeep-archive".into(),
        region: "us-east-1".into(),
        endpoint: None,
        access_key_id: "AKIAEXAMPLE".into(),
        secret_access_key: "SECRETEXAMPLE".into(),
        prefix: "backups".into(),
        storage_class: "DEEP_ARCHIVE".into(),
    };

    let signed = dokeep::s3::sign_s3_put(&cfg, "backups/dokeep.zip", b"zip-bytes");
    assert_eq!(
        signed.url,
        "https://my-dokeep-archive.s3.us-east-1.amazonaws.com/backups/dokeep.zip"
    );
    assert_eq!(signed.storage_class, "DEEP_ARCHIVE");
    assert!(signed.authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/"));
    assert!(signed.authorization.contains("x-amz-storage-class"));
}

#[test]
fn feature_classifier_rejects_unrelated_documents() {
    let dir = tempfile::tempdir().unwrap();
    let model_path = dir.path().join("clf.json");
    let clf = dokeep::classifier::LocalTagClassifier::load_or_init(&model_path);

    // Unrelated casual text should not trigger any tag.
    let unrelated = clf.predict("Hello friend, please check the date and page number on this note.", 3);
    assert!(unrelated.is_empty());
}

#[test]
fn feature_image_rotate_crop_and_webp_conversion() {
    let (_dir, cfg, _db) = test_env();
    let png_path = cfg.uploads_dir.join("sample.png");
    let img = image::RgbImage::from_pixel(100, 60, image::Rgb([8, 176, 232]));
    img.save(&png_path).unwrap();

    let webp_path = cfg.uploads_dir.join("sample.webp");
    extract::convert_image_to_webp(&png_path, &webp_path).unwrap();
    assert!(webp_path.exists());

    // Rotate 90 degrees -> dimensions swap to 60x100
    let rot_path = cfg.uploads_dir.join("rotated.webp");
    let thumb = dokeep::ops::edit_image_document(
        &webp_path,
        &rot_path,
        &cfg.thumbnails_dir,
        99,
        "rotate90",
        0,
        0,
        100,
        100,
    )
    .unwrap();
    assert!(cfg.thumbnails_dir.join(&thumb).exists());
    let rotated = image::open(&rot_path).unwrap();
    assert_eq!((rotated.width(), rotated.height()), (60, 100));

    // Crop 50% width and 50% height -> 30x50
    let crop_path = cfg.uploads_dir.join("cropped.webp");
    dokeep::ops::edit_image_document(
        &rot_path,
        &crop_path,
        &cfg.thumbnails_dir,
        99,
        "crop",
        0,
        0,
        50,
        50,
    )
    .unwrap();
    let cropped = image::open(&crop_path).unwrap();
    assert_eq!((cropped.width(), cropped.height()), (30, 50));
}

#[test]
fn feature_non_webp_image_detection() {
    let (_dir, _cfg, db) = test_env();
    let uid = db.create_user("img_user", "hash").unwrap();
    db.insert_queued_document(uid, "Photo", "p.heic", "1.heic", "image/heic", 100, "h1")
        .unwrap();
    db.insert_queued_document(uid, "Already WebP", "w.webp", "2.webp", "image/webp", 100, "h2")
        .unwrap();
    db.insert_queued_document(uid, "PDF", "d.pdf", "3.pdf", "application/pdf", 100, "h3")
        .unwrap();

    let non_webp = db.list_non_webp_images(uid).unwrap();
    assert_eq!(non_webp.len(), 1);
    assert_eq!(non_webp[0].stored_filename, "1.heic");
}
