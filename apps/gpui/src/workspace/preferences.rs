use super::*;
use crate::settings::Section;
use Section::*;

pub(crate) const RUNTIME: &str = "/api/v1/runtime/settings";
const AUTOMATIONS: &str = "/api/v1/automations";
pub(crate) const AGENT: &str = "/api/v1/preferences/agent";

impl Section {
    fn path(self) -> &'static str {
        match self {
            Engine | Chat | Voice | Generate | Web | Advanced => RUNTIME,
            Agent => AGENT,
            Computer => "/api/v1/preferences/computer",
            Automations => "/api/v1/automations/overview",
            Skills => "/api/v1/skills",
            Mcp => "/api/v1/mcp/servers",
            Remote => "/api/v1/remote/connections",
            Server => "/api/v1/daemon/remote-access",
        }
    }
}

fn redact_brave_key(data: &mut Value, section: Section) {
    let secret = data["brave_api_key"].take();
    let key = secret.as_str().unwrap_or_default().trim();
    if !key.is_empty() {
        data["key_saved"] = json!(true);
        if section == Web
            && let Some((start, _)) = key.char_indices().rev().nth(3)
            && start > 0
        {
            data["brave_key_suffix"] = json!(&key[start..]);
        } else if section != Web {
            data["brave_key_suffix"] = Value::Null;
        }
    } else {
        if !data["key_saved"].is_boolean() {
            data["key_saved"] = json!(false);
        }
        if section != Web {
            data["brave_key_suffix"] = Value::Null;
        }
    }
}

pub(crate) async fn load(api: &Daemon, section: Section) -> Result<Value> {
    if section == Server {
        if !api.is_local() {
            return Ok(json!({"remote":true}));
        }
        let access = crate::pairing::access_status(api).await?;
        let clients = api.list("/api/v1/auth/clients").await?;
        let lan_address = crate::pairing::Route::Automatic.local_address().ok();
        let runtime = get(api, RUNTIME).await.ok();
        let info = get(api, "/api/v1/daemon/info").await.ok();
        return Ok(
            json!({"server_port":access["openai_server"]["port"].as_u64().unwrap_or(7614),
            "uptime_ms":info.as_ref().map(|i| i["uptime_ms"].clone()).unwrap_or(Value::Null),
            "enabled":access["openai_server"]["enabled"],"localhost_only":access["openai_server"]["localhost_only"],
            "require_api_key":access["openai_server"]["require_api_key"],
            "allow_insecure_remote":access["openai_server"]["allow_insecure_remote"],"access":access,
            "lan_address":lan_address,"clients":clients,
            "jit_loading":runtime.map(|r| r["jit_loading"].clone()).unwrap_or(Value::Null)}),
        );
    }
    let (settings, voice_features) = tokio::join!(get(api, section.path()), async {
        if section == Voice {
            get(api, "/api/v1/capabilities").await.ok()
        } else {
            None
        }
    });
    let mut data = settings?;
    if section.path() == RUNTIME {
        redact_brave_key(&mut data, section);
    }
    match section {
        Automations => {
            let settings = &mut data["settings"];
            settings["key_saved"] = json!(settings["notify_webhook_url"].is_string());
            settings["notify_webhook_url"].take();
            if let Ok(enriched) = get(api, "/api/v1/automations/jobs").await
                && enriched["data"].is_array()
            {
                data["jobs"] = enriched["data"].clone();
            }
        }
        Voice => {
            if let Some(caps) = voice_features {
                data["features"] = caps["features"].clone();
            }
        }
        Engine => data["hardware"] = get(api, "/api/v1/hardware").await?,
        Chat => {
            data["memory_preferences"] = get(api, "/api/v1/memories/settings")
                .await
                .unwrap_or_else(|_| json!({}));
        }
        Computer => {
            data["setup"] = get(api, "/api/v1/computer/setup")
                .await
                .unwrap_or(Value::Null);
            // The host answers this for the request's own proof, which a plain read
            // does not carry, so report what this app can actually authorize.
            if data["setup"].is_object() {
                data["setup"]["local_control"] = json!(api.has_local_control());
            }
            data["setups"] = json!(
                api.list("/api/v1/recommendations/setups")
                    .await
                    .unwrap_or_default()
            );
            if api.has_local_control()
                && cfg!(target_os = "linux")
                && (data["setup"]["os_permissions"]["display_server"] == "wayland"
                    || data["setup"]["os_permissions"]["platform"] == "wayland")
                && let Ok(guard) =
                    serde_json::to_value(crate::domains::computer::input_guard::status().await)
            {
                data["input_guard"] = guard;
            }
        }
        Mcp => data["catalog"] = get(api, "/api/v1/tools").await.unwrap_or_default()["data"].take(),
        Agent => {
            data["catalog"] = get(api, "/api/v1/agent/tools").await?["data"].take();
            data["capabilities"] = get(api, "/api/v1/agent/capabilities").await?;
        }
        _ => {}
    }
    Ok(data)
}

