//! The agent's `computer_use` tool: one browser action per call, run by the
//! Computer Use broker of the daemon the agent runs on.
//!
//! The policy asks before every call unless the session was granted the tool
//! or the host's "allow without asking" setting is on, so the Computer Use
//! session behind it does not ask a second time.

use anyhow::{Context, Result, bail};
#[cfg(feature = "execution")]
use brazier_protocol::agent_types::ToolImage;
use brazier_protocol::computer_types::ComputerAction;
#[cfg(feature = "execution")]
use brazier_protocol::computer_types::{
    ComputerActionStatus, ComputerPermissionMode, ComputerTarget,
};
use serde_json::Value;

#[cfg(feature = "execution")]
use crate::computer_exec::{ComputerBroker, ComputerExecRequest};

pub const TOOL_NAME: &str = "computer_use";

/// How a result says its screenshot came with it.
pub const SCREENSHOT_ATTACHED: &str = "The screenshot is attached.";

/// The session grant "Allow for this session" stores.
pub const SCOPE_KEY: &str = "computer-use";

/// Supported targets for the agent `computer_use` tool, in display order.
pub const TARGETS: &[&str] = &["browser", "android", "ios_simulator", "isolated"];

/// Default subcategories enabled for agent Computer Use when not overridden.
pub const DEFAULT_TARGETS: &[&str] = &["browser", "android", "ios_simulator"];

/// Platform support, independent of the SDKs and devices currently installed.
/// A phone or a remote desktop must use the *daemon's* operating system here.
pub fn supported_targets() -> Vec<&'static str> {
    TARGETS
        .iter()
        .copied()
        .filter(|name| match *name {
            "browser" => cfg!(unix),
            "android" => true,
            "ios_simulator" => cfg!(target_os = "macos"),
            "isolated" => cfg!(target_os = "linux"),
            _ => false,
        })
        .collect()
}

/// Preserve saved preferences across hosts. An unsupported-only selection
/// disables the tool on this host instead of granting a different screen.
pub fn effective_targets(metadata: Option<&Value>) -> Vec<String> {
    let supported = supported_targets();
    allowed_targets_from_metadata(metadata)
        .into_iter()
        .filter(|target| supported.contains(&target.as_str()))
        .collect()
}

/// Key under `AgentSessionRecord.runtime_metadata` storing enabled subcategories.
pub const METADATA_TARGETS_KEY: &str = "computer_use_targets";

/// Keep only valid target names, deduplicated in canonical [`TARGETS`] order.
pub fn sanitize_targets(raw: &[String]) -> Vec<String> {
    TARGETS
        .iter()
        .filter(|target| raw.iter().any(|entry| entry == *target))
        .map(|target| (*target).to_owned())
        .collect()
}

/// Enabled `computer_use` subcategories for a session, defaulting to
/// [`DEFAULT_TARGETS`] when not explicitly stored.
pub fn allowed_targets_from_metadata(metadata: Option<&Value>) -> Vec<String> {
    if let Some(list) = metadata
        .and_then(|meta| meta.get(METADATA_TARGETS_KEY))
        .and_then(Value::as_array)
    {
        let raw: Vec<String> = list
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let cleaned = sanitize_targets(&raw);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    DEFAULT_TARGETS.iter().map(|t| (*t).to_owned()).collect()
}

/// Store `computer_use` subcategories inside session `runtime_metadata` without
/// touching unrelated metadata (such as worktree or undo records).
pub fn metadata_with_targets(metadata: Option<Value>, targets: &[String]) -> Value {
    let mut obj = match metadata {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let cleaned = sanitize_targets(targets);
    let final_targets = if cleaned.is_empty() {
        DEFAULT_TARGETS.iter().map(|t| (*t).to_owned()).collect()
    } else {
        cleaned
    };
    obj.insert(
        METADATA_TARGETS_KEY.to_owned(),
        serde_json::json!(final_targets),
    );
    Value::Object(obj)
}

const ACTIONS: &[&str] = &[
    "screenshot",
    "left_click",
    "right_click",
    "double_click",
    "triple_click",
    "mouse_move",
    "left_click_drag",
    "type",
    "key",
    "scroll",
    "visit_url",
    "web_search",
    "history_back",
    "launch_app",
    "wait",
    "list_devices",
    "boot_device",
    "shutdown_device",
];

fn actions_for_targets(targets: &[String]) -> Vec<&'static str> {
    let has_browser = targets.iter().any(|t| t == "browser");
    let has_mobile = targets
        .iter()
        .any(|t| matches!(t.as_str(), "android" | "ios_simulator"));
    let has_launch = has_mobile || targets.iter().any(|t| t == "isolated");
    ACTIONS
        .iter()
        .copied()
        .filter(|action| match *action {
            "web_search" => has_browser,
            "visit_url" | "history_back" => has_browser || has_mobile,
            "mouse_move" => has_browser || targets.iter().any(|t| t == "isolated"),
            "launch_app" => has_launch,
            "list_devices" | "boot_device" | "shutdown_device" => has_mobile,
            _ => true,
        })
        .collect()
}

pub fn description() -> &'static str {
    "Look at and control a web browser, Android device/emulator, macOS Xcode iOS Simulator, or isolated desktop on the computer the agent runs on, one action per call. \
     Defaults to \"browser\" when \"target\" is omitted. Use \"list_devices\" to discover Android devices/AVDs and iOS Simulators, \"boot_device\" to boot an AVD or simulator, and \"shutdown_device\" to stop one. \
     Start with \"screenshot\" to see a screen. After every action you are shown a new screenshot. \
     Coordinates are [x, y] from 0 to 1000, with [0, 0] the top-left corner. The user is asked \
     before each action and may decline it; if they do, do not retry it."
}

