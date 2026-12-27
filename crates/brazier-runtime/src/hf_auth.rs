//! Hugging Face access token storage with environment override.

use std::path::{Path, PathBuf};

use anyhow::Context;

pub fn token_file(data_dir: &Path) -> PathBuf {
    data_dir.join("huggingface").join("token")
}

// The status shown to clients must follow the same precedence as downloads.
// An empty environment variable must not hide a saved token or disable setup.
fn resolve_token(
    data_dir: &Path,
    environment: impl IntoIterator<Item = String>,
) -> Option<(&'static str, String)> {
    for value in environment {
        if !value.trim().is_empty() {
            return Some(("environment", value.trim().to_owned()));
        }
    }
    std::fs::read_to_string(token_file(data_dir))
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
        .map(|token| ("stored", token))
}

fn resolved(data_dir: &Path) -> Option<(&'static str, String)> {
    resolve_token(
        data_dir,
        ["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok()),
    )
}

pub fn token_source(data_dir: &Path) -> &'static str {
    resolved(data_dir).map_or("none", |(source, _)| source)
}

/// Resolved token for Hub API calls, if any.
pub fn load_token(data_dir: &Path) -> Option<String> {
    resolved(data_dir).map(|(_, token)| token)
}

pub fn token_configured(data_dir: &Path) -> bool {
    load_token(data_dir).is_some()
}

pub async fn save_token(data_dir: &Path, token: &str) -> anyhow::Result<()> {
    let token = token.trim();
    anyhow::ensure!(!token.is_empty(), "token must not be empty");
    let path = token_file(data_dir);
    crate::persistence::write(&path, format!("{token}\n").as_bytes(), "Hugging Face token").await
}

pub async fn clear_token(data_dir: &Path) -> anyhow::Result<()> {
    let path = token_file(data_dir);
    if path.is_file() {
        tokio::fs::remove_file(path)
            .await
            .context("remove hugging face token")?;
    }
    Ok(())
}

pub fn apply_auth(builder: reqwest::RequestBuilder, data_dir: &Path) -> reqwest::RequestBuilder {
    if let Some(token) = load_token(data_dir) {
        builder.header("authorization", format!("Bearer {token}"))
    } else {
        builder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn blank_environment_values_leave_token_setup_available() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        assert!(resolve_token(path, ["  ".into(), "".into()]).is_none());
        save_token(path, "example").await.unwrap();
        assert_eq!(
            resolve_token(path, ["  ".into()]),
            Some(("stored", "example".into()))
        );
        assert_eq!(
            resolve_token(path, ["".into(), " other ".into()]),
            Some(("environment", "other".into()))
        );
        clear_token(path).await.unwrap();
        assert!(resolve_token(path, []).is_none());
    }
}