pub(crate) async fn default_chat(api: &Daemon) -> String {
    match get(api, RUNTIME).await {
        Ok(data) => text(&data["default_chat_model"]),
        Err(_) => String::new(),
    }
}

#[derive(Clone)]
pub enum Change {
    Settings(Section, Value, Value),
    Integration(Section, Option<Value>, Value),
    Remove(Section, String),
    Automation(Method, String, Value),
    DreamSettings(Value),
    MemoryPreference(Value),
    OpenAiServer(Value),
}

fn merge(mut current: Value, original: &Value, patch: &Value) -> Result<Value> {
    for (key, value) in patch.as_object().context("Missing changes")? {
        ensure!(
            key == "brave_api_key" || current[key] == original[key] || current[key] == *value,
            "{} changed on the host. Refresh before saving.",
            key.replace('_', " ")
        );
        current[key] = value.clone();
    }
    Ok(current)
}

pub(crate) async fn save(api: &Daemon, change: Change) -> Result<(Section, String)> {
    use Change::*;
    let section = match change {
        Settings(section, original, mut patch) => {
            let (path, body) = if section == Automations {
                ("/api/v1/automations/settings", patch)
            } else {
                if section == Web
                    && patch
                        .as_object()
                        .is_some_and(|map| map.get("brave_api_key") == Some(&Value::Null))
                {
                    checked(api.request(Method::DELETE, "/api/v1/runtime/settings/brave-key"))
                        .await?;
                    if let Some(map) = patch.as_object_mut() {
                        map.remove("brave_api_key");
                    }
                    if patch.as_object().is_some_and(|map| map.is_empty()) {
                        return Ok((section, "Settings saved".into()));
                    }
                }
                let latest = get(api, section.path()).await?;
                (section.path(), merge(latest, &original, &patch)?)
            };
            checked(api.request(Method::PUT, path).json(&body)).await?;
            section
        }
        Integration(section, original, body) => {
            let path = section.path();
            let id = segment(body["id"].as_str().context("Enter an ID")?)?;
            let list = api.list(path).await?;
            let current = list.iter().find(|v| v["id"] == id);
            ensure!(
                current == original.as_ref(),
                "This ID is already in use or the server changed. Refresh and try again."
            );
            let (method, url) = match (section, original) {
                (Skills | Mcp, None) => (Method::POST, path.into()),
                (Skills | Mcp, Some(_)) => (Method::PUT, format!("{path}/{id}")),
                (Remote, _) => (Method::PUT, path.into()),
                _ => anyhow::bail!("Invalid integration"),
            };
            checked(api.request(method, &url).json(&body)).await?;
            section
        }
        Remove(section, id) => {
            checked(api.request(
                Method::DELETE,
                &format!("{}/{}", section.path(), segment(&id)?),
            ))
            .await?;
            let message = if section == Skills {
                "Removed skill"
            } else {
                "Removed server"
            };
            return Ok((section, message.into()));
        }
        DreamSettings(patch) => {
            checked(
                api.request(Method::PUT, "/api/v1/memories/settings")
                    .json(&patch),
            )
            .await?;
            return Ok((Automations, "Dreaming settings saved".into()));
        }
        MemoryPreference(patch) => {
            checked(
                api.request(Method::PUT, "/api/v1/memories/settings")
                    .json(&patch),
            )
            .await?;
            Chat
        }
        OpenAiServer(mut settings) => {
            let jit_loading = settings
                .as_object_mut()
                .and_then(|object| object.remove("jit_loading"));
            checked(
                api.local_request("/api/v1/daemon/local-api")?
                    .json(&settings),
            )
            .await?;
            if let Some(jit_loading) = jit_loading.filter(|value| value.is_boolean()) {
                let mut runtime = get(api, RUNTIME).await?;
                runtime["jit_loading"] = jit_loading;
                checked(api.request(Method::PUT, RUNTIME).json(&runtime)).await?;
            }
            Server
        }
        Automation(method, suffix, body) => {
            for part in suffix.split('/') {
                segment(part)?;
            }
            let response = checked(
                api.request(method.clone(), &format!("{AUTOMATIONS}/{suffix}"))
                    .json(&body),
            )
            .await?;
            let raw = response.text().await.unwrap_or_default();
            let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            return Ok((Automations, automation_summary(&method, &suffix, &value)));
        }
    };
    let message = match section {
        Server => "Server settings saved and applied",
        Automations => "Automation settings saved",
        _ => "Saved",
    };
    Ok((section, message.into()))
}