pub fn description_for_targets(targets: &[String]) -> String {
    let cleaned = sanitize_targets(targets);
    let active: Vec<&str> = if cleaned.is_empty() {
        DEFAULT_TARGETS.to_vec()
    } else {
        cleaned.iter().map(String::as_str).collect()
    };
    let names: Vec<&str> = active
        .iter()
        .map(|t| match *t {
            "browser" => "a web browser (\"browser\")",
            "android" => "an Android device/emulator (\"android\")",
            "ios_simulator" => "a macOS Xcode iOS Simulator (\"ios_simulator\")",
            "isolated" => "an isolated desktop (\"isolated\")",
            _ => *t,
        })
        .collect();
    let default_target = if active.contains(&"browser") {
        "browser"
    } else {
        active[0]
    };
    let mobile_note = if active
        .iter()
        .any(|t| matches!(*t, "android" | "ios_simulator"))
    {
        " Use \"list_devices\" to find devices. Pass target and device_id for mobile actions. For an online Android avd_name use its serial directly. Use an AVD name or simulator UDID for \"boot_device\", then use the returned serial or UDID for screen actions and \"shutdown_device\"."
    } else {
        ""
    };
    format!(
        "Look at and control {} on the computer the agent runs on, one action per call. \
         Defaults to \"{default_target}\" when \"target\" is omitted.{mobile_note} \
         Start with \"screenshot\" to see a screen. After every screen action you are shown a new screenshot. \
         Coordinates are [x, y] from 0 to 1000, with [0, 0] the top-left corner. The user is asked \
         before each action and may decline it; if they do, do not retry it.",
        names.join(", ")
    )
}

pub fn schema() -> Value {
    let all: Vec<String> = TARGETS.iter().map(|t| (*t).to_owned()).collect();
    schema_for_targets(&all)
}

pub fn schema_for_targets(targets: &[String]) -> Value {
    let cleaned = sanitize_targets(targets);
    let active = if cleaned.is_empty() {
        DEFAULT_TARGETS
            .iter()
            .map(|t| (*t).to_owned())
            .collect::<Vec<_>>()
    } else {
        cleaned
    };
    let actions = actions_for_targets(&active);
    let default_target = if active.iter().any(|t| t == "browser") {
        "browser"
    } else {
        active[0].as_str()
    };
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "target": { "type": "string", "enum": active, "description": format!("Where to run the action (default \"{default_target}\").") },
            "device_id": { "type": "string", "description": "Android ADB serial / AVD name (for boot_device) or iOS Simulator UDID when target is \"android\" or \"ios_simulator\"." },
            "action": { "type": "string", "enum": actions, "description": "The single action to perform." },
            "coordinate": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2, "description": "Target [x, y], or the end point of a drag. Optional for \"scroll\", which then scrolls the middle of the page." },
            "start_coordinate": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2, "description": "Start [x, y] of a left_click_drag." },
            "text": { "type": "string", "description": "Text to enter for \"type\"." },
            "keys": { "type": "array", "items": { "type": "string" }, "description": "Key for \"key\", e.g. [\"Enter\"]. Browser and desktop accept chords such as [\"Ctrl\", \"L\"]. Mobile targets take one key at a time, e.g. [\"Home\"]. Android also supports [\"Back\"] and [\"Recents\"]." },
            "delta_x": { "type": "number", "description": "Horizontal scroll amount in pixels for \"scroll\"; positive scrolls right." },
            "delta_y": { "type": "number", "description": "Vertical scroll amount in pixels for \"scroll\"; positive scrolls down, negative scrolls up (default 400)." },
            "url": { "type": "string", "description": "Full URL for \"visit_url\"." },
            "query": { "type": "string", "description": "Search text for \"web_search\" (browser only)." },
            "command": { "type": "string", "description": "App package name (Android), bundle identifier (iOS Simulator), AVD name (boot_device), or shell command (isolated desktop) for \"launch_app\"." },
            "milliseconds": { "type": "integer", "minimum": 100, "maximum": 30000, "description": "Duration to wait in milliseconds for \"wait\" (default 1000)." }
        }
    })
}

