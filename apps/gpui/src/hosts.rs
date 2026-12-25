use super::*;
use crate::daemon::{Daemon, checked};
use crate::settings::Section;
use crate::shell::Entry;
use pairing::Profile;
use reqwest::Method;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HostState {
    #[default]
    Unknown,
    Probing,
    Connected,
    Restarted,
    IdentityChanged,
    Unauthorized,
    Unreachable,
}

impl HostState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Not checked",
            Self::Probing => "Checking…",
            Self::Connected => "Online",
            Self::Restarted => "Restarted",
            Self::IdentityChanged => "Identity changed",
            Self::Unauthorized => "Access denied",
            Self::Unreachable => "Unreachable",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Connected => Tone::Success,
            Self::Restarted | Self::Probing => Tone::Warning,
            Self::IdentityChanged | Self::Unauthorized | Self::Unreachable => Tone::Danger,
            Self::Unknown => Tone::Neutral,
        }
    }

    pub fn is_problem(self) -> bool {
        matches!(
            self,
            Self::IdentityChanged | Self::Unauthorized | Self::Unreachable | Self::Restarted
        )
    }
}

/// Parsed result of `/api/v1/daemon/ping` (or `/api/v1/auth/session`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostHealth {
    pub state: HostState,
    pub checked_at: Option<i64>,
    pub identity: Option<String>,
    pub version: Option<String>,
    pub uptime_ms: Option<u64>,
    pub boot_id: Option<String>,
    pub user: Option<String>,
    pub role: Option<String>,
    pub scopes: Vec<String>,
    pub can_manage: bool,
    pub can_use_agent: bool,
    pub can_use_computer: bool,
    pub advice: Option<String>,
    pub warnings: Vec<String>,
    pub raw_error: Option<String>,
}

