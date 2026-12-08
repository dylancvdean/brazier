//! OpenAI embeddings use a separate request and a bounded, checked vector result.
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub model: String,
    pub input: Value,
    #[serde(default)]
    pub dimensions: Option<usize>,
    #[serde(default)]
    pub encoding_format: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
}
impl Request {
    pub fn batch_size(&self) -> anyhow::Result<usize> {
        ensure!(
            self.encoding_format.as_deref().is_none_or(|v| v == "float"),
            "expected float embeddings"
        );
        ensure!(
            self.dimensions.is_none_or(|d| (1..=65536).contains(&d)),
            "invalid embedding dimensions"
        );
        let tokens = |a: &Vec<Value>| {
            !a.is_empty()
                && a.iter()
                    .all(|v| v.as_u64().is_some_and(|t| t <= u32::MAX as u64))
        };
        if self.input.is_string() {
            return Ok(1);
        }
        let a = self
            .input
            .as_array()
            .context("expected a string or an array of inputs")?;
        if tokens(a) {
            return Ok(1);
        }
        ensure!(
            !a.is_empty()
                && (a.iter().all(Value::is_string)
                    || a.iter().all(|v| v.as_array().is_some_and(tokens))),
            "invalid embedding inputs"
        );
        Ok(a.len())
    }
}

pub async fn generate(
    client: &reqwest::Client,
    base_url: &str,
    alias: &str,
    req: &Request,
) -> anyhow::Result<Value> {
    let count = req.batch_size()?;
    let mut body = json!({"model":alias,"input":req.input,"encoding_format":"float"});
    if let Some(d) = req.dimensions {
        body["dimensions"] = json!(d);
    }
    let mut response = client
        .post(format!("{base_url}/v1/embeddings"))
        .json(&body)
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= 32 * 1024 * 1024,
            "embedding response exceeds 32 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let mut result: Value = serde_json::from_slice(&bytes)?;
    let rows = result["data"].as_array().context("missing embeddings")?;
    ensure!(
        rows.len() == count,
        "engine returned the wrong embedding count"
    );
    let mut seen = std::collections::BTreeSet::new();
    let mut dimension = req.dimensions;
    for row in rows {
        let index = row["index"].as_u64().context("missing embedding index")?;
        ensure!(
            index < count as u64 && seen.insert(index),
            "invalid embedding index"
        );
        let vector = row["embedding"]
            .as_array()
            .context("expected a float vector")?;
        ensure!(
            !vector.is_empty() && vector.len() <= 65536 && vector.iter().all(Value::is_number),
            "invalid embedding vector"
        );
        ensure!(
            *dimension.get_or_insert(vector.len()) == vector.len(),
            "unexpected vector dimensions"
        );
    }
    result["model"] = json!(req.model);
    Ok(result)
}
