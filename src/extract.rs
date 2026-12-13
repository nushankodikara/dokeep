//! Multi-format document text extraction, lightweight English OCR, thumbnail generation,
//! and deterministic English date extraction.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use chrono::NaiveDate;
use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;
use tracing::{debug, warn};
use zip::ZipArchive;

/// Output of the local extraction and OCR stage.
#[derive(Debug, Clone)]
pub struct ExtractionOutput {
    pub text: String,
    pub thumbnail_filename: Option<String>,
    pub extracted_date: Option<String>,
}

/// Extracts text, generates a preview thumbnail when possible, and finds a document date.
pub fn extract_document(
    file_path: &Path,
    original_filename: &str,
    thumbnails_dir: &Path,
    doc_id: i64,
    ocr_lang: &str,
) -> Result<ExtractionOutput> {
    let ext = Path::new(original_filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let (text, thumb) = match ext.as_str() {
        "pdf" => extract_pdf(file_path, thumbnails_dir, doc_id, ocr_lang)?,
        "png" | "jpg" | "jpeg" | "webp" | "tif" | "tiff" | "bmp" | "gif" | "heic" | "heif"
        | "avif" => extract_image(file_path, thumbnails_dir, doc_id, ocr_lang)?,
        "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" => {
            (extract_zip_xml_text(file_path)?, None)
        }
        "txt" | "md" | "markdown" | "csv" | "json" | "xml" | "eml" | "log" => {
            (std::fs::read_to_string(file_path).unwrap_or_default(), None)
        }
        "html" | "htm" | "svg" => {
            let raw = std::fs::read_to_string(file_path).unwrap_or_default();
            (strip_html_tags(&raw), None)
        }
        "doc" | "xls" | "ppt" | "rtf" => (extract_via_libreoffice(file_path).unwrap_or_default(), None),
        _ => {
            // Fallback: attempt UTF-8 read for unknown text-like files.
            let raw = std::fs::read(file_path).unwrap_or_default();
            let text = String::from_utf8(raw).unwrap_or_default();
            (text, None)
        }
    };

    let cleaned_text = text.trim().to_string();
    let extracted_date = extract_english_date(&cleaned_text);

    Ok(ExtractionOutput {
        text: cleaned_text,
        thumbnail_filename: thumb,
        extracted_date,
    })
}

/// Extracts text from a PDF using native `pdftotext` first, falling back to `pdftoppm` + `tesseract`
/// for scanned PDFs, and creates a JPEG thumbnail of page 1.
fn extract_pdf(
    file_path: &Path,
    thumbnails_dir: &Path,
    doc_id: i64,
    ocr_lang: &str,
) -> Result<(String, Option<String>)> {
    let mut text = String::new();

    if let Ok(output) = Command::new("pdftotext")
        .arg("-layout")
        .arg(file_path)
        .arg("-")
        .output()
    {
        if output.status.success() {
            text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        }
    }

    let tmp_dir = std::env::temp_dir().join(format!("dokeep_pdf_{doc_id}_{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let mut thumb_filename = None;

    // Generate page 1 thumbnail via pdftoppm.
    let thumb_prefix = tmp_dir.join("thumb");
    if let Ok(status) = Command::new("pdftoppm")
        .args(["-jpeg", "-f", "1", "-l", "1", "-scale-to", "480"])
        .arg(file_path)
        .arg(&thumb_prefix)
        .status()
    {
        if status.success() {
            if let Some(first_jpg) = find_first_jpg(&tmp_dir) {
                let target_name = format!("doc_{doc_id}.jpg");
                let target_path = thumbnails_dir.join(&target_name);
                if std::fs::copy(&first_jpg, &target_path).is_ok() {
                    thumb_filename = Some(target_name);
                }
            }
        }
    }

    // If native PDF text is empty or very short, run lightweight OCR on rendered pages.
    if text.len() < 32 {
        debug!("PDF {doc_id} has minimal embedded text; running Tesseract OCR");
        let ocr_dir = tmp_dir.join("ocr");
        let _ = std::fs::create_dir_all(&ocr_dir);
        let page_prefix = ocr_dir.join("page");
        if let Ok(status) = Command::new("pdftoppm")
            .args(["-png", "-r", "200"])
            .arg(file_path)
            .arg(&page_prefix)
            .status()
        {
            if status.success() {
                let mut page_files: Vec<_> = std::fs::read_dir(&ocr_dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
                    .collect();
                page_files.sort();

                let mut combined = String::new();
                for page in page_files {
                    if let Some(page_text) = run_tesseract(&page, ocr_lang) {
                        combined.push_str(&page_text);
                        combined.push('\n');
                    }
                }
                if !combined.trim().is_empty() {
                    text = combined;
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok((text, thumb_filename))
}

/// Runs Tesseract OCR on an image (converting HEIC/HEIF/AVIF first when needed)
/// and generates a 480px JPEG thumbnail.
fn extract_image(
    file_path: &Path,
    thumbnails_dir: &Path,
    doc_id: i64,
    ocr_lang: &str,
) -> Result<(String, Option<String>)> {
    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    // If HEIC/HEIF/AVIF, decode to a temporary PNG first so both Tesseract and `image` can read it.
    let tmp_png = if matches!(ext.as_str(), "heic" | "heif" | "avif") {
        let out = std::env::temp_dir().join(format!("dokeep_heic_{doc_id}_{}.png", uuid::Uuid::new_v4()));
        if decode_heic_to_png(file_path, &out) {
            Some(out)
        } else {
            None
        }
    } else {
        None
    };

    let readable_path = tmp_png.as_deref().unwrap_or(file_path);
    let text = run_tesseract(readable_path, ocr_lang).unwrap_or_default();

    let mut thumb_filename = None;
    if let Ok(img) = image::open(readable_path) {
        let thumb = img.thumbnail(480, 480);
        let target_name = format!("doc_{doc_id}.jpg");
        let target_path = thumbnails_dir.join(&target_name);
        if thumb.to_rgb8().save(&target_path).is_ok() {
            thumb_filename = Some(target_name);
        }
    }

    if let Some(tmp) = tmp_png {
        let _ = std::fs::remove_file(tmp);
    }

    Ok((text, thumb_filename))
}

/// Decodes a HEIC/HEIF/AVIF file to PNG using `heif-convert` (Linux/Docker), `sips` (macOS),
/// or ImageMagick `convert`.
pub fn decode_heic_to_png(src: &Path, dst_png: &Path) -> bool {
    if let Ok(status) = Command::new("heif-convert")
        .arg(src)
        .arg(dst_png)
        .status()
    {
        if status.success() && dst_png.exists() {
            return true;
        }
    }
    if let Ok(status) = Command::new("sips")
        .args(["-s", "format", "png"])
        .arg(src)
        .arg("--out")
        .arg(dst_png)
        .status()
    {
        if status.success() && dst_png.exists() {
            return true;
        }
    }
    if let Ok(status) = Command::new("convert")
        .arg(src)
        .arg(dst_png)
        .status()
    {
        if status.success() && dst_png.exists() {
            return true;
        }
    }
    false
}

/// Converts any supported image (including HEIC/HEIF/JPG/PNG/TIFF/BMP) to WebP format.
pub fn convert_image_to_webp(src: &Path, dst_webp: &Path) -> Result<()> {
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let tmp_png = if matches!(ext.as_str(), "heic" | "heif" | "avif") {
        let out = std::env::temp_dir().join(format!("dokeep_webp_{}.png", uuid::Uuid::new_v4()));
        if decode_heic_to_png(src, &out) {
            Some(out)
        } else {
            return Err(anyhow::anyhow!("Failed to decode HEIC/HEIF image"));
        }
    } else {
        None
    };

    let readable = tmp_png.as_deref().unwrap_or(src);
    let img = image::open(readable)?;
    img.save_with_format(dst_webp, image::ImageFormat::WebP)?;

    if let Some(tmp) = tmp_png {
        let _ = std::fs::remove_file(tmp);
    }
    Ok(())
}

/// Invokes the `tesseract` CLI for lightweight English OCR.
fn run_tesseract(image_path: &Path, ocr_lang: &str) -> Option<String> {
    let output = Command::new("tesseract")
        .arg(image_path)
        .arg("stdout")
        .args(["-l", ocr_lang, "--oem", "1", "--psm", "3"])
        .output()
        .ok()?;

    if !output.status.success() {
        warn!(
            "Tesseract exited with status {} on {:?}",
            output.status, image_path
        );
        return None;
    }

    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Extracts text from ZIP-based Office formats (DOCX, XLSX, PPTX, ODT, ODS, ODP).
fn extract_zip_xml_text(file_path: &Path) -> Result<String> {
    let file = File::open(file_path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut out = String::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name().to_string();
        let is_text_xml = name.ends_with(".xml")
            && (name.starts_with("word/document")
                || name.starts_with("xl/sharedStrings")
                || name.starts_with("ppt/slides/slide")
                || name == "content.xml");

        if !is_text_xml {
            continue;
        }

        let mut xml = String::new();
        if entry.read_to_string(&mut xml).is_ok() {
            let mut reader = Reader::from_str(&xml);
            let mut buf = Vec::new();
            loop {
                match reader.read_event_into(&mut buf) {
                    Ok(Event::Text(e)) => {
                        if let Ok(t) = e.unescape() {
                            let s = t.trim();
                            if !s.is_empty() {
                                out.push_str(s);
                                out.push(' ');
                            }
                        }
                    }
                    Ok(Event::Eof) | Err(_) => break,
                    _ => {}
                }
                buf.clear();
            }
            out.push('\n');
        }
    }

    Ok(out)
}

/// Converts legacy Office documents (DOC, XLS, PPT, RTF) to plain text via LibreOffice when installed.
fn extract_via_libreoffice(file_path: &Path) -> Option<String> {
    let tmp_dir = std::env::temp_dir().join(format!("dokeep_lo_{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let status = Command::new("soffice")
        .args(["--headless", "--convert-to", "txt:Text", "--outdir"])
        .arg(&tmp_dir)
        .arg(file_path)
        .status()
        .ok()?;

    let mut text = None;
    if status.success() {
        if let Ok(entries) = std::fs::read_dir(&tmp_dir) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|e| e.to_str()) == Some("txt") {
                    text = std::fs::read_to_string(entry.path()).ok();
                    break;
                }
            }
        }
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
    text
}

fn find_first_jpg(dir: &Path) -> Option<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jpg"))
        .collect();
    files.sort();
    files.into_iter().next()
}

/// Strips HTML/XML tags to produce searchable plain text.
fn strip_html_tags(input: &str) -> String {
    let re = Regex::new(r"<[^>]+>").unwrap();
    re.replace_all(input, " ").to_string()
}

/// Extracts the first valid English date from document text or filename and formats it as `YYYY-MM-DD`.
pub fn extract_english_date(text: &str) -> Option<String> {
    // 1. ISO-like format: YYYY-MM-DD, YYYY_MM_DD, YYYY.MM.DD, YYYY/MM/DD
    let iso_re = Regex::new(
        r"(?:^|[^0-9])(19\d{2}|20\d{2})[-_./](0[1-9]|1[0-2])[-_./](0[1-9]|[12]\d|3[01])(?:$|[^0-9])",
    )
    .unwrap();
    if let Some(cap) = iso_re.captures(text) {
        if let (Ok(y), Ok(m), Ok(d)) = (
            cap[1].parse::<i32>(),
            cap[2].parse::<u32>(),
            cap[3].parse::<u32>(),
        ) {
            if let Some(date) = NaiveDate::from_ymd_opt(y, m, d) {
                return Some(date.format("%Y-%m-%d").to_string());
            }
        }
    }

    // 2. Named month: "January 1st, 2023", "Jan 15, 2026", "15 March 2025"
    let month_first_re = Regex::new(
        r"(?i)\b(January|February|March|April|May|June|July|August|September|October|November|December|Jan|Feb|Mar|Apr|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec)\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(19\d{2}|20\d{2})\b",
    )
    .unwrap();
    if let Some(cap) = month_first_re.captures(text) {
        if let Some(m) = parse_month(&cap[1]) {
            if let (Ok(d), Ok(y)) = (cap[2].parse::<u32>(), cap[3].parse::<i32>()) {
                if let Some(date) = NaiveDate::from_ymd_opt(y, m, d) {
                    return Some(date.format("%Y-%m-%d").to_string());
                }
            }
        }
    }

    let day_first_re = Regex::new(
        r"(?i)\b(\d{1,2})(?:st|nd|rd|th)?\s+(January|February|March|April|May|June|July|August|September|October|November|December|Jan|Feb|Mar|Apr|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec)\.?,?\s+(19\d{2}|20\d{2})\b",
    )
    .unwrap();
    if let Some(cap) = day_first_re.captures(text) {
        if let Some(m) = parse_month(&cap[2]) {
            if let (Ok(d), Ok(y)) = (cap[1].parse::<u32>(), cap[3].parse::<i32>()) {
                if let Some(date) = NaiveDate::from_ymd_opt(y, m, d) {
                    return Some(date.format("%Y-%m-%d").to_string());
                }
            }
        }
    }

    // 3. Slash format: MM/DD/YYYY or DD/MM/YYYY
    let slash_re = Regex::new(r"\b(\d{1,2})/(\d{1,2})/(19\d{2}|20\d{2})\b").unwrap();
    if let Some(cap) = slash_re.captures(text) {
        if let (Ok(a), Ok(b), Ok(y)) = (
            cap[1].parse::<u32>(),
            cap[2].parse::<u32>(),
            cap[3].parse::<i32>(),
        ) {
            if let Some(date) = NaiveDate::from_ymd_opt(y, a, b)
                .or_else(|| NaiveDate::from_ymd_opt(y, b, a))
            {
                return Some(date.format("%Y-%m-%d").to_string());
            }
        }
    }

    None
}

fn parse_month(name: &str) -> Option<u32> {
    match name.to_lowercase().as_str() {
        "january" | "jan" => Some(1),
        "february" | "feb" => Some(2),
        "march" | "mar" => Some(3),
        "april" | "apr" => Some(4),
        "may" => Some(5),
        "june" | "jun" => Some(6),
        "july" | "jul" => Some(7),
        "august" | "aug" => Some(8),
        "september" | "sep" | "sept" => Some(9),
        "october" | "oct" => Some(10),
        "november" | "nov" => Some(11),
        "december" | "dec" => Some(12),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_common_english_dates() {
        assert_eq!(
            extract_english_date("Invoice dated January 1st, 2023 for services"),
            Some("2023-01-01".into())
        );
        assert_eq!(
            extract_english_date("Statement Date: 2026-04-18"),
            Some("2026-04-18".into())
        );
        assert_eq!(
            extract_english_date("Issued on 14 Mar 2025"),
            Some("2025-03-14".into())
        );
        assert_eq!(
            extract_english_date("Paid 07/22/2024"),
            Some("2024-07-22".into())
        );
    }
}