fn point(arguments: &Value, key: &str) -> Result<(f64, f64)> {
    let pair = arguments
        .get(key)
        .and_then(Value::as_array)
        .filter(|pair| pair.len() == 2)
        .with_context(|| format!("`{key}` must be [x, y]"))?;
    let axis = |value: &Value| {
        value
            .as_f64()
            .with_context(|| format!("`{key}` must hold two numbers"))
    };
    Ok((axis(&pair[0])?, axis(&pair[1])?))
}

fn text<'a>(arguments: &'a Value, key: &str) -> Result<&'a str> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .with_context(|| format!("`{key}` is required for this action"))
}

/// Treat an omitted optional selector as a default, but never redirect a
/// malformed selector to the first screen/device.
fn validate_selectors(arguments: &Value) -> Result<()> {
    for field in ["target", "device_id"] {
        if let Some(value) = arguments.get(field)
            && !value.is_null()
            && value.as_str().is_none_or(|s| s.trim().is_empty())
        {
            bail!("Supply a non-empty string for {field}, or leave it out.");
        }
    }
    Ok(())
}

/// The action a call asks for.
pub fn action(arguments: &Value) -> Result<ComputerAction> {
    validate_selectors(arguments)?;
    let name = arguments
        .get("action")
        .and_then(Value::as_str)
        .context("`action` is required")?;
    Ok(match name {
        "screenshot" => ComputerAction::Screenshot,
        "left_click" | "right_click" | "double_click" | "triple_click" | "mouse_move" => {
            let (x, y) = point(arguments, "coordinate")?;
            match name {
                "left_click" => ComputerAction::LeftClick { x, y },
                "right_click" => ComputerAction::RightClick { x, y },
                "double_click" => ComputerAction::DoubleClick { x, y },
                "triple_click" => ComputerAction::TripleClick { x, y },
                _ => ComputerAction::MouseMove { x, y },
            }
        }
        "left_click_drag" => {
            let (start_x, start_y) = point(arguments, "start_coordinate")?;
            let (end_x, end_y) = point(arguments, "coordinate")?;
            ComputerAction::LeftClickDrag {
                start_x,
                start_y,
                end_x,
                end_y,
            }
        }
        "type" => ComputerAction::Type {
            text: text(arguments, "text")?.to_owned(),
        },
        "key" => {
            let keys: Vec<String> = arguments
                .get("keys")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|key| {
                    key.as_str()
                        .filter(|k| !k.trim().is_empty())
                        .map(str::to_owned)
                })
                .collect::<Option<_>>()
                .context("Each entry in keys must be a non-empty key name.")?;
            if keys.is_empty() {
                bail!("`keys` is required for this action");
            }
            ComputerAction::Keypress { keys }
        }
        "scroll" => {
            // With no point given, scroll the middle of the page.
            let (x, y) = point(arguments, "coordinate").unwrap_or((500.0, 500.0));
            let delta = |key: &str| arguments.get(key).and_then(Value::as_f64);
            let (delta_x, delta_y) = (delta("delta_x"), delta("delta_y"));
            ComputerAction::Scroll {
                x,
                y,
                delta_x: delta_x.unwrap_or(0.0),
                // A call that gives no amount at all still means to move.
                delta_y: delta_y.unwrap_or(if delta_x.is_none() { 400.0 } else { 0.0 }),
            }
        }
        "visit_url" => ComputerAction::VisitUrl {
            url: text(arguments, "url")?.to_owned(),
        },
        "web_search" => ComputerAction::WebSearch {
            query: text(arguments, "query")?.to_owned(),
        },
        "history_back" => ComputerAction::HistoryBack,
        "launch_app" => ComputerAction::LaunchApp {
            command: text(arguments, "command")?.to_owned(),
        },
        "wait" => ComputerAction::Wait {
            milliseconds: arguments
                .get("milliseconds")
                .and_then(Value::as_u64)
                .unwrap_or(1000)
                .clamp(100, 30_000),
        },
        other => bail!(
            "`{other}` is not an action of this tool. Use one of: {}",
            ACTIONS.join(", ")
        ),
    })
}

fn quoted(value: &str, limit: usize) -> String {
    let flat = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > limit {
        format!("“{}…”", flat.chars().take(limit).collect::<String>())
    } else {
        format!("“{flat}”")
    }
}

fn at(x: f64, y: f64) -> String {
    format!(
        "at {}% across, {}% down",
        (x / 10.0).round(),
        (y / 10.0).round()
    )
}

/// Simulator lifecycle operations handled directly inside `computer_use`
/// (outside the per-screen `ComputerAction` protocol).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceOp {
    ListDevices,
    BootDevice { id: String },
    ShutdownDevice { id: String },
}

