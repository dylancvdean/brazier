//! Typed, declarative options for a process engine.
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub type Values = BTreeMap<String, Value>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub engine: Schema,
    #[serde(default)]
    pub model: Schema,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Property>,
}
impl Default for Schema {
    fn default() -> Self {
        Self {
            kind: "object".into(),
            properties: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Property {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default, rename = "enum")]
    pub choices: Vec<Value>,
    #[serde(default)]
    pub minimum: Option<f64>,
    #[serde(default)]
    pub maximum: Option<f64>,
    #[serde(default)]
    pub items: Option<Item>,
    #[serde(default)]
    pub arg: Vec<String>,
    #[serde(default)]
    pub env: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    #[serde(rename = "type")]
    pub kind: String,
}

impl Property {
    fn validate_value(&self, value: &Value) -> anyhow::Result<()> {
        let valid = match self.kind.as_str() {
            "boolean" => value.is_boolean(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            "string" => value.as_str().is_some_and(|s| !s.contains('\0')),
            "array" => value.as_array().is_some_and(|v| {
                v.iter()
                    .all(|x| x.as_str().is_some_and(|s| !s.contains('\0')))
            }),
            _ => false,
        };
        ensure!(valid, "expected {}", self.kind);
        if let Some(n) = value.as_f64() {
            ensure!(
                self.minimum.is_none_or(|min| n >= min) && self.maximum.is_none_or(|max| n <= max),
                "value outside allowed range"
            );
        }
        ensure!(
            self.choices.is_empty() || self.choices.contains(value),
            "value is outside the declared enum"
        );
        Ok(())
    }
}

impl Schema {
    fn validate(&self) -> anyhow::Result<()> {
        ensure!(self.kind == "object", "settings schema must be an object");
        for (name, prop) in &self.properties {
            ensure!(
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid setting name"
            );
            ensure!(
                matches!(
                    prop.kind.as_str(),
                    "boolean" | "integer" | "number" | "string" | "array"
                ),
                "unsupported setting type"
            );
            ensure!(
                prop.kind != "array" || prop.items.as_ref().is_some_and(|i| i.kind == "string"),
                "array settings must contain strings"
            );
            ensure!(
                prop.minimum
                    .zip(prop.maximum)
                    .is_none_or(|(min, max)| min <= max),
                "invalid setting range"
            );
            if let Some(key) = &prop.env {
                ensure!(
                    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "invalid setting environment key"
                );
            }
            for value in prop.choices.iter().chain(prop.default.iter()) {
                prop.validate_value(value)
                    .with_context(|| format!("invalid definition for {name}"))?;
            }
            for arg in &prop.arg {
                super::render(arg, |key| (key == "value").then(String::new))?;
                ensure!(
                    prop.kind != "array" || arg == "{value}" || !arg.contains("{value}"),
                    "list expansions require their own argument"
                );
            }
        }
        Ok(())
    }

    pub fn values(&self, saved: &Values) -> anyhow::Result<Values> {
        let mut result = Values::new();
        for (name, prop) in &self.properties {
            if let Some(value) = saved.get(name).or(prop.default.as_ref()) {
                prop.validate_value(value)
                    .with_context(|| format!("invalid value for {name}"))?;
                result.insert(name.clone(), value.clone());
            }
        }
        ensure!(
            saved.keys().all(|k| self.properties.contains_key(k)),
            "unknown engine setting"
        );
        Ok(result)
    }
}

impl Settings {
    pub fn validate(&self) -> anyhow::Result<()> {
        self.engine.validate()?;
        self.model.validate()?;
        ensure!(
            !self
                .engine
                .properties
                .keys()
                .any(|k| self.model.properties.contains_key(k)),
            "engine and model setting names overlap"
        );
        Ok(())
    }
    pub fn property(&self, key: &str) -> Option<&Property> {
        self.engine
            .properties
            .get(key)
            .or_else(|| self.model.properties.get(key))
    }
}

fn path(data_dir: &Path, id: &str) -> PathBuf {
    data_dir
        .join("engines/extension-settings")
        .join(format!("{id}.json"))
}
pub fn load(data_dir: &Path, id: &str) -> anyhow::Result<Values> {
    super::validate_id(id)?;
    match std::fs::read(path(data_dir, id)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Values::new()),
        Err(e) => Err(e.into()),
    }
}
pub async fn save(data_dir: &Path, id: &str, values: &Values) -> anyhow::Result<()> {
    let _guard = super::WRITER.lock().await;
    let package = super::installed(data_dir, id)?;
    package.request.manifest.settings.engine.values(values)?;
    crate::persistence::write_json(&path(data_dir, id), values, "engine settings").await
}
pub(super) async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    match tokio::fs::remove_file(path(data_dir, id)).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
pub fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Bool(_) | Value::Number(_) => Some(value.to_string()),
        _ => None,
    }
}
