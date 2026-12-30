use crate::daemon::{Daemon, checked};
use crate::workspace::browser::{CoordinateSpace, build_computer_use_tool};
use crate::workspace::{COMPUTER, segment};
use anyhow::{Context, Result, ensure};
use brazier_protocol::computer_types::{ComputerAction, ComputerTarget};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, Mutex};
use std::{fs, io::ErrorKind, path::{Path, PathBuf}};

/// Targets an agent's `computer_use` tool can control, in display order.
pub(crate) const AGENT_TARGETS: [&str; 4] = ["browser", "android", "ios_simulator", "isolated"];

/// Default subcategories enabled for agent Computer Use.
pub(crate) const DEFAULT_AGENT_TARGETS: [&str; 3] = ["browser", "android", "ios_simulator"];

/// Everything a chat can control, in the order it is shown.
pub(crate) const TARGETS: [&str; 5] = ["browser", "desktop", "isolated", "android", "ios_simulator"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatComputerConfig {
    pub enabled: bool,
    /// Some of [`TARGETS`], and never none.
    pub targets: BTreeSet<String>,
    pub without_asking: bool,
    /// Offer the experimental isolated desktop. Off by default, Linux only.
    pub isolated_desktop: bool,
}

impl Default for ChatComputerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            targets: ["browser".into()].into(),
            without_asking: false,
            isolated_desktop: false,
        }
    }
}

impl ChatComputerConfig {
    pub(crate) fn allows(&self, target: &str) -> bool {
        self.enabled && self.targets.contains(target)
    }

    /// Turn one target on or off. Without its last one Computer Use is off, and
    /// that target is kept for when it is turned on again.
    pub(crate) fn with_target(&self, target: &str, on: bool) -> Self {
        let mut config = self.clone();
        if on {
            config.targets.insert(target.to_owned());
        } else if config.targets.len() > 1 {
            config.targets.remove(target);
        } else if config.targets.contains(target) {
            config.enabled = false;
        }
        config
    }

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
                // Before 0.5.9 a chat had one target.
                let targets: Vec<&Value> = match fields.get("targets") {
                    Some(value) => value.as_array().context("Expected targets list")?.iter().collect(),
                    None => fields.get("target").into_iter().collect(),
                };
                let targets = targets
                    .into_iter()
                    .map(|value| value.as_str().context("Expected target string"))
                    .filter(|target| target.as_ref().map_or(true, |target| TARGETS.contains(target)))
                    .map(|target| target.map(str::to_owned))
                    .collect::<Result<BTreeSet<_>>>()?;
                if !targets.is_empty() {
                    config.targets = targets;
                }
                if let Some(value) = fields.get("without_asking") {
                    config.without_asking =
                        value.as_bool().context("Expected without_asking boolean")?;
                }
                if let Some(value) = fields.get("isolated_desktop") {
                    config.isolated_desktop =
                        value.as_bool().context("Expected isolated_desktop boolean")?;
                }
                Ok(config)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("Read Chat Computer Use settings"),
        }
    }

    pub(crate) fn save(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir).context("Create Brazier data directory")?;
        let path = data_dir.join("chat-computer.json");
        let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
        serde_json::to_writer_pretty(
            file.as_file_mut(),
            &json!({
                "enabled": self.enabled,
                "targets": self.targets,
                "without_asking": self.without_asking,
                "isolated_desktop": self.isolated_desktop,
            }),
        )?;
        file.as_file().sync_all()?;
        file.persist(&path).context("Save Chat Computer Use settings")?;
        Ok(())
    }
}

/// Persisted local preferences for the agent's `computer_use` tool:
/// whether Computer Use is enabled in Heavy/Light mode (remembered across
/// tasks instead of reset every time), which subcategories (Browser, Android,
/// iOS Simulator, Isolated Desktop) are enabled, and whether actions run
/// without asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentComputerConfig {
    pub without_asking: bool,
    /// Explicit user override for Heavy mode. `None` defaults ON when the host sandbox is trusted.
    pub heavy_enabled: Option<bool>,
    /// Explicit user override for Light mode. `None` defaults OFF.
    pub light_enabled: Option<bool>,
    /// False until a target is selected here. Unmodified clients follow the host defaults.
    pub targets_explicit: bool,
    /// Enabled subcategories from [`AGENT_TARGETS`]; never empty.
    pub targets: BTreeSet<String>,
}