/// Parse a simulator lifecycle action if `arguments["action"]` is one of
/// `list_devices`, `boot_device`, or `shutdown_device`.
pub fn device_op(arguments: &Value) -> Result<Option<DeviceOp>> {
    validate_selectors(arguments)?;
    let Some(name) = arguments.get("action").and_then(Value::as_str) else {
        return Ok(None);
    };
    let id = || {
        arguments
            .get("device_id")
            .and_then(Value::as_str)
            .or_else(|| arguments.get("command").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    match name {
        "list_devices" => Ok(Some(DeviceOp::ListDevices)),
        "boot_device" => Ok(Some(DeviceOp::BootDevice {
            id: id().context(
                "`device_id` (Android AVD name or iOS Simulator UDID) is required for `boot_device`",
            )?,
        })),
        "shutdown_device" => Ok(Some(DeviceOp::ShutdownDevice {
            id: id().context(
                "`device_id` (Android emulator serial or iOS Simulator UDID) is required for `shutdown_device`",
            )?,
        })),
        _ => Ok(None),
    }
}

/// Resolve an omitted target consistently for the approval, log and actual call.
/// A device listing can cover multiple enabled screen types at once.
#[cfg(any(feature = "execution", test))]
pub(crate) fn review_arguments(arguments: &Value, metadata: Option<&Value>) -> Option<Value> {
    if !arguments.is_object() || arguments.get("target").is_some_and(|t| !t.is_null()) {
        return None;
    }
    let targets = effective_targets(metadata);
    let default = if let Some(op) = device_op(arguments).ok()? {
        let mut mobile = targets
            .iter()
            .filter(|name| matches!(name.as_str(), "android" | "ios_simulator"));
        if matches!(op, DeviceOp::ShutdownDevice { ref id } if id.starts_with("emulator-")) {
            "android"
        } else {
            let only = mobile.next()?;
            if mobile.next().is_some() {
                return None;
            }
            only.as_str()
        }
    } else {
        // allowed_targets_from_metadata returns canonical order, browser first.
        targets.first()?.as_str()
    };
    let mut review = arguments.clone();
    review["target"] = serde_json::json!(default);
    Some(review)
}

/// One line a person can read before allowing the call.
pub fn summary(arguments: &Value) -> String {
    if let Ok(Some(op)) = device_op(arguments) {
        let where_label = match arguments.get("target").and_then(Value::as_str) {
            Some("android") => "Android on the host",
            Some("ios_simulator") => "iOS Simulator on the host",
            _ => "Mobile devices on the host",
        };
        let what = match op {
            DeviceOp::ListDevices => "list available devices and simulators".to_owned(),
            DeviceOp::BootDevice { id } => format!("boot {}", quoted(&id, 80)),
            DeviceOp::ShutdownDevice { id } => format!("shut down {}", quoted(&id, 80)),
        };
        return format!("{where_label} · {what}");
    }
    let what = match action(arguments) {
        Ok(ComputerAction::Screenshot) => "take a screenshot".to_owned(),
        Ok(ComputerAction::LeftClick { x, y }) => format!("click {}", at(x, y)),
        Ok(ComputerAction::RightClick { x, y }) => format!("right-click {}", at(x, y)),
        Ok(ComputerAction::DoubleClick { x, y }) => format!("double-click {}", at(x, y)),
        Ok(ComputerAction::TripleClick { x, y }) => format!("triple-click {}", at(x, y)),
        Ok(ComputerAction::MouseMove { x, y }) => format!("move the pointer {}", at(x, y)),
        Ok(ComputerAction::LeftClickDrag { .. }) => "drag".to_owned(),
        Ok(ComputerAction::Type { text }) => format!("type {}", quoted(&text, 80)),
        Ok(ComputerAction::Keypress { keys }) => format!("press {}", keys.join(" + ")),
        Ok(ComputerAction::Scroll { .. }) => "scroll".to_owned(),
        Ok(ComputerAction::VisitUrl { url }) => format!("open {}", quoted(&url, 120)),
        Ok(ComputerAction::WebSearch { query }) => {
            format!("search the web for {}", quoted(&query, 80))
        }
        Ok(ComputerAction::HistoryBack) => "go back one page".to_owned(),
        Ok(ComputerAction::LaunchApp { command }) => format!("launch {}", quoted(&command, 80)),
        Ok(ComputerAction::Wait { .. }) => "wait".to_owned(),
        _ => "run an action".to_owned(),
    };
    let where_label = match arguments.get("target").and_then(Value::as_str) {
        Some("android") => "Android on the host",
        Some("ios_simulator") => "iOS Simulator on the host",
        Some("isolated") => "Isolated desktop on the host",
        _ => "Browser on the host",
    };
    let device = arguments
        .get("device_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .map(|id| format!(" ({})", quoted(id, 80)))
        .unwrap_or_default();
    format!("{where_label}{device} · {what}")
}

/// What the model gets back: a line of text and the new screenshot.
#[cfg(feature = "execution")]
pub struct Outcome {
    pub output: String,
    pub is_error: bool,
    pub images: Vec<ToolImage>,
}

/// The host resolves this owner through the parent task when a paired
/// client lists or opens an agent screen. Agent actions use the task policy.
pub fn session_owner(agent_session_id: &str) -> String {
    format!("agent-session:{agent_session_id}")
}

/// Close the Computer Use sessions an agent session's tool opened.
#[cfg(feature = "execution")]
pub async fn close(broker: &ComputerBroker, agent_session_id: &str) {
    let owner = session_owner(agent_session_id);
    for session in broker.list_sessions().await {
        if session.owner_client_id == owner {
            let _ = broker.delete_session(&session.id).await;
        }
    }
}

/// List the active Computer Use sessions owned by an agent session, ordered
/// most recently updated first so live viewers follow the latest active target.
#[cfg(feature = "execution")]
pub async fn sessions_for_agent(
    broker: &ComputerBroker,
    agent_session_id: &str,
) -> Vec<brazier_protocol::computer_types::ComputerSession> {
    broker
        .active_sessions_for(&session_owner(agent_session_id))
        .await
}

#[cfg(feature = "execution")]
fn target_name(target: ComputerTarget) -> &'static str {
    match target {
        ComputerTarget::Browser => "browser",
        ComputerTarget::Android => "android",
        ComputerTarget::IosSimulator => "ios_simulator",
        ComputerTarget::Isolated => "isolated",
        ComputerTarget::Desktop => "desktop",
    }
}

#[cfg(feature = "execution")]
fn requested_target_with_default(
    arguments: &Value,
    default_target: &str,
) -> Result<ComputerTarget> {
    match arguments
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or(default_target)
    {
        "browser" => Ok(ComputerTarget::Browser),
        "android" => Ok(ComputerTarget::Android),
        "ios_simulator" => Ok(ComputerTarget::IosSimulator),
        "isolated" => Ok(ComputerTarget::Isolated),
        other => bail!(
            "Unsupported computer_use target `{other}`. Use one of: browser, android, ios_simulator, isolated."
        ),
    }
}

#[cfg(feature = "execution")]
async fn open(
    broker: &ComputerBroker,
    owner: &str,
    model: &str,
    target: ComputerTarget,
    device_id: Option<String>,
) -> Result<String> {
    let title = match target {
        ComputerTarget::Browser => "Agent · Browser",
        ComputerTarget::Android => "Agent · Android",
        ComputerTarget::IosSimulator => "Agent · iOS Simulator",
        ComputerTarget::Isolated => "Agent · Isolated Desktop",
        ComputerTarget::Desktop => "Agent",
    };
    Ok(broker
        .create_session_for_device(
            Some(title.to_owned()),
            target,
            Some(model.to_owned()),
            ComputerPermissionMode::AllowAll,
            None,
            owner,
            device_id,
        )
        .await?
        .id)
}

#[cfg(feature = "execution")]
async fn find_or_open(
    broker: &ComputerBroker,
    owner: &str,
    model: &str,
    target: ComputerTarget,
    device_id: Option<String>,
) -> Result<String> {
    let mut matches = broker
        .active_sessions_for(owner)
        .await
        .into_iter()
        .filter(|session| {
            session.target == target && (device_id.is_none() || session.device_id == device_id)
        });
    let existing = matches.next().map(|session| session.id);
    if target.is_mobile() && device_id.is_none() && matches.next().is_some() {
        bail!(
            "Multiple {} devices are open in this task. Specify device_id from list_devices.",
            target.as_str()
        );
    }
    match existing {
        Some(id) => Ok(id),
        None => open(broker, owner, model, target, device_id).await,
    }
}

#[cfg(feature = "execution")]
async fn run_device_op(
    broker: &ComputerBroker,
    agent_session_id: &str,
    model: &str,
    op: DeviceOp,
    explicit_target: Option<&str>,
    allowed_targets: &[String],
) -> Result<Outcome> {
    let allow_android = allowed_targets.iter().any(|t| t == "android");
    let allow_ios = allowed_targets.iter().any(|t| t == "ios_simulator");
    match op {
        DeviceOp::ListDevices => {
            if let Some(target) = explicit_target
                && !allowed_targets.iter().any(|t| t == target)
            {
                return Ok(Outcome {
                    output: format!(
                        "Error: Computer Use subcategory `{target}` is disabled for this session. Enabled targets: {}.",
                        allowed_targets.join(", ")
                    ),
                    is_error: true,
                    images: Vec::new(),
                });
            }
            let want_android =
                allow_android && explicit_target.is_none_or(|target| target == "android");
            let want_ios =
                allow_ios && explicit_target.is_none_or(|target| target == "ios_simulator");
            if !want_android && !want_ios {
                return Ok(Outcome {
                    output: "No mobile simulator targets (android, ios_simulator) are enabled for this session."
                        .to_owned(),
                    is_error: true,
                    images: Vec::new(),
                });
            }
            let (android, ios) = tokio::join!(
                async {
                    if want_android {
                        Some(crate::computer_android::discover().await)
                    } else {
                        None
                    }
                },
                async {
                    if want_ios {
                        Some(crate::computer_ios::discover().await)
                    } else {
                        None
                    }
                }
            );
            let mut payload = serde_json::Map::new();
            if let Some(status) = android {
                payload.insert("android".to_owned(), serde_json::to_value(status)?);
            }
            if let Some(status) = ios {
                payload.insert("ios_simulator".to_owned(), serde_json::to_value(status)?);
            }
            Ok(Outcome {
                output: serde_json::to_string_pretty(&Value::Object(payload))?,
                is_error: false,
                images: Vec::new(),
            })
        }
        DeviceOp::BootDevice { id } => {
            let target = match explicit_target {
                Some("android") => "android",
                Some("ios_simulator") => "ios_simulator",
                Some(other) => {
                    return Ok(Outcome {
                        output: format!(
                            "Error: `boot_device` requires target `android` or `ios_simulator`, got `{other}`."
                        ),
                        is_error: true,
                        images: Vec::new(),
                    });
                }
                None if allow_android && !allow_ios => "android",
                None if allow_ios && !allow_android => "ios_simulator",
                None => {
                    return Ok(Outcome {
                        output:
                            "Error: `boot_device` requires `target` (`android` or `ios_simulator`)."
                                .to_owned(),
                        is_error: true,
                        images: Vec::new(),
                    });
                }
            };
            if !allowed_targets.iter().any(|t| t == target) {
                return Ok(Outcome {
                    output: format!(
                        "Error: Computer Use subcategory `{target}` is disabled for this session. Enabled targets: {}.",
                        allowed_targets.join(", ")
                    ),
                    is_error: true,
                    images: Vec::new(),
                });
            }
            let owner = session_owner(agent_session_id);
            let (computer_target, resolved_id, summary_line) = match target {
                "android" => {
                    let dev = crate::computer_android::boot_avd(&id, true).await?;
                    let label = dev.display_name();
                    (
                        ComputerTarget::Android,
                        dev.serial,
                        format!("Booted Android emulator {label}."),
                    )
                }
                _ => {
                    let dev = crate::computer_ios::boot_simulator(&id).await?;
                    let label = dev.display_name();
                    (
                        ComputerTarget::IosSimulator,
                        dev.udid,
                        format!("Booted iOS Simulator {label}."),
                    )
                }
            };
            let session_id = find_or_open(
                broker,
                &owner,
                model,
                computer_target,
                Some(resolved_id.clone()),
            )
            .await?;
            let mut images = Vec::new();
            let mut output = format!("{summary_line} device_id: {resolved_id}.");
            if let Ok(shot) = broker.live_screenshot(&session_id).await
                && let Some(data) = shot.screenshot_base64
            {
                images.push(ToolImage {
                    mime_type: shot.mime_type.unwrap_or_else(|| "image/png".to_owned()),
                    data,
                });
                output.push(' ');
                output.push_str(SCREENSHOT_ATTACHED);
            }
            Ok(Outcome {
                output,
                is_error: false,
                images,
            })
        }
        DeviceOp::ShutdownDevice { id } => {
            let target = match explicit_target {
                Some("android") => "android",
                Some("ios_simulator") => "ios_simulator",
                Some(other) => {
                    return Ok(Outcome {
                        output: format!(
                            "Error: `shutdown_device` requires target `android` or `ios_simulator`, got `{other}`."
                        ),
                        is_error: true,
                        images: Vec::new(),
                    });
                }
                None if id.starts_with("emulator-") => "android",
                None if allow_ios && !allow_android => "ios_simulator",
                None => {
                    return Ok(Outcome {
                        output: "Error: `shutdown_device` requires `target` (`android` or `ios_simulator`)."
                            .to_owned(),
                        is_error: true,
                        images: Vec::new(),
                    });
                }
            };
            if !allowed_targets.iter().any(|t| t == target) {
                return Ok(Outcome {
                    output: format!(
                        "Error: Computer Use subcategory `{target}` is disabled for this session. Enabled targets: {}.",
                        allowed_targets.join(", ")
                    ),
                    is_error: true,
                    images: Vec::new(),
                });
            }
            let stopped = match target {
                "android" => {
                    crate::computer_android::shutdown_emulator(&id).await?;
                    ComputerTarget::Android
                }
                _ => {
                    crate::computer_ios::shutdown_simulator(&id).await?;
                    ComputerTarget::IosSimulator
                }
            };
            broker.device_stopped(stopped, &id).await;
            Ok(Outcome {
                output: format!("Shut down {target} device `{id}`."),
                is_error: false,
                images: Vec::new(),
            })
        }
    }
}

/// Run one call in the agent session's Computer Use session, opening it on
/// first use (keyed by target + optional device_id so an agent can drive both
/// a browser and a mobile simulator in the same task).
#[cfg(feature = "execution")]
pub async fn run(
    broker: &ComputerBroker,
    agent_session_id: &str,
    model: &str,
    arguments: &Value,
) -> Result<Outcome> {
    let all: Vec<String> = TARGETS.iter().map(|t| (*t).to_owned()).collect();
    run_with_targets(broker, agent_session_id, model, arguments, &all).await
}

/// Like [`run`], enforcing the session's enabled Computer Use subcategories.
#[cfg(feature = "execution")]
pub async fn run_with_targets(
    broker: &ComputerBroker,
    agent_session_id: &str,
    model: &str,
    arguments: &Value,
    allowed_targets: &[String],
) -> Result<Outcome> {
    let mut allowed = sanitize_targets(allowed_targets);
    let supported = supported_targets();
    allowed.retain(|name| supported.contains(&name.as_str()));
    if allowed.is_empty() {
        bail!(
            "None of the selected screens are supported on this host. Choose a different target in Tools."
        );
    }
    if let Some(op) = device_op(arguments)? {
        let explicit_target = arguments.get("target").and_then(Value::as_str);
        return run_device_op(
            broker,
            agent_session_id,
            model,
            op,
            explicit_target,
            &allowed,
        )
        .await;
    }
    let default_target = if allowed.iter().any(|t| t == "browser") {
        "browser"
    } else {
        allowed[0].as_str()
    };
    let target = requested_target_with_default(arguments, default_target)?;
    let target_str = target_name(target);
    if !allowed.iter().any(|t| t == target_str) {
        return Ok(Outcome {
            output: format!(
                "Error: Computer Use subcategory `{target_str}` is disabled for this session. Enabled targets: {}.",
                allowed.join(", ")
            ),
            is_error: true,
            images: Vec::new(),
        });
    }
    let device_id = arguments
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if device_id.is_some() && !target.is_mobile() {
        bail!("device_id requires an Android or iOS Simulator target.");
    }
    let action = action(arguments)?;
    if !action.allowed_on(target) {
        bail!("{} is not supported on {target_str}.", action.kind());
    }
    let owner = session_owner(agent_session_id);
    let session_id = find_or_open(broker, &owner, model, target, device_id).await?;
    let took_screenshot = action == ComputerAction::Screenshot;
    // The broker reopens the browser of a session kept from before a restart,
    // so a failed action is reported, never repeated.
    let mut result = broker
        .execute(ComputerExecRequest {
            session_id: session_id.clone(),
            action,
            approval_id: None,
            settle_delay_ms: None,
            user_initiated: false,
        })
        .await?;
    if !matches!(
        result.status,
        ComputerActionStatus::Ok | ComputerActionStatus::Finished
    ) {
        let reason = result
            .message
            .unwrap_or_else(|| "the action did not run.".to_owned());
        return Ok(Outcome {
            output: format!("Error: {reason}"),
            is_error: true,
            images: Vec::new(),
        });
    }
    if result.screenshot_base64.is_none()
        && let Ok(shot) = broker.live_screenshot(&session_id).await
    {
        result.screenshot_base64 = shot.screenshot_base64;
        result.mime_type = shot.mime_type;
    }
    let page = [result.title.as_deref(), result.url.as_deref()]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let mut output = if took_screenshot {
        "Screenshot taken.".to_owned()
    } else {
        "Done.".to_owned()
    };
    if !page.is_empty() {
        output.push_str(&format!(" Now showing: {page}."));
    }
    let images: Vec<ToolImage> = result
        .screenshot_base64
        .map(|data| ToolImage {
            mime_type: result.mime_type.unwrap_or_else(|| "image/png".to_owned()),
            data,
        })
        .into_iter()
        .collect();
    output.push(' ');
    output.push_str(if images.is_empty() {
        "No screenshot could be taken."
    } else {
        SCREENSHOT_ATTACHED
    });
    Ok(Outcome {
        output,
        is_error: false,
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_review_names_the_effective_host_target() {
        let ios = json!({"computer_use_targets":["ios_simulator"]});
        let call = json!({"action":"screenshot","device_id":"sim-2"});
        let review = review_arguments(&call, Some(&ios));
        if cfg!(target_os = "macos") {
            let review = review.unwrap();
            assert!(summary(&review).contains("iOS Simulator on the host"));
            assert!(summary(&review).contains("sim-2"));
        } else {
            assert!(review.is_none());
            assert!(effective_targets(Some(&ios)).is_empty());
        }
        assert!(call.get("target").is_none());
        let android = json!({"computer_use_targets":["android","browser"]});
        assert_eq!(
            review_arguments(&call, Some(&android)).unwrap()["target"],
            if cfg!(unix) { "browser" } else { "android" }
        );
        let boot = json!({"action":"boot_device","device_id":"Pixel"});
        assert_eq!(
            review_arguments(&boot, Some(&android)).unwrap()["target"],
            "android"
        );
        let list = review_arguments(&json!({"action":"list_devices"}), None);
        if cfg!(target_os = "macos") {
            assert!(list.is_none());
        } else {
            assert_eq!(list.unwrap()["target"], "android");
        }
        assert!(
            review_arguments(
                &json!({"target":"android","action":"screenshot"}),
                Some(&ios)
            )
            .is_none()
        );
    }

    #[test]
    fn a_call_becomes_one_action() {
        assert_eq!(
            action(&json!({ "action": "screenshot" })).unwrap(),
            ComputerAction::Screenshot
        );
        assert_eq!(
            action(&json!({ "action": "left_click", "coordinate": [500, 2500] })).unwrap(),
            ComputerAction::LeftClick {
                x: 500.0,
                y: 2500.0
            }
        );
        assert!(action(&json!({ "action": "left_click" })).is_err());
        assert!(action(&json!({ "action": "terminate" })).is_err());
        assert!(action(&json!({"action":"key", "keys":[false, "delete"]})).is_err());
        assert!(action(&json!({"action":"screenshot","target":3})).is_err());
        assert!(action(&json!({"action":"screenshot","device_id":" "})).is_err());
        assert!(
            device_op(
                &json!({"action":"shutdown_device","device_id":123,"command":"emulator-5594"})
            )
            .is_err()
        );
        assert!(action(&json!({ "action": "type", "text": "" })).is_err());
        assert_eq!(
            action(&json!({ "action": "wait" })).unwrap(),
            ComputerAction::Wait { milliseconds: 1000 }
        );
        assert_eq!(
            action(&json!({ "action": "wait", "milliseconds": 2500 })).unwrap(),
            ComputerAction::Wait { milliseconds: 2500 }
        );
    }

    #[test]
    fn the_schema_offers_every_action_it_reads() {
        let schema = schema();
        for name in schema["properties"]["action"]["enum"].as_array().unwrap() {
            let name = name.as_str().unwrap();
            let arguments = json!({
                "action": name,
                "coordinate": [1, 2],
                "start_coordinate": [3, 4],
                "text": "a",
                "keys": ["Enter"],
                "url": "https://example.com",
                "query": "q",
                "command": "com.android.settings",
                "device_id": "Pixel_8"
            });
            let parsed_op = device_op(&arguments).unwrap();
            if parsed_op.is_none() {
                assert!(action(&arguments).is_ok(), "{name}");
            }
        }
    }

    #[test]
    fn schema_and_metadata_narrow_to_enabled_subcategories() {
        let browser_only = vec!["browser".to_owned()];
        let s = schema_for_targets(&browser_only);
        assert_eq!(s["properties"]["target"]["enum"], json!(["browser"]));
        let actions = s["properties"]["action"]["enum"].as_array().unwrap();
        assert!(!actions.iter().any(|a| a == "boot_device"));
        assert!(actions.iter().any(|a| a == "web_search"));

        let mobile_only = vec!["ios_simulator".to_owned(), "android".to_owned()];
        let s = schema_for_targets(&mobile_only);
        assert_eq!(
            s["properties"]["target"]["enum"],
            json!(["android", "ios_simulator"])
        );
        let actions = s["properties"]["action"]["enum"].as_array().unwrap();
        assert!(actions.iter().any(|a| a == "list_devices"));
        assert!(actions.iter().any(|a| a == "boot_device"));
        assert!(!actions.iter().any(|a| a == "web_search"));

        assert!(!actions.iter().any(|a| a == "mouse_move"));
        let isolated = schema_for_targets(&["isolated".to_owned()]);
        let isolated_actions = isolated["properties"]["action"]["enum"].as_array().unwrap();
        assert!(
            !isolated_actions
                .iter()
                .any(|a| a == "visit_url" || a == "history_back")
        );
        let meta = metadata_with_targets(Some(json!({"worktree":{"branch":"x"}})), &mobile_only);
        assert_eq!(meta["worktree"]["branch"], "x");
        assert_eq!(
            allowed_targets_from_metadata(Some(&meta)),
            vec!["android".to_owned(), "ios_simulator".to_owned()]
        );
        assert_eq!(
            allowed_targets_from_metadata(None),
            vec![
                "browser".to_owned(),
                "android".to_owned(),
                "ios_simulator".to_owned()
            ]
        );
    }

    #[test]
    fn the_summary_says_what_will_happen() {
        assert_eq!(
            summary(&json!({ "action": "type", "text": "hello\nthere" })),
            "Browser on the host · type “hello there”"
        );
        assert_eq!(
            summary(&json!({ "action": "list_devices", "target": "ios_simulator" })),
            "iOS Simulator on the host · list available devices and simulators"
        );
        assert_eq!(
            summary(
                &json!({ "action": "boot_device", "target": "android", "device_id": "Pixel_8" })
            ),
            "Android on the host · boot “Pixel_8”"
        );
    }
}
