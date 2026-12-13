//! Application configuration loaded from environment variables.

use std::env;
use std::path::PathBuf;

/// Runtime configuration for the Dokeep server and worker pipeline.
#[derive(Debug, Clone)]
pub struct Config {
    /// TCP bind address for the HTTP server (for example, `0.0.0.0:8080`).
    pub bind_addr: String,
    /// Root directory for persistent data (SQLite database, uploads, thumbnails).
    pub data_dir: PathBuf,
    /// Path to the SQLite database file.
    pub database_path: PathBuf,
    /// Directory for stored original document files.
    pub uploads_dir: PathBuf,
    /// Directory for generated preview thumbnails.
    pub thumbnails_dir: PathBuf,
    /// Directory for downloaded AI and local classifier models (persisted on disk).
    pub models_dir: PathBuf,
    /// Directory monitored for automatic document ingestion.
    pub consume_dir: PathBuf,
    /// Maximum upload size in bytes (default: 100 MiB).
    pub max_upload_bytes: usize,
    /// Number of concurrent background worker tasks for OCR and analysis.
    pub worker_concurrency: usize,
    /// Default state for AI features (`true` by default).
    pub ai_enabled_default: bool,
    /// AI provider: `"llamacpp"` (default), `"ollama"`, or `"openai"`.
    pub ai_provider: String,
    /// Path or binary name for `llama.cpp` CLI (`llama-cli`).
    pub llama_bin: String,
    /// Local GGUF filename stored inside `models_dir`.
    pub llama_model_file: String,
    /// Download URL for the default GGUF model on first run.
    pub llama_model_url: String,
    /// Base URL for the Ollama API (default: `http://host.docker.internal:11434`).
    pub ollama_host: String,
    /// Model name for Ollama (default: `qwen2.5:1.5b`).
    pub ollama_model: String,
    /// Base URL for an OpenAI-compatible API (default: `https://api.openai.com/v1`).
    pub openai_base_url: String,
    /// Optional API key for OpenAI-compatible endpoints.
    pub openai_api_key: Option<String>,
    /// Model name for OpenAI-compatible endpoints (default: `gpt-4o-mini`).
    pub openai_model: String,
    /// Tesseract OCR language code (default: `eng`).
    pub ocr_language: String,
    /// Session cookie lifetime in hours (default: 24).
    pub session_lifetime_hours: i64,
}

impl Config {
    /// Loads configuration from environment variables and applies defaults.
    pub fn from_env() -> Self {
        let data_dir = PathBuf::from(env::var("DOKEEP_DATA_DIR").unwrap_or_else(|_| "data".into()));
        let database_path = env::var("DOKEEP_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join("dokeep.db"));
        let uploads_dir = data_dir.join("uploads");
        let thumbnails_dir = data_dir.join("thumbnails");
        let models_dir = data_dir.join("models");
        let consume_dir =
            PathBuf::from(env::var("DOKEEP_CONSUME_DIR").unwrap_or_else(|_| "consume".into()));

        let ai_enabled_default = match env::var("DOKEEP_AI_ENABLED") {
            Ok(v) => !matches!(v.to_lowercase().as_str(), "0" | "false" | "no" | "off"),
            Err(_) => {
                // Backward compatibility with legacy DISABLE_AI=1
                env::var("DISABLE_AI").map(|v| v != "1").unwrap_or(true)
            }
        };

        let openai_api_key = env::var("OPENAI_API_KEY").ok().filter(|s| !s.is_empty());
        let ai_provider = env::var("DOKEEP_AI_PROVIDER").unwrap_or_else(|_| {
            if openai_api_key.is_some() {
                "openai".into()
            } else {
                "llamacpp".into()
            }
        });

        let worker_concurrency = env::var("DOKEEP_WORKERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(2);

        let max_upload_bytes = env::var("DOKEEP_MAX_UPLOAD_MB")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|mb| mb * 1024 * 1024)
            .unwrap_or(100 * 1024 * 1024);

        Self {
            bind_addr: env::var("DOKEEP_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into()),
            data_dir,
            database_path,
            uploads_dir,
            thumbnails_dir,
            models_dir,
            consume_dir,
            max_upload_bytes,
            worker_concurrency,
            ai_enabled_default,
            ai_provider,
            llama_bin: env::var("DOKEEP_LLAMA_BIN").unwrap_or_else(|_| "llama-cli".into()),
            llama_model_file: env::var("DOKEEP_LLAMA_MODEL_FILE")
                .unwrap_or_else(|_| "qwen2.5-0.5b-instruct-q4_k_m.gguf".into()),
            llama_model_url: env::var("DOKEEP_LLAMA_MODEL_URL").unwrap_or_else(|_| {
                "https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_k_m.gguf".into()
            }),
            ollama_host: env::var("OLLAMA_HOST")
                .unwrap_or_else(|_| "http://host.docker.internal:11434".into()),
            ollama_model: env::var("OLLAMA_MODEL").unwrap_or_else(|_| "qwen2.5:1.5b".into()),
            openai_base_url: env::var("OPENAI_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".into()),
            openai_api_key,
            openai_model: env::var("OPENAI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".into()),
            ocr_language: env::var("DOKEEP_OCR_LANG").unwrap_or_else(|_| "eng".into()),
            session_lifetime_hours: env::var("DOKEEP_SESSION_HOURS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(24),
        }
    }

    /// Creates all required runtime directories if they do not exist.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(&self.uploads_dir)?;
        std::fs::create_dir_all(&self.thumbnails_dir)?;
        std::fs::create_dir_all(&self.models_dir)?;
        std::fs::create_dir_all(&self.consume_dir)?;
        Ok(())
    }
}
