//! Cloudflare cache purge client.
//!
//! The SSM SecureString parameter holds only the API token:
//!
//! ```json
//! { "api_token": "..." }
//! ```
//!
//! Non-secret identifiers (`zone_id`, `origin_base_url`) come from Lambda
//! environment variables set by Pulumi. This minimises both:
//!   - the SSM blast radius (only the secret value lives there), and
//!   - what flows through Pulumi state (no secret ever serialised).
//!
//! What gets purged: the Worker proxies `<public host>/<path>` with
//! `fetch(<origin_base_url>/<path>, { cf: { cacheEverything: true } })`, so the
//! edge cache holds the S3 origin URL, not the public URL. Purging the public
//! URL has no effect, and in practice a single-file purge of the origin URL
//! did not evict the entry either (verified 2026-12-04); purge by prefix
//! (`<origin host>/<prefix>/<path>`, no scheme) does. Each changed key is sent
//! as its own prefix, which matches that object exactly (plus any key that
//! merely extends its name, which is harmless here).
//!
//! Prefix purge accepts up to 100 prefixes per request; on the Free plan the
//! account is limited to 5 purge requests per minute, so batches are as large
//! as allowed.

use std::time::Duration;

use anyhow::{Context, Result};
use aws_sdk_ssm::Client as SsmClient;
use serde::{Deserialize, Serialize};
use tracing::info;

const PURGE_BATCH_SIZE: usize = 100;
const HTTP_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Deserialize)]
struct SsmCredentials {
    api_token: String,
}

pub struct CloudflarePurger {
    api_token: String,
    zone_id: String,
    origin_base_url: String,
    http: reqwest::Client,
}

#[derive(Serialize)]
struct PurgeBody<'a> {
    prefixes: &'a [String],
}

#[derive(Deserialize)]
struct PurgeResponse {
    success: bool,
}

impl CloudflarePurger {
    /// Fetch the API token from SSM and construct a purger.
    /// `zone_id` and `origin_base_url` (the Worker's ORIGIN_BASE_URL) come
    /// from Lambda env vars set by Pulumi.
    pub async fn from_ssm(
        ssm_client: &SsmClient,
        ssm_param: &str,
        zone_id: String,
        origin_base_url: String,
    ) -> Result<Self> {
        if zone_id.is_empty() {
            anyhow::bail!("Cloudflare zone_id is empty");
        }
        if origin_base_url.is_empty() {
            anyhow::bail!("Cloudflare origin_base_url is empty");
        }

        info!("Fetching Cloudflare API token from SSM: {ssm_param}");
        let resp = ssm_client
            .get_parameter()
            .name(ssm_param)
            .with_decryption(true)
            .send()
            .await
            .context("Failed to get SSM parameter for Cloudflare API token")?;
        let json = resp
            .parameter()
            .and_then(|p| p.value())
            .context("SSM parameter for Cloudflare has no value")?;
        let creds: SsmCredentials = serde_json::from_str(json)
            .context("Failed to parse Cloudflare API token JSON from SSM")?;
        if creds.api_token.is_empty() {
            anyhow::bail!("Cloudflare api_token in SSM is empty");
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
            .build()
            .context("Failed to build HTTP client")?;
        Ok(Self {
            api_token: creds.api_token,
            zone_id,
            origin_base_url,
            http,
        })
    }

    /// Convert S3 keys to origin purge prefixes and purge them in batches.
    /// `s3_prefix` is stripped from each key before joining with
    /// `origin_base_url` (which already ends with that prefix).
    pub async fn purge_keys(&self, keys: &[String], s3_prefix: Option<&str>) -> Result<()> {
        let mut prefixes: Vec<String> = keys
            .iter()
            .map(|k| key_to_purge_prefix(&self.origin_base_url, k, s3_prefix))
            .collect();
        prefixes.sort();
        prefixes.dedup();

        if prefixes.is_empty() {
            return Ok(());
        }

        info!(
            "Purging {} prefix(es) from Cloudflare in batches of {}",
            prefixes.len(),
            PURGE_BATCH_SIZE
        );
        for batch in prefixes.chunks(PURGE_BATCH_SIZE) {
            self.purge_batch(batch).await?;
        }
        Ok(())
    }

    async fn purge_batch(&self, batch: &[String]) -> Result<()> {
        let body = serde_json::to_string(&PurgeBody { prefixes: batch })
            .context("Failed to serialize purge body")?;
        let url = format!(
            "https://api.cloudflare.com/client/v4/zones/{}/purge_cache",
            self.zone_id
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.api_token)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .context("Failed to send Cloudflare purge request")?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("Cloudflare purge HTTP {status}: {text}");
        }
        let parsed: PurgeResponse = serde_json::from_str(&text)
            .with_context(|| format!("Failed to parse Cloudflare response: {text}"))?;
        if !parsed.success {
            anyhow::bail!("Cloudflare purge returned success=false: {text}");
        }
        info!("Cloudflare purge batch ok ({} prefixes)", batch.len());
        Ok(())
    }
}