impl Default for AgentComputerConfig {
    fn default() -> Self {
        Self {
            without_asking: false,
            heavy_enabled: None,
            light_enabled: None,
            targets_explicit: false,
            targets: DEFAULT_AGENT_TARGETS.into_iter().map(str::to_owned).collect(),
        }
    }
}

impl AgentComputerConfig {
    pub(crate) fn enabled_for(&self, heavy: bool, sandbox_trusted: bool) -> bool {
        if heavy {
            self.heavy_enabled.unwrap_or(sandbox_trusted)
        } else {
            self.light_enabled.unwrap_or(false)
        }
    }

    pub(crate) fn explicit_enabled(&self, heavy: bool) -> Option<bool> {
        if heavy {
            self.heavy_enabled
        } else {
            self.light_enabled
        }
    }

    pub(crate) fn with_enabled(&self, heavy: bool, on: bool) -> Self {
        let mut next = self.clone();
        if heavy {
            next.heavy_enabled = Some(on);
        } else {
            next.light_enabled = Some(on);
        }
        next
    }

    /// Turn one subcategory on or off. Turning off the last enabled target
    /// turns Computer Use off for `heavy` mode while keeping that target for
    /// when Computer Use is turned back on.
    pub(crate) fn with_target(&self, heavy: bool, target: &str, on: bool) -> (Self, bool) {
        let mut next = self.clone();
        if !AGENT_TARGETS.contains(&target) {
            return (next, true);
        }
        next.targets_explicit = true;
        if on {
            next.targets.insert(target.to_owned());
            (next, true)
        } else if next.targets.len() > 1 {
            next.targets.remove(target);
            (next, true)
        } else if next.targets.contains(target) {
            next = next.with_enabled(heavy, false);
            (next, false)
        } else {
            (next, true)
        }
    }

    pub(crate) fn ordered_targets(&self) -> Vec<String> {
        let ordered: Vec<String> = AGENT_TARGETS
            .iter()
            .filter(|target| self.targets.contains(**target))
            .map(|target| (*target).to_owned())
            .collect();
        if ordered.is_empty() {
            DEFAULT_AGENT_TARGETS.into_iter().map(str::to_owned).collect()
        } else {
            ordered
        }
    }

    pub(crate) fn load(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("agent-computer.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let value: Value =
                    serde_json::from_slice(&bytes).context("Invalid Agent Computer Use settings")?;
                let fields = value
                    .as_object()
                    .context("Expected Agent Computer Use settings object")?;
                let mut config = Self::default();
                if let Some(value) = fields.get("without_asking").and_then(Value::as_bool) {
                    config.without_asking = value;
                }
                if let Some(value) = fields.get("heavy_enabled").and_then(Value::as_bool) {
                    config.heavy_enabled = Some(value);
                }
                if let Some(value) = fields.get("light_enabled").and_then(Value::as_bool) {
                    config.light_enabled = Some(value);
                }
                if let Some(items) = fields.get("targets").and_then(Value::as_array) {
                    let targets: BTreeSet<String> = items
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|target| AGENT_TARGETS.contains(target))
                        .map(str::to_owned)
                        .collect();
                    if !targets.is_empty() {
                        config.targets_explicit = fields.get("targets_explicit").and_then(Value::as_bool)
                            .unwrap_or(targets != config.targets);
                        config.targets = targets;
                    }
                }
                Ok(config)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("Read Agent Computer Use settings"),
        }
    }

    pub(crate) fn save(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir).context("Create Brazier data directory")?;
        let path = data_dir.join("agent-computer.json");
        let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
        serde_json::to_writer_pretty(
            file.as_file_mut(),
            &json!({
                "without_asking": self.without_asking,
                "heavy_enabled": self.heavy_enabled,
                "light_enabled": self.light_enabled,
                "targets_explicit": self.targets_explicit,
                "targets": self.ordered_targets(),
            }),
        )?;
        file.as_file().sync_all()?;
        file.persist(&path).context("Save Agent Computer Use settings")?;
        Ok(())
    }
}

fn computer_target(target: &str) -> ComputerTarget {
    match target {
        "browser" => ComputerTarget::Browser,
        "isolated" => ComputerTarget::Isolated,
        "android" => ComputerTarget::Android,
        "ios_simulator" => ComputerTarget::IosSimulator,
        _ => ComputerTarget::Desktop,
    }
}

