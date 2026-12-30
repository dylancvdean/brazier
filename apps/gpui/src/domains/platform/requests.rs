use crate::daemon::Daemon;
use crate::session::{Event, Job};
use crate::workspace::{Action, Page};
use crate::settings::Section;
use anyhow::Result;
use futures::channel::mpsc::UnboundedSender;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use crate::workspace::{MODES, get, post, preferences, segment};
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
            let users = get(api, crate::pairing::USERS).await.ok();
            let clients = api.list("/api/v1/auth/clients").await.unwrap_or_default();
            let session = get(api, "/api/v1/auth/session").await.unwrap_or(Value::Null);
            let mut data = json!({"daemon":info["daemon"], "session":session, "clients":clients});
            if let Some(users) = users {
                data["users"] = users["data"].clone();
                data["warning"] = users["agent_access_warning"].clone();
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
    _jobs: &mut UnboundedReceiver<Job>,
    notice: &mut String,
) -> Result<Option<Page>> {
    use Action::*;
    let page = match action {
        CheckInvite(_) | CheckCode(..) | Claim(..) | Reconnect(_) | Forget(_) => {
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
            let saved = if let Some(path) = path {
                let directory = path.parent().ok_or_else(|| anyhow::anyhow!("Choose a folder for the support bundle"))?;
                let mut file = tempfile::NamedTempFile::new_in(directory)?;
                std::io::Write::write_all(file.as_file_mut(), &bytes)?;
                file.persist(&path)?;
                path
            } else {
                crate::workspace::save_file("support.zip", &bytes)?
            };
            *notice = format!("Saved {}", saved.display());
            events.unbounded_send(Event::SupportBundleSaved(saved))?;
            Page::Support
        }
        Access(on) => {
            api.access(on).await?;
            Page::Devices
        }
        RepairDevices => {
            checked(api.local_control_request(Method::POST, "/api/v1/daemon/re-pair")?).await?;
            *notice = "Pairing certificate replaced. Create a new invitation for each device.".into();
            Page::Devices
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
            let qr = crate::pairing::qr(&crate::pairing::encode(&invite))?;
            events.unbounded_send(Event::Invitation(invite, qr))?;
            Page::Devices
        }
        Revoke(kind, id, page) => {
            checked(api.request(
                Method::DELETE,
                &format!("/api/v1/auth/{kind}/{}", segment(&id)?),
            ))
            .await?;
            *notice = match kind {
                "clients" => "Access revoked.",
                "users" => "User and their data removed.",
                "pairings" => "Invitation cancelled.",
                _ => "Removed.",
            }
            .into();
            page
        }
        SetMemberWorkspace { user, path, share } => {
            let method = if share { Method::POST } else { Method::DELETE };
            checked(api.request(method, "/api/v1/agent/workspace")
                .json(&json!({"path":path,"user_id":user}))).await?;
            *notice = if share { "Folder shared for Agent tasks." } else { "Folder sharing stopped." }.into();
            Page::Users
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
            *notice = "User access updated.".into();
            Page::Users
        }
        RenameUser(id, name) => {
            checked(
                api.request(
                    Method::PATCH,
                    &format!("{}/{}", crate::pairing::USERS, segment(&id)?),
                )
                .json(&json!({"name":name})),
            )
            .await?;
            Page::Users
        }
        RevokeUserDevices(id) => {
            checked(
                api.request(
                    Method::POST,
                    &format!("{}/{}/devices", crate::pairing::USERS, segment(&id)?),
                )
                .json(&json!({})),
            )
            .await?;
            *notice = "Revoked all devices for this user.".into();
            Page::Users
        }
        IssueKey(name) => {
            let (client, key) = preferences::issue_key(api, &name).await?;
            events.unbounded_send(Event::ApiKey(client, key))?;
            return Ok(None);
        }
        AddUser(name) => {
            post(api, crate::pairing::USERS, json!({"name":name})).await?;
            *notice = "User added.".into();
            Page::Users
        }
        RenameHost(name) => {
            checked(
                api.request(Method::PUT, "/api/v1/daemon/name")
                    .json(&json!({"name":name})),
            )
            .await?;
            *notice = "Host name updated.".into();
            Page::Users
        }
        ResetHostName => {
            checked(
                api.request(Method::PUT, "/api/v1/daemon/name")
                    .json(&json!({"name":null,"reset_to_computer_name":true})),
            )
            .await?;
            *notice = "Host name reset to the computer name.".into();
            Page::Users
        }
        Configure(change) => {
            let (section, message) = preferences::save(api, change).await?;
            *notice = message;
            if matches!(
                section,
                Section::Remote | Section::Advanced | Section::Voice
            ) {
                crate::session::refresh(api, events).await?;
            }
            Page::Preferences(section)
        }
        _ => unreachable!(),
    };
    Ok(Some(page))
}