impl HostHealth {
    pub fn from_payload(value: &Value) -> Self {
        let daemon = &value["daemon"];
        let access = &value["access"];
        let user = &value["user"];
        let identity = [
            "display_name",
            "custom_name",
            "computer_name",
            "instance_id",
        ]
        .iter()
        .find_map(|key| daemon[*key].as_str().filter(|s| !s.trim().is_empty()))
        .map(str::to_owned);
        let scopes = ["allowed_scopes", "scopes"]
            .iter()
            .find_map(|key| access[*key].as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let warnings = access["warnings"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|warning| {
                        warning["message"]
                            .as_str()
                            .or_else(|| warning.as_str())
                            .map(str::to_owned)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let restarted = value["restarted"] == true || value["status"] == "restarted";
        let advice = value["advice"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                restarted.then(|| {
                    "The host restarted since this session connected. Active runs and jobs may have been interrupted."
                        .into()
                })
            });
        let can_manage = access["can_manage"]
            .as_bool()
            .or_else(|| value["can_manage"].as_bool())
            .unwrap_or(false);
        let can_use_agent = access["can_use_agent"].as_bool().unwrap_or(false);
        let can_use_computer = access["can_use_computer"].as_bool().unwrap_or(false);
        let role = access["role"]
            .as_str()
            .or_else(|| user["role"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let user_name = user["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Self {
            state: if restarted {
                HostState::Restarted
            } else {
                HostState::Connected
            },
            checked_at: Some(now_unix_secs()),
            identity,
            version: value["version"].as_str().map(str::to_owned),
            uptime_ms: value["uptime_ms"].as_u64(),
            boot_id: value["boot_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            user: user_name,
            role,
            scopes,
            can_manage,
            can_use_agent,
            can_use_computer,
            advice,
            warnings,
            raw_error: None,
        }
    }

    pub fn failure(state: HostState, raw: impl Into<String>) -> Self {
        let raw = raw.into();
        Self {
            state,
            checked_at: Some(now_unix_secs()),
            advice: Some(humanize_error(&raw)),
            raw_error: Some(raw),
            ..Default::default()
        }
    }

    pub fn probing(previous: Option<&HostHealth>) -> Self {
        previous
            .cloned()
            .map(|mut health| {
                health.raw_error = None;
                health
            })
            .unwrap_or_default()
    }
}

pub fn classify_probe_error(raw: &str) -> HostState {
    let lower = raw.to_lowercase();
    if lower.contains("different identity")
        || lower.contains("identity_changed")
        || lower.contains("unexpected host identity")
    {
        return HostState::IdentityChanged;
    }
    if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("revoked")
        || lower.contains("api key")
        || lower.contains("missing scope")
        || lower.contains("invalid key")
    {
        return HostState::Unauthorized;
    }
    HostState::Unreachable
}

async fn ping(
    api: &Daemon,
    expected_boot_id: Option<&str>,
    expected_instance_id: Option<&str>,
) -> std::result::Result<Value, String> {
    let mut query = Vec::new();
    if let Some(id) = expected_boot_id.filter(|id| !id.is_empty()) {
        query.push(("expected_boot_id", id));
    }
    if let Some(id) = expected_instance_id.filter(|id| !id.is_empty()) {
        query.push(("expected_instance_id", id));
    }
    let mut request = api
        .request(Method::GET, "/api/v1/daemon/ping")
        .timeout(Duration::from_secs(10));
    if !query.is_empty() {
        request = request.query(&query);
    }
    let response = checked(request)
        .await
        .map_err(|error| format!("{error:#}"))?;
    response
        .json::<Value>()
        .await
        .map_err(|error| format!("{error:#}"))
}

async fn probe_saved(
    id: &str,
    expected_boot_id: Option<&str>,
) -> std::result::Result<Value, String> {
    let connected = pairing::reconnect(id)
        .await
        .map_err(|error| format!("{error:#}"))?;
    ping(
        &connected.daemon,
        expected_boot_id,
        connected
            .profile
            .as_ref()
            .and_then(|profile| profile.daemon_instance_id.as_deref()),
    )
    .await
    .map_err(|error| format!("{error:#}"))
}

async fn probe_session(api: &Daemon, path: &str) -> std::result::Result<Value, String> {
    let response = checked(
        api.request(Method::GET, path)
            .timeout(Duration::from_secs(10)),
    )
    .await
    .map_err(|error| format!("{error:#}"))?;
    response
        .json::<Value>()
        .await
        .map_err(|error| format!("{error:#}"))
}

#[derive(Default)]
pub struct Hosts {
    pub current: Option<Profile>,
    pub saved: Vec<Profile>,
    pub switching: bool,
    loading: bool,
    pub error: Option<String>,
    pub health: HashMap<String, HostHealth>,
    pub access: Value,
    pub selected: usize,
    pub probe_generation: u64,
}

const LOCAL: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This computer"
};

pub(crate) fn local_health_key() -> String {
    "local".into()
}

pub(crate) fn profile_health_key(id: &str) -> String {
    format!("profile:{id}")
}

fn active_unsaved_key() -> String {
    "active".into()
}

#[derive(Clone)]
pub(crate) struct HostOption {
    pub index: usize,
    pub key: String,
    pub name: String,
    pub origin: Option<String>,
    pub selected: bool,
    pub profile_id: Option<String>,
    pub profile: Option<Profile>,
    pub local: bool,
}

impl Hosts {
    fn selected(&self, profile: &Profile) -> bool {
        self.current
            .as_ref()
            .is_some_and(|p| p.id == profile.id && p.origin == profile.origin)
    }
}

impl Desktop {
    pub fn host_name(&self) -> &str {
        if self.host == "This computer" {
            LOCAL
        } else if let Some(profile) = &self.hosts.current {
            &profile.name
        } else {
            &self.host
        }
    }

    pub(crate) fn active_health_key(&self) -> String {
        if self.host == "This computer" {
            local_health_key()
        } else if let Some(profile) = &self.hosts.current {
            profile_health_key(&profile.id)
        } else {
            active_unsaved_key()
        }
    }

    pub(crate) fn active_health(&self) -> Option<&HostHealth> {
        self.hosts.health.get(&self.active_health_key())
    }

    pub fn rename_saved_host(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            self.connections.error = Some("Enter a host name.".into());
            cx.notify();
            return;
        }
        let work_id = id.clone();
        let work = self.runtime.spawn(async move {
            let profile = pairing::rename_profile(&work_id, &name).await?;
            anyhow::Ok(profile)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| match result {
                Ok(profile) => {
                    if let Some(saved) = v.hosts.saved.iter_mut().find(|p| p.id == id) {
                        *saved = profile.clone();
                    }
                    if v.hosts.current.as_ref().is_some_and(|p| p.id == id) {
                        v.hosts.current = Some(profile.clone());
                    }
                    if v.host == profile.origin {
                        v.host = profile.origin.clone();
                    }
                    v.notice = format!("Renamed host to {}.", profile.name);
                    v.connections.error = None;
                    cx.notify();
                }
                Err(error) => {
                    v.connections.error = Some(format!("{error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn clear_saved_key(&mut self, id: String, cx: &mut Context<Self>) {
        let work_id = id.clone();
        let work = self.runtime.spawn(async move {
            let profile = pairing::clear_api_key(&work_id).await?;
            anyhow::Ok(profile)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| match result {
                Ok(profile) => {
                    if let Some(saved) = v.hosts.saved.iter_mut().find(|p| p.id == id) {
                        *saved = profile.clone();
                    }
                    if v.hosts.current.as_ref().is_some_and(|p| p.id == id) {
                        v.hosts.current = Some(profile);
                    }
                    v.connections.confirm = None;
                    v.connections.error = None;
                    v.notice =
                        "Cleared the saved API key for this host. The host profile was kept."
                            .into();
                    cx.notify();
                }
                Err(error) => {
                    v.connections.error =
                        Some(format!("Could not clear the saved key · {error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn open_connections(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.picker != Some(Picker::Connections) {
            self.picker = Some(Picker::Connections);
            self.underlying_connections = Some(std::mem::replace(
                &mut self.connections,
                connections::Connections::new(w, cx),
            ));
        }
        self.connections.name.read(cx).focus_handle(cx).focus(w, cx);
        cx.notify();
    }

    pub fn restore_connections(&mut self) {
        if let Some(form) = self.underlying_connections.take() {
            self.connections = form;
        }
    }

    pub fn open_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_return = window.focused(cx);
        self.picker = Some(Picker::Hosts);
        self.overlay_focus.focus(window, cx);
        self.hosts.error = None;
        let options = self.host_options();
        self.hosts.selected = options
            .iter()
            .position(|option| option.selected)
            .unwrap_or(0);
        self.refresh_hosts(cx);
        self.probe_hosts(cx);
        cx.notify();
    }

    // Reading the OS credential store must not take over the current page, clear a draft
    // or compete with a streaming request on the session worker.
    pub fn refresh_hosts(&mut self, cx: &mut Context<Self>) {
        if self.hosts.loading {
            return;
        }
        self.hosts.loading = true;
        self.hosts.error = None;
        let profiles = self.runtime.spawn(pairing::saved());
        cx.spawn(async move |this, cx| {
            let result = profiles
                .await
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let _ = this.update(cx, |v, cx| {
                v.hosts.loading = false;
                match result {
                    Ok(profiles) => v.hosts.saved = profiles,
                    Err(e) => {
                        v.hosts.saved.clear();
                        v.hosts.error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Fetch the active host's access snapshot so Manage can hide admin-only
    /// entries without waiting for the host popover to open.
    pub fn probe_active_access(&mut self, cx: &mut Context<Self>) {
        let Some(api) = self.queue_client.as_ref().map(|client| client.api()) else {
            return;
        };
        let api = api.background_client();
        let generation = self.connection_generation;
        let key = self.active_health_key();
        let probe = self.hosts.probe_generation;
        let had_health = self.hosts.health.contains_key(&key);
        if !had_health {
            self.hosts
                .health
                .insert(key.clone(), HostHealth::probing(None));
        }
        let handle = self
            .runtime
            .spawn(async move { probe_session(&api, "/api/v1/auth/session").await });
        cx.spawn(async move |this, cx| {
            let result = handle
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = this.update(cx, |view, cx| {
                if view.connection_generation != generation || view.hosts.probe_generation != probe
                {
                    return;
                }
                match result {
                    Ok(payload) => {
                        view.hosts.access = payload.get("access").cloned().unwrap_or(Value::Null);
                        view.hosts
                            .health
                            .insert(key.clone(), HostHealth::from_payload(&payload));
                    }
                    Err(error) => {
                        let raw = format!("{error:#}");
                        let state = classify_probe_error(&raw);
                        view.hosts
                            .health
                            .insert(key.clone(), HostHealth::failure(state, raw));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn probe_hosts(&mut self, cx: &mut Context<Self>) {
        self.hosts.probe_generation = self.hosts.probe_generation.wrapping_add(1);
        let probe = self.hosts.probe_generation;
        let active_key = self.active_health_key();
        let active_generation = self.connection_generation;
        let previous_active_boot = self
            .hosts
            .health
            .get(&active_key)
            .and_then(|health| health.boot_id.clone());
        if let Some(health) = self.hosts.health.get_mut(&active_key) {
            health.state = HostState::Probing;
            health.raw_error = None;
        } else {
            self.hosts.health.insert(
                active_key.clone(),
                HostHealth {
                    state: HostState::Probing,
                    ..Default::default()
                },
            );
        }
        if let Some(api) = self.queue_client.as_ref().map(|client| client.api()) {
            let api = api.background_client();
            let key = active_key.clone();
            let expected_boot = previous_active_boot.clone();
            let expected_instance = self
                .hosts
                .current
                .as_ref()
                .and_then(|profile| profile.daemon_instance_id.clone());
            let handle = self.runtime.spawn(async move {
                ping(&api, expected_boot.as_deref(), expected_instance.as_deref()).await
            });
            cx.spawn(async move |this, cx| {
                let result = handle
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result);
                let _ = this.update(cx, |view, cx| {
                    if view.hosts.probe_generation != probe
                        || view.connection_generation != active_generation
                    {
                        return;
                    }
                    match result {
                        Ok(payload) => {
                            view.hosts.access =
                                payload.get("access").cloned().unwrap_or(Value::Null);
                            view.hosts
                                .health
                                .insert(key.clone(), HostHealth::from_payload(&payload));
                        }
                        Err(error) => {
                            let raw = format!("{error:#}");
                            let state = classify_probe_error(&raw);
                            view.hosts
                                .health
                                .insert(key.clone(), HostHealth::failure(state, raw));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.hosts.health.insert(
                active_key.clone(),
                HostHealth::failure(HostState::Unreachable, "No active connection to this host."),
            );
        }
        for profile in self.hosts.saved.clone() {
            let key = profile_health_key(&profile.id);
            if key == active_key && self.queue_client.is_some() {
                continue;
            }
            let previous_boot = self
                .hosts
                .health
                .get(&key)
                .and_then(|health| health.boot_id.clone());
            self.hosts.health.insert(
                key.clone(),
                HostHealth {
                    state: HostState::Probing,
                    ..Default::default()
                },
            );
            let id = profile.id.clone();
            let handle = self
                .runtime
                .spawn(async move { probe_saved(&id, previous_boot.as_deref()).await });
            cx.spawn(async move |this, cx| {
                let result = handle
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result);
                let _ = this.update(cx, |view, cx| {
                    if view.hosts.probe_generation != probe {
                        return;
                    }
                    match result {
                        Ok(payload) => {
                            view.hosts
                                .health
                                .insert(key.clone(), HostHealth::from_payload(&payload));
                        }
                        Err(error) => {
                            let state = classify_probe_error(&error);
                            view.hosts
                                .health
                                .insert(key.clone(), HostHealth::failure(state, error));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn probe_host_key(
        &mut self,
        key: String,
        profile_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let probe = self.hosts.probe_generation;
        let previous_boot = self
            .hosts
            .health
            .get(&key)
            .and_then(|health| health.boot_id.clone());
        let expected_instance = self
            .hosts
            .current
            .as_ref()
            .and_then(|profile| profile.daemon_instance_id.clone());
        self.hosts.health.insert(
            key.clone(),
            HostHealth {
                state: HostState::Probing,
                ..Default::default()
            },
        );
        if let Some(id) = profile_id {
            let health_key = key.clone();
            let handle = self
                .runtime
                .spawn(async move { probe_saved(&id, previous_boot.as_deref()).await });
            cx.spawn(async move |this, cx| {
                let result = handle
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result);
                let _ = this.update(cx, |view, cx| {
                    if view.hosts.probe_generation != probe {
                        return;
                    }
                    match result {
                        Ok(payload) => {
                            if health_key == view.active_health_key() {
                                view.hosts.access =
                                    payload.get("access").cloned().unwrap_or(Value::Null);
                            }
                            view.hosts
                                .health
                                .insert(health_key.clone(), HostHealth::from_payload(&payload));
                        }
                        Err(error) => {
                            let state = classify_probe_error(&error);
                            view.hosts
                                .health
                                .insert(health_key.clone(), HostHealth::failure(state, error));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else if let Some(api) = self
            .queue_client
            .as_ref()
            .map(|client| client.api())
            .filter(|api| key != local_health_key() || api.is_local())
        {
            let api = api.background_client();
            let health_key = key.clone();
            let handle = self.runtime.spawn(async move {
                ping(&api, previous_boot.as_deref(), expected_instance.as_deref()).await
            });
            cx.spawn(async move |this, cx| {
                let result = handle
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result);
                let _ = this.update(cx, |view, cx| {
                    if view.hosts.probe_generation != probe {
                        return;
                    }
                    match result {
                        Ok(payload) => {
                            view.hosts
                                .health
                                .insert(health_key.clone(), HostHealth::from_payload(&payload));
                        }
                        Err(error) => {
                            let raw = format!("{error:#}");
                            let state = classify_probe_error(&raw);
                            view.hosts
                                .health
                                .insert(health_key.clone(), HostHealth::failure(state, raw));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.hosts.health.insert(
                key,
                HostHealth::failure(HostState::Unreachable, "No active connection to this host."),
            );
        }
        cx.notify();
    }

    pub(crate) fn host_options(&self) -> Vec<HostOption> {
        let local = self.host == "This computer";
        let mut options = vec![HostOption {
            index: 0,
            key: local_health_key(),
            name: LOCAL.to_owned(),
            origin: None,
            selected: local,
            profile_id: None,
            profile: None,
            local: true,
        }];
        let any_saved_selected = self.hosts.saved.iter().any(|p| self.hosts.selected(p));
        if !local && !any_saved_selected {
            options.push(HostOption {
                index: 1,
                key: active_unsaved_key(),
                name: self.host_name().to_owned(),
                origin: Some(self.host.clone()),
                selected: true,
                profile_id: None,
                profile: self.hosts.current.clone(),
                local: false,
            });
        }
        for (i, profile) in self.hosts.saved.iter().enumerate() {
            options.push(HostOption {
                index: i + 2,
                key: profile_health_key(&profile.id),
                name: profile.name.clone(),
                origin: Some(profile.origin.clone()),
                selected: self.hosts.selected(profile),
                profile_id: Some(profile.id.clone()),
                profile: Some(profile.clone()),
                local: false,
            });
        }
        options
    }

    pub(crate) fn move_host_selection(&mut self, up: bool) {
        let count = self.host_options().len();
        if count == 0 {
            self.hosts.selected = 0;
            return;
        }
        let last = count - 1;
        self.hosts.selected = match (up, self.hosts.selected.min(last)) {
            (true, 0) => last,
            (false, i) if i == last => 0,
            (true, i) => i - 1,
            (false, i) => i + 1,
        };
    }

    pub(crate) fn activate_selected_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self
            .host_options()
            .get(self.hosts.selected)
            .map(|option| option.index)
            .unwrap_or(0);
        self.activate_host(index, window, cx);
    }

    pub(crate) fn activate_host(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(option) = self
            .host_options()
            .into_iter()
            .find(|option| option.index == index)
        else {
            return;
        };
        if self.busy {
            return;
        }
        let remote = option.origin.is_some();
        let current = option.selected
            && ((self.picker == Some(Picker::Hosts)
                && self.sync_error.is_none()
                && (self.queue_client.is_some() || self.status.is_empty()))
                || (remote && option.profile_id.is_none()));
        let quick = self.picker == Some(Picker::Hosts);
        if current {
            if quick {
                self.dismiss_picker(window, cx);
            }
            return;
        }
        let job = match &option.profile_id {
            Some(id) => Job::Work(Command::Reconnect(id.clone())),
            None if option.local => Job::Connect(None),
            None => Job::Connect(None),
        };
        if self.has_unsaved_edits(cx) {
            let guard = match &option.profile_id {
                Some(id) => Job::Work(Command::Reconnect(id.clone())),
                None => Job::Connect(None),
            };
            if self.guard_host_job(guard, window, cx) {
                return;
            }
        }
        self.start(job);
        if quick && self.busy {
            self.picker = Some(Picker::Hosts);
            self.overlay_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn host_row(&self, option: &HostOption, highlighted: bool, cx: &Context<Self>) -> Button {
        let health = self
            .hosts
            .health
            .get(&option.key)
            .cloned()
            .unwrap_or_default();
        let remote = option.origin.is_some();
        let state = if health.state == HostState::Unknown && option.selected {
            if self.queue_client.is_some() && self.sync_error.is_none() {
                HostState::Connected
            } else if self.busy {
                HostState::Probing
            } else {
                HostState::Unreachable
            }
        } else {
            health.state
        };
        let status_line = match state {
            HostState::Connected if health.user.is_some() || health.role.is_some() => {
                let mut parts = vec![];
                if let Some(user) = &health.user {
                    parts.push(user.clone());
                }
                if let Some(role) = &health.role {
                    parts.push(role.clone());
                }
                format!("{} · {}", state.label(), parts.join(" · "))
            }
            HostState::Connected => state.label().to_owned(),
            HostState::Unknown => String::new(),
            HostState::Unreachable if !remote && option.selected && self.busy => {
                "Connecting…".into()
            }
            other => other.label().to_owned(),
        };
        let status_tone = if state == HostState::Connected && self.busy && option.selected {
            Tone::Warning
        } else {
            state.tone()
        };
        let label = if status_line.is_empty() {
            option.name.clone()
        } else {
            format!("{}, {}", option.name, status_line)
        };
        let mut button = crate::ember::button(("host-option", option.index))
            .ghost()
            .cursor_pointer()
            .w_full()
            .h_auto()
            .min_h(px(44.))
            .py(px(space::XS))
            .px_2()
            .flex_shrink_0()
            .disabled(self.busy)
            .toggled(option.selected)
            .accessibility_label(label)
            .tooltip(match (&health.advice, &option.origin) {
                (Some(advice), _) => format!("{} · {}", option.name, advice),
                (None, Some(origin)) => format!("{} · {}", option.name, origin),
                (None, None) => option.name.clone(),
            })
            .when(highlighted, |b| b.border_1().border_color(cx.theme().ring))
            .child(div().size(px(7.)).rounded_full().flex_shrink_0().bg(
                if status_line.is_empty() {
                    cx.theme().muted_foreground
                } else {
                    crate::ember::tone_color(status_tone, cx)
                },
            ))
            .child(Icon::new(if remote { Glyph::Cloud } else { Glyph::Monitor }).small())
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .gap(px(space::HAIR))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .child(option.name.clone()),
                    )
                    .when_some(option.origin.clone(), |d, origin| {
                        d.child(
                            crate::ember::middle_ellipsis(
                                ("host-origin", option.index),
                                origin.trim_start_matches("https://").to_owned(),
                                cx,
                            )
                            .text_size(px(type_scale::CAPTION))
                            .text_color(cx.theme().muted_foreground)
                            .line_height(relative(1.4)),
                        )
                    })
                    .when(!status_line.is_empty(), |d| {
                        d.child(
                            div()
                                .truncate()
                                .text_size(px(type_scale::CAPTION))
                                .text_color(crate::ember::tone_color(status_tone, cx))
                                .child(status_line.clone()),
                        )
                    }),
            )
            .when(
                self.picker != Some(Picker::Hosts) && !(remote && option.profile_id.is_none()),
                |b| {
                    b.child(caption(
                        if option.selected {
                            match state {
                                HostState::Unreachable | HostState::Unauthorized => "Reconnect",
                                _ => "Reconnect",
                            }
                        } else {
                            "Connect"
                        },
                        cx,
                    ))
                },
            )
            .when(option.selected, |b| {
                b.bg(cx.theme().accent).child(
                    Icon::new(Glyph::Check)
                        .small()
                        .text_color(cx.theme().primary),
                )
            });
        if let Some(HostHealth {
            state: HostState::Restarted,
            ..
        }) = self.hosts.health.get(&option.key)
        {
            button =
                button.child(crate::ember::badge("Restarted", Tone::Warning, cx).flex_shrink_0());
        }
        button
    }

    fn host_context_menu(
        &self,
        pos: usize,
        option: HostOption,
        content: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let weak = cx.weak_entity();
        let menu_option = option.clone();
        let in_popover = self.picker == Some(Picker::Hosts);
        div()
            .id(("host-menu", option.index))
            .flex()
            .flex_shrink_0()
            .min_w_0()
            .when(in_popover, |d| d.w(px(248.)))
            .when(!in_popover, |d| d.w_full())
            .when(in_popover, |d| {
                d.on_mouse_move(cx.listener(move |v, _, _, cx| {
                    if v.hosts.selected != pos {
                        v.hosts.selected = pos;
                        cx.notify();
                    }
                }))
            })
            .context_menu(move |menu, _, _| {
                let o = menu_option.clone();
                let selected = o.selected;
                let is_current = selected
                    && ((o.origin.is_some() && o.profile_id.is_none())
                        || (o.local && o.origin.is_none()));
                let switch_label = if is_current {
                    "Connected"
                } else if o.profile_id.is_some() {
                    if selected {
                        "Reconnect to Host"
                    } else {
                        "Switch to Host"
                    }
                } else if o.local {
                    "Switch to This Computer"
                } else {
                    "Reconnect to Host"
                };
                let mut items = vec![
                    PopupMenuItem::new(switch_label)
                        .disabled(is_current)
                        .on_click({
                            let weak = weak.clone();
                            let index = o.index;
                            move |_, window, cx| {
                                let _ = weak.update(cx, |view, cx| {
                                    view.activate_host(index, window, cx);
                                });
                            }
                        }),
                ];
                items.push(PopupMenuItem::new("Test Connection").on_click({
                    let weak = weak.clone();
                    let key = o.key.clone();
                    let profile_id = o.profile_id.clone();
                    move |_, _, cx| {
                        let _ = weak.update(cx, |view, cx| {
                            view.probe_host_key(key.clone(), profile_id.clone(), cx);
                        });
                    }
                }));
                if let Some(profile) = o.profile.clone() {
                    let id = profile.id.clone();
                    let edit_profile = profile.clone();
                    items.push(PopupMenuItem::new("Edit Host in Connections…").on_click({
                        let weak = weak.clone();
                        move |_, window, cx| {
                            let edit_profile = edit_profile.clone();
                            let _ = weak.update(cx, |view, cx| {
                                view.open_connections(window, cx);
                                view.connections.edit(Some(&edit_profile), window, cx);
                            });
                        }
                    }));
                    if profile.has_key {
                        items.push(PopupMenuItem::new("Clear Saved API Key…").on_click({
                            let weak = weak.clone();
                            let id = id.clone();
                            move |_, window, cx| {
                                let id = id.clone();
                                let _ = weak.update(cx, |view, cx| {
                                    view.pending_confirm =
                                        Some(crate::ConfirmAction::ClearHostKey { id });
                                    view.confirm_focus.open(true, window, cx);
                                    cx.notify();
                                });
                            }
                        }));
                    }
                    items.push(PopupMenuItem::separator());
                    let forget_name = profile.name.clone();
                    items.push(
                        PopupMenuItem::new("Forget Host…")
                            .danger()
                            .disabled(selected)
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    let id = id.clone();
                                    let forget_name = forget_name.clone();
                                    let answer = window.prompt(
                                        PromptLevel::Warning,
                                        "Forget saved host?",
                                        Some(&format!(
                                            "Remove {forget_name} and any saved credentials for it from this device?"
                                        )),
                                        &[
                                            PromptButton::Cancel("Cancel".into()),
                                            PromptButton::Other("Forget Host".into()),
                                        ],
                                        cx,
                                    );
                                    let weak = weak.clone();
                                    cx.spawn(async move |cx| {
                                        if answer.await == Ok(1) {
                                            let _ = weak.update(cx, |view, cx| {
                                                view.hosts.saved.retain(|p| p.id != id);
                                                view.start(Job::Work(Command::Forget(id.clone())));
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                }
                            }),
                    );
                } else if o.local {
                    items.push(PopupMenuItem::new("Manage Connections…").on_click({
                        let weak = weak.clone();
                        move |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| {
                                view.open_connections(window, cx);
                            });
                        }
                    }));
                }
                let mut menu = menu;
                for item in items {
                    menu = menu.item(item);
                }
                menu
            })
            .child(content)
            .into_any_element()
    }

    pub fn host_list(&self, cx: &Context<Self>) -> Div {
        let options = self.host_options();
        let mut rows = column()
            .id("host-list")
            .when(self.picker == Some(Picker::Hosts), |d| d.w(px(248.)))
            .when(self.picker != Some(Picker::Hosts), |d| d.w_full())
            .overflow_y_scroll()
            .max_h(px(260.))
            .gap(px(2.));
        let hosts_picker = self.picker == Some(Picker::Hosts);
        for (pos, option) in options.iter().enumerate() {
            let highlighted = hosts_picker && self.hosts.selected == pos;
            let button = self.host_row(option, highlighted, cx);
            let button_el = button.on_click(cx.listener({
                let index = option.index;
                move |v, _, w, cx| {
                    v.hosts.selected = pos;
                    v.activate_host(index, w, cx);
                }
            }));
            let content = button_el.into_any_element();
            if let Some(profile) = (!hosts_picker).then_some(option.profile.as_ref()).flatten() {
                let i = option.index.saturating_sub(2);
                let action = self.profile_actions(i, profile, option.selected, cx);
                rows = rows.child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .w_full()
                        .child(div().flex_1().min_w_0().child(self.host_context_menu(
                            pos,
                            option.clone(),
                            content,
                            cx,
                        )))
                        .child(action),
                );
            } else {
                rows = rows.child(self.host_context_menu(pos, option.clone(), content, cx));
            }
        }
        column()
            .when(self.picker == Some(Picker::Hosts), |d| d.w(px(248.)))
            .when(self.picker != Some(Picker::Hosts), |d| d.w_full())
            .gap_1()
            .child(rows)
            .when(self.hosts.loading, |d| {
                d.child(
                    row()
                        .gap_2()
                        .items_center()
                        .px_1()
                        .child(ember::spinner(cx))
                        .child(caption("Loading saved hosts…", cx)),
                )
            })
            .when_some(self.hosts.error.as_ref(), |d, err| {
                d.child(notice(&humanize_error(err), cx))
            })
    }

    fn active_health_card(&self, cx: &Context<Self>) -> Div {
        let key = self.active_health_key();
        let health = self.hosts.health.get(&key).cloned().unwrap_or_default();
        let state = health.state;
        let host = self.host_name().to_owned();
        let remote_id = self
            .hosts
            .current
            .as_ref()
            .map(|profile| profile.id.clone());
        let checked = health
            .checked_at
            .map(|at| format!("Checked {}", relative_time(at, now_unix_secs())))
            .unwrap_or_default();
        let uptime = health
            .uptime_ms
            .map(|ms| format!("up {}", format_elapsed(Duration::from_millis(ms))));
        let mut card = column()
            .w(px(248.))
            .min_w_0()
            .gap(px(space::XS))
            .px(px(space::SM))
            .py(px(space::SM))
            .rounded(px(radius::GROUP))
            .bg(cx.theme().group_box)
            .border_1()
            .border_color(cx.theme().border);
        if state != HostState::Unknown {
            let mut status_row = row()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(crate::ember::badge(state.label(), state.tone(), cx));
            if !checked.is_empty() {
                status_row = status_row.child(
                    div()
                        .text_size(px(type_scale::CAPTION))
                        .text_color(cx.theme().muted_foreground)
                        .child(checked),
                );
            }
            if let (Some(version), Some(uptime)) = (&health.version, &uptime) {
                status_row = status_row.child(
                    div()
                        .text_size(px(type_scale::CAPTION))
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("v{version} · {uptime}")),
                );
            }
            card = card.child(status_row);
        }
        if let Some(identity) = &health.identity {
            card = card.child(
                row().gap_1().child(caption("Host", cx)).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(type_scale::CAPTION))
                        .child(identity.clone()),
                ),
            );
        }
        if let Some(user) = &health.user {
            let mut parts = vec![user.clone()];
            if let Some(role) = &health.role {
                parts.push(role.clone());
            }
            card = card.child(
                row().gap_1().child(caption("Signed in as", cx)).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(type_scale::CAPTION))
                        .child(parts.join(" · ")),
                ),
            );
        }
        if !health.scopes.is_empty() {
            let mut scopes = row()
                .gap_1()
                .flex_wrap()
                .items_center()
                .child(caption("Scopes", cx));
            for scope in &health.scopes {
                scopes = scopes.child(crate::ember::badge(scope.clone(), Tone::Info, cx));
            }
            card = card.child(scopes);
        }
        if let Some(advice) = &health.advice {
            let color = if state == HostState::Connected {
                cx.theme().muted_foreground
            } else {
                crate::ember::tone_color(state.tone(), cx)
            };
            card = card.child(
                div()
                    .text_size(px(type_scale::CAPTION))
                    .line_height(relative(1.4))
                    .text_color(color)
                    .child(advice.clone()),
            );
        }
        for warning in &health.warnings {
            card = card.child(
                div()
                    .text_size(px(type_scale::CAPTION))
                    .line_height(relative(1.4))
                    .text_color(cx.theme().warning)
                    .child(warning.clone()),
            );
        }
        let mut actions = row().gap_1().flex_wrap();
        actions = actions.child(
            control("test-active-host", "Test", false, cx)
                .small()
                .disabled(self.busy || state == HostState::Probing)
                .on_click(cx.listener({
                    let key = key.clone();
                    let remote_id = remote_id.clone();
                    move |v, _, _, cx| {
                        v.probe_host_key(key.clone(), remote_id.clone(), cx);
                    }
                })),
        );
        if state.is_problem() {
            let reconnect_id = remote_id.clone();
            actions = actions.child(
                control(
                    "reconnect-active-host",
                    if state == HostState::Restarted {
                        "Reconnect"
                    } else {
                        "Retry"
                    },
                    true,
                    cx,
                )
                .small()
                .disabled(self.busy)
                .on_click(cx.listener(move |v, _, window, cx| {
                    if let Some(id) = &reconnect_id {
                        v.start(Job::Work(Command::Reconnect(id.clone())));
                    } else if v.host == "This computer" {
                        v.start(Job::Connect(None));
                    }
                    v.picker = Some(Picker::Hosts);
                    v.overlay_focus.focus(window, cx);
                    cx.notify();
                })),
            );
        }
        card = card.child(actions);

        // The selected host is also the execution location for chat and
        // generation, and gates agent/computer execution through its access
        // snapshot. There is no separate per-mode host preference in the
        // daemon, so summarize the effective scope here.
        let access = &self.hosts.access;
        let can_use_agent = access["can_use_agent"]
            .as_bool()
            .or_else(|| if access.is_null() { None } else { Some(false) });
        let can_use_computer = access["can_use_computer"]
            .as_bool()
            .or_else(|| if access.is_null() { None } else { Some(false) });
        let can_manage = access["can_manage"]
            .as_bool()
            .or_else(|| if access.is_null() { None } else { Some(false) });
        let scope_line = |label: &'static str,
                          allowed: Option<bool>,
                          reason: &'static str,
                          cx: &Context<Self>| {
            let (text, tone) = match allowed {
                Some(true) | None => (label.to_owned(), Tone::Accent),
                Some(false) => (format!("{label} · {reason}"), Tone::Warning),
            };
            crate::ember::badge(text, tone, cx)
        };
        let execution = column()
            .gap(px(space::XS))
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .child(crate::ember::section_label("What this device can use", cx))
                    .child(caption(format!("On {host}"), cx)),
            )
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(crate::ember::badge("Chat & generation", Tone::Accent, cx))
                    .child(scope_line(
                        "Agent",
                        can_use_agent,
                        "unavailable for this device",
                        cx,
                    ))
                    .child(scope_line(
                        "Computer use",
                        can_use_computer,
                        "off for this device or user",
                        cx,
                    )),
            )
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        control("host-open-agent-settings", "Agent settings", false, cx)
                            .small()
                            .disabled(can_manage == Some(false))
                            .tooltip(if can_manage == Some(false) {
                                "This device is not allowed to manage host settings"
                            } else {
                                "Open Agent defaults for this host"
                            })
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.execute(&Entry::Visit(Page::Preferences(Section::Agent)), w, cx);
                            })),
                    )
                    .child(
                        control(
                            "host-open-computer-settings",
                            "Computer Use settings",
                            false,
                            cx,
                        )
                        .small()
                        .disabled(can_manage == Some(false))
                        .tooltip(if can_manage == Some(false) {
                            "This device is not allowed to manage host settings"
                        } else {
                            "Open Computer Use defaults for this host"
                        })
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.execute(&Entry::Visit(Page::Preferences(Section::Computer)), w, cx);
                        })),
                    ),
            )
            .when(can_manage == Some(false), |d| {
                d.child(caption(
                    "This device can chat and use allowed data, but cannot change host settings.",
                    cx,
                ))
            });
        card.child(div().h(px(1.)).bg(cx.theme().border))
            .child(execution)
    }

    pub fn host_popover(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let viewport = window.viewport_size();
        let sidebar = self.sidebar_width.as_f32();
        let left = if viewport.width.as_f32() < sidebar + 282. {
            10.
        } else {
            sidebar + 10.
        };
        let max_height = (viewport.height.as_f32() - 70.).max(180.);
        card(cx, radius::CARD)
            .id("hosts-popover")
            .absolute()
            .left(px(left))
            .bottom(px(10.))
            .w(px(272.))
            .max_w(relative(0.96))
            .track_focus(&self.overlay_focus)
            .occlude()
            .shadow_xl()
            .p(px(space::MD))
            .flex()
            .flex_col()
            .gap(px(space::SM))
            .max_h(px(max_height))
            .overflow_y_scroll()
            .child(
                row()
                    .w_full()
                    .px_1()
                    .justify_between()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Hosts"))
                    .child(
                        icon_button("refresh-hosts", Glyph::RefreshCw, "Test saved hosts")
                            .ghost()
                            .size(px(22.))
                            .disabled(self.hosts.loading || self.busy)
                            .on_click(cx.listener(|v, _, _, cx| v.probe_hosts(cx))),
                    ),
            )
            .child(self.host_list(cx))
            .child(self.active_health_card(cx))
            .when(self.busy && self.hosts.switching, |d| {
                d.child(caption("Connecting…", cx))
            })
            .when(self.busy, |d| {
                d.child(caption(
                    "Finish or stop the current request before switching hosts.",
                    cx,
                ))
            })
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(
                list_button("manage-hosts", "Manage Connections…".into(), false, cx)
                    .icon(Glyph::Settings)
                    .disabled(self.busy)
                    .tooltip(if self.busy {
                        "Finish or stop the current request first"
                    } else {
                        "Manage saved hosts and pairing"
                    })
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.open_connections(w, cx);
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{HostHealth, HostState, classify_probe_error};
    use serde_json::json;

    #[test]
    fn ping_payload_parses_identity_scope_advice_and_restart() {
        let payload = json!({
            "status": "connected",
            "version": "1.4.0",
            "uptime_ms": 5_000,
            "restarted": true,
            "daemon": {
                "instance_id": "host-1",
                "display_name": "Studio Mac",
                "computer_name": "studio"
            },
            "user": {"name": "Ana", "role": "admin"},
            "access": {
                "can_manage": true,
                "can_use_agent": true,
                "can_use_computer": false,
                "role": "admin",
                "allowed_scopes": ["inference", "management", "agent"],
                "warnings": [{"code": "agent_host_access", "message": "Agent tools run on this host."}]
            }
        });
        let health = HostHealth::from_payload(&payload);
        assert_eq!(health.state, HostState::Restarted);
        assert_eq!(health.identity.as_deref(), Some("Studio Mac"));
        assert_eq!(health.user.as_deref(), Some("Ana"));
        assert_eq!(health.role.as_deref(), Some("admin"));
        assert!(health.can_manage && health.can_use_agent && !health.can_use_computer);
        assert_eq!(health.scopes, ["inference", "management", "agent"]);
        assert_eq!(health.version.as_deref(), Some("1.4.0"));
        assert_eq!(health.uptime_ms, Some(5_000));
        assert!(health.advice.as_deref().unwrap().contains("restarted"));
        assert_eq!(health.warnings.len(), 1);
        assert!(health.checked_at.is_some());
    }

    #[test]
    fn probe_errors_are_classified_for_identity_and_revocation() {
        assert_eq!(
            classify_probe_error("Unexpected host identity"),
            HostState::IdentityChanged
        );
        assert_eq!(
            classify_probe_error("401 Unauthorized · invalid api key"),
            HostState::Unauthorized
        );
        assert_eq!(
            classify_probe_error("403 Forbidden · missing scope"),
            HostState::Unauthorized
        );
        assert_eq!(
            classify_probe_error("error sending request for url (https://lab.example)"),
            HostState::Unreachable
        );
        let health = HostHealth::failure(
            HostState::Unauthorized,
            "401 Unauthorized · invalid api key",
        );
        assert_eq!(health.state.label(), "Access denied");
        assert!(health.advice.as_deref().unwrap().contains("rejected"));
        assert!(health.raw_error.as_deref().unwrap().contains("401"));
    }
}
