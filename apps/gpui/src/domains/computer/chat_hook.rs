use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct ChatComputerConfig {
    pub enabled: bool,
    pub target: String,
    pub without_asking: bool,
}

impl Default for ChatComputerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target: "browser".into(),
            without_asking: false,
        }
    }
}

#[allow(dead_code)]
impl ChatComputerConfig {
    pub(crate) fn load(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("chat-computer.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let value: Value =
                    serde_json::from_slice(&bytes).context("Invalid Chat Computer Use settings")?;
                let fields = value
                    .as_object()
                    .context("Expected Chat Computer Use settings object")?;
                let mut config = Self::default();
                if let Some(value) = fields.get("enabled") {
                    config.enabled = value.as_bool().context("Expected enabled boolean")?;
                }
                if let Some(value) = fields.get("target") {
                    config.target = value.as_str().context("Expected target string")?.to_owned();
                }
                if let Some(value) = fields.get("without_asking") {
                    config.without_asking =
                        value.as_bool().context("Expected without_asking boolean")?;
                }
                Ok(config)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("Read Chat Computer Use settings"),
        }
    }

    pub(crate) fn save(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir).context("Create Brazier data directory")?;
        fs::write(
            data_dir.join("chat-computer.json"),
            serde_json::to_vec_pretty(&json!({
                "enabled": self.enabled,
                "target": self.target,
                "without_asking": self.without_asking,
            }))?,
        )
        .context("Save Chat Computer Use settings")
    }
}

#[allow(dead_code)]
pub(crate) fn chat_computer_tool_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "computer_use",
            "description": "Request a supervised browser or desktop task. Actions require user approval.",
            "parameters": {
                "type": "object",
                "properties": {
                    "task": {"type":"string","description":"Describe the task for the computer session."},
                    "target": {"type":"string","enum":["browser","desktop"],"default":"browser"}
                },
                "required": ["task"],
                "additionalProperties": false
            }
        }
    })
}

pub(crate) fn can_use_desktop_target(is_local_http: bool, is_windows: bool) -> bool {
    is_local_http && !is_windows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_target_requires_a_supported_local_host() {
        assert!(can_use_desktop_target(true, false));
        for (local, windows) in [(false, false), (true, true), (false, true)] {
            assert!(!can_use_desktop_target(local, windows));
        }
    }

    #[test]
    fn settings_round_trip_and_legacy_settings_ask_by_default() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(
            ChatComputerConfig::load(dir.path())?,
            ChatComputerConfig::default()
        );
        let config = ChatComputerConfig {
            enabled: true,
            target: "desktop".into(),
            without_asking: false,
        };
        config.save(dir.path())?;
        assert_eq!(ChatComputerConfig::load(dir.path())?, config);
        fs::write(dir.path().join("chat-computer.json"), r#"{"enabled":true}"#)?;
        let legacy = ChatComputerConfig::load(dir.path())?;
        assert!(legacy.enabled);
        assert!(!legacy.without_asking);
        assert_eq!(legacy.target, "browser");
        fs::write(dir.path().join("chat-computer.json"), "{")?;
        assert!(ChatComputerConfig::load(dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn tool_schema_requests_a_task_without_approval_override() {
        let tool = chat_computer_tool_definition();
        assert_eq!(tool["type"], "function");
        let function = &tool["function"];
        assert_eq!(function["name"], "computer_use");
        let parameters = &function["parameters"];
        assert_eq!(parameters["type"], "object");
        assert_eq!(parameters["required"], json!(["task"]));
        assert_eq!(
            parameters["properties"]["target"]["enum"],
            json!(["browser", "desktop"])
        );
        assert_eq!(parameters["additionalProperties"], false);
        assert!(parameters["properties"]["without_asking"].is_null());
    }
}
