//! Direct S3 and S3-compatible backup uploader using AWS Signature Version 4 (SigV4)
//! with direct archival storage class support (`DEEP_ARCHIVE`, `GLACIER`, `GLACIER_IR`, etc.).

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::Client;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// Configuration for direct S3 archival backups.
#[derive(Debug, Clone)]
pub struct S3BackupConfig {
    pub bucket: String,
    pub region: String,
    pub endpoint: Option<String>,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub prefix: String,
    /// S3 storage class header value (default: `DEEP_ARCHIVE` for lowest archival cost).
    pub storage_class: String,
}

impl S3BackupConfig {
    /// Loads S3 backup configuration from environment variables.
    pub fn from_env() -> Result<Self> {
        let bucket = std::env::var("DOKEEP_S3_BUCKET")
            .or_else(|_| std::env::var("AWS_S3_BUCKET"))
            .context("DOKEEP_S3_BUCKET (or AWS_S3_BUCKET) is required")?;
        let region = std::env::var("DOKEEP_S3_REGION")
            .or_else(|_| std::env::var("AWS_REGION"))
            .unwrap_or_else(|_| "us-east-1".into());
        let endpoint = std::env::var("DOKEEP_S3_ENDPOINT")
            .or_else(|_| std::env::var("AWS_ENDPOINT_URL"))
            .ok()
            .filter(|s| !s.trim().is_empty());
        let access_key_id = std::env::var("DOKEEP_S3_ACCESS_KEY")
            .or_else(|_| std::env::var("AWS_ACCESS_KEY_ID"))
            .context("AWS_ACCESS_KEY_ID is required")?;
        let secret_access_key = std::env::var("DOKEEP_S3_SECRET_KEY")
            .or_else(|_| std::env::var("AWS_SECRET_ACCESS_KEY"))
            .context("AWS_SECRET_ACCESS_KEY is required")?;
        let prefix = std::env::var("DOKEEP_S3_PREFIX").unwrap_or_else(|_| "dokeep-backups".into());
        let storage_class =
            std::env::var("DOKEEP_S3_STORAGE_CLASS").unwrap_or_else(|_| "DEEP_ARCHIVE".into());

        Ok(Self {
            bucket,
            region,
            endpoint,
            access_key_id,
            secret_access_key,
            prefix,
            storage_class,
        })
    }
}

/// Signed HTTP PUT metadata returned by `sign_s3_put`.
#[derive(Debug, Clone)]
pub struct SignedS3Put {
    pub url: String,
    pub host: String,
    pub amz_date: String,
    pub payload_hash: String,
    pub storage_class: String,
    pub authorization: String,
}

/// Signs an S3 `PUT` request using AWS Signature Version 4 with `x-amz-storage-class`.
pub fn sign_s3_put(cfg: &S3BackupConfig, object_key: &str, payload: &[u8]) -> SignedS3Put {
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();

    let payload_hash = sha256_hex(payload);
    let clean_key = object_key.trim_start_matches('/');
    let storage_class = if cfg.storage_class.trim().is_empty() {
        "DEEP_ARCHIVE".to_string()
    } else {
        cfg.storage_class.trim().to_uppercase()
    };

    let (url, host, canonical_uri) = if let Some(ref ep) = cfg.endpoint {
        let ep_trimmed = ep.trim_end_matches('/');
        let host = ep_trimmed
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        let uri = format!("/{}/{}", cfg.bucket, clean_key);
        (format!("{ep_trimmed}{uri}"), host, uri)
    } else {
        let host = format!("{}.s3.{}.amazonaws.com", cfg.bucket, cfg.region);
        let uri = format!("/{clean_key}");
        (format!("https://{host}{uri}"), host, uri)
    };

    let signed_headers = "host;x-amz-content-sha256;x-amz-date;x-amz-storage-class";
    let canonical_headers = format!(
        "host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\nx-amz-storage-class:{storage_class}\n"
    );
    let canonical_request = format!(
        "PUT\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );

    let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", cfg.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(format!("AWS4{}", cfg.secret_access_key).as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, cfg.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        cfg.access_key_id
    );

    SignedS3Put {
        url,
        host,
        amz_date,
        payload_hash,
        storage_class,
        authorization,
    }
}

/// Uploads `payload` directly to S3 with the configured archival storage class (for example, `DEEP_ARCHIVE`).
pub async fn upload_backup_to_s3(
    cfg: &S3BackupConfig,
    filename: &str,
    payload: Vec<u8>,
) -> Result<String> {
    let prefix = cfg.prefix.trim_matches('/');
    let key = if prefix.is_empty() {
        filename.to_string()
    } else {
        format!("{prefix}/{filename}")
    };

    let signed = sign_s3_put(cfg, &key, &payload);
    let client = Client::new();
    let resp = client
        .put(&signed.url)
        .header("host", &signed.host)
        .header("x-amz-date", &signed.amz_date)
        .header("x-amz-content-sha256", &signed.payload_hash)
        .header("x-amz-storage-class", &signed.storage_class)
        .header("authorization", &signed.authorization)
        .header("content-type", "application/zip")
        .body(payload)
        .send()
        .await
        .context("S3 upload request failed")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("S3 returned HTTP {status}: {body}"));
    }

    Ok(format!("s3://{}/{key} ({})", cfg.bucket, signed.storage_class))
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}
