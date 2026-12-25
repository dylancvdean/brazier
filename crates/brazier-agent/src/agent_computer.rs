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
];

pub fn description() -> &'static str {
    "Look at and control a web browser, Android device/emulator, macOS Xcode iOS Simulator, or isolated desktop on the computer the agent runs on, one action per call. \
     Defaults to \"browser\" when \"target\" is omitted. Start with \"screenshot\" to see it. After every action you are shown a new screenshot. \
     Coordinates are [x, y] from 0 to 1000, with [0, 0] the top-left corner. The user is asked \
     before each action and may decline it; if they do, do not retry it."
}

pub fn schema() -> Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "target": { "type": "string", "enum": ["browser", "android", "ios_simulator", "isolated"], "description": "Where to run the action (default \"browser\")." },
            "device_id": { "type": "string", "description": "Optional Android ADB serial or iOS Simulator UDID when target is \"android\" or \"ios_simulator\"." },
            "action": { "type": "string", "enum": ACTIONS, "description": "The single action to perform." },
            "coordinate": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2, "description": "Target [x, y], or the end point of a drag. Optional for \"scroll\", which then scrolls the middle of the page." },
            "start_coordinate": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2, "description": "Start [x, y] of a left_click_drag." },
            "text": { "type": "string", "description": "Text to enter for \"type\"." },
            "keys": { "type": "array", "items": { "type": "string" }, "description": "Key or chord for \"key\", e.g. [\"Enter\"], [\"Ctrl\", \"L\"], or mobile buttons [\"Home\"], [\"Back\"], [\"Recents\"]." },
            "delta_x": { "type": "number", "description": "Horizontal scroll amount in pixels for \"scroll\"; positive scrolls right." },
            "delta_y": { "type": "number", "description": "Vertical scroll amount in pixels for \"scroll\"; positive scrolls down, negative scrolls up (default 400)." },
            "url": { "type": "string", "description": "Full URL for \"visit_url\"." },
            "query": { "type": "string", "description": "Search text for \"web_search\" (browser only)." },
            "command": { "type": "string", "description": "App package name (Android), bundle identifier (iOS Simulator), or shell command (isolated desktop) for \"launch_app\"." },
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

/// The action a call asks for.
pub fn action(arguments: &Value) -> Result<ComputerAction> {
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
                .filter_map(|key| key.as_str().map(str::to_owned))
                .collect();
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

/// One line a person can read before allowing the call.
pub fn summary(arguments: &Value) -> String {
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
        Some("android") => "an Android device on this computer",
        Some("ios_simulator") => "an iOS Simulator on this computer",
        Some("isolated") => "an isolated desktop on this computer",
        _ => "a browser on this computer",
    };
    format!("Computer use in {where_label}: {what}")
}

/// What the model gets back: a line of text and the new screenshot.
#[cfg(feature = "execution")]
pub struct Outcome {
    pub output: String,
    pub is_error: bool,
    pub images: Vec<ToolImage>,
}

/// Who owns the Computer Use session behind an agent session's tool. It is
/// no client's id, so no device can reach through the Computer Use API a
/// session that runs without asking; the asking is done by the agent policy.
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

/// List the active Computer Use sessions owned by an agent session.
#[cfg(feature = "execution")]
pub async fn sessions_for_agent(
    broker: &ComputerBroker,
    agent_session_id: &str,
) -> Vec<brazier_protocol::computer_types::ComputerSession> {
    let owner = session_owner(agent_session_id);
    broker
        .list_sessions()
        .await
        .into_iter()
        .filter(|session| session.owner_client_id == owner)
        .collect()
}

#[cfg(feature = "execution")]
fn requested_target(arguments: &Value) -> Result<ComputerTarget> {
    match arguments
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("browser")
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
    let target = requested_target(arguments)?;
    let device_id = arguments
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let action = action(arguments)?;
    let owner = session_owner(agent_session_id);
    let existing = broker
        .list_sessions()
        .await
        .into_iter()
        .find(|session| {
            session.owner_client_id == owner
                && session.target == target
                && (device_id.is_none() || session.device_id == device_id)
        })
        .map(|session| session.id);
    let session_id = match existing {
        Some(id) => id,
        None => open(broker, &owner, model, target, device_id).await?,
    };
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
                "command": "com.android.settings"
            });
            assert!(action(&arguments).is_ok(), "{name}");
        }
    }

    #[test]
    fn the_summary_says_what_will_happen() {
        assert_eq!(
            summary(&json!({ "action": "type", "text": "hello\nthere" })),
            "Computer use in a browser on this computer: type “hello there”"
        );
    }
}
