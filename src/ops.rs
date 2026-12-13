//! Document merge, PDF split, and full ZIP export/backup operations.

use std::io::{Cursor, Write};
use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use crate::config::Config;
use crate::db::Database;
use crate::models::{Correspondent, Document, DocumentType, SavedView, Tag};
use crate::worker::compute_sha256;

/// Serializable manifest included as `metadata.json` in backup archives.
#[derive(Serialize)]
struct ExportManifest {
    exported_at: String,
    documents: Vec<Document>,
    tags: Vec<Tag>,
    correspondents: Vec<Correspondent>,
    document_types: Vec<DocumentType>,
    saved_views: Vec<SavedView>,
}

/// Merges two or more documents owned by `user_id` into a single new queued document.
///
/// Uses `pdfunite` when all inputs are PDFs; otherwise concatenates extracted/plain text.
pub fn merge_documents(
    db: &Database,
    config: &Config,
    user_id: i64,
    doc_ids: &[i64],
    merged_title: &str,
) -> Result<i64> {
    if doc_ids.len() < 2 {
        return Err(anyhow!("Select at least two documents to merge"));
    }

    let mut docs = Vec::new();
    for &id in doc_ids {
        if let Some(d) = db.get_document(id, user_id)? {
            docs.push(d);
        }
    }
    if docs.len() < 2 {
        return Err(anyhow!("Fewer than two valid documents found"));
    }

    let all_pdfs = docs.iter().all(|d| d.mime_type == "application/pdf");
    let (ext, mime, bytes) = if all_pdfs {
        let out_tmp = std::env::temp_dir().join(format!("dokeep_merge_{}.pdf", uuid::Uuid::new_v4()));
        let mut cmd = Command::new("pdfunite");
        for d in &docs {
            cmd.arg(config.uploads_dir.join(&d.stored_filename));
        }
        cmd.arg(&out_tmp);
        let status = cmd.status().context("Failed to execute pdfunite")?;
        if !status.success() {
            return Err(anyhow!("pdfunite exited with status {status}"));
        }
        let data = std::fs::read(&out_tmp)?;
        let _ = std::fs::remove_file(&out_tmp);
        (".pdf", "application/pdf", data)
    } else {
        let mut combined = String::new();
        for d in &docs {
            combined.push_str(&format!("=== {} ===\n", d.title));
            if !d.content.is_empty() {
                combined.push_str(&d.content);
            } else if let Ok(raw) = std::fs::read_to_string(config.uploads_dir.join(&d.stored_filename)) {
                combined.push_str(&raw);
            }
            combined.push_str("\n\n");
        }
        (".txt", "text/plain", combined.into_bytes())
    };

    let file_hash = compute_sha256(&bytes);
    let stored_filename = format!("{}{}", uuid::Uuid::new_v4(), ext);
    std::fs::write(config.uploads_dir.join(&stored_filename), &bytes)?;

    let title = if merged_title.trim().is_empty() {
        format!("Merged ({} documents)", docs.len())
    } else {
        merged_title.trim().to_string()
    };
    let original_filename = format!("merged_{}{}", uuid::Uuid::new_v4(), ext);

    let new_id = db.insert_queued_document(
        user_id,
        &title,
        &original_filename,
        &stored_filename,
        mime,
        bytes.len() as i64,
        &file_hash,
    )?;

    Ok(new_id)
}

