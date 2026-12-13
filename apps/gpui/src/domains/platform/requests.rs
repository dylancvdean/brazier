use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use crate::settings::Section;
use anyhow::Result;
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{MODES, get, post, preferences, save, segment};
use crate::daemon::checked;
use reqwest::Method;
use serde_json::json;
use std::time::Duration;

pub(crate) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
    Ok(match page {
        Page::Preferences(section) => preferences::load(api, *section).await?,
        Page::Modes => get(api, MODES).await?["modes"].take(),
        Page::Support => get(api, "/api/v1/daemon/info").await?,
        Page::Devices => crate::pairing::devices(api).await?,
        Page::Users => {
            let info = get(api, "/api/v1/daemon/info").await?;
            let users = get(api, crate::pairing::USERS).await?;
            let clients = api.list("/api/v1/auth/clients").await?;
            json!({"daemon":info["daemon"], "users":users["data"], "warning":users["agent_access_warning"], "clients":clients})
        }
        _ => Value::Null,
    })
}

pub(crate) async fn execute(
    api: &Daemon,
    action: Action,
    events: &UnboundedSender<Event>,
    _jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    let page = match action {
        CheckInvite(_) | Claim(..) | Reconnect(_) | Forget(_) => {
            anyhow::bail!("Use the connection worker")
        }
        SetModes(modes) => {
            checked(
                api.request(Method::PUT, MODES)
                    .json(&json!({"modes": modes})),
            )
            .await?;
            Page::Modes
        }
        SupportBundle(path) => {
            let response = checked(
                api.request(Method::GET, "/api/v1/support/bundle")
                    .timeout(Duration::from_secs(60)),
            )
            .await?;
            let bytes = response.bytes().await?;
            *notice = if let Some(path) = path {
                let directory = path.parent().ok_or_else(|| anyhow::anyhow!("Choose a folder for the support bundle"))?;
                let mut file = tempfile::NamedTempFile::new_in(directory)?;
                std::io::Write::write_all(file.as_file_mut(), &bytes)?;
                file.persist(&path)?;
                format!("Saved {}", path.display())
            } else {
                save("support.zip", &bytes)?
            };
            Page::Support
        }
        Access(on) => {
            api.access(on).await?;
            Page::Devices
        }
        ReissueCertificate(page) => {
            checked(api.local_request("/api/v1/daemon/reissue-certificate")?
                .json(&json!({"confirm_repair": true}))).await?;
            events.unbounded_send(Event::Devices(crate::pairing::devices(api).await?))?;
            *notice = "Certificate re-issued. Create a new invitation for each paired device.".into();
            page
        }
        Invite(form) => {
            let invite = match crate::pairing::invite(api, form).await {
                Ok(invite) => invite,
                Err(error) => {
                    // The listener may already be open even if endpoint verification failed.
                    // Keep the control for closing it available in that case.
                    if let Ok(data) = crate::pairing::devices(api).await {
                        events.unbounded_send(Event::Devices(data))?;
                    }
                    return Err(error);
                }
            };
            let encoded = format!("brazier-pairing:{invite}");
            let qr = crate::pairing::qr(&encoded)?;
            events.unbounded_send(Event::Invitation(invite, qr))?;
            Page::Devices
        }
        Revoke(kind, id, page) => {
            checked(api.request(
                Method::DELETE,
                &format!("/api/v1/auth/{kind}/{}", segment(&id)?),
            ))
            .await?;
            page
        }
        EditUser(id, patch) => {
            checked(
                api.request(
                    Method::PATCH,
                    &format!("{}/{}", crate::pairing::USERS, segment(&id)?),
                )
                .json(&patch),
            )
            .await?;
            Page::Users
        }
        IssueKey(name) => {
            let (client, key) = preferences::issue_key(api, &name).await?;
            events.unbounded_send(Event::ApiKey(client, key))?;
            return Ok(None);
        }
        AddUser(name) => {
            post(api, crate::pairing::USERS, json!({"name":name})).await?;
            Page::Users
        }
        RenameHost(name) => {
            checked(
                api.request(Method::PUT, "/api/v1/daemon/name")
                    .json(&json!({"name":name})),
            )
            .await?;
            Page::Users
        }
        Configure(change) => {
            let (section, message) = preferences::save(api, change).await?;
            *notice = message;
            if section == Section::Remote {
                crate::session::refresh(api, events).await?;
            }
            Page::Preferences(section)
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}
