//! The one card that sets up live voice: what it needs, the license, and a
//! single button. Voice, Recommended and first-run setup all show it.
use crate::daemon::checked;
use crate::domains::models::downloads::format_bytes;
use crate::ember::{Tone, badge, hint, space};
use crate::panels::entries;
use crate::*;
use reqwest::Method;
use std::time::{Duration, Instant};

const PATH: &str = "/api/v1/voice/setup";
/// How often to look while something is being installed, and otherwise.
const ACTIVE_POLL: Duration = Duration::from_secs(3);
const IDLE_POLL: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct State {
    pub data: Value,
    pub error: Option<String>,
    pub accepted: bool,
    pub starting: bool,
    in_flight: bool,
    checked: Option<Instant>,
}

impl State {
    fn running(&self) -> bool {
        self.data["setup"]["can_cancel"] == true
    }

    fn due(&self) -> bool {
        let every = if self.running() {
            ACTIVE_POLL
        } else {
            IDLE_POLL
        };
        !self.in_flight && self.checked.is_none_or(|at| at.elapsed() >= every)
    }

    /// Whether the card says more than the voice page's own checks: there is
    /// something to install, or this computer cannot run live voice at all.
    pub(crate) fn needed(&self) -> bool {
        self.data.is_object() && self.data["ready"] != true
    }
}

/// The parts of the setup, each with whether it is here already.
fn parts(data: &Value) -> Vec<(String, bool)> {
    let mut parts: Vec<_> = entries(&data["models"])
        .iter()
        .map(|model| {
            let installed = model["installed"] == true;
            let label = text(&model["label"]);
            let label = match model["bytes"].as_u64() {
                Some(bytes) if !installed => format!("{label} · {}", format_bytes(bytes)),
                _ => label,
            };
            (label, installed)
        })
        .collect();
    parts.push((
        "Voice engine".to_owned(),
        data["engine"]["installed"] == true,
    ));
    parts
}

impl Desktop {
    /// Look again when it is time to, from wherever the card is showing.
    pub(crate) fn watch_voice_setup(&mut self, cx: &mut Context<Self>) {
        let showing = matches!(self.page, Page::Voice | Page::Recommendations)
            || (self.picker == Some(Picker::Welcome) && self.welcome.wanted.contains(&"voice"));
        if cfg!(voice_enabled) && showing && self.manage.voice_setup.due() {
            self.voice_setup_request(None, cx);
        }
    }

    fn start_voice_setup(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.manage.voice_setup;
        if state.starting {
            return;
        }
        let license = &state.data["license"];
        let body = if license.is_object() && license["accepted"] != true {
            if !state.accepted {
                return;
            }
            json!({"accept_license": {"id": license["id"], "version": license["version"]}})
        } else {
            json!({})
        };
        state.starting = true;
        self.voice_setup_request(Some(body), cx);
    }