/// The Computer page's tool, plus a way for a chat to look at the screen first.
pub(crate) fn tool_for_target(target: &str) -> Value {
    let mut tool = build_computer_use_tool(
        computer_target(target),
        CoordinateSpace::Norm1000,
        None,
    );
    let function = &mut tool["function"];
    let place = match target {
        "isolated" => "isolated desktop",
        "android" => "Android device or emulator",
        "ios_simulator" => "Xcode iOS Simulator",
        _ => target,
    };
    let start = match target {
        // Nothing is open on it at first.
        "isolated" => "This desktop is yours alone and starts empty. Open apps with \"launch_app\".",
        "android" => "Start with \"screenshot\" to see the Android screen, or launch an app with \"launch_app\".",
        "ios_simulator" => "Start with \"screenshot\" to see the iOS Simulator screen, or launch an app with \"launch_app\".",
        _ => "Start with \"screenshot\".",
    };
    function["description"] = json!(format!(
        "Run one action on the {place} and see the new screen. {start} Coordinates are [x, y] from 0 to 1000, starting at the top left. Do not retry an action the user declined."
    ));
    if let Some(actions) = function["parameters"]["properties"]["action"]["enum"].as_array_mut() {
        actions.insert(0, json!("screenshot"));
    }
    tool
}

/// One tool for every target the person turned on. With more than one, each
/// call says which it is for.
pub(crate) fn tool_for_targets(targets: &[&str]) -> Value {
    let mut tools = targets.iter().map(|target| tool_for_target(target));
    let mut tool = tools.next().unwrap_or_default();
    if targets.len() < 2 {
        return tool;
    }
    let mut actions = Vec::new();
    let mut properties = tool["function"]["parameters"]["properties"].take();
    let first = properties["action"]["enum"].take();
    for (action, more) in std::iter::once((first, Value::Null)).chain(tools.map(|mut tool| {
        let mut more = tool["function"]["parameters"]["properties"].take();
        (more["action"]["enum"].take(), more)
    })) {
        for action in action.as_array().into_iter().flatten() {
            if !actions.contains(action) {
                actions.push(action.clone());
            }
        }
        if let (Some(properties), Value::Object(more)) = (properties.as_object_mut(), more) {
            for (name, property) in more {
                properties.entry(name).or_insert(property);
            }
        }
    }
    properties["action"]["enum"] = json!(actions);
    let mut limits = String::new();
    if targets.contains(&"browser") {
        limits.push_str(" \"web_search\" works only in \"browser\".");
    }
    if targets.iter().any(|t| matches!(*t, "isolated" | "android" | "ios_simulator")) {
        limits.push_str(" \"launch_app\" works on \"isolated\", \"android\", and \"ios_simulator\".");
    }
    properties["target"] = json!({
        "type": "string",
        "enum": targets,
        "description": format!("Where to run the action.{limits}")
    });
    let places = targets
        .iter()
        .map(|target| match *target {
            "browser" => "\"browser\" is a web browser of your own: use it for anything on the web.",
            "isolated" => "\"isolated\" is a desktop of your own that starts empty: open apps there with \"launch_app\".",
            "android" => "\"android\" is a connected Android device or emulator: tap, swipe, type, press Home/Back/Recents, or open apps with \"launch_app\".",
            "ios_simulator" => "\"ios_simulator\" is a booted macOS Xcode iOS Simulator: tap, swipe, type, or open apps with \"launch_app\".",
            _ => "\"desktop\" is the user's own screen: use it when the task is about their open apps or windows.",
        })
        .collect::<Vec<_>>()
        .join(" ");
    let function = &mut tool["function"];
    function["description"] = json!(format!(
        "Run one action on one target and see its new screen. {places} Each target has its own screen, so take a \"screenshot\" of it before your first action there. Coordinates are [x, y] from 0 to 1000, starting at the top left. Do not retry an action the user declined."
    ));
    function["parameters"]["properties"] = properties;
    function["parameters"]["required"] = json!(["target", "action"]);
    tool
}