fn automation_summary(method: &Method, suffix: &str, value: &Value) -> String {
    if let Some(summary) = value["summary"]
        .as_str()
        .filter(|summary| !summary.is_empty())
    {
        return summary.to_owned();
    }
    if let Some(message) = value["message"]
        .as_str()
        .filter(|message| !message.is_empty())
    {
        return message.to_owned();
    }
    match method.as_str() {
        "DELETE" => {
            if suffix.starts_with("jobs/") {
                return "Deleted scheduled task".into();
            }
            if suffix.starts_with("goals/") {
                return "Deleted goal".into();
            }
            if suffix.starts_with("agents/") {
                return "Deleted Zot".into();
            }
            "Deleted".into()
        }
        "POST" => {
            if suffix.starts_with("jobs/") && suffix.ends_with("/run") {
                return value["summary_text"]
                    .as_str()
                    .or_else(|| value["result"].as_str())
                    .filter(|text| !text.is_empty())
                    .unwrap_or("Ran scheduled task")
                    .to_owned();
            }
            if suffix.starts_with("goals/") && suffix.ends_with("/run") {
                return value["summary_text"]
                    .as_str()
                    .or_else(|| value["result"].as_str())
                    .filter(|text| !text.is_empty())
                    .unwrap_or("Ran goal check")
                    .to_owned();
            }
            if suffix.starts_with("dream/") && !suffix.ends_with("/revert") {
                let added = value["created_count"].as_u64().unwrap_or(0);
                let updated = value["updated_count"].as_u64().unwrap_or(0);
                let removed = value["deleted_count"].as_u64().unwrap_or(0);
                return value["summary"]
                    .as_str()
                    .filter(|summary| !summary.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!("Dreaming: {added} added, {updated} updated, {removed} removed.")
                    });
            }
            if suffix.starts_with("dream/history/") && suffix.ends_with("/revert") {
                return "Reverted the dream run; its memory changes were undone.".into();
            }
            if suffix.starts_with("activity/") && suffix.ends_with("/cancel") {
                return value["summary"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Cancellation requested.".into());
            }
            if suffix == "jobs" {
                return "Scheduled task created".into();
            }
            if suffix == "dream/decline" {
                return "Dreaming request declined".into();
            }
            if suffix.starts_with("agents/") && suffix.ends_with("/retire") {
                return "Zot retired".into();
            }
            if suffix.starts_with("agents/") && suffix.ends_with("/restore") {
                return "Zot restored".into();
            }
            if suffix.starts_with("agents/") && suffix.ends_with("/pause") {
                return "Zot paused".into();
            }
            if suffix.starts_with("agents/") && suffix.ends_with("/resume") {
                return "Zot resumed".into();
            }
            "Automation settings saved".into()
        }
        "PATCH" => {
            if suffix.starts_with("jobs/") {
                return "Scheduled task updated".into();
            }
            if suffix.starts_with("goals/") {
                return "Goal updated".into();
            }
            if suffix.starts_with("agents/") {
                return "Zot updated".into();
            }
            "Automation settings saved".into()
        }
        "PUT" => {
            if suffix.starts_with("access/users/") {
                return "Member access updated".into();
            }
            if suffix == "access/defaults" {
                return "Member defaults updated".into();
            }
            "Automation settings saved".into()
        }
        _ => "Automation settings saved".into(),
    }
}

