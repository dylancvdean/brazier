use super::*;
use crate::daemon::{Daemon, checked};
use crate::ember::space;
use anyhow::Context as _;
use reqwest::Method;

const MCP_SERVERS: &str = "/api/v1/mcp/servers";

async fn probe(api: &Daemon, mcp: bool, id: &str) -> Result<Value> {
    let segment = workspace::segment(id)?;
    let path = if mcp {
        format!("/api/v1/mcp/servers/{segment}/refresh")
    } else {
        format!("/api/v1/remote/connections/{segment}/test")
    };
    let response = checked(api.request(Method::POST, &path).json(&json!({}))).await?;
    if mcp {
        api.list("/api/v1/mcp/servers")
            .await?
            .into_iter()
            .find(|server| server["id"] == id)
            .context("Server no longer configured")
    } else {
        Ok(response.json().await?)
    }
}

pub(crate) fn slug_id(input: &str) -> String {
    let input = input.trim();
    let source = if input.starts_with("http://") || input.starts_with("https://") {
        reqwest::Url::parse(input)
            .ok()
            .and_then(|url| {
                let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
                Some(match url.port() {
                    Some(port) => format!("{host}-{port}"),
                    None => host,
                })
            })
            .unwrap_or_else(|| input.to_owned())
    } else {
        input.to_owned()
    };
    let mut slug = String::new();
    for ch in source.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').chars().take(64).collect()
}

pub(crate) fn auto_slug_remote(view: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>) {
    let id_now = view
        .settings
        .inputs
        .get("id")
        .map(|input| input.read(cx).value().trim().to_owned())
        .unwrap_or_default();
    if !(id_now.is_empty() || view.settings.auto_id.as_deref() == Some(id_now.as_str())) {
        return;
    }
    let label = view
        .settings
        .inputs
        .get("label")
        .map(|input| input.read(cx).value().trim().to_owned())
        .unwrap_or_default();
    let base = view
        .settings
        .inputs
        .get("base_url")
        .map(|input| input.read(cx).value().trim().to_owned())
        .unwrap_or_default();
    let source = if label.is_empty() { base } else { label };
    let slug = slug_id(&source);
    if !slug.is_empty() && slug != id_now {
        view.settings.auto_id = Some(slug.clone());
        if let Some(input) = view.settings.inputs.get("id").cloned() {
            input.update(cx, |state, cx| state.set_value(slug, w, cx));
        }
    }
}

fn status_text(mcp: bool, result: Option<&Value>) -> String {
    match result {
        None if mcp => "Tool list not checked this session".into(),
        None => "Connection not tested".into(),
        Some(value) if value.is_null() => "Checking…".into(),
        Some(value) if value["reachable"] == false => {
            format!("Unreachable · {}", text(&value["error"]))
        }
        Some(value) if value["error"].is_string() => {
            format!("Check failed · {}", text(&value["error"]))
        }
        Some(value) if mcp => format!("Tools refreshed · {} found", entries(&value["tools"]).len()),
        Some(value) => format!("Reachable · {} models", entries(&value["models"]).len()),
    }
}

