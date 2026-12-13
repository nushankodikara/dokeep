# Agent Instructions for Dokeep

This document defines the mandatory architecture, engineering standards, and documentation rules for Dokeep.
Follow these rules for all code, configuration, and documentation changes.

## 1. Project Goal

Build Dokeep from scratch as a high-performance, high-stability, self-hosted document management system inspired by Paperless-ngx.
Prioritize low memory usage, fast startup, deterministic behavior, and simple deployment.

## 2. Technology Stack

- **Backend**: Rust (single compiled binary for the web server, background worker, and processing pipeline).
- **Database**: SQLite with WAL mode and FTS5 for global full-text search.
- **Frontend**: Server-rendered HTML with HTMX for dynamic interactions.
- **Design System and Styling**: Tailwind CSS combined with IBM Carbon Design System tokens, typography, spacing, and utilitarian UI patterns.
- **OCR**: Lightweight English OCR model/engine integrated into the Rust pipeline to extract text, dates, and document metadata for global search.
- **AI Features**: Optional AI analysis (summarization, tagging, title generation, and metadata extraction). AI features must be enabled by default and configurable via an explicit toggle to disable them cleanly.
- **Containerization**: Full Docker and Docker Compose support with minimal, reproducible multi-stage images.

## 3. Supported File Formats

The ingestion pipeline must support all common document and image formats, including:
- **Documents**: PDF, DOCX, DOC, ODT, RTF, TXT, Markdown, HTML, CSV, XLSX, XLS, ODS, PPTX, PPT, ODP, EML, MSG.
- **Images**: PNG, JPEG/JPG, WebP, TIFF, BMP, GIF, HEIC/HEIF, AVIF, SVG.

Convert or extract text from each format reliably, generate a preview thumbnail, and index the extracted text in SQLite FTS5.

## 4. Documentation Standard (ASD-STE100)

- Write all documentation in strict accordance with the ASD-STE100 (Simplified Technical English) specification.
- Use short, clear sentences. Limit procedural sentences to 20 words and descriptive sentences to 25 words.
- Use active voice and imperative mood for procedures.
- Put one instruction in each sentence.
- Use consistent terminology: assign one term to each concept and do not use synonyms.
- Do not use emojis anywhere in documentation, code comments, commit messages, or UI copy.
- Keep the application fully documented and self-documented:
  - Maintain up-to-date architecture, API, deployment, and user documentation in `docs/`.
  - Document public Rust modules, structs, traits, and functions with concise `///` doc comments.
  - Document all configuration options and environment variables with defaults and examples.

## 5. Engineering Principles

- **Performance and Stability**: Avoid blocking the async runtime with CPU-bound OCR or file conversion. Run heavy tasks on dedicated worker threads or bounded thread pools.
- **Data Integrity**: Use SQLite transactions, foreign keys, and content-hash deduplication (SHA-256). Never leave orphaned files or partial database records on failure.
- **Security**: Hash passwords with Argon2id. Protect sessions with secure, HttpOnly cookies. Support TOTP two-factor authentication. Validate and sanitize all uploaded files and user inputs.
- **Graceful Degradation**: When AI features are disabled or unreachable, the application must continue to ingest, OCR, index, and search documents without errors.
- **Testing**: Write unit tests and integration tests for each individual feature so every feature can be verified independently (database queries, authentication, ingestion, deduplication, OCR/text extraction, date extraction, FTS5 search, tags, queue, settings/AI toggle, consume folder, and HTTP handlers).
- **Mandatory Build Verification**: After any change to `Cargo.toml`, `Cargo.lock`, `Dockerfile`, or `docker-compose.yml`, run `cargo test` and `docker build -t dokeep:verify .` before completing the task.
- **Feature Tracking**: Keep `TODO.md` updated with Paperless-ngx parity status whenever a feature is added or verified.
