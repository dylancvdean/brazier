use crate::daemon::Daemon;
use crate::daemon::checked;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use crate::workspace::{COMPUTER, browser, control, get, post, segment};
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
            if super::chat_hook::can_use_desktop_target(
                api.origin().starts_with("http://"),
                cfg!(windows),
            ) {
                data["permissions"] = get(api, "/api/v1/computer/permissions").await?;
            }
            data
        }
        Page::Steps(id) => browser::history(api, id).await?,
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
        Permissions => {
            checked(api.local_request("/api/v1/computer/permissions")?).await?;
            Page::Computer
        }
        RevokeDesktop => {
            checked(api.local_request("/api/v1/computer/desktop-authority/revoke-all")?).await?;
            *notice = "Revoked desktop control authority".into();
            Page::Computer
        }
        Desktop(goal, model, adapter) => {
            *notice = control::run(api, goal, model, adapter, events, jobs).await?;
            Page::Computer
        }
        StartBrowser(goal, model) => {
            Page::Steps(browser::create(api, goal, model, "browser").await?)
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
        Review(id, pending, approve) => {
            let approval = segment(
                pending["approval_id"]
                    .as_str()
                    .context("Missing approval")?,
            )?;
            let body = json!({"approve":approve,"expected_execution_location":pending["execution_location"]});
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
            events.unbounded_send(Event::BrowserResolved(id.clone()))?;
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
            events.unbounded_send(Event::BrowserResolved(id))?;
            Page::Computer
        }
        DeleteComputer(id) => {
            checked(api.request(Method::DELETE, &format!("{COMPUTER}/{}", segment(&id)?))).await?;
            events.unbounded_send(Event::BrowserResolved(id))?;
            Page::Computer
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}