/// Extracts pages `start_page..=end_page` (1-indexed) from a PDF document into a new queued PDF.
pub fn split_pdf_document(
    db: &Database,
    config: &Config,
    user_id: i64,
    doc_id: i64,
    start_page: u32,
    end_page: u32,
) -> Result<i64> {
    if start_page == 0 || end_page < start_page {
        return Err(anyhow!("Invalid page range"));
    }

    let doc = db
        .get_document(doc_id, user_id)?
        .ok_or_else(|| anyhow!("Document not found"))?;
    if doc.mime_type != "application/pdf" {
        return Err(anyhow!("Split is supported for PDF documents only"));
    }

    let tmp_dir = std::env::temp_dir().join(format!("dokeep_split_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir)?;

    let src_path = config.uploads_dir.join(&doc.stored_filename);
    let page_pattern = tmp_dir.join("page-%d.pdf");

    let sep_status = Command::new("pdfseparate")
        .args(["-f", &start_page.to_string(), "-l", &end_page.to_string()])
        .arg(&src_path)
        .arg(&page_pattern)
        .status()
        .context("Failed to execute pdfseparate")?;

    if !sep_status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(anyhow!("pdfseparate failed for pages {start_page}-{end_page}"));
    }

    let mut page_files = Vec::new();
    for p in start_page..=end_page {
        let pf = tmp_dir.join(format!("page-{p}.pdf"));
        if pf.exists() {
            page_files.push(pf);
        }
    }
    if page_files.is_empty() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(anyhow!("No pages extracted in range {start_page}-{end_page}"));
    }

    let out_bytes = if page_files.len() == 1 {
        std::fs::read(&page_files[0])?
    } else {
        let out_pdf = tmp_dir.join("split.pdf");
        let mut unite = Command::new("pdfunite");
        for pf in &page_files {
            unite.arg(pf);
        }
        unite.arg(&out_pdf);
        let status = unite.status().context("Failed to execute pdfunite")?;
        if !status.success() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(anyhow!("pdfunite failed during split"));
        }
        std::fs::read(&out_pdf)?
    };
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let file_hash = compute_sha256(&out_bytes);
    let stored_filename = format!("{}.pdf", uuid::Uuid::new_v4());
    std::fs::write(config.uploads_dir.join(&stored_filename), &out_bytes)?;

    let new_title = format!("{} (Pages {}-{})", doc.title, start_page, end_page);
    let orig_name = format!("split_{}_{}_{}.pdf", doc_id, start_page, end_page);

    let new_id = db.insert_queued_document(
        user_id,
        &new_title,
        &orig_name,
        &stored_filename,
        "application/pdf",
        out_bytes.len() as i64,
        &file_hash,
    )?;

    Ok(new_id)
}

/// Builds a ZIP backup archive in memory for `user_id` containing `metadata.json` and all files.
pub fn build_backup_zip_bytes(db: &Database, config: &Config, user_id: i64) -> Result<Vec<u8>> {
    let (documents, _) = db.search_documents(user_id, "", None, 1, 100_000)?;
    let tags = db.list_tags(user_id)?;
    let correspondents = db.list_correspondents(user_id)?;
    let document_types = db.list_document_types(user_id)?;
    let saved_views = db.list_saved_views(user_id)?;

    let manifest = ExportManifest {
        exported_at: chrono::Utc::now().to_rfc3339(),
        documents: documents.clone(),
        tags,
        correspondents,
        document_types,
        saved_views,
    };

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default();

        zip.start_file("metadata.json", options)?;
        let json = serde_json::to_vec_pretty(&manifest)?;
        zip.write_all(&json)?;

        for doc in &documents {
            let path = config.uploads_dir.join(&doc.stored_filename);
            if let Ok(bytes) = std::fs::read(&path) {
                let entry_name = format!("files/{}_{}", doc.id, doc.original_filename);
                zip.start_file(entry_name, options)?;
                zip.write_all(&bytes)?;
            }
        }
        zip.finish()?;
    }

    Ok(cursor.into_inner())
}

/// Exports a full backup archive to `output_path` on disk (used by the CLI `dokeep export`).
pub fn export_backup_to_file(
    db: &Database,
    config: &Config,
    user_id: i64,
    output_path: &Path,
) -> Result<()> {
    let bytes = build_backup_zip_bytes(db, config, user_id)?;
    std::fs::write(output_path, bytes)?;
    Ok(())
}

/// Renders a templated storage path for a document (for example, `archive/{year}/{correspondent}/{title}`).
pub fn render_storage_path(template: &str, doc: &Document) -> String {
    let date_str = doc.document_date.as_deref().unwrap_or(&doc.created_at);
    let year = date_str.get(0..4).unwrap_or("unknown");
    let month = date_str.get(5..7).unwrap_or("00");
    let corr = doc.correspondent_name.as_deref().unwrap_or("unassigned");
    let dtype = doc.document_type_name.as_deref().unwrap_or("general");
    let asn = doc.asn.map(|n| n.to_string()).unwrap_or_else(|| "none".into());

    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect()
    };

    template
        .replace("{year}", &sanitize(year))
        .replace("{month}", &sanitize(month))
        .replace("{correspondent}", &sanitize(corr))
        .replace("{document_type}", &sanitize(dtype))
        .replace("{title}", &sanitize(&doc.title))
        .replace("{asn}", &sanitize(&asn))
        .replace("{id}", &doc.id.to_string())
}

