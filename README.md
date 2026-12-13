# Dokeep

Dokeep is a self-hosted document management system written in Rust.
It ingests, indexes, and searches documents with low memory usage and high stability.

## Features

- **Single Rust Binary**: The web server, ingestion worker pool, and consume-folder monitor run in one compiled process.
- **SQLite with FTS5 Search**: Dokeep stores all metadata and full-text search indexes in SQLite with WAL mode.
- **Universal Format Support**: Dokeep extracts text from PDF, DOCX, XLSX, PPTX, ODT, ODS, ODP, HTML, TXT, Markdown, CSV, JSON, XML, EML, and image formats (PNG, JPEG, WebP, TIFF, BMP, GIF, HEIC, AVIF).
- **Lightweight English OCR**: Dokeep reads embedded PDF text first. For scanned PDFs and images, Dokeep runs Tesseract with the English language pack.
- **English Date Extraction**: Dokeep extracts document dates in ISO, slash, and named-month English formats.
- **Consume Folder**: Drop files into the consume directory to ingest and index them automatically.
- **Content-Hash Deduplication**: Dokeep computes a SHA-256 hash for every file and rejects duplicate uploads.
- **Optional AI Analysis**: AI features are enabled by default. Dokeep connects directly to Ollama or an OpenAI-compatible API to generate summaries, tags, titles, and refined dates. You can disable AI features at any time from the Settings page or with `DOKEEP_AI_ENABLED=false`.
- **Utilitarian Frontend**: The web interface uses server-rendered HTML, HTMX, Tailwind CSS, and IBM Carbon Design System tokens.

## Quick Start with Docker

1. Build and start the container:
   ```sh
   docker compose up -d --build
   ```
2. Open `http://localhost:8080` in your browser.
3. Create your account on the registration page.
4. Upload documents from the dashboard or place files in the `./consume` directory.

## Local Development

### Prerequisites

- Rust 1.85 or newer (`rustc`, `cargo`).
- `tesseract` with `eng` traineddata.
- `poppler-utils` (`pdftotext` and `pdftoppm`).

### Run Locally

1. Run unit tests:
   ```sh
   cargo test
   ```
2. Start the server:
   ```sh
   cargo run --release
   ```
3. Open `http://localhost:8080`.

## Configuration

Set these environment variables to configure Dokeep:

| Variable | Default | Description |
| --- | --- | --- |
| `DOKEEP_BIND_ADDR` | `0.0.0.0:8080` | HTTP server bind address. |
| `DOKEEP_DATA_DIR` | `data` | Directory for the SQLite database, uploads, and thumbnails. |
| `DOKEEP_CONSUME_DIR` | `consume` | Directory monitored for automatic document ingestion. |
| `DOKEEP_WORKERS` | `2` | Number of concurrent background ingestion workers. |
| `DOKEEP_MAX_UPLOAD_MB` | `100` | Maximum upload file size in megabytes. |
| `DOKEEP_OCR_LANG` | `eng` | Tesseract language code. |
| `DOKEEP_AI_ENABLED` | `true` | Enables or disables AI analysis by default. |
| `DOKEEP_AI_PROVIDER` | `ollama` | Selects `ollama` or `openai`. |
| `OLLAMA_HOST` | `http://host.docker.internal:11434` | Base URL for the Ollama server. |
| `OLLAMA_MODEL` | `qwen2.5:1.5b` | Model name for Ollama analysis. |
| `OPENAI_BASE_URL` | `https://api.openai.com/v1` | Base URL for an OpenAI-compatible API. |
| `OPENAI_API_KEY` | empty | API key for OpenAI-compatible endpoints. |
| `OPENAI_MODEL` | `gpt-4o-mini` | Model name for OpenAI-compatible analysis. |

## Documentation

- [AGENTS.md](AGENTS.md): Architecture, engineering standards, and ASD-STE100 documentation rules.
- [docs/EXISTING_FEATURES.md](docs/EXISTING_FEATURES.md): Feature inventory of the archived legacy Go and Python implementation in `legacy/`.
