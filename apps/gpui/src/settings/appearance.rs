use super::*;

struct Accent {
    id: &'static str,
    name: &'static str,
    dark: u32,
    light: u32,
    ink: u32,
    fill: u32,
}

const ACCENTS: &[Accent] = &[
    Accent {
        id: "ember",
        name: "Ember",
        dark: 0xff8a3d,
        light: 0xb44300,
        ink: 0x1a0e04,
        fill: 0x2a1608,
    },
    Accent {
        id: "blue",
        name: "Blue",
        dark: 0x6aa9ff,
        light: 0x1859ab,
        ink: 0x081522,
        fill: 0x10253d,
    },
    Accent {
        id: "green",
        name: "Green",
        dark: 0x63d68b,
        light: 0x14723d,
        ink: 0x07190f,
        fill: 0x102a1b,
    },
    Accent {
        id: "violet",
        name: "Violet",
        dark: 0xb59aff,
        light: 0x6743af,
        ink: 0x120c20,
        fill: 0x211738,
    },
    Accent {
        id: "rose",
        name: "Rose",
        dark: 0xff7fae,
        light: 0xb4275c,
        ink: 0x200a12,
        fill: 0x331322,
    },
    Accent {
        id: "gold",
        name: "Gold",
        dark: 0xe8bc58,
        light: 0x805e09,
        ink: 0x1b1506,
        fill: 0x2b220d,
    },
    Accent {
        id: "monochrome",
        name: "Black / White",
        dark: 0xffffff,
        light: 0x000000,
        ink: 0,
        fill: 0x222222,
    },
];

fn path() -> std::path::PathBuf {
    brazier_protocol::desktop::default_data_dir().join("gpui-appearance.json")
}

pub fn load() -> Value {
    if cfg!(test) {
        return Value::Null;
    }
    std::fs::File::open(path())
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Value>(file).ok())
        .filter(Value::is_object)
        .unwrap_or_default()
}

pub fn save(value: &Value) -> Result<()> {
    let path = path();
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, value)?;
    file.persist(path)?;
    Ok(())
}

pub fn colors(id: &Value) -> (u32, u32, u32, u32) {
    let a = ACCENTS.iter().find(|a| *id == a.id).unwrap_or(&ACCENTS[0]);
    (a.dark, a.light, a.ink, a.fill)
}

impl Desktop {
    fn local_option(
        &self,
        key: &'static str,
        value: &'static str,
        label: &'static str,
        selected: bool,
        cx: &Context<Self>,
    ) -> Button {
        choice_button(value, label, selected, cx).on_click(cx.listener(move |v, _, window, cx| {
            let mut settings = v.appearance.clone();
            settings[key] = json!(value);
            match save(&settings) {
                Ok(()) => {
                    v.appearance = settings;
                    if key == "accent" {
                        ember::sync(window, cx);
                        cx.refresh_windows();
                    }
                    v.status.clear();
                }
                Err(e) => v.status = format!("Could not save customization · {e}"),
            }
            cx.notify()
        }))
    }
    pub fn customization_panel(
        &self,
        mut body: Stateful<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let accent = self.appearance["accent"].as_str().unwrap_or("ember");
        let titles = self.appearance["titles"].as_str().unwrap_or("always");
        let mut swatches = row().gap_2().flex_wrap();
        for a in ACCENTS {
            let selected = accent == a.id;
            let swatch_color = if cx.theme().is_dark() {
                a.dark
            } else {
                a.light
            };
            let check_ink = ember::contrast_ink_rgb(swatch_color);
            let swatch = div()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .size(px(20.))
                .bg(rgb(swatch_color))
                .border_1()
                .border_color(if selected {
                    cx.theme().foreground
                } else {
                    cx.theme().border
                })
                .when(selected, |d| {
                    d.child(
                        Icon::new(Glyph::Check)
                            .with_size(px(12.))
                            .text_color(rgb(check_ink)),
                    )
                });
            swatches = swatches.child(
                self.local_option("accent", a.id, a.name, selected, cx)
                    .h(px(38.))
                    .when(selected, |b| b.bg(cx.theme().accent))
                    .child(swatch),
            );
        }
        let mut modes = row().gap_2().flex_wrap();
        for (id, label) in [
            ("always", "Always"),
            ("fast", "When faster than 20 tok/s"),
            ("never", "Never"),
        ] {
            modes = modes.child(self.local_option("titles", id, label, titles == id, cx));
        }
        let help = concat!(
            "Ask the current model for a short title after its first reply. ",
            "Ask only when faster than 20 tok/s (faster than 20 generated tokens per second). ",
            "Private chats are excluded. Theme follows your system appearance."
        );
        body = body
            .child(
                settings_card(cx)
                    .child(card_heading("Accent color").mt_0())
                    .child(caption(
                        "Theme follows your system appearance; the accent color is saved for this computer.",
                        cx,
                    ))
                    .child(swatches),
            )
            .child(
                settings_card(cx)
                    .child(card_heading("Automatic chat titles").mt_0())
                    .child(modes)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().secondary_foreground)
                            .child(help),
                    ),
            )
            .child(card_heading("Desktop updates").mt_0());
        self.updater.panel(body, cx)
    }
}
