//! Optional AI metadata analysis using direct HTTP calls to Ollama or OpenAI-compatible APIs.

use std::time::Duration;

use chrono::NaiveDate;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::config::Config;
use crate::models::AppSettings;

/// Structured metadata returned by the AI provider.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AiAnalysis {
    pub title: Option<String>,
    pub document_date: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub summary: String,
}

#[derive(Serialize)]
struct OllamaRequest<'a> {
    model: &'a str,
    prompt: &'a str,
    format: &'a str,
    stream: bool,
}

#[derive(Deserialize)]
struct OllamaResponse {
    response: String,
}

#[derive(Serialize)]
struct OpenAiRequest<'a> {
    model: &'a str,
    messages: Vec<OpenAiMessage<'a>>,
    response_format: OpenAiResponseFormat<'a>,
}

#[derive(Serialize)]
struct OpenAiMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct OpenAiResponseFormat<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Deserialize)]
struct OpenAiResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiChoiceMessage,
}

#[derive(Deserialize)]
struct OpenAiChoiceMessage {
    content: String,
}

/// Analyzes extracted document text with the configured LLM provider.
///
/// Returns an empty `AiAnalysis` when AI features are disabled or when the provider is unreachable.
pub async fn analyze_document(
    config: &Config,
    settings: &AppSettings,
    content: &str,
    original_filename: &str,
    needs_title: bool,
) -> AiAnalysis {
    if !settings.ai_enabled {
        return AiAnalysis::default();
    }

    let trimmed = content.trim();
    if trimmed.is_empty() {
        return AiAnalysis::default();
    }

    // Keep prompt compact for fast, low-memory inference.
    let snippet: String = trimmed.chars().take(8000).collect();

    let title_instruction = if needs_title {
        format!(
            "- \"title\": a short, descriptive document title (original filename: \"{original_filename}\").\n"
        )
    } else {
        "- \"title\": null.\n".to_string()
    };

    let prompt = format!(
        "You are a precise document indexing assistant.\n\
         Analyze the English document text below and respond with ONLY a JSON object containing:\n\
         {title_instruction}\
         - \"document_date\": the primary date of the document in YYYY-MM-DD format, or null if none is present.\n\
         - \"tags\": an array of 2 to 5 concise lowercase topic tags.\n\
         - \"summary\": a concise one-sentence or two-sentence summary in plain English.\n\n\
         Document text:\n---\n{snippet}\n---"
    );

    let client = match Client::builder().timeout(Duration::from_secs(90)).build() {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to build HTTP client for AI analysis: {e}");
            return AiAnalysis::default();
        }
    };

    let raw_json = match settings.ai_provider.as_str() {
        "openai" => call_openai(&client, config, settings, &prompt).await,
        "ollama" => call_ollama(&client, settings, &prompt).await,
        _ => call_llamacpp(&client, config, &prompt).await,
    };

    let Some(json_str) = raw_json else {
        return AiAnalysis::default();
    };

    match serde_json::from_str::<AiAnalysis>(&json_str) {
        Ok(mut parsed) => {
            // Validate ISO date format before accepting it.
            if let Some(ref d) = parsed.document_date {
                if NaiveDate::parse_from_str(d, "%Y-%m-%d").is_err() {
                    parsed.document_date = None;
                }
            }
            parsed.tags = parsed
                .tags
                .into_iter()
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
                .take(5)
                .collect();
            info!("AI analysis completed successfully");
            parsed
        }
        Err(e) => {
            warn!("Failed to parse AI JSON response: {e}");
            AiAnalysis::default()
        }
    }
}

async fn call_llamacpp(client: &Client, config: &Config, prompt: &str) -> Option<String> {
    let model_path = config.models_dir.join(&config.llama_model_file);
    if !model_path.exists() {
        info!(
            "Local GGUF model not found at {:?}; downloading on first run...",
            model_path
        );
        if let Err(e) = download_model_to_persistent_storage(client, &config.llama_model_url, &model_path).await {
            warn!("Failed to download GGUF model (continuing without LLM): {e}");
            return None;
        }
    }

    let bin = config.llama_bin.clone();
    let prompt_owned = prompt.to_string();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(&bin)
            .args([
                "-m",
                &model_path.to_string_lossy(),
                "-p",
                &prompt_owned,
                "-n",
                "256",
                "--temp",
                "0.1",
                "--no-display-prompt",
            ])
            .output()
    })
    .await
    .ok()?
    .ok()?;

    if !output.status.success() {
        warn!("llama.cpp exited with status {}", output.status);
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Extract the first JSON object from model output.
    let start = stdout.find('{')?;
    let end = stdout.rfind('}')?;
    if end > start {
        Some(stdout[start..=end].to_string())
    } else {
        None
    }
}

async fn download_model_to_persistent_storage(
    client: &Client,
    url: &str,
    dest: &std::path::Path,
) -> anyhow::Result<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = dest.with_extension("gguf.part");
    let resp = client.get(url).send().await?.error_for_status()?;
    let bytes = resp.bytes().await?;
    tokio::fs::write(&tmp, &bytes).await?;
    tokio::fs::rename(&tmp, dest).await?;
    info!("Downloaded GGUF model to {:?}", dest);
    Ok(())
}

async fn call_ollama(client: &Client, settings: &AppSettings, prompt: &str) -> Option<String> {
    let url = format!("{}/api/generate", settings.ollama_host.trim_end_matches('/'));
    let req = OllamaRequest {
        model: &settings.ollama_model,
        prompt,
        format: "json",
        stream: false,
    };

    match client.post(&url).json(&req).send().await {
        Ok(resp) if resp.status().is_success() => resp
            .json::<OllamaResponse>()
            .await
            .ok()
            .map(|r| r.response),
        Ok(resp) => {
            warn!("Ollama returned HTTP {}", resp.status());
            None
        }
        Err(e) => {
            warn!("Ollama request failed (continuing without AI): {e}");
            None
        }
    }
}

async fn call_openai(
    client: &Client,
    config: &Config,
    settings: &AppSettings,
    prompt: &str,
) -> Option<String> {
    let Some(api_key) = config.openai_api_key.as_deref() else {
        warn!("OpenAI provider selected but OPENAI_API_KEY is not set");
        return None;
    };

    let url = format!(
        "{}/chat/completions",
        settings.openai_base_url.trim_end_matches('/')
    );
    let req = OpenAiRequest {
        model: &settings.openai_model,
        messages: vec![OpenAiMessage {
            role: "user",
            content: prompt,
        }],
        response_format: OpenAiResponseFormat {
            kind: "json_object",
        },
    };

    match client
        .post(&url)
        .bearer_auth(api_key)
        .json(&req)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp
            .json::<OpenAiResponse>()
            .await
            .ok()
            .and_then(|r| r.choices.into_iter().next())
            .map(|c| c.message.content),
        Ok(resp) => {
            warn!("OpenAI API returned HTTP {}", resp.status());
            None
        }
        Err(e) => {
            warn!("OpenAI API request failed (continuing without AI): {e}");
            None
        }
    }
}