    fn voice_setup_request(&mut self, start: Option<Value>, cx: &mut Context<Self>) {
        let Some(client) = self.queue_client.as_ref().map(|queue| queue.api()) else {
            self.manage.voice_setup.starting = false;
            return;
        };
        let generation = self.connection_generation;
        let state = &mut self.manage.voice_setup;
        state.in_flight = true;
        state.checked = Some(Instant::now());
        let starting = start.is_some();
        let task = self.runtime.spawn(async move {
            let request = match &start {
                Some(body) => client.request(Method::POST, PATH).json(body),
                None => client.request(Method::GET, PATH),
            };
            anyhow::Ok(checked(request).await?.json::<Value>().await?)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await.map_err(anyhow::Error::from).and_then(|r| r);
            let _ = this.update(cx, |v, cx| {
                if v.connection_generation != generation {
                    return;
                }
                let state = &mut v.manage.voice_setup;
                state.in_flight = false;
                if starting {
                    state.starting = false;
                }
                match result {
                    Ok(data) => {
                        let finished =
                            state.data.is_object() && state.data["ready"] != true && data["ready"] == true;
                        state.data = data;
                        state.error = None;
                        if starting {
                            v.load_setups(cx);
                            // Starting also turned live voice on for the host.
                            if v.modes.is_object() && v.modes["voice"] != true {
                                let mut modes = v.modes.clone();
                                modes["voice"] = json!(true);
                                v.set_modes(modes, cx);
                            }
                        }
                        if finished {
                            v.pending_model_refresh = true;
                            if v.page == Page::Voice && !v.busy {
                                v.start(Job::Work(Command::Visit(Page::Voice)));
                            }
                        }
                    }
                    // A failed look keeps what is on screen; only a failed
                    // start is something to tell the person about.
                    Err(error) if starting => state.error = Some(format!("{error:#}")),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The card, or nothing while its state is unknown.
    pub(crate) fn voice_setup_card(&self, cx: &Context<Self>) -> Option<Div> {
        let state = &self.manage.voice_setup;
        let data = &state.data;
        if !data.is_object() {
            return None;
        }
        let ready = data["ready"] == true;
        let mut card = section_card(cx).child(
            row()
                .gap_2()
                .items_center()
                .flex_wrap()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if ready { "Live voice is ready" } else { "Set up live voice" }),
                )
                .when(data["experimental"] == true, |d| {
                    d.child(badge("Experimental", Tone::Neutral, cx))
                }),
        );
        if data["supported"] == false {
            return Some(card.child(hint(text(&data["reason"]), cx)));
        }
        card = card.child(hint(
            "Talk to a model that listens and answers out loud. It runs on your own computer, so nothing you say is sent to a company.",
            cx,
        ));
        if ready {
            return Some(card.when(self.page != Page::Voice, |card| {
                card.child(row().child(task(
                    "voice-setup-open",
                    "Open Voice",
                    Command::Visit(Page::Voice),
                    cx,
                )))
            }));
        }
        let running = state.running();
        let mut list = column().gap(px(space::XS));
        for (label, installed) in parts(data) {
            list = list.child(
                row()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(div().flex_1().min_w_0().child(label))
                    .child(if installed {
                        badge("Installed", Tone::Success, cx)
                    } else if running {
                        badge("In progress", Tone::Accent, cx)
                    } else {
                        badge("Needed", Tone::Neutral, cx)
                    }),
            );
        }
        card = card.child(list);
        if running {
            return Some(
                card.child(self.setup_row(&data["setup"], false, cx))
                    .child(hint(
                        "This can take a while. You can keep using Brazier, and voice turns on by itself when it’s done.",
                        cx,
                    )),
            );
        }
        let license = &data["license"];
        let must_accept = license.is_object() && license["accepted"] != true;
        if must_accept {
            card = card
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(text(&license["name"])),
                )
                .child(hint(text(&license["summary"]), cx));
            let mut links = row().gap_2().flex_wrap().items_center().child(
                crate::ember::toggle("voice-setup-license")
                    .label("I’ve read and accept these licenses")
                    .checked(state.accepted)
                    .disabled(state.starting)
                    .on_change(cx.listener(|v, on, _, cx| {
                        v.manage.voice_setup.accepted = *on;
                        cx.notify();
                    })),
            );
            for (index, url) in entries(&license["urls"]).iter().enumerate() {
                let url = text(url);
                if !url.starts_with("https://") {
                    continue;
                }
                links = links.child(
                    control(
                        ("voice-setup-read-license", index),
                        format!("Read License {}", index + 1),
                        false,
                        cx,
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url)),
                );
            }
            card = card.child(links);
        }
        let failure = state.error.clone().or_else(|| {
            (data["setup"]["status"] == "failed")
                .then(|| text(&data["setup"]["error"]))
                .filter(|error| !error.is_empty())
                .map(|error| format!("Setup stopped: {error}"))
        });
        let failed = failure.is_some();
        for message in data["blocker"].as_str().map(str::to_owned).into_iter().chain(failure) {
            card = card.child(
                crate::ember::notice_kind(message, crate::ember::NoticeKind::Warning, cx).mx_0(),
            );
        }
        let size = data["download_bytes"].as_u64().unwrap_or_default();
        let label = match (failed, size) {
            (true, _) => "Try Again".to_owned(),
            (false, 0) => "Set Up Live Voice".to_owned(),
            (false, size) => format!("Set Up Live Voice · {}", format_bytes(size)),
        };
        Some(
            card.child(
                row()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        control("voice-setup-start", label, true, cx)
                            .disabled(state.starting || (must_accept && !state.accepted))
                            .on_click(cx.listener(|v, _, _, cx| v.start_voice_setup(cx))),
                    )
                    .when(state.starting, |d| d.child(crate::ember::spinner(cx))),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::parts;
    use serde_json::json;

    #[test]
    fn parts_name_sizes_only_for_what_is_still_to_download() {
        let parts = parts(&json!({
            "models": [
                {"label": "Talker", "bytes": 6_700_000_000_u64, "installed": false},
                {"label": "Thinker", "bytes": 20_000_000_000_u64, "installed": true}
            ],
            "engine": {"installed": false}
        }));
        assert!(parts[0].0.starts_with("Talker · ") && !parts[0].1);
        assert_eq!(parts[1], ("Thinker".to_owned(), true));
        assert_eq!(parts[2], ("Voice engine".to_owned(), false));
    }
}