pub(super) fn integration(
    section: Section,
    existing: &Value,
    mut draft: Value,
    patch: Value,
) -> Result<Option<Change>> {
    if existing.is_object() && patch == json!({}) {
        return Ok(None);
    }
    draft
        .as_object_mut()
        .unwrap()
        .extend(patch.as_object().unwrap().clone());
    if section == Remote {
        let base_url = text(&draft["base_url"]).trim().to_owned();
        ensure!(
            !base_url.is_empty()
                && reqwest::Url::parse(&base_url)
                    .is_ok_and(
                        |url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                    ),
            "Enter a valid HTTP or HTTPS server URL."
        );
        draft["base_url"] = json!(base_url);
        let mut id = text(&draft["id"]).trim().to_ascii_lowercase();
        if id.is_empty() {
            let label = text(&draft["label"]);
            let source = if label.trim().is_empty() {
                text(&draft["base_url"])
            } else {
                label
            };
            id = slug_id(&source);
        }
        ensure!(!id.is_empty(), "Enter a connection ID or server URL.");
        draft["id"] = json!(id);
        if text(&draft["label"]).trim().is_empty() {
            draft["label"] = draft["id"].clone();
        }
        if existing.is_object() && existing["base_url"] != draft["base_url"] {
            ensure!(
                !existing["certificate_sha256"].is_string(),
                "Add a new connection to change a pinned server address."
            );
            ensure!(
                existing["has_api_key"] != true || draft["api_key"].is_string(),
                "Enter a new key or remove the saved key before changing the address."
            );
            // Never let the host reuse credentials on an address change.
            if draft["api_key"].is_null() {
                draft["api_key"] = json!("");
            }
        }
    }
    if section == Mcp {
        let filled = |key: &str| !text(&draft[key]).trim().is_empty();
        ensure!(
            filled("command") != filled("url"),
            "Enter either a command or a remote server's address."
        );
        for key in ["command", "url"] {
            if draft[key].is_null() {
                draft[key] = json!("");
            }
        }
    }
    let keys: &[&str] = if section == Mcp {
        &["id", "name", "command", "args", "url", "api_key", "enabled"]
    } else {
        &[
            "id",
            "label",
            "base_url",
            "enabled",
            "llama_cpp_compatible",
            "api_key",
        ]
    };
    draft
        .as_object_mut()
        .unwrap()
        .retain(|k, _| keys.contains(&k.as_str()));
    Ok(Some(Change::Integration(
        section,
        existing.is_object().then(|| existing.clone()),
        draft,
    )))
}

