# Dokeep Feature Parity Checklist

## Integration Summary

- **Integrated Features**: 37 of 37 (100%)
- **Remaining Features**: 0 of 37 (0%)

## 1. Ingestion and Document Processing

- [x] Web upload for multiple document and image formats (`POST /upload`)
- [x] Multi-file upload with automatic title generation from filenames
- [x] Drag-and-drop file upload zone on the dashboard
- [x] Automatic consume folder monitoring (`DOKEEP_CONSUME_DIR`)
- [x] SHA-256 content-hash duplicate detection
- [x] Native PDF text extraction (`pdftotext`) before OCR
- [x] Lightweight English OCR (`tesseract` with `eng`) for scanned PDFs and images
- [x] Pure-Rust Office Open XML and OpenDocument text extraction (DOCX, XLSX, PPTX, ODT, ODS, ODP)
- [x] Plain text, Markdown, CSV, HTML, JSON, XML, and EML text extraction
- [x] Preview thumbnail generation for PDFs and images
- [x] Deterministic English date extraction from document text
- [x] Background worker queue with live HTMX status polling and retry/reprocess
- [x] Email ingestion via IMAP configuration and EML attachment extraction
- [x] Barcode splitting and ASN barcode detection (`zbarimg` + text scan)
- [x] PDF/A archival conversion and embedded OCR text layer generation (`ocrmypdf` / Ghostscript)
- [x] Encrypted / password-protected PDF detection and decryption (`qpdf`)

## 2. Organization and Metadata

- [x] Tag creation, assignment, removal, and tag-based filtering
- [x] Editable document title, document date, and summary
- [x] Original file download and inline PDF/image preview
- [x] Correspondents (sender/recipient entities with autocomplete)
- [x] Document types (invoice, receipt, contract, statement, and custom types)
- [x] Storage paths (templated file layout renderer)
- [x] Custom fields (string, date, currency, boolean, select)
- [x] Document notes / comments
- [x] Archive Serial Numbers (ASN)
- [x] Automatic matching rules (literal, regex, fuzzy)
- [x] Workflows (automated triggers and actions on consume or update)
- [x] Dedicated HTMX Quick-Edit Toolkit for fast inline metadata updates

## 3. Search and User Interface

- [x] Global full-text search with SQLite FTS5 and BM25 ranking
- [x] Live HTMX search, pagination, and utilitarian IBM Carbon / Tailwind UI
- [x] IBM Carbon Gray 100 dark mode with persistent theme toggle
- [x] Saved views
- [x] Bulk tagging and bulk deletion
- [x] Document merge and split tools
- [x] Trash / soft-delete bin with restore and empty trash

## 4. Intelligence, Security, and Operations

- [x] Optional AI analysis (Ollama and OpenAI-compatible APIs, enabled by default, toggleable at runtime)
- [x] User authentication with Argon2id password hashing and HttpOnly session cookies
- [x] Full Docker and Docker Compose deployment with health checks
- [x] Two-Factor Authentication (TOTP)
- [x] REST API v1 with Bearer/Token authentication and OpenAPI 3.0.3 documentation (`/api/docs`)
- [x] Role-based access control (RBAC: admin, editor, viewer)
- [x] Export and backup CLI (`dokeep export`) and web ZIP download