// Issue a normal revocable inference client. The host keeps the hash and
// returns the secret once. No additional listener is needed for issuance.
pub(crate) async fn issue_key(api: &Daemon, name: &str) -> Result<(Value, String)> {
    ensure!(api.is_local(), "Switch to this computer to create a key");
    let name = name.trim();
    let name = if name.is_empty() { "Unnamed key" } else { name };
    let mut issued = checked(
        api.local_request("/api/v1/auth/clients")?
            .json(&json!({"name":name})),
    )
    .await?
    .json::<Value>()
    .await?;
    let key = issued["api_key"]
        .as_str()
        .context("Missing API key")?
        .to_owned();
    Ok((issued["client"].take(), key))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automation_summaries_surface_returned_results() {
        assert_eq!(
            super::automation_summary(
                &Method::POST,
                "jobs/job-1/run",
                &json!({"summary":"Checked releases","summary_text":"Checked releases"})
            ),
            "Checked releases"
        );
        assert_eq!(
            super::automation_summary(
                &Method::POST,
                "dream/run",
                &json!({"summary":"Dreaming: 1 added, 2 updated, 0 removed."})
            ),
            "Dreaming: 1 added, 2 updated, 0 removed."
        );
        assert_eq!(
            super::automation_summary(&Method::DELETE, "jobs/job-1", &json!({"deleted":true})),
            "Deleted scheduled task"
        );
        assert_eq!(
            super::automation_summary(
                &Method::POST,
                "activity/act-1/cancel",
                &json!({"summary":"Cancelled the running automation."})
            ),
            "Cancelled the running automation."
        );
        assert_eq!(
            super::automation_summary(
                &Method::POST,
                "dream/history/run-1/revert",
                &json!({"summary":"Reverted the dream run; its memory changes were undone."})
            ),
            "Reverted the dream run; its memory changes were undone."
        );
        assert_eq!(
            super::automation_summary(&Method::PUT, "settings", &json!({})),
            "Automation settings saved"
        );
    }

    #[test]
    fn only_web_settings_show_a_partial_brave_key() {
        for (section, key, suffix) in [
            (super::Web, "test-only", json!("only")),
            (super::Web, "abcd", Value::Null),
            (super::Engine, "test-only", Value::Null),
            (super::Web, "", Value::Null),
        ] {
            let mut data = json!({"brave_api_key": key});
            super::redact_brave_key(&mut data, section);
            assert!(data["brave_api_key"].is_null());
            assert_eq!(data["brave_key_suffix"], suffix);
            assert_eq!(data["key_saved"], !key.is_empty());
        }
    }

    #[test]
    fn merge_keeps_unrelated_settings_and_detects_conflicts() {
        let initial = json!({"threads":2});
        let current = json!({"threads":2,"other":"new","brave_api_key":"saved"});
        assert_eq!(
            merge(current.clone(), &initial, &json!({"threads":null})).unwrap(),
            json!({"threads":null,"other":"new","brave_api_key":"saved"})
        );
        assert!(merge(current, &json!({"threads":3}), &json!({"threads":4})).is_err());
    }
}