/// Evaluates automatic matching rules (`literal`, `regex`, `fuzzy`) and enabled workflows
/// for `trigger_event` (`"consume"` or `"update"`).
pub fn apply_rules_and_workflows(
    db: &Database,
    user_id: i64,
    doc_id: i64,
    trigger_event: &str,
    haystack: &str,
) -> Result<usize> {
    let lower_haystack = haystack.to_lowercase();
    let mut applied = 0usize;

    // 1. Automatic matching rules
    if trigger_event == "consume" {
        for rule in db.list_matching_rules()? {
            if rule.pattern.is_empty() {
                continue;
            }
            let matched = match rule.match_type.as_str() {
                "regex" => regex::Regex::new(&rule.pattern)
                    .map(|re| re.is_match(haystack))
                    .unwrap_or(false),
                "fuzzy" => {
                    let words: Vec<&str> = rule.pattern.split_whitespace().collect();
                    !words.is_empty()
                        && words
                            .iter()
                            .all(|w| lower_haystack.contains(&w.to_lowercase()))
                }
                _ => lower_haystack.contains(&rule.pattern.to_lowercase()),
            };

            if matched {
                if !rule.assign_tag.is_empty() {
                    let _ = db.add_tag_to_document(doc_id, &rule.assign_tag);
                }
                if !rule.assign_correspondent.is_empty() || !rule.assign_document_type.is_empty() {
                    let corr = (!rule.assign_correspondent.is_empty())
                        .then_some(rule.assign_correspondent.as_str());
                    let dtype = (!rule.assign_document_type.is_empty())
                        .then_some(rule.assign_document_type.as_str());
                    let _ = db.set_document_classification(doc_id, user_id, corr, dtype);
                }
                applied += 1;
            }
        }
    }

    // 2. Automated workflows
    for wf in db.list_workflows()? {
        if !wf.enabled || wf.trigger_event != trigger_event {
            continue;
        }
        let matches_filter = wf.filter_pattern.is_empty()
            || lower_haystack.contains(&wf.filter_pattern.to_lowercase());
        if !matches_filter {
            continue;
        }
        if !wf.action_add_tag.is_empty() {
            let _ = db.add_tag_to_document(doc_id, &wf.action_add_tag);
        }
        if !wf.action_set_correspondent.is_empty() || !wf.action_set_document_type.is_empty() {
            let corr = (!wf.action_set_correspondent.is_empty())
                .then_some(wf.action_set_correspondent.as_str());
            let dtype = (!wf.action_set_document_type.is_empty())
                .then_some(wf.action_set_document_type.as_str());
            let _ = db.set_document_classification(doc_id, user_id, corr, dtype);
        }
        applied += 1;
    }

    Ok(applied)
}

/// Detects an Archive Serial Number (ASN) from barcodes (`zbarimg` when installed) or OCR text
/// matching `ASN-000123` / `ASN000123`.
pub fn detect_asn_barcode(file_path: &Path, extracted_text: &str) -> Option<i64> {
    let re = regex::Regex::new(r"(?i)\bASN[-_ ]?0*(\d{1,9})\b").ok()?;

    if let Ok(output) = Command::new("zbarimg")
        .args(["--quiet", "--raw"])
        .arg(file_path)
        .output()
    {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(cap) = re.captures(&stdout) {
                if let Ok(n) = cap[1].parse::<i64>() {
                    return Some(n);
                }
            }
        }
    }

    re.captures(extracted_text)
        .and_then(|cap| cap[1].parse::<i64>().ok())
}

/// Converts a PDF to archival PDF/A with an embedded OCR text layer using `ocrmypdf` or Ghostscript.
pub fn convert_to_pdfa_with_ocr(src_pdf: &Path, dst_pdf: &Path, ocr_lang: &str) -> Result<()> {
    if let Ok(status) = Command::new("ocrmypdf")
        .args(["--skip-text", "--output-type", "pdfa", "-l", ocr_lang])
        .arg(src_pdf)
        .arg(dst_pdf)
        .status()
    {
        if status.success() {
            return Ok(());
        }
    }

    let gs_status = Command::new("gs")
        .args([
            "-dPDFA=2",
            "-dBATCH",
            "-dNOPAUSE",
            "-sColorConversionStrategy=UseDeviceIndependentColor",
            "-sDEVICE=pdfwrite",
            "-dPDFACompatibilityPolicy=1",
        ])
        .arg(format!("-sOutputFile={}", dst_pdf.display()))
        .arg(src_pdf)
        .status()
        .context("Neither ocrmypdf nor gs (Ghostscript) is available")?;

    if !gs_status.success() {
        return Err(anyhow!("PDF/A conversion failed with status {gs_status}"));
    }
    Ok(())
}