fn call_arguments(call: &Value) -> Result<Value> {
    let arguments = call
        .get("function")
        .and_then(|function| function.get("arguments"))
        .or_else(|| call.get("arguments"));
    match arguments {
        Some(Value::String(raw)) => serde_json::from_str(raw).context("Invalid tool arguments JSON"),
        Some(Value::Object(_)) => Ok(arguments.cloned().unwrap_or(Value::Null)),
        _ => anyhow::bail!("Missing arguments"),
    }
}

/// Which of the targets that are on a call is for. `known` is where it was
/// already about to run.
pub(crate) fn call_target(
    call: &Value,
    targets: &[&'static str],
    known: Option<&str>,
) -> Result<&'static str> {
    let arguments = call_arguments(call)?;
    let named = known.or_else(|| arguments["target"].as_str());
    match (named, targets) {
        (None, [target]) => Ok(target),
        (None, _) => anyhow::bail!("Missing target. Use one of: {}", targets.join(", ")),
        (Some(named), _) => targets
            .iter()
            .find(|target| **target == named)
            .copied()
            .with_context(|| format!("The target \"{named}\" is not turned on. Use one of: {}", targets.join(", "))),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ChatComputerProposal {
    pub action: Value,
    pub target: &'static str,
    pub location: Value,
    pub restore_browser: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatComputerDecision {
    Deny,
    Once,
    Session,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ChatComputerGrants(Arc<Mutex<HashSet<(&'static str, String)>>>);

impl ChatComputerGrants {
    pub fn allows(&self, target: &'static str, chat: &str) -> bool {
        self.0.lock().is_ok_and(|grants| grants.contains(&(target, chat.into())))
    }

    pub fn allow(&self, target: &'static str, chat: &str) {
        if let Ok(mut grants) = self.0.lock() {
            grants.insert((target, chat.into()));
        }
    }

    pub fn forget(&self, chat: &str) {
        if let Ok(mut grants) = self.0.lock() {
            grants.retain(|(_, id)| id != chat);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct InterruptedApproval {
    pub target: String,
    pub session: String,
    pub assistant: String,
    pub call: String,
}

pub(crate) struct ApprovalJournal(PathBuf);

impl ApprovalJournal {
    pub fn new(dir: &Path, scope: &str, chat: &str) -> Result<Self> {
        Ok(Self(dir.join("chat-computer-approvals").join(segment(scope)?)
            .join(format!("{}.json", segment(chat)?))))
    }

    pub fn load(&self) -> Result<Option<InterruptedApproval>> {
        match fs::read(&self.0) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn save(&self, approval: &InterruptedApproval) -> Result<()> {
        let dir = self.0.parent().context("Missing approval journal directory")?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file_mut(), approval)?;
        file.as_file().sync_all()?;
        file.persist(&self.0)?;
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        match fs::remove_file(&self.0) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

pub(crate) fn parse_action(call: &Value, target: &str) -> Result<ComputerAction> {
    let name = call["function"]["name"]
        .as_str()
        .or_else(|| call["name"].as_str())
        .context("Unknown client tool")?;
    ensure!(name == "computer_use", "Unknown client tool");
    let args = call_arguments(call)?;
    let kind = args["action"].as_str().context("Missing action")?;
    let tool = tool_for_target(target);
    ensure!(
        tool["function"]["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .is_some_and(|actions| actions.iter().any(|action| action == kind)),
        "`{kind}` is not an action of this tool on the {target}"
    );
    let point = |key: &str| -> Result<[f64; 2]> {
        let [x, y] = args[key]
            .as_array()
            .map(Vec::as_slice)
            .with_context(|| format!("Missing {key}"))?
        else {
            anyhow::bail!("Expected an [x, y] pair")
        };
        let valid = |v: &Value| {
            v.as_f64()
                .filter(|n| (0. ..=1000.).contains(n))
                .context("Coordinates must be within 0 to 1000")
        };
        Ok([valid(x)?, valid(y)?])
    };
    let mut action = args.clone();
    let canonical = match kind {
        "key" => "keypress",
        "pause_and_memorize_fact" => "memorize",
        "ask_user_question" => "ask_user",
        other => other,
    };
    action["type"] = json!(canonical);
    match kind {
        "scroll" if args["coordinate"].is_null() => {
            action["x"] = json!(500);
            action["y"] = json!(500);
        }
        "left_click" | "right_click" | "double_click" | "triple_click" | "mouse_move" | "scroll" => {
            let [x, y] = point("coordinate")?;
            action["x"] = json!(x);
            action["y"] = json!(y);
        }
        "left_click_drag" => {
            let [x, y] = point("start_coordinate")?;
            let [end_x, end_y] = point("coordinate")?;
            action["start_x"] = json!(x);
            action["start_y"] = json!(y);
            action["end_x"] = json!(end_x);
            action["end_y"] = json!(end_y);
        }
        "key" => {
            let keys = match &args["keys"] {
                Value::Array(items) => {
                    let mut keys = Vec::new();
                    for item in items {
                        let key = item.as_str().context("Key names must be strings")?;
                        if key.chars().count() > 1 && key.contains('+') {
                            keys.extend(
                                key.split('+')
                                    .map(str::trim)
                                    .filter(|part| !part.is_empty())
                                    .map(str::to_owned),
                            );
                        } else if !key.trim().is_empty() {
                            keys.push(key.trim().to_owned());
                        }
                    }
                    keys
                }
                Value::String(key) => key
                    .split('+')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect(),
                _ => anyhow::bail!("key requires a \"keys\" array of key names"),
            };
            ensure!(!keys.is_empty(), "key requires at least one key");
            action["keys"] = json!(keys);
        }
        "pause_and_memorize_fact" => {
            let fact = args["fact"]
                .as_str()
                .or_else(|| args["text"].as_str())
                .context("pause_and_memorize_fact requires a string \"fact\"")?;
            action["fact"] = json!(fact);
        }
        "ask_user_question" => {
            let question = args["question"]
                .as_str()
                .or_else(|| args["text"].as_str())
                .context("ask_user_question requires a string \"question\"")?;
            action["question"] = json!(question);
        }
        "terminate"
            if !action["response"].is_null() && !action["response"].is_string() =>
        {
            anyhow::bail!("terminate expects \"response\" to be a string when provided");
        }
        _ => {}
    }
    if kind == "scroll" {
        if action["delta_x"].is_null() && action["delta_y"].is_null() {
            action["delta_y"] = json!(400);
        }
        for key in ["delta_x", "delta_y"] {
            if action[key].is_null() {
                action[key] = json!(0);
            }
        }
    }
    let action: ComputerAction =
        serde_json::from_value(action).context("Invalid computer action")?;
    ensure!(
        action.allowed_on(computer_target(target)),
        "Wrong computer target"
    );
    Ok(action)
}

pub(crate) async fn post(api: &Daemon, path: &str, body: Value) -> Result<Value> {
    Ok(checked(api.request(Method::POST, path).json(&body)).await?.json().await?)
}

pub(crate) async fn create_session(api: &Daemon, model: &str, target: &str) -> Result<String> {
    let request = if target == "isolated" {
        api.local_request(COMPUTER)?
    } else {
        api.request(Method::POST, COMPUTER)
    };
    let body = json!({"title":"Chat","model_id":model,"target":target,"permission_mode":"ask"});
    let session: Value = checked(request.json(&body)).await?.json().await?;
    let id = segment(session["id"].as_str().context("Missing computer session ID")?)?;
    ensure!(session["target"] == target && session["permission_mode"] == "ask", "Unexpected Computer Use session");
    Ok(id.to_owned())
}

pub(crate) async fn review(api: &Daemon, pending: &Value, approve: bool) -> Result<Value> {
    let id = segment(pending["approval_id"].as_str().context("Missing approval ID")?)?;
    let location = &pending["execution_location"];
    let verified = location["kind"].as_str().is_some_and(|kind| !kind.trim().is_empty());
    ensure!(
        !approve || verified,
        "This legacy approval has no verified execution location and cannot be approved."
    );
    let mut body = json!({"approve":approve});
    if verified {
        body["expected_execution_location"] = location.clone();
    }
    let mut resolved = post(api, &format!("/api/v1/computer/approvals/{id}"), body).await?;
    Ok(resolved["result"].take())
}

pub(crate) fn can_use_desktop_target(is_local_http: bool, is_windows: bool) -> bool {
    is_local_http && !is_windows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_grant_is_scoped_to_chat_and_target() {
        let grants = ChatComputerGrants::default();
        grants.allow("browser", "one");
        assert!(grants.clone().allows("browser", "one"));
        assert!(!grants.allows("desktop", "one"));
        assert!(!grants.allows("browser", "two"));
        grants.forget("one");
        assert!(!grants.allows("browser", "one"));
    }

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
            targets: ["browser".into(), "desktop".into()].into(),
            without_asking: false,
            isolated_desktop: true,
        };
        config.save(dir.path())?;
        assert_eq!(ChatComputerConfig::load(dir.path())?, config);
        fs::write(dir.path().join("chat-computer.json"), r#"{"enabled":true}"#)?;
        let legacy = ChatComputerConfig::load(dir.path())?;
        assert!(legacy.enabled);
        assert!(!legacy.without_asking);
        assert!(!legacy.isolated_desktop);
        assert_eq!(legacy.targets, ["browser".into()].into());
        fs::write(
            dir.path().join("chat-computer.json"),
            r#"{"enabled":true,"target":"desktop"}"#,
        )?;
        let legacy = ChatComputerConfig::load(dir.path())?;
        assert!(legacy.allows("desktop") && !legacy.allows("browser"));
        fs::write(dir.path().join("chat-computer.json"), "{")?;
        assert!(ChatComputerConfig::load(dir.path()).is_err());
        Ok(())
    }

    #[test]
    fn tool_schema_requests_an_action_without_approval_override() {
        let tool = tool_for_target("browser");
        assert_eq!(tool["type"], "function");
        let function = &tool["function"];
        assert_eq!(function["name"], "computer_use");
        let parameters = &function["parameters"];
        assert_eq!(parameters["type"], "object");
        assert_eq!(parameters["required"], json!(["action"]));
        assert!(parameters["properties"]["target"].is_null());
        assert_eq!(parameters["additionalProperties"], false);
        assert!(parameters["properties"]["without_asking"].is_null());
    }

    #[test]
    fn targets_turn_on_together_and_the_last_one_turns_computer_use_off() {
        let config = ChatComputerConfig { enabled: true, ..Default::default() };
        let both = config.with_target("desktop", true);
        assert!(both.allows("browser") && both.allows("desktop"));
        let desktop = both.with_target("browser", false);
        assert!(desktop.allows("desktop") && !desktop.allows("browser"));
        let off = desktop.with_target("desktop", false);
        assert!(!off.enabled);
        assert_eq!(off.targets, desktop.targets);
    }

    #[test]
    fn several_targets_share_one_tool_whose_calls_name_theirs() -> Result<()> {
        assert_eq!(tool_for_targets(&["desktop"]), tool_for_target("desktop"));
        let tool = tool_for_targets(&TARGETS);
        let parameters = &tool["function"]["parameters"];
        assert_eq!(parameters["required"], json!(["target", "action"]));
        assert_eq!(parameters["properties"]["target"]["enum"], json!(TARGETS));
        assert!(parameters["properties"]["command"].is_object());
        let actions = parameters["properties"]["action"]["enum"].as_array().unwrap();
        for name in ["screenshot", "left_click", "visit_url", "launch_app"] {
            assert_eq!(actions.iter().filter(|action| *action == name).count(), 1, "{name}");
        }

        let call = |args: Value| json!({"function":{"name":"computer_use","arguments":args.to_string()}});
        let click = call(json!({"target":"desktop","action":"left_click","coordinate":[10,20]}));
        let both = ["browser", "desktop"];
        assert_eq!(call_target(&click, &both, None)?, "desktop");
        assert_eq!(parse_action(&click, "desktop")?, ComputerAction::LeftClick { x: 10., y: 20. });
        // Never run an action somewhere other than where the model meant it.
        assert!(call_target(&click, &["browser"], None).is_err());
        let unnamed = call(json!({"action":"screenshot"}));
        assert!(call_target(&unnamed, &both, None).is_err());
        assert_eq!(call_target(&unnamed, &["browser"], None)?, "browser");
        assert_eq!(call_target(&unnamed, &both, Some("desktop"))?, "desktop");
        Ok(())
    }

    #[test]
    fn accepts_only_supported_actions_for_the_user_selected_target() {
        let call = |args: Value| json!({"function":{"name":"computer_use","arguments":args.to_string()}});
        assert_eq!(parse_action(&call(json!({"action":"left_click","coordinate":[10,20]})), "browser").unwrap(), ComputerAction::LeftClick { x: 10., y: 20. });
        let url = call(json!({"action":"visit_url","url":"https://example.com"}));
        assert!(parse_action(&url, "browser").is_ok());
        assert!(parse_action(&url, "desktop").is_err());
        assert!(parse_action(&call(json!({"action":"left_click","coordinate":[-1,20]})), "browser").is_err());
        assert_eq!(
            parse_action(&call(json!({"action":"key","keys":["Ctrl+L"]})), "browser").unwrap(),
            ComputerAction::Keypress {
                keys: vec!["Ctrl".into(), "L".into()]
            }
        );
        assert_eq!(
            parse_action(&call(json!({"action":"pause_and_memorize_fact","fact":"note"})), "desktop").unwrap(),
            ComputerAction::Memorize { fact: "note".into() }
        );
        assert_eq!(
            parse_action(&call(json!({"action":"ask_user_question","question":"Which?"})), "browser").unwrap(),
            ComputerAction::AskUser { question: "Which?".into() }
        );
        assert_eq!(
            parse_action(&call(json!({"action":"terminate","response":"done"})), "desktop").unwrap(),
            ComputerAction::Terminate { response: Some("done".into()) }
        );
        assert!(parse_action(&call(json!({"action":"key","keys":[]})), "browser").is_err());
        assert!(parse_action(&call(json!({"action":"ask_user_question"})), "browser").is_err());
        let launch = call(json!({"action":"launch_app","command":"kcalc"}));
        assert_eq!(
            parse_action(&launch, "isolated").unwrap(),
            ComputerAction::LaunchApp { command: "kcalc".into() }
        );
        assert!(parse_action(&launch, "desktop").is_err());
        assert!(parse_action(&launch, "browser").is_err());
        assert!(parse_action(&url, "isolated").is_err());
        let tool = tool_for_target("desktop");
        let names = tool["function"]["parameters"]["properties"]["action"]["enum"]
            .as_array().unwrap();
        for expected in ["terminate","ask_user_question","pause_and_memorize_fact","screenshot"] {
            assert!(names.iter().any(|name| name == expected), "{expected}");
        }
        assert!(!names.iter().any(|name| name == "visit_url"));
    }

    #[test]
    fn accepts_already_decoded_tool_arguments() {
        let call = json!({
            "function": {
                "name": "computer_use",
                "arguments": {"action": "left_click", "coordinate": [10, 20]}
            }
        });
        assert_eq!(
            parse_action(&call, "browser").unwrap(),
            ComputerAction::LeftClick { x: 10., y: 20. }
        );
        let named = json!({
            "name": "computer_use",
            "arguments": "{\"action\":\"wait\",\"milliseconds\":50}"
        });
        assert_eq!(
            parse_action(&named, "desktop").unwrap(),
            ComputerAction::Wait { milliseconds: 50 }
        );
        let wrong = json!({"function":{"name":"other","arguments":"{}"}});
        assert!(parse_action(&wrong, "browser").is_err());
    }

    #[test]
    fn agent_computer_config_remembers_modes_and_subcategories() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let default = AgentComputerConfig::load(dir.path())?;
        assert!(default.enabled_for(true, true));
        assert!(!default.enabled_for(true, false));
        assert!(!default.enabled_for(false, true));
        assert_eq!(
            default.ordered_targets(),
            vec!["browser", "android", "ios_simulator"]
        );

        let updated = default
            .with_enabled(true, false)
            .with_enabled(false, true);
        let (mut updated, still_on) = updated.with_target(true, "browser", false);
        assert!(still_on);
        updated.without_asking = true;
        updated.save(dir.path())?;

        let loaded = AgentComputerConfig::load(dir.path())?;
        assert_eq!(loaded, updated);
        assert!(!loaded.enabled_for(true, true));
        assert!(loaded.enabled_for(false, false));
        assert_eq!(loaded.ordered_targets(), vec!["android", "ios_simulator"]);

        // Legacy file with only `without_asking` still loads cleanly.
        fs::write(
            dir.path().join("agent-computer.json"),
            r#"{"without_asking":true}"#,
        )?;
        let legacy = AgentComputerConfig::load(dir.path())?;
        assert!(legacy.without_asking);
        assert_eq!(legacy.heavy_enabled, None);
        assert_eq!(legacy.light_enabled, None);
        assert_eq!(
            legacy.ordered_targets(),
            vec!["browser", "android", "ios_simulator"]
        );
        Ok(())
    }
}
