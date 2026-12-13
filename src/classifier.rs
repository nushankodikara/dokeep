//! Local, lightweight TF-IDF and seed-vocabulary automatic document tagger.
//!
//! Runs completely offline in Rust with negligible memory usage and persists
//! learned tag weights to `<data_dir>/models/tag_classifier.json`.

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

    /// Trains or reinforces token weights for `tags` using `text` and `title`.
    /// Uses normalized term-frequency weighting so shared tokens across similarly tagged
    /// documents accumulate stronger similarity scores over time.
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
                let delta = (1.0 + count.ln()).min(3.0);
                *entry.entry(tok.clone()).or_insert(0.0) += delta;
            }
        }
    }

    /// Predicts up to `max_tags` relevant tags for `text` using weighted token scoring.
    pub fn predict(&self, text: &str, max_tags: usize) -> Vec<String> {
        let tokens: HashSet<String> = tokenize(text).into_iter().collect();
        if tokens.is_empty() {
            return Vec::new();
        }

        let mut scores: Vec<(String, f32)> = self
            .tag_weights
            .iter()
            .filter_map(|(tag, weights)| {
                let mut score = 0.0f32;
                for tok in &tokens {
                    if let Some(&w) = weights.get(tok) {
                        score += w;
                    }
                }
                if score >= 2.0 {
                    Some((tag.clone(), score))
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
            ("invoice", &["invoice", "subtotal", "amount", "due", "billing", "payable", "remit"]),
            ("receipt", &["receipt", "paid", "cashier", "change", "purchase", "order", "card"]),
            ("tax", &["tax", "irs", "deduction", "w2", "1099", "return", "withholding", "filing"]),
            ("utilities", &["electric", "kilowatt", "water", "gas", "sewer", "utility", "meter"]),
            ("finance", &["bank", "statement", "account", "balance", "deposit", "withdrawal", "interest"]),
            ("medical", &["patient", "clinic", "hospital", "doctor", "prescription", "diagnosis", "lab"]),
            ("insurance", &["policy", "premium", "coverage", "claim", "deductible", "insured"]),
            ("contract", &["agreement", "contract", "hereby", "party", "signature", "terms", "clause"]),
            ("travel", &["flight", "boarding", "hotel", "itinerary", "reservation", "airline"]),
            ("legal", &["court", "attorney", "notary", "affidavit", "statute", "jurisdiction"]),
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
            if lower.len() >= 3 && !is_stopword(&lower) {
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
        "the" | "and" | "for" | "with" | "that" | "this" | "from" | "are" | "was" | "were"
            | "have" | "has" | "had" | "not" | "but" | "you" | "your" | "our" | "their"
    )
}
