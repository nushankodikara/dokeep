//! Local, lightweight TF-IDF and seed-vocabulary automatic document tagger.
//!
//! Uses inverse-tag-frequency weighting and strict minimum token-overlap thresholds
//! so unrelated documents are not mis-tagged.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Persisted lightweight local classification model.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalTagClassifier {
    /// Map of tag name -> (token -> weight).
    pub tag_weights: HashMap<String, HashMap<String, f32>>,
}

impl LocalTagClassifier {
    /// Loads the persisted classifier from `model_path`, or initializes a default seed model.
    pub fn load_or_init(model_path: &Path) -> Self {
        if let Ok(raw) = std::fs::read_to_string(model_path) {
            if let Ok(parsed) = serde_json::from_str::<Self>(&raw) {
                if !parsed.tag_weights.is_empty() {
                    return parsed;
                }
            }
        }
        let seeded = Self::default_seeded();
        let _ = seeded.save(model_path);
        seeded
    }

    /// Saves the model to persistent storage as compact JSON.
    pub fn save(&self, model_path: &Path) -> std::io::Result<()> {
        if let Some(parent) = model_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).unwrap_or_default();
        std::fs::write(model_path, json)
    }

    /// Trains or reinforces token weights for `tags` using `text`.
    /// Only retains discriminative tokens (length >= 4, non-boilerplate).
    pub fn learn(&mut self, text: &str, tags: &[String]) {
        let tokens = tokenize(text);
        if tokens.is_empty() {
            return;
        }
        let mut freq: HashMap<String, f32> = HashMap::new();
        for tok in tokens {
            *freq.entry(tok).or_insert(0.0) += 1.0;
        }
        for tag in tags {
            let norm = tag.trim().to_lowercase();
            if norm.is_empty() {
                continue;
            }
            let entry = self.tag_weights.entry(norm).or_default();
            for (tok, count) in &freq {
                let delta = (1.0 + count.ln()).min(2.5);
                *entry.entry(tok.clone()).or_insert(0.0) += delta;
            }
        }
    }

    /// Predicts up to `max_tags` high-confidence tags for `text`.
    /// Requires at least 3 distinct matching discriminative tokens and a strong IDF-weighted score.
    pub fn predict(&self, text: &str, max_tags: usize) -> Vec<String> {
        let tokens: HashSet<String> = tokenize(text).into_iter().collect();
        if tokens.len() < 3 {
            return Vec::new();
        }

        // Compute how many tags contain each token (for inverse-tag-frequency down-weighting).
        let num_tags = self.tag_weights.len().max(1) as f32;
        let mut token_tag_df: HashMap<&str, f32> = HashMap::new();
        for weights in self.tag_weights.values() {
            for tok in weights.keys() {
                *token_tag_df.entry(tok.as_str()).or_insert(0.0) += 1.0;
            }
        }

        let mut scores: Vec<(String, f32)> = self
            .tag_weights
            .iter()
            .filter_map(|(tag, weights)| {
                let mut matched_tokens = 0usize;
                let mut weighted_sum = 0.0f32;
                let mut norm_sq = 0.0f32;

                for (tok, &w) in weights {
                    let df = token_tag_df.get(tok.as_str()).copied().unwrap_or(1.0);
                    let idf = (1.0 + num_tags / df).ln();
                    let eff = w * idf;
                    norm_sq += eff * eff;
                    if tokens.contains(tok) {
                        matched_tokens += 1;
                        weighted_sum += eff;
                    }
                }

                if matched_tokens < 3 || norm_sq <= 0.0 {
                    return None;
                }

                let cosine = weighted_sum / (norm_sq.sqrt() * (tokens.len() as f32).sqrt());
                // Require both strong absolute overlap and normalized similarity.
                if weighted_sum >= 4.5 && cosine >= 0.14 {
                    Some((tag.clone(), cosine * weighted_sum))
                } else {
                    None
                }
            })
            .collect();

        scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scores.into_iter().take(max_tags).map(|(t, _)| t).collect()
    }

    /// Built-in English seed vocabulary for day-one local auto-tagging.
    fn default_seeded() -> Self {
        let mut model = Self::default();
        let seeds: &[(&str, &[&str])] = &[
            ("invoice", &["invoice", "subtotal", "billing", "payable", "remit", "invoiced", "balance"]),
            ("receipt", &["receipt", "cashier", "purchase", "merchant", "transaction", "visa", "mastercard"]),
            ("tax", &["taxpayer", "deduction", "withholding", "filing", "irs", "taxable", "refund"]),
            ("utilities", &["electric", "kilowatt", "water", "sewer", "utility", "meter", "kwh"]),
            ("finance", &["bank", "statement", "checking", "savings", "deposit", "withdrawal", "interest"]),
            ("medical", &["patient", "clinic", "hospital", "doctor", "prescription", "diagnosis", "pharmacy"]),
            ("insurance", &["policy", "premium", "coverage", "claim", "deductible", "insured", "underwriter"]),
            ("contract", &["agreement", "contract", "hereby", "signature", "clause", "covenant", "indemnity"]),
            ("travel", &["flight", "boarding", "hotel", "itinerary", "reservation", "airline", "passenger"]),
            ("legal", &["court", "attorney", "notary", "affidavit", "statute", "jurisdiction", "plaintiff"]),
        ];

        for (tag, words) in seeds {
            let map = model.tag_weights.entry((*tag).to_string()).or_default();
            for &w in *words {
                map.insert(w.to_string(), 1.5);
            }
        }
        model
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| {
            let lower = w.to_lowercase();
            if lower.len() >= 4 && !lower.chars().all(|c| c.is_ascii_digit()) && !is_stopword(&lower)
            {
                Some(lower)
            } else {
                None
            }
        })
        .collect()
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "this" | "that" | "with" | "from" | "have" | "were" | "been" | "will" | "would"
            | "could" | "should" | "their" | "there" | "where" | "which" | "about" | "into"
            | "over" | "after" | "before" | "under" | "between" | "through" | "during"
            | "date" | "name" | "page" | "number" | "total" | "please" | "thank" | "thanks"
            | "address" | "email" | "phone" | "document" | "file" | "copy" | "form"
            | "info" | "information" | "http" | "https" | "your" | "dear" | "sincerely"
            | "regards" | "hello" | "subject" | "sent" | "received" | "attached"
    )
}