/// Returns `true` if `pdf_path` is encrypted / password-protected (via `qpdf --is-encrypted`).
pub fn is_pdf_encrypted(pdf_path: &Path) -> bool {
    Command::new("qpdf")
        .arg("--is-encrypted")
        .arg(pdf_path)
        .status()
        .map(|s| s.code() == Some(0))
        .unwrap_or(false)
}

/// Decrypts a password-protected PDF using `qpdf`.
pub fn decrypt_pdf(src_pdf: &Path, dst_pdf: &Path, password: &str) -> Result<()> {
    let status = Command::new("qpdf")
        .arg(format!("--password={password}"))
        .arg("--decrypt")
        .arg(src_pdf)
        .arg(dst_pdf)
        .status()
        .context("qpdf is not installed")?;
    if !status.success() {
        return Err(anyhow!("Failed to decrypt PDF (incorrect password or invalid PDF)"));
    }
    Ok(())
}

/// Extracts attachment filenames and raw bodies from a plain `.eml` message.
pub fn extract_eml_attachment_names(raw_eml: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"(?i)filename="?([^"\r\n;]+)"?"#).unwrap();
    re.captures_iter(raw_eml)
        .filter_map(|c| c.get(1).map(|m| m.as_str().trim().to_string()))
        .collect()
}

/// Applies rotate, flip, or percentage-based crop to an image, saves as WebP, and regenerates its thumbnail.
#[allow(clippy::too_many_arguments)]
pub fn edit_image_document(
    src_path: &Path,
    dst_webp: &Path,
    thumbnails_dir: &Path,
    doc_id: i64,
    action: &str,
    crop_x_pct: u32,
    crop_y_pct: u32,
    crop_w_pct: u32,
    crop_h_pct: u32,
) -> Result<String> {
    let mut img = image::open(src_path).context("Failed to open image for editing")?;
    img = match action {
        "rotate90" => img.rotate90(),
        "rotate180" => img.rotate180(),
        "rotate270" => img.rotate270(),
        "fliph" => img.fliph(),
        "flipv" => img.flipv(),
        "crop" => {
            let w = img.width();
            let h = img.height();
            let x = ((crop_x_pct.min(95) as u64 * w as u64) / 100) as u32;
            let y = ((crop_y_pct.min(95) as u64 * h as u64) / 100) as u32;
            let cw = ((crop_w_pct.clamp(5, 100) as u64 * w as u64) / 100)
                .min((w.saturating_sub(x)) as u64)
                .max(1) as u32;
            let ch = ((crop_h_pct.clamp(5, 100) as u64 * h as u64) / 100)
                .min((h.saturating_sub(y)) as u64)
                .max(1) as u32;
            img.crop_imm(x, y, cw, ch)
        }
        _ => img,
    };

    img.save_with_format(dst_webp, image::ImageFormat::WebP)?;

    let thumb_name = format!("doc_{doc_id}.jpg");
    let thumb = img.thumbnail(480, 480);
    let _ = thumb.to_rgb8().save(thumbnails_dir.join(&thumb_name));
    Ok(thumb_name)
}

/// Crops margins (in points) from all pages of a PDF using `gs` (Ghostscript) or `pdfcrop`.
pub fn crop_pdf_margins(
    src_pdf: &Path,
    dst_pdf: &Path,
    top_pt: i32,
    right_pt: i32,
    bottom_pt: i32,
    left_pt: i32,
) -> Result<()> {
    // Use pdfcrop with negative margins to trim edges if installed.
    let margin_arg = format!("{} {} {} {}", -left_pt, -top_pt, -right_pt, -bottom_pt);
    if let Ok(status) = Command::new("pdfcrop")
        .args(["--margins", &margin_arg])
        .arg(src_pdf)
        .arg(dst_pdf)
        .status()
    {
        if status.success() && dst_pdf.exists() {
            return Ok(());
        }
    }

    // Fallback: Ghostscript CropBox trim via pdfwrite.
    let ps_hook = format!(
        "[ /CropBox [{} {} 595 {}] /PAGES pdfmark",
        left_pt.max(0),
        bottom_pt.max(0),
        (842 - top_pt.max(0)).max(100)
    );
    let status = Command::new("gs")
        .args([
            "-dBATCH",
            "-dNOPAUSE",
            "-sDEVICE=pdfwrite",
            &format!("-sOutputFile={}", dst_pdf.display()),
            "-c",
            &ps_hook,
            "-f",
        ])
        .arg(src_pdf)
        .status()
        .context("Neither pdfcrop nor gs is installed")?;

    if !status.success() {
        return Err(anyhow!("PDF crop failed with status {status}"));
    }
    Ok(())
}