#[cfg(test)]
mod daemon_tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires built brazierd and loopback"]
    async fn settings_and_local_api_round_trip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bin = std::env::current_exe()?
            .ancestors()
            .map(|dir| dir.join(format!("brazierd{}", std::env::consts::EXE_SUFFIX)))
            .find(|path| path.is_file())
            .context("Build brazierd first")?;
        let api = Daemon::connect(dir.path(), &bin).await?;
        assert!(api.owns_child());
        for section in [Chat, Generate, Voice, Server, Mcp, Remote] {
            assert!(
                load(&api, section)
                    .await
                    .context(section.label())?
                    .is_object()
            );
        }
        for (section, key, value) in [
            (Engine, "threads", json!(3)),
            (Web, "web_safesearch", json!("strict")),
            (Computer, "action_settle_delay_ms", json!(317)),
            (Agent, "default_runtime_id", json!("heavy")),
            (Automations, "idle_only", json!(true)),
        ] {
            let data = load(&api, section).await?;
            if section == Engine {
                assert!(data["hardware"]["targets"].is_array());
            }
            if section == Agent {
                assert!(
                    data["catalog"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|tool| tool["power_tool"] == true)
                );
            }
            save(&api, Change::Settings(section, data, json!({(key):value})))
                .await
                .context(key)?;
            let data = load(&api, section).await?;
            let current = if section == Automations {
                &data["settings"]
            } else {
                &data
            };
            assert_eq!(current[key], value, "{key}");
        }
        assert_eq!(load(&api, Engine).await?["threads"], 3);
        let web = load(&api, Web).await?;
        save(
            &api,
            Change::Settings(Web, web, json!({"brave_api_key":"test-only"})),
        )
        .await?;
        let web = load(&api, Web).await?;
        assert_eq!(web["key_saved"], true);
        assert_eq!(web["brave_key_suffix"], "only");
        assert!(web["brave_api_key"].is_null());

        save(
            &api,
            Change::DreamSettings(json!({"dreaming":"ask","dream_interval_days":12})),
        )
        .await?;
        let overview = load(&api, Automations).await?;
        assert_eq!(overview["memory_preference"]["dreaming"], "ask");
        assert_eq!(overview["memory_preference"]["dream_interval_days"], 12);
        let job = json!({"name":"Daily review","prompt":"Review activity","model":"test",
            "schedule_kind":"daily","daily_hour":12,"daily_minute":5,"enabled":false,"allowed_tools":[]});
        save(&api, Change::Automation(Method::POST, "jobs".into(), job)).await?;
        let data = load(&api, Automations).await?;
        let new_job = &data["jobs"][0];
        assert_eq!(new_job["name"], "Daily review");
        let path = format!("jobs/{}", text(&new_job["id"]));
        save(
            &api,
            Change::Automation(Method::PATCH, path.clone(), json!({"daily_hour":15})),
        )
        .await?;
        assert_eq!(load(&api, Automations).await?["jobs"][0]["daily_hour"], 15);
        save(&api, Change::Automation(Method::DELETE, path, json!({}))).await?;
        assert_eq!(load(&api, Automations).await?["jobs"], json!([]));
        for (section, body) in [
            (
                Mcp,
                json!({"id":"local","name":"Offline","command":"unused","args":["--a","two words"],"enabled":false}),
            ),
            (
                Remote,
                json!({"id":"local","label":"Offline","base_url":"http://127.0.0.1:12345","enabled":false}),
            ),
        ] {
            save(&api, Change::Integration(section, None, body.clone())).await?;
            let original = load(&api, section).await?["data"][0].clone();
            assert_eq!(original["id"], "local");
            assert!(
                save(&api, Change::Integration(section, None, body.clone()))
                    .await
                    .is_err()
            );
            save(&api, Change::Integration(section, Some(original), body)).await?;
            save(&api, Change::Remove(section, "local".into())).await?;
        }

        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let client = reqwest::Client::builder().no_proxy().build()?;
        let url = format!("http://127.0.0.1:{port}/v1/models");
        let configure = |enabled, localhost_only, require_api_key, port| {
            Change::OpenAiServer(json!({"enabled":enabled,"localhost_only":localhost_only,
                "require_api_key":require_api_key,"port":port}))
        };
        assert_eq!(load(&api, Server).await?["enabled"], false);
        save(&api, configure(true, true, true, port)).await?;
        assert!(!client.get(&url).send().await?.status().is_success());
        let (device, key) = issue_key(&api, "Test client").await?;
        let management = client
            .get(format!("http://127.0.0.1:{port}/api/v1/daemon/info"))
            .bearer_auth(&key)
            .send()
            .await?;
        assert_eq!(management.status(), reqwest::StatusCode::NOT_FOUND);
        assert_eq!(device["scopes"], json!(["inference"]));
        let request = || client.get(&url).bearer_auth(&key);
        assert!(request().send().await?.status().is_success());
        let access = crate::pairing::access_status(&api).await?;
        assert_eq!(access["listening"], false);
        assert_eq!(access["local_api_port"], port);
        let occupied = std::net::TcpListener::bind("127.0.0.1:0")?;
        assert!(
            save(
                &api,
                configure(true, true, true, occupied.local_addr()?.port())
            )
            .await
            .is_err()
        );
        assert!(request().send().await?.status().is_success());
        assert!(
            save(&api, configure(true, false, false, port))
                .await
                .is_err()
        );
        assert!(!client.get(&url).send().await?.status().is_success());
        save(&api, configure(true, true, false, port)).await?;
        let settings = load(&api, Server).await?;
        assert_eq!(settings["require_api_key"], false);
        assert_eq!(settings["localhost_only"], true);
        assert!(client.get(&url).send().await?.status().is_success());
        assert_eq!(
            client
                .get(&url)
                .header("X-Forwarded-For", "192.0.2.1")
                .send()
                .await?
                .status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        // Without a key, only the model endpoints are served: the management
        // API would otherwise answer any local page as the owner.
        assert_eq!(
            client
                .get(format!("http://127.0.0.1:{port}/api/v1/daemon/info"))
                .send()
                .await?
                .status(),
            reqwest::StatusCode::NOT_FOUND
        );
        drop(api);
        let api = Daemon::connect(dir.path(), &bin).await?;
        assert_eq!(load(&api, Server).await?["require_api_key"], false);
        assert!(client.get(&url).send().await?.status().is_success());
        save(&api, configure(true, true, true, port)).await?;
        assert!(!client.get(&url).send().await?.status().is_success());
        assert!(request().send().await?.status().is_success());
        let network_port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        save(&api, configure(true, false, true, network_port)).await?;
        let other_port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        save(&api, configure(true, false, true, other_port)).await?;
        assert_eq!(load(&api, Server).await?["access"]["port"], other_port);
        save(&api, configure(true, true, true, port)).await?;
        checked(api.request(
            Method::DELETE,
            &format!("/api/v1/auth/clients/{}", text(&device["id"])),
        ))
        .await?;
        assert!(!request().send().await?.status().is_success());
        save(&api, configure(false, true, true, port)).await?;
        assert!(request().send().await.is_err());
        save(&api, configure(true, false, true, port)).await?;
        assert_eq!(load(&api, Server).await?["access"]["listening"], true);
        api.access(false).await?;
        assert_eq!(load(&api, Server).await?["enabled"], true);
        save(&api, configure(false, false, true, port)).await?;
        drop(api);
        let api = Daemon::connect(dir.path(), &bin).await?;
        let settings = load(&api, Server).await?;
        assert_eq!(settings["enabled"], false);
        assert_eq!(settings["access"]["listening"], false);
        Ok(())
    }
}
