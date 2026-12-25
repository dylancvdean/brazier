use crate::daemon::Daemon;
use crate::daemon::checked;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use crate::workspace::{COMPUTER, browser, control, get, post, segment};
use super::input_guard;
use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use reqwest::Method;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Computer => {
            let mut data = get(api, COMPUTER).await?;
            data["local_control"] = json!(api.has_local_control());
            if super::chat_hook::can_use_desktop_target(api.is_local(), cfg!(windows)) {
                data["permissions"] = get(api, "/api/v1/computer/permissions").await?;
            }
            if data["local_control"] == true
                && cfg!(target_os = "linux")
                && (data["permissions"]["display_server"] == "wayland"
                    || data["permissions"]["platform"] == "wayland")
            {
                data["input_guard"] = serde_json::to_value(input_guard::status().await)?;
            }
            data["setup"] = get(api, "/api/v1/computer/setup")
                .await
                .unwrap_or(Value::Null);
            data
        }
        Page::Steps(id) => {
            let mut data = browser::history(api, id).await?;
            data["setup"] = get(api, "/api/v1/computer/setup")
                .await
                .unwrap_or(Value::Null);
            if let Ok(mut sessions) = get(api, COMPUTER).await {
                data["sessions"] = sessions["sessions"].take();
            }
            if data["session"]["target"] == "desktop"
                && super::chat_hook::can_use_desktop_target(api.is_local(), cfg!(windows))
                && let Ok(permissions) = get(api, "/api/v1/computer/permissions").await
            {
                data["permissions"] = permissions;
            }
            data
        }
        _ => Value::Null,
    })
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    let page = match action {
        SetupInputGuard => {
            let _ = api.local_request(COMPUTER)?;
            input_guard::setup().await?;
            *notice = "Keyboard safety fallback installed and ready".into();
            Page::Preferences(crate::settings::Section::Computer)
        }
        Permissions => {
            checked(api.local_request("/api/v1/computer/permissions")?).await?;
            Page::Preferences(crate::settings::Section::Computer)
        }
        RequestComputerOsPermissions => {
            checked(api.local_request("/api/v1/computer/permissions")?).await?;
            *notice = "Requested OS permissions. Approve Brazier in the system prompt or settings, then check again.".into();
            Page::Preferences(crate::settings::Section::Computer)
        }
        ComputerSetupInstall(entry, page) => {
            let body = crate::domains::models::requests::setup("computer_use", &entry)?;
            checked(
                api.request(Method::POST, "/api/v1/recommendations/setups")
                    .json(&body),
            )
            .await?;
            // The page it returns to shows the progress.
            page
        }
        ComputerSetupCancel(id) => {
            let id = segment(&id)?.to_owned();
            checked(
                api.request(
                    Method::POST,
                    &format!("/api/v1/recommendations/setups/{id}/cancel"),
                ),
            )
            .await?;
            *notice = "Computer Use setup cancelled. Completed downloads were kept.".into();
            Page::Preferences(crate::settings::Section::Computer)
        }
        ComputerTransfer(job, op) => {
            anyhow::ensure!(
                matches!(op.as_str(), "pause" | "resume" | "cancel" | "dismiss"),
                "Invalid setup action"
            );
            post(
                api,
                &format!("/api/v1/models/download/{op}"),
                json!({"job_id": job}),
            )
            .await?;
            *notice = format!(
                "Computer Use setup {} requested",
                match op.as_str() {
                    "pause" => "pause",
                    "resume" => "resume",
                    "cancel" => "cancellation",
                    _ => "dismissal",
                }
            );
            Page::Preferences(crate::settings::Section::Computer)
        }
        RevokeDesktop => {
            checked(api.local_request("/api/v1/computer/desktop-authority/revoke-all")?).await?;
            *notice = "Revoked desktop control authority".into();
            Page::Computer
        }
        Desktop(goal, model, adapter, mode) => {
            let (session_id, message) =
                control::run(api, goal, model, adapter, mode, events, jobs).await?;
            *notice = message;
            session_id.map(Page::Steps).unwrap_or(Page::Computer)
        }
        ResumeDesktop(id, adapter, follow_up) => {
            let (session_id, message) =
                control::resume(api, id, adapter, follow_up, events, jobs).await?;
            *notice = message;
            Page::Steps(session_id)
        }
        StartBrowser(goal, model, mode) => {
            Page::Steps(browser::create(api, goal, model, "browser", mode).await?)
        }
        StartComputerTarget {
            goal,
            model,
            target,
            mode,
            device_id,
        } => Page::Steps(
            browser::create_with_device(api, goal, model, &target, mode, device_id.as_deref())
                .await?,
        ),
        SetComputerPermission(id, mode, proposal) => {
            let data = browser::history(api, &id).await?;
            anyhow::ensure!(data["pending"].is_null(), "Review the pending step before changing permissions");
            if data["session"]["target"] == "desktop" {
                control::require_desktop_mode(mode)?;
            }
            browser::set_permission_mode(api, &id, mode).await?;
            let mut data = browser::history(api, &id).await?;
            browser::retain_proposal(&mut data, proposal);
            events.unbounded_send(Event::Panel(Page::Steps(id), data, String::new()))?;
            return Ok(None);
        }
        BrowserTask(id, goal) => {
            post(
                api,
                &format!("{COMPUTER}/{}/steps", segment(&id)?),
                json!({"role":"user","content":goal}),
            )
            .await?;
            Page::Steps(id)
        }
        Suggest(id, adapter) => {
            return browser::suggest(api, id, adapter, events)
                .await
                .map(|()| None);
        }
        RefreshPreview(id, proposal) => {
            return browser::refresh_preview(api, id, proposal, events)
                .await
                .map(|()| None);
        }
        Submit(id, proposal) => {
            return browser::submit(api, id, proposal, events)
                .await
                .map(|()| None);
        }
        DirectInput(id, action) => {
            return browser::direct_input(api, id, action, true, events)
                .await
                .map(|()| None);
        }
        SaveComputerMemory(id, fact) => {
            crate::workspace::put(
                api,
                &format!("{COMPUTER}/{}/memories", segment(&id)?),
                json!({"memory": fact}),
            )
            .await?;
            *notice = "Saved note to session memory".into();
            Page::Steps(id)
        }
        ClearComputerMemories(id) => {
            checked(api.request(
                Method::DELETE,
                &format!("{COMPUTER}/{}/memories", segment(&id)?),
            ))
            .await?;
            *notice = "Cleared session notes".into();
            Page::Steps(id)
        }
        Review(id, pending, approve) => {
            let approval = segment(
                pending["approval_id"]
                    .as_str()
                    .context("Missing approval")?,
            )?;
            let verified = pending["execution_location"]["kind"]
                .as_str()
                .is_some_and(|kind| !kind.trim().is_empty())
                && pending["legacy_missing_location"] != true;
            anyhow::ensure!(
                !approve || verified,
                "This legacy approval has no verified execution location and cannot be approved. Deny it instead."
            );
            let mut body = json!({"approve":approve});
            if verified {
                body["expected_execution_location"] = pending["execution_location"].clone();
            }
            let response = checked(
                api.request(
                    Method::POST,
                    &format!("/api/v1/computer/approvals/{approval}"),
                )
                .json(&body),
            )
            .await?
            .json::<Value>()
            .await?;
            events.unbounded_send(Event::BrowserResolved(
                id.clone(),
                pending["approval_id"].as_str().map(str::to_owned),
            ))?;
            let frame = &response["result"];
            if frame["screenshot_base64"].is_string() {
                let data = browser::history(api, &id).await?;
                return browser::publish_preview(id, data, frame.clone(), events).map(|()| None);
            }
            Page::Steps(id)
        }
        StopComputer(id) => {
            post(
                api,
                &format!("{COMPUTER}/{}/stop", segment(&id)?),
                json!({}),
            )
            .await?;
            events.unbounded_send(Event::BrowserResolved(id.clone(), None))?;
            Page::Steps(id)
        }
        DeleteComputer(id) => {
            checked(api.request(Method::DELETE, &format!("{COMPUTER}/{}", segment(&id)?))).await?;
            events.unbounded_send(Event::BrowserResolved(id, None))?;
            Page::Computer
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}