impl Desktop {
    fn probe_integration(&mut self, mcp: bool, server: Value, cx: &mut Context<Self>) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let id = text(&server["id"]);
        let key = (self.preference_scope.clone(), mcp, id.clone());
        self.manage
            .integration_status
            .insert(key.clone(), (server.clone(), Value::Null));
        let work = self
            .runtime
            .spawn(async move { probe(&host, mcp, &id).await });
        cx.spawn(async move |this, cx| {
            let result = work
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| r)
                .unwrap_or_else(|error| json!({"error":error.to_string()}));
            let _ = this.update(cx, |v, cx| {
                if key.0 != v.preference_scope {
                    v.manage.integration_status.remove(&key);
                    return;
                }
                let section = if mcp { Mcp } else { Remote };
                let mut server = server;
                let mut refreshed = result.clone();
                refreshed["tools"] = server["tools"].clone();
                if mcp
                    && refreshed == server
                    && result["tools"].is_array()
                    && v.page == Page::Preferences(section)
                    && let Some(rows) = v.panel["data"].as_array_mut()
                    && let Some(current) = rows.iter_mut().find(|entry| **entry == server)
                {
                    current["tools"] = result["tools"].clone();
                    server = current.clone();
                }
                v.manage.integration_status.insert(key, (server, result));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Opens a remote server's sign-in page, then waits for the host to report
    /// that it worked.
    fn sign_in_mcp(&mut self, server: Value, cx: &mut Context<Self>) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let id = text(&server["id"]);
        let scope = self.preference_scope.clone();
        let generation = self.connection_generation;
        let start = self.runtime.spawn({
            let (host, id) = (host.clone(), id.clone());
            async move {
                let path = format!("{MCP_SERVERS}/{}/sign-in", workspace::segment(&id)?);
                let started = checked(host.request(Method::POST, &path)).await?;
                let page = text(&started.json::<Value>().await?["authorize_url"]);
                ensure!(
                    page.starts_with("https://") || page.starts_with("http://"),
                    "The server gave no sign-in page."
                );
                anyhow::Ok(page)
            }
        });
        self.notice = "Finding the sign-in page…".into();
        cx.spawn(async move |this, cx| {
            let page = start.await.map_err(anyhow::Error::from).and_then(|r| r);
            let opened = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return (false, v.runtime.clone());
                }
                match &page {
                    Ok(page) => {
                        cx.open_url(page);
                        v.notice = "Finish signing in in your browser.".into();
                    }
                    Err(error) => v.notice = format!("{error:#}"),
                }
                cx.notify();
                (page.is_ok(), v.runtime.clone())
            });
            let Ok((true, runtime)) = opened else { return };
            let waiting = runtime.spawn(async move {
                for _ in 0..300 {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    let Ok(rows) = host.list(MCP_SERVERS).await else {
                        continue;
                    };
                    let row = rows.into_iter().find(|row| row["id"] == *id)?;
                    if row["signed_in"] == true && row != server {
                        return Some(row);
                    }
                }
                None
            });
            let Ok(Some(row)) = waiting.await else { return };
            let _ = this.update(cx, |v, cx| {
                if scope != v.preference_scope || v.connection_generation != generation {
                    return;
                }
                if v.page == Page::Preferences(Mcp)
                    && let Some(rows) = v.panel["data"].as_array_mut()
                    && let Some(current) = rows.iter_mut().find(|entry| entry["id"] == row["id"])
                {
                    *current = row.clone();
                }
                v.notice = format!("Signed in to {}.", text(&row["name"]));
                if row["enabled"] == true {
                    v.probe_integration(true, row, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn sign_out_mcp(&mut self, server: Value, cx: &mut Context<Self>) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let id = text(&server["id"]);
        let name = text(&server["name"]);
        let scope = self.preference_scope.clone();
        let generation = self.connection_generation;
        let handle = self.runtime.spawn({
            let id = id.clone();
            async move {
                let path = format!("{MCP_SERVERS}/{}/sign-in", workspace::segment(&id)?);
                checked(host.request(Method::DELETE, &path)).await?;
                let rows = host.list(MCP_SERVERS).await?;
                anyhow::Ok(rows)
            }
        });
        self.notice = format!("Signing out of {name}…");
        cx.spawn(async move |this, cx| {
            let result = handle.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if scope != v.preference_scope || v.connection_generation != generation {
                    return;
                }
                match result {
                    Ok(rows) => {
                        if v.page == Page::Preferences(Mcp) {
                            v.panel["data"] = json!(rows);
                        }
                        v.manage
                            .integration_status
                            .remove(&(scope, true, id.clone()));
                        v.notice = format!("Signed out of {name}.");
                    }
                    Err(error) => {
                        v.notice = format!("Could not sign out of {name}: {error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn test_integration_draft(
        &mut self,
        section: Section,
        existing: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.queue_client.as_ref().map(|q| q.api()) else {
            return;
        };
        let patch = match self.settings.patch(schema::fields(section), cx) {
            Ok(patch) => patch,
            Err(error) => {
                self.settings.draft_test = Some(json!({"error": error.to_string()}));
                cx.notify();
                return;
            }
        };
        let body = match integration(section, &existing, self.settings.original.clone(), patch) {
            Ok(Some(Change::Integration(_, _, body))) => body,
            Ok(None) if existing.is_object() => {
                // Allow testing an unmodified existing server configuration.
                match integration(section, &Value::Null, existing.clone(), json!({})) {
                    Ok(Some(Change::Integration(_, _, body))) => body,
                    Ok(_) => {
                        self.settings.draft_test =
                            Some(json!({"error": "Complete the required fields before testing."}));
                        cx.notify();
                        return;
                    }
                    Err(error) => {
                        self.settings.draft_test = Some(json!({"error": error.to_string()}));
                        cx.notify();
                        return;
                    }
                }
            }
            Ok(_) => {
                self.settings.draft_test =
                    Some(json!({"error": "Complete the required fields before testing."}));
                cx.notify();
                return;
            }
            Err(error) => {
                self.settings.draft_test = Some(json!({"error": error.to_string()}));
                cx.notify();
                return;
            }
        };
        let key = (self.preference_scope.clone(), false, "__draft".to_owned());
        self.manage
            .integration_status
            .insert(key.clone(), (Value::Null, Value::Null));
        self.settings.draft_test = Some(Value::Null);
        let work = self.runtime.spawn(async move {
            let response = checked(
                host.request(Method::POST, "/api/v1/remote/connections/test")
                    .json(&body),
            )
            .await?;
            anyhow::Ok(response.json::<Value>().await?)
        });
        cx.spawn(async move |this, cx| {
            let result = work
                .await
                .map_err(anyhow::Error::from)
                .and_then(|r| r)
                .unwrap_or_else(|error| json!({"error": error.to_string()}));
            let _ = this.update(cx, |v, cx| {
                v.manage.integration_status.remove(&key);
                if v.page == Page::Preferences(Remote) {
                    v.settings.draft_test = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn edit_integration(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        section: Section,
        existing: Value,
        source: Value,
        cx: &Context<Self>,
    ) -> Button {
        control(id, label, false, cx)
            .disabled(self.busy)
            .on_click(cx.listener(move |v, _, w, cx| {
                v.settings = Form::new(schema::fields(section), &source, w, cx);
                v.settings.editing = Some(existing.clone());
                v.notice.clear();
                v.settings.inputs[if existing.is_null() {
                    "id"
                } else if section == Mcp {
                    "name"
                } else {
                    "label"
                }]
                .read(cx)
                .focus_handle(cx)
                .focus(w, cx);
                cx.notify()
            }))
    }

    pub(super) fn integration_panel(
        &self,
        mut body: Stateful<Div>,
        section: Section,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mcp = section == Mcp;
        if let Some(existing) = &self.settings.editing {
            let fields = schema::fields(section);
            let creating = existing.is_null();
            let mut card = settings_card(cx)
                .child(card_heading(if creating {
                    if mcp {
                        "Add MCP server"
                    } else {
                        "Add remote server"
                    }
                } else {
                    if mcp {
                        "Edit MCP server"
                    } else {
                        "Edit remote server"
                    }
                }))
                .child(self.settings_fields(fields, cx));
            if !mcp {
                let base_url = self
                    .settings
                    .inputs
                    .get("base_url")
                    .map(|input| input.read(cx).value().trim().to_owned())
                    .unwrap_or_default();
                let api_key_typed = self
                    .settings
                    .inputs
                    .get("api_key")
                    .map(|input| !input.read(cx).value().trim().is_empty())
                    .unwrap_or(false)
                    || self.settings.clear_key;
                if base_url.to_ascii_lowercase().starts_with("http://") {
                    card = card.child(
                        caption(
                            if api_key_typed {
                                "Plain HTTP warning: your API key and conversation are sent unencrypted. Use HTTPS or a trusted private network only."
                            } else {
                                "Plain HTTP warning: requests and any saved API key are sent unencrypted. Use only a trusted private network."
                            },
                            cx,
                        )
                        .text_color(cx.theme().danger),
                    );
                }
                if creating {
                    card = card.child(caption(
                        "Start Strata with a model loaded, then use its server address, or enter another OpenAI-compatible endpoint.",
                        cx,
                    ));
                }
            }
            if mcp {
                card = card.child(caption(
                    "Arguments are shell-quoted, for example: -y \"folder with spaces\" --flag. Commands run on the selected host.",
                    cx,
                ));
            }
            if !mcp {
                let existing = existing.clone();
                let test_label = if self
                    .settings
                    .draft_test
                    .as_ref()
                    .is_some_and(Value::is_null)
                {
                    "Testing draft…"
                } else {
                    "Test Draft"
                };
                let status = match &self.settings.draft_test {
                    Some(Value::Null) => "Checking draft connection…".to_owned(),
                    Some(value) => status_text(false, Some(value)),
                    None => "Draft test checks the URL and key without saving.".to_owned(),
                };
                card = card
                    .child(
                        row()
                            .gap(px(space::SM))
                            .flex_wrap()
                            .items_center()
                            .child(
                                control("test-draft", test_label, false, cx)
                                    .disabled(
                                        self.busy
                                            || self
                                                .settings
                                                .draft_test
                                                .as_ref()
                                                .is_some_and(Value::is_null),
                                    )
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        v.test_integration_draft(Remote, existing.clone(), cx);
                                    })),
                            )
                            .when(creating, |r| {
                                r.child(
                                    control("strata-defaults", "Use Strata defaults", false, cx)
                                        .on_click(cx.listener(|v, _, w, cx| {
                                            let mut set =
                                            |key: &str, value: &str, cx: &mut Context<Desktop>| {
                                                if let Some(input) =
                                                    v.settings.inputs.get(key).cloned()
                                                {
                                                    input.update(cx, |state, cx| {
                                                        state.set_value(value, w, cx)
                                                    });
                                                }
                                            };
                                            set("id", "strata", cx);
                                            set("label", "Strata", cx);
                                            set("base_url", "http://127.0.0.1:8080/v1", cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(caption(status, cx));
            }
            return body.child(card);
        }
        let actions = row()
            .gap(px(space::SM))
            .flex_wrap()
            .child(self.edit_integration(
                "new-server",
                "Add Server",
                section,
                Value::Null,
                if mcp {
                    json!({"enabled":false,"args":[]})
                } else {
                    json!({"enabled":true,"llama_cpp_compatible":false})
                },
                cx,
            ));
        body = body.child(settings_card(cx)
            .child(card_heading(if mcp { "Tool servers" } else { "OpenAI-compatible servers" }))
            .child(caption(if mcp {
                format!("Add tools from MCP servers, for chat and both agent modes. Commands run on {}.", self.host_name())
            } else {
                "Add models from vLLM, llama-server, or another OpenAI-compatible endpoint to this host’s model library.".to_owned()
            }, cx))
            .child(actions));
        if mcp {
            let preset = json!({
                "id":"blender","name":"Blender bridge","command":"blender-mcp-server",
                "args":[],"enabled":false
            });
            let exists = entries(&self.panel["data"])
                .iter()
                .any(|server| server["id"] == "blender");
            body = body.child(settings_card(cx)
                .child(card_heading("Server recipes"))
                .child(caption("Blender Bridge · control an open Blender scene, edit materials, render and export.", cx))
                .child(caption("Install blender-mcp-server and enable the Blender MCP Bridge add-on before starting the server. The recipe only fills the form.", cx))
                .child(self.edit_integration("blender", if exists { "Already Configured" } else { "Use Blender Recipe…" },
                    section, Value::Null, preset, cx).disabled(self.busy || exists)));
        }
        let servers = entries(&self.panel["data"]);
        if servers.is_empty() {
            body = body.child(caption("No servers configured", cx));
        }
        for (i, server) in servers.iter().enumerate() {
            let id = text(&server["id"]);
            let name = text(&server[if mcp { "name" } else { "label" }]);
            let enabled = server["enabled"] == true;
            let probe_result = self
                .manage
                .integration_status
                .get(&(self.preference_scope.clone(), mcp, id.clone()))
                .filter(|(checked, _)| checked == server)
                .map(|(_, value)| value);
            let probe_running = probe_result.is_some_and(Value::is_null);
            let probe_server = server.clone();
            let toggle = integration(section, server, server.clone(), json!({"enabled":!enabled}))
                .ok()
                .flatten();
            let base_url = text(&server["base_url"]);
            let plain_http = !mcp && base_url.to_ascii_lowercase().starts_with("http://");
            let tools = entries(&server["tools"]);
            let tools_open = self.settings.server_tools_open.as_deref() == Some(id.as_str());
            let mut card = settings_card(cx)
                .child(card_heading(format!(
                    "{name} · {}",
                    if enabled { "Enabled" } else { "Disabled" }
                )))
                .child(caption(
                    if mcp {
                        let args = entries(&server["args"])
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" ");
                        let command = if server["url"].is_string() {
                            format!(
                                "{} · {}",
                                text(&server["url"]),
                                if server["signed_in"] == true {
                                    "signed in"
                                } else if server["has_api_key"] == true {
                                    "access token saved"
                                } else {
                                    "not signed in"
                                }
                            )
                        } else if args.is_empty() {
                            text(&server["command"])
                        } else {
                            format!("{} {}", text(&server["command"]), args)
                        };
                        format!(
                            "{command} · {} cached {}",
                            tools.len(),
                            if tools.len() == 1 { "tool" } else { "tools" }
                        )
                    } else {
                        format!(
                            "{} · {}",
                            base_url,
                            if server["has_api_key"] == true {
                                "API key saved"
                            } else {
                                "No API key"
                            }
                        )
                    },
                    cx,
                ))
                .child(caption(status_text(mcp, probe_result), cx));
            if plain_http {
                card = card.child(
                    caption(
                        "Plain HTTP — credentials and conversations are unencrypted on this connection.",
                        cx,
                    )
                    .text_color(cx.theme().danger),
                );
            }
            if !mcp && server["llama_cpp_compatible"] == true {
                card = card.child(caption(
                    "llama.cpp KV hints enabled · sends cache_prompt and id_slot for slot reuse.",
                    cx,
                ));
            }
            if mcp && !tools.is_empty() {
                let id_key = id.clone();
                card = card.child(
                    control(
                        ("mcp-tools-toggle", i),
                        format!("{} cached tools", tools.len()),
                        tools_open,
                        cx,
                    )
                    .icon(if tools_open {
                        Glyph::ChevronDown
                    } else {
                        Glyph::ChevronRight
                    })
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.settings.server_tools_open =
                            if v.settings.server_tools_open.as_deref() == Some(id_key.as_str()) {
                                None
                            } else {
                                Some(id_key.clone())
                            };
                        cx.notify();
                    })),
                );
                if tools_open {
                    for tool in tools {
                        card = card.child(caption(
                            format!("{} · {}", text(&tool["title"]), text(&tool["description"])),
                            cx,
                        ));
                    }
                }
            }
            if !mcp
                && let Some(result) = probe_result
                && result["reachable"] == true
            {
                for model in entries(&result["models"]) {
                    card = card.child(caption(text(model), cx));
                }
            }
            let buttons = row()
                .gap(px(space::SM))
                .flex_wrap()
                .child(self.edit_integration(
                    ("edit-server", i),
                    "Edit…",
                    section,
                    server.clone(),
                    server.clone(),
                    cx,
                ))
                .child(
                    control(
                        ("probe-server", i),
                        if mcp {
                            "Refresh Tools"
                        } else {
                            "Test Connection"
                        },
                        false,
                        cx,
                    )
                    .disabled(self.busy || probe_running || (mcp && !enabled))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.probe_integration(mcp, probe_server.clone(), cx)
                    })),
                )
                .when(mcp && server["url"].is_string() && server["has_api_key"] != true, |line| {
                    let local = self
                        .queue_client
                        .as_ref()
                        .is_some_and(|client| client.api().is_local());
                    let signed_in = server["signed_in"] == true;
                    let sign_out_server = server.clone();
                    let server = server.clone();
                    line.child(
                        control(
                            ("sign-in-server", i),
                            if signed_in { "Sign In Again…" } else { "Sign In…" },
                            false,
                            cx,
                        )
                        .disabled(self.busy || !local)
                        .tooltip(if local {
                            "Opens the provider's page in your browser"
                        } else {
                            "Sign in from the Brazier app on the host itself, or use an access token"
                        })
                        .on_click(cx.listener(move |v, _, _, cx| v.sign_in_mcp(server.clone(), cx))),
                    )
                    .when(signed_in, |line| {
                        line.child(
                            control(("sign-out-server", i), "Sign Out", false, cx)
                                .disabled(self.busy)
                                .tooltip("Revoke stored OAuth sign-in credentials for this server")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.sign_out_mcp(sign_out_server.clone(), cx);
                                })),
                        )
                    })
                })
                .when_some(toggle, |line, change| {
                    line.child(
                        action(
                            ("toggle-server", i),
                            if enabled { "Disable" } else { "Enable" },
                            change,
                            cx,
                        )
                        .disabled(self.busy || probe_running),
                    )
                })
                .child(
                    control(("remove-server", i), "Remove…", false, cx)
                        .disabled(self.busy)
                        .on_click(cx.listener({
                            let id = id.clone();
                            let name = name.clone();
                            move |v, _, w, cx| {
                                v.pending_confirm = Some(crate::ConfirmAction::RemoveIntegration {
                                    section,
                                    id: id.clone(),
                                    name: name.clone(),
                                });
                                v.confirm_focus.open(true, w, cx);
                                cx.notify();
                            }
                        })),
                );
            body = body.child(card.child(buttons));
        }
        if mcp {
            let tools = settings_card(cx)
                .child(card_heading("Built-in tools"))
                .child(caption(
                    "Web search, documents, image generation and more work without an MCP server.",
                    cx,
                ))
                .child(task(
                    "configure-chat-tools",
                    "Chat Tool Settings",
                    Command::Visit(Page::Tools),
                    cx,
                ));
            body = body.child(tools);
        } else {
            body = body.child(task(
                "remote-library",
                "Open Model Library",
                Command::Visit(Page::Models),
                cx,
            ));
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Kind, Remote, display, integration, json, slug_id, status_text};

    #[test]
    fn connection_status_reports_empty_model_lists_and_per_server_failures() {
        assert_eq!(
            status_text(false, Some(&json!({"reachable":true,"models":[]}))),
            "Reachable · 0 models"
        );
        assert_eq!(
            status_text(false, Some(&json!({"reachable":false,"error":"offline"}))),
            "Unreachable · offline"
        );
        assert_eq!(
            status_text(true, Some(&json!({"tools":[{"name":"example"}]}))),
            "Tools refreshed · 1 found"
        );
    }
    #[test]
    fn remote_edits_do_not_transfer_credentials() {
        let server = json!({"id":"lab","label":"Lab","base_url":"https://lab","has_api_key":true,"enabled":true});
        let edit = |patch| integration(Remote, &server, server.clone(), patch);
        assert!(edit(json!({"base_url":"https://other"})).is_err());
        let Some(Change::Integration(_, _, body)) = edit(json!({"enabled":false})).unwrap() else {
            panic!()
        };
        assert!(body.get("api_key").is_none());
        let Some(Change::Integration(_, _, body)) =
            edit(json!({"base_url":"https://other","api_key":""})).unwrap()
        else {
            panic!()
        };
        assert_eq!(body["api_key"], "");
    }
    #[test]
    fn remote_ids_slug_from_url_or_name_and_labels_default_to_ids() {
        assert_eq!(slug_id("Workstation (vLLM)"), "workstation-vllm");
        assert_eq!(slug_id("http://127.0.0.1:8080/v1"), "127-0-0-1-8080");
        assert_eq!(slug_id("https://lab.example:8443/v1"), "lab-example-8443");
        let Some(Change::Integration(_, _, body)) = integration(
            Remote,
            &serde_json::Value::Null,
            json!({"enabled":true,"llama_cpp_compatible":false}),
            json!({"base_url":"http://127.0.0.1:8080/v1"}),
        )
        .unwrap() else {
            panic!("expected integration change");
        };
        assert_eq!(body["id"], "127-0-0-1-8080");
        assert_eq!(body["label"], "127-0-0-1-8080");
        let Some(Change::Integration(_, _, body)) = integration(
            Remote,
            &serde_json::Value::Null,
            json!({"enabled":true,"llama_cpp_compatible":false}),
            json!({"id":"","label":"Lab GPU","base_url":"http://127.0.0.1:8080/v1"}),
        )
        .unwrap() else {
            panic!("expected integration change");
        };
        assert_eq!(body["id"], "lab-gpu");
        assert_eq!(body["label"], "Lab GPU");
    }

    #[test]
    fn mcp_arguments_round_trip() {
        let args = json!(["a b", "--test", "one'two", ""]);
        assert_eq!(
            Kind::Arguments.parse("Arguments", &display(&args)).unwrap(),
            args
        );
        assert!(Kind::Arguments.parse("Arguments", "'unclosed").is_err());
    }
}

#[cfg(test)]
mod server_tests {
    use super::{Change, Mcp, Value, integration};
    use serde_json::json;

    #[test]
    fn a_tool_server_is_a_command_or_an_address() {
        let add = |patch| integration(Mcp, &Value::Null, json!({"enabled":true}), patch);
        assert!(add(json!({"id":"x"})).is_err());
        assert!(add(json!({"id":"x","command":"run","url":"https://a.example/mcp"})).is_err());
        let Ok(Some(Change::Integration(_, None, body))) =
            add(json!({"id":"x","url":"https://a.example/mcp","api_key":"token"}))
        else {
            panic!("a remote server can be added");
        };
        assert_eq!(body["url"], "https://a.example/mcp");
        assert_eq!(body["api_key"], "token");
        assert_eq!(body["command"], "");
    }
}
