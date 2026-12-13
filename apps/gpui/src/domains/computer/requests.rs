use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{COMPUTER, browser, control, get, post, segment};
use crate::daemon::checked;
use serde_json::json;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Computer => {
            let mut data = get(api, COMPUTER).await?;
            if !cfg!(windows) && api.origin().starts_with("http://") {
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
        Desktop(goal, model) => {
            *notice = control::run(api, goal, model, events, jobs).await?;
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
        Suggest(id) => return browser::suggest(api, id, events).await.map(|()| None),
        Submit(id, proposal) => return browser::submit(api, id, proposal, events).await.map(|()| None),
        Review(id, pending, approve) => {
            let approval = segment(
                pending["approval_id"]
                    .as_str()
                    .context("Missing approval")?,
            )?;
            let body = json!({"approve":approve,"expected_execution_location":pending["execution_location"]});
            post(api, &format!("/api/v1/computer/approvals/{approval}"), body).await?;
            events.unbounded_send(Event::BrowserResolved(id.clone()))?;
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
        _ => unreachable!(),
    };
    Ok(Some(page))
}