/// Strip `{s3_prefix}/` from `key`, join with `base`, and drop the URL
/// scheme: purge-by-prefix entries are `host/path` without `https://`.
fn key_to_purge_prefix(base: &str, key: &str, s3_prefix: Option<&str>) -> String {
    let base = base.trim_end_matches('/');
    let base = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))
        .unwrap_or(base);
    let relative = match s3_prefix {
        Some(p) => {
            let trimmed = p.trim_end_matches('/');
            if trimmed.is_empty() {
                key
            } else {
                let p_with_slash = format!("{trimmed}/");
                key.strip_prefix(&p_with_slash).unwrap_or(key)
            }
        }
        None => key,
    };
    format!("{base}/{relative}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://bucket.s3.amazonaws.com/apt";

    #[test]
    fn strips_prefix_and_scheme() {
        let p = key_to_purge_prefix(ORIGIN, "apt/dists/stable/Release", Some("apt"));
        assert_eq!(p, "bucket.s3.amazonaws.com/apt/dists/stable/Release");
    }

    #[test]
    fn with_no_prefix() {
        let p = key_to_purge_prefix(
            "https://bucket.s3.amazonaws.com",
            "dists/stable/Release",
            None,
        );
        assert_eq!(p, "bucket.s3.amazonaws.com/dists/stable/Release");
    }

    #[test]
    fn strips_trailing_slash_from_base() {
        let p = key_to_purge_prefix(
            "https://bucket.s3.amazonaws.com/",
            "dists/stable/Release",
            None,
        );
        assert_eq!(p, "bucket.s3.amazonaws.com/dists/stable/Release");
    }

    #[test]
    fn handles_prefix_with_trailing_slash() {
        let p = key_to_purge_prefix(ORIGIN, "apt/dists/stable/Release", Some("apt/"));
        assert_eq!(p, "bucket.s3.amazonaws.com/apt/dists/stable/Release");
    }

    #[test]
    fn unrelated_key_used_as_is() {
        // Defensive: keys that don't start with the prefix are emitted as-is
        // rather than panicking.
        let p = key_to_purge_prefix(ORIGIN, "other/file", Some("apt"));
        assert_eq!(p, "bucket.s3.amazonaws.com/apt/other/file");
    }

    #[test]
    fn handles_nested_prefix() {
        let p = key_to_purge_prefix(
            "https://bucket.s3.amazonaws.com/deep/nested/apt",
            "deep/nested/apt/pool/main/x.deb",
            Some("deep/nested/apt"),
        );
        assert_eq!(p, "bucket.s3.amazonaws.com/deep/nested/apt/pool/main/x.deb");
    }

    #[test]
    fn purge_body_uses_prefixes_field() {
        let batch = vec!["bucket.s3.amazonaws.com/apt/dists/stable/InRelease".to_string()];
        let body = serde_json::to_string(&PurgeBody { prefixes: &batch }).unwrap();
        assert_eq!(
            body,
            r#"{"prefixes":["bucket.s3.amazonaws.com/apt/dists/stable/InRelease"]}"#
        );
    }
}
