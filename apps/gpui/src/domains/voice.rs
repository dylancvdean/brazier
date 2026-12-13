pub(super) mod requests;

use crate::*;
use crate::workspace::Action as A;
use crate::panels::entries;

pub(super) fn render(view: &Desktop, pane: Div, _window: &Window, cx: &Context<Desktop>) -> Div {
    pane.child(view.workspace_panel(cx, |body| view.voice_panel(body, cx)))
}

impl Desktop {
    fn voice_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let icon = if self.voice_live {
            Glyph::AudioLines
        } else {
            Glyph::Mic
        };
        let tile = card(cx, 10.)
            .size(px(40.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(cx.theme().accent)
            .border_color(cx.theme().primary.opacity(0.3))
            .child(Icon::new(icon).text_color(cx.theme().primary));
        let message = format!(
            "Microphone audio goes to {} while connected. Use headphones to avoid feedback.",
            self.host_name()
        );
        let mut status = row().gap_3().child(tile).child(
            column()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("PersonaPlex"))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().secondary_foreground)
                        .child(message),
                ),
        );
        let mut config = section_card(cx).child(
            row()
                .gap_2()
                .child(Icon::new(Glyph::SlidersHorizontal).small())
                .child("Session configuration"),
        );
        if self.voice_live {
            status = status.child(
                row()
                    .gap_2()
                    .child(
                        control(
                            "mute",
                            if self.muted {
                                "Unmute microphone"
                            } else {
                                "Mute microphone"
                            },
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.muted = !v.muted;
                            let _ = v.jobs.send(Job::Mute(v.muted));
                            cx.notify()
                        })),
                    )
                    .child(
                        control("hangup", "End call", true, cx).on_click(cx.listener(
                            |v, _, _, cx| {
                                let _ = v.jobs.send(Job::Stop);
                                v.status = "Ending call…".into();
                                cx.notify()
                            },
                        )),
                    ),
            );
        } else if self.panel["features"]["voice_enabled"] != true {
            config = config.child("This host needs a voice-enabled daemon.");
        } else {
            if self.panel["features"]["audio_interfaces"]["realtime_voice"]["available"] != true {
                config=config.child("Voice is not ready. Install a PersonaPlex runtime and choose a voice model on the host.");
            }
            for (i, m) in self
                .models
                .iter()
                .filter(|m| {
                    text(&m["id"]).starts_with("personaplex:")
                        || entries(&m["operations"])
                            .iter()
                            .any(|o| o == "realtime-voice")
                })
                .enumerate()
            {
                let id = text(&m["id"]);
                config = config.child(
                    control(("voice-model", i), id.clone(), self.voice_model == id, cx).on_click(
                        cx.listener(move |v, _, _, cx| {
                            v.voice_model = id.clone();
                            cx.notify()
                        }),
                    ),
                );
            }
            config = config
                .child(Input::new(&self.fields.persona))
                .child(Input::new(&self.fields.speaker));
            status = status.child(
                control("call", "Start Voice", true, cx)
                    .self_center()
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(A::Live(
                            v.voice_model.clone(),
                            v.fields.persona.read(cx).value().trim().into(),
                            v.fields.speaker.read(cx).value().trim().into(),
                        )));
                        cx.notify()
                    })),
            );
        }
        body = body
            .child(section_card(cx).child(status))
            .when(!self.voice_live, |d| d.child(config));
        if !self.voice_text.is_empty() {
            body = body
                .child(heading("Model transcript"))
                .child(self.voice_text.clone());
        }
        body
    }
}
