use super::*;
use crate::panels::entries;
use gpui_kit::base::{HandleEdge, resize_handle};
use gpui_kit::component::FocusTrapElement;
use gpui_kit::component::TitleBar;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenuItem};
use settings::Section;

pub(super) const SIDEBAR_MIN: Pixels = px(220.);
pub(super) const SIDEBAR_IDEAL: Pixels = px(248.);
pub(super) const SIDEBAR_MAX: Pixels = px(320.);
const SIDEBAR_KEY_STEP: f32 = 16.;

#[derive(Clone, Copy)]
struct SidebarDrag;

const MODES: &[Page] = &[
    Page::Chat,
    Page::Zots,
    Page::Agents,
    Page::Generate,
    #[cfg(voice_enabled)]
    Page::Voice,
    Page::Computer,
];
const MANAGE: &[(&str, Glyph, Page)] = &[
    ("Model Library", Glyph::Library, Page::Models),
    ("Recommended", Glyph::Star, Page::Recommendations),
    ("Download Models", Glyph::CircleArrowDown, Page::Discover),
    (
        "Engine",
        Glyph::SlidersHorizontal,
        Page::Preferences(Section::Engine),
    ),
    ("Runtimes", Glyph::Box, Page::Runtimes),
    ("Downloads", Glyph::Download, Page::Downloads),
    ("Workspace Modes", Glyph::SlidersHorizontal, Page::Modes),
    (
        "Chat",
        Glyph::MessagesSquare,
        Page::Preferences(Section::Chat),
    ),
    ("Agent", Glyph::Bot, Page::Preferences(Section::Agent)),
    (
        "Computer Use",
        Glyph::Monitor,
        Page::Preferences(Section::Computer),
    ),
    (
        "Generate",
        Glyph::Sparkles,
        Page::Preferences(Section::Generate),
    ),
    #[cfg(voice_enabled)]
    ("Voice", Glyph::Mic, Page::Preferences(Section::Voice)),
    (
        "Automations",
        Glyph::RefreshCw,
        Page::Preferences(Section::Automations),
    ),
    (
        "Conversation Options",
        Glyph::MessagesSquare,
        Page::Settings,
    ),
    ("Chat Tools", Glyph::Wrench, Page::Tools),
    ("Memory", Glyph::Brain, Page::Memories),
    ("Knowledge", Glyph::BookOpen, Page::Knowledge),
    ("Web Search", Glyph::Cloud, Page::Preferences(Section::Web)),
    (
        "MCP Servers",
        Glyph::Wrench,
        Page::Preferences(Section::Mcp),
    ),
    (
        "Remote Models",
        Glyph::Box,
        Page::Preferences(Section::Remote),
    ),
    (
        "OpenAI Server",
        Glyph::Monitor,
        Page::Preferences(Section::Server),
    ),
    ("Pairing", Glyph::Link2, Page::Devices),
    ("Users & Devices", Glyph::Users, Page::Users),
    ("Connections", Glyph::Cloud, Page::Host),
    (
        "Customization",
        Glyph::SlidersHorizontal,
        Page::Customization,
    ),
    (
        "Advanced",
        Glyph::SlidersHorizontal,
        Page::Preferences(Section::Advanced),
    ),
    ("Support", Glyph::Settings, Page::Support),
];

impl Page {
    pub(super) fn available_in_build(&self) -> bool {
        cfg!(voice_enabled) || (*self != Page::Voice && *self != Page::Preferences(Section::Voice))
    }

    pub(super) fn panel_icon(&self) -> Glyph {
        let section = self.section();
        match section {
            Page::Chat | Page::Settings => Glyph::MessagesSquare,
            Page::Agents => Glyph::Bot,
            Page::Generate => Glyph::Sparkles,
            Page::Voice => Glyph::Mic,
            Page::Computer => Glyph::Monitor,
            _ => MANAGE
                .iter()
                .find(|(_, _, page)| page == &section)
                .map(|(_, icon, _)| *icon)
                .unwrap_or(Glyph::SlidersHorizontal),
        }
    }
    fn section(&self) -> Self {
        match self {
            Page::Agent(_) => Page::Agents,
            Page::Steps(_) | Page::Control => Page::Computer,
            Page::Build => Page::Runtimes,
            Page::Profile(_) => Page::Models,
            Page::Files(_) => Page::Discover,
            Page::Archives(_) => Page::Knowledge,
            Page::Updates => Page::Customization,
            other => other.clone(),
        }
    }
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = brazier, no_json)]
pub(super) enum Entry {
    New,
    Incognito,
    Privacy,
    Sidebar,
    Search,
    Refresh,
    Palette,
    ChooseModel,
    Downloads,
    Manage,
    CheckUpdates,
    Background,
    Quit,
    Stop,
    Visit(Page),
    Mode(usize),
    Connections,
    Welcome,
    Model(String),
    Chat(String),
    UnloadModel,
    ExportChat,
    OpenInference,
    RunDream,
    About,
    Minimize,
    Zoom,
    Help,
    ReportIssue,
}

const SHORTCUTS: &[(&str, bool, Entry)] = &[
    ("w", false, Entry::Background),
    ("n", false, Entry::New),
    ("n", true, Entry::Incognito),
    ("i", true, Entry::Privacy),
    ("f", false, Entry::Search),
    ("b", false, Entry::Sidebar),
    ("k", false, Entry::Palette),
    ("m", true, Entry::ChooseModel),
    ("r", false, Entry::Refresh),
    (",", false, Entry::Manage),
    ("j", false, Entry::Downloads),
    (".", false, Entry::Stop),
];

fn shortcut(key: &str, shift: bool) -> Option<Entry> {
    if !shift && let Ok(number) = key.parse::<usize>() {
        return (1..=MODES.len())
            .contains(&number)
            .then(|| Entry::Mode(number - 1));
    }
    SHORTCUTS
        .iter()
        .find(|(k, s, _)| *k == key && *s == shift)
        .map(|(_, _, e)| e.clone())
}

fn mode_key(page: &Page) -> &'static str {
    match page {
        Page::Chat => "chat",
        Page::Zots => "zots",
        Page::Agents => "agent",
        Page::Generate => "generate",
        Page::Voice => "voice",
        Page::Computer => "computer",
        _ => unreachable!("Expected a workspace"),
    }
}

fn enabled_modes(modes: &Value) -> impl Iterator<Item = Page> {
    let none_visible = MODES.iter().all(|page| modes[mode_key(page)] == false);
    MODES
        .iter()
        .filter(move |page| {
            modes[mode_key(page)] != false || (none_visible && **page == Page::Chat)
        })
        .cloned()
}

#[cfg(target_os = "macos")]
gpui_kit::actions!(brazier, [Quit, Hide]);

/// Install key bindings and application menus for every platform. macOS uses
/// the native menu bar; Windows and Linux render the shared `AppMenuBar` from
/// the same menu definitions.
pub fn install_menus(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
    }
    let mut keys = vec![];
    #[cfg(target_os = "macos")]
    keys.extend([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
    ]);
    let mut bind = |key: &str, entry: Entry| {
        keys.push(
            KeyBinding::load(key, Box::new(entry), None, false, None, cx)
                .expect("Workspace shortcut"),
        );
    };
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    for (key, shift, entry) in SHORTCUTS {
        bind(
            &format!("{modifier}-{}{key}", if *shift { "shift-" } else { "" }),
            entry.clone(),
        );
    }
    for i in 0..MODES.len() {
        bind(&format!("{modifier}-{}", i + 1), Entry::Mode(i));
    }
    if !cfg!(target_os = "macos") {
        bind("ctrl-q", Entry::Quit);
    }
    cx.bind_keys(keys);
    refresh_menus(&Value::Null, cx);
}

fn menu_definitions(modes: &Value) -> Vec<Menu> {
    use gpui_kit::component::input;
    let mut workspace = vec![
        MenuItem::action("Find Conversations", Entry::Search),
        MenuItem::action("Toggle Sidebar", Entry::Sidebar),
        MenuItem::action("Choose Model…", Entry::ChooseModel),
        MenuItem::action("Toggle Incognito", Entry::Privacy),
        MenuItem::action("Command Palette…", Entry::Palette),
        MenuItem::separator(),
        MenuItem::action("Connections…", Entry::Connections),
        MenuItem::action("Inference Settings…", Entry::OpenInference),
        MenuItem::action("Manage", Entry::Manage),
        MenuItem::action("Downloads…", Entry::Downloads),
        MenuItem::separator(),
        MenuItem::action("Unload Model", Entry::UnloadModel),
        MenuItem::action("Run Memory Dreaming", Entry::RunDream),
        MenuItem::separator(),
        MenuItem::action("Stop Response", Entry::Stop),
        MenuItem::action("Refresh", Entry::Refresh),
        MenuItem::separator(),
    ];
    for (i, page) in enabled_modes(modes).enumerate() {
        workspace.push(MenuItem::action(page.label(), Entry::Mode(i)));
    }

    #[cfg(target_os = "macos")]
    let app_items = vec![
        MenuItem::action("About Brazier", Entry::About),
        MenuItem::action("Check for Updates…", Entry::CheckUpdates),
        MenuItem::action("Welcome to Brazier…", Entry::Welcome),
        MenuItem::separator(),
        MenuItem::action("Settings…", Entry::Manage),
        MenuItem::action("Inference Settings…", Entry::OpenInference),
        MenuItem::separator(),
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action("Hide Brazier", Hide),
        MenuItem::separator(),
        MenuItem::action("Quit Brazier", Quit),
    ];
    #[cfg(not(target_os = "macos"))]
    let app_items = vec![
        MenuItem::action("About Brazier", Entry::About),
        MenuItem::action("Check for Updates…", Entry::CheckUpdates),
        MenuItem::action("Welcome to Brazier…", Entry::Welcome),
        MenuItem::separator(),
        MenuItem::action("Settings…", Entry::Manage),
        MenuItem::action("Inference Settings…", Entry::OpenInference),
        MenuItem::separator(),
        MenuItem::action("Quit Brazier", Entry::Quit),
    ];

    vec![
        Menu::new("Brazier").items(app_items),
        Menu::new("File").items([
            MenuItem::action("New Chat", Entry::New),
            MenuItem::action("New Incognito Chat", Entry::Incognito),
            MenuItem::separator(),
            MenuItem::action("Export Conversation…", Entry::ExportChat),
            MenuItem::separator(),
            MenuItem::action("Close Window", Entry::Background),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("Workspace").items(workspace),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Entry::Minimize),
            MenuItem::action("Toggle Full Screen", Entry::Zoom),
            MenuItem::action("Close Window", Entry::Background),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Brazier Help", Entry::Help),
            MenuItem::action("Report an Issue…", Entry::ReportIssue),
        ]),
    ]
}

/// Refresh the platform menu bar after workspace modes change.
fn highlighted_snippet(
    cx: &App,
    id: impl Into<ElementId>,
    snippet: String,
    query: &str,
) -> Stateful<Div> {
    let query_lower = query.trim().to_lowercase();
    let lower = snippet.to_lowercase();
    let mut line = div()
        .id(id)
        .flex()
        .flex_wrap()
        .line_clamp(2)
        .min_w_0()
        .text_size(px(11.))
        .line_height(relative(1.35));
    let tip = snippet.clone();
    if query_lower.is_empty() || lower.len() != snippet.len() {
        line = line.child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(snippet),
        );
    } else {
        let mut cursor = 0usize;
        while let Some(found) = lower[cursor..].find(&query_lower) {
            let start = cursor + found;
            let end = start + query_lower.len();
            if start > cursor {
                line = line.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(snippet[cursor..start].to_owned()),
                );
            }
            line = line.child(
                div()
                    .text_color(cx.theme().primary)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(snippet[start..end].to_owned()),
            );
            cursor = end;
            if end >= snippet.len() {
                break;
            }
        }
        if cursor < snippet.len() {
            line = line.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(snippet[cursor..].to_owned()),
            );
        }
    }
    line.tooltip(move |window, cx| {
        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
    })
}

pub fn refresh_menus(modes: &Value, cx: &mut App) {
    let menus = menu_definitions(modes);
    #[cfg(target_os = "macos")]
    {
        cx.set_menus(menus);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if cx.has_global::<gpui_kit::component::GlobalState>() {
            gpui_kit::component::GlobalState::global_mut(cx).set_app_menus(
                menus.into_iter().map(Menu::owned).collect::<Vec<_>>(),
            );
        }
    }
}

/// Shortcut label for a command palette entry, if it has one.
pub(crate) fn shortcut_for_entry(entry: &Entry) -> Option<String> {
    if let Entry::Mode(index) = entry {
        return Some(crate::ember::shortcut_label(&(index + 1).to_string(), false));
    }
    if matches!(entry, Entry::Quit) {
        return Some(crate::ember::shortcut_label("q", false));
    }
    SHORTCUTS
        .iter()
        .find(|(_, _, candidate)| candidate == entry)
        .map(|(key, shift, _)| crate::ember::shortcut_label(key, *shift))
}

pub(crate) fn remembered_manage_page(appearance: &Value) -> Page {
    appearance["manage_page"]
        .as_str()
        .and_then(|label| {
            MANAGE
                .iter()
                .find(|(candidate, _, _)| *candidate == label)
                .map(|(_, _, page)| page.clone())
        })
        .unwrap_or(Page::Models)
}

pub(crate) fn remember_manage_page(appearance: &mut Value, page: &Page) {
    let section = match page {
        Page::Updates => Page::Customization,
        other => other.section(),
    };
    let Some((label, _, _)) = MANAGE.iter().find(|(_, _, candidate)| *candidate == section) else {
        return;
    };
    if !appearance.is_object() {
        *appearance = serde_json::json!({});
    }
    appearance["manage_page"] = serde_json::json!(label);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Picker {
    Hosts,
    Connections,
    Downloads,
    Commands,
    Models,
    Settings,
    Inference,
    Tools,
    Welcome,
}

fn picker_model_size(model: &Value) -> Option<u64> {
    let base = model["size_bytes"]
        .as_u64()
        .or_else(|| model["bytes"].as_u64())
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let projectors: u64 = entries(&model["projectors"])
        .iter()
        .filter_map(|projector| {
            let key = projector["filename"]
                .as_str()
                .or_else(|| projector["name"].as_str())
                .or_else(|| projector["path"].as_str())
                .unwrap_or_default()
                .to_owned();
            if key.is_empty() || !seen.insert(key) {
                return None;
            }
            projector["size_bytes"]
                .as_u64()
                .or_else(|| projector["bytes"].as_u64())
        })
        .sum();
    let total = base.saturating_add(projectors);
    (total > 0).then_some(total)
}

fn picker_model_size_label(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.)
    } else if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.)
    } else if bytes >= 1_000 {
        format!("{:.1} KB", bytes as f64 / 1_000.)
    } else {
        format!("{bytes} B")
    }
}

fn picker_model_fit(
    model: &Value,
    size: Option<u64>,
    hardware: &Value,
) -> Option<(String, crate::ember::Tone)> {
    if let Some(label) = model["fit_label"]
        .as_str()
        .or_else(|| model["fit"].as_str())
        .filter(|label| !label.is_empty())
    {
        let lower = label.to_lowercase();
        let tone = if lower.contains("too large") || lower.contains("none") {
            crate::ember::Tone::Danger
        } else if lower.contains("offload") || lower.contains("tight") || lower.contains("cpu") {
            crate::ember::Tone::Warning
        } else {
            crate::ember::Tone::Success
        };
        return Some((label.to_owned(), tone));
    }
    let size = size?;
    if !hardware.is_object() {
        return None;
    }
    let gpu = hardware["gpu_offload_memory_bytes"]
        .as_u64()
        .or_else(|| hardware["vram_bytes"].as_u64());
    let system = hardware["memory_bytes"].as_u64();
    if let Some(gpu) = gpu {
        if (size as f64) <= (gpu as f64) * 0.7 {
            return Some(("Fits GPU".into(), crate::ember::Tone::Success));
        }
        return if system.is_some_and(|system| (size as f64) <= (system as f64) * 0.6) {
            Some(("Fits with offload".into(), crate::ember::Tone::Warning))
        } else {
            Some(("Too large".into(), crate::ember::Tone::Danger))
        };
    }
    let unified = hardware["os"].as_str() == Some("macos")
        || hardware["amd_apu"] == true
        || hardware["intel_igpu"] == true
        || hardware["gpu"].is_null();
    if !unified {
        return None;
    }
    match system {
        Some(system) if (size as f64) <= (system as f64) * 0.6 => {
            Some(("Fits in RAM".into(), crate::ember::Tone::Success))
        }
        Some(_) => Some(("Too large".into(), crate::ember::Tone::Danger)),
        None => None,
    }
}

fn picker_model_capabilities(model: &Value) -> Vec<(Glyph, &'static str)> {
    let caps = &model["capabilities"];
    let accepts = |kind: &str| {
        caps["input_modalities"]
            .as_array()
            .is_some_and(|modalities| modalities.iter().any(|value| value == kind))
    };
    let mut icons = Vec::new();
    if accepts("image") || caps["vision"] == true {
        icons.push((Glyph::Image, "Vision"));
    }
    if caps["tools"] == true {
        icons.push((Glyph::Wrench, "Tools"));
    }
    if caps["reasoning"] == true
        || caps["reasoning_modes"]
            .as_array()
            .is_some_and(|modes| !modes.is_empty())
    {
        icons.push((Glyph::Brain, "Reasoning"));
    }
    if accepts("audio") || !caps["audio_input"].is_null() {
        icons.push((Glyph::Mic, "Audio"));
    }
    if caps["computer_use"] == true {
        icons.push((Glyph::Monitor, "Computer use"));
    }
    icons
}

fn model_detail(model: &Value) -> String {
    let id = text(&model["id"]);
    let caps = &model["capabilities"];
    let mut parts = vec![];
    if let Some(engine) = model["engine"].as_str().filter(|s| !s.is_empty()) {
        parts.push(engine.to_owned());
    }
    if let Some(tokens) = caps["max_context_length"].as_u64() {
        parts.push(format!("{tokens} context"));
    }
    if id.starts_with("remote:") {
        parts.push("Remote".into());
    } else if id.contains("-ext:") {
        parts.push("External library".into());
    } else if let Some((source, _)) = id.rsplit_once('/') {
        parts.push(source.rsplit(':').next().unwrap_or(source).to_owned());
    }
    let accepts = |kind: &str| {
        caps["input_modalities"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == kind))
    };
    for (enabled, label) in [
        (accepts("image"), "Vision"),
        (caps["tools"] == true, "Tools"),
        (
            caps["reasoning"] == true
                || caps["reasoning_modes"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty()),
            "Reasoning",
        ),
        (accepts("audio") || !caps["audio_input"].is_null(), "Audio"),
        (caps["computer_use"] == true, "Computer use"),
    ] {
        if enabled {
            parts.push(label.into());
        }
    }
    if parts.is_empty() {
        return "Local library".into();
    }
    parts.join(" · ")
}

fn move_highlight(index: usize, count: usize, up: bool, wrap: bool) -> usize {
    if count == 0 {
        return 0;
    }
    let last = count - 1;
    match (up, index.min(last)) {
        (true, 0) if wrap => last,
        (false, i) if i == last && wrap => 0,
        (true, i) => i.saturating_sub(1),
        (false, i) => (i + 1).min(last),
    }
}

fn model_override_count(profile: &Value) -> usize {
    profile.as_object().map_or(0, |fields| {
        fields
            .iter()
            .filter(|(key, value)| {
                key.as_str() != "kind"
                    && !value.is_null()
                    && !value.as_array().is_some_and(Vec::is_empty)
            })
            .count()
    })
}

impl Desktop {
    pub(crate) fn picker_model(&self) -> &str {
        match self.page {
            Page::Agent(_) => self.panel["session"]["model"].as_str().unwrap_or_default(),
            Page::Computer => self.computer_model(),
            Page::Chat => match &self.model_operation {
                Some(Command::Load(id)) => id,
                _ => self.residency["model_id"].as_str().unwrap_or_default(),
            },
            _ => &self.model,
        }
    }

    fn picker_models(&self) -> Vec<&Value> {
        if self.picker == Some(Picker::Models) && self.page == Page::Computer {
            self.computer_models()
        } else {
            self.models
                .iter()
                .filter(|model| chat_model(model))
                .collect()
        }
    }

    pub fn reset_highlight(&mut self, cx: &App) {
        self.selected_index =
            if self.picker == Some(Picker::Models) && self.filter.read(cx).value().is_empty() {
                self.picker_models()
                    .into_iter()
                    .position(|m| m["id"] == self.picker_model())
                    .unwrap_or_default()
            } else {
                0
            };
        self.picker_scroll.set_offset(Point::default());
        if self.selected_index != 0 {
            self.picker_scroll.scroll_to_item(self.selected_index);
        }
    }

    pub(super) fn open_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker_return = window.focused(cx);
        self.picker = Some(Picker::Downloads);
        self.download_error = None;
        self.load_extension_recipes(cx);
        self.overlay_focus.focus(window, cx);
        if !self.busy && !self.polling {
            self.polling = self.jobs.send(Job::Poll(session::Poll::Downloads)).is_ok();
        }
        cx.notify();
    }

    pub fn navigate(&mut self, page: Page) {
        let page = if page == Page::Updates {
            self.updater.check();
            Page::Customization
        } else {
            page
        };
        if self.busy || self.page == page || !page.available_in_build() {
            return;
        }
        self.delete_confirm.disarm();
        if !MODES.contains(&page.section()) {
            self.manage_page = page.section();
            self.sidebar_visible = true;
            self.persist_manage_page();
        }
        if matches!(page, Page::Models | Page::Downloads) && !self.options.private {
            self.page = page;
            self.start(Job::Refresh);
        } else if page == Page::Chat {
            self.page = page;
            self.status.clear();
            self.notice.clear();
        } else {
            self.start(Job::Work(Command::Visit(page)));
        }
    }

    pub(crate) fn persist_sidebar_preferences(&mut self) {
        if cfg!(test) {
            return;
        }
        let mut prefs = self.appearance.clone();
        if !prefs.is_object() {
            prefs = serde_json::json!({});
        }
        prefs["sidebar_visible"] = serde_json::json!(self.sidebar_visible);
        prefs["sidebar_width"] = serde_json::json!(self.sidebar_width.as_f32());
        remember_manage_page(&mut prefs, &self.manage_page);
        if settings::appearance::save(&prefs).is_ok() {
            self.appearance = prefs;
        }
    }

    pub(crate) fn persist_manage_page(&mut self) {
        if cfg!(test) {
            return;
        }
        let mut prefs = self.appearance.clone();
        remember_manage_page(&mut prefs, &self.manage_page);
        if settings::appearance::save(&prefs).is_ok() {
            self.appearance = prefs;
        }
    }

    fn persist_sidebar_width(&mut self) {
        if cfg!(test) {
            return;
        }
        let mut prefs = self.appearance.clone();
        if !prefs.is_object() {
            prefs = serde_json::json!({});
        }
        prefs["sidebar_width"] = serde_json::json!(self.sidebar_width.as_f32());
        if settings::appearance::save(&prefs).is_ok() {
            self.appearance = prefs;
        }
    }

    fn arm_delete_confirm(
        &mut self,
        chat: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_confirm.arm(chat);
        self.delete_confirm_focus.focus(window, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(ember::InlineConfirm::TIMEOUT)
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.delete_confirm.expire(std::time::Instant::now()) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn new_chat(&mut self, private: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.delete_confirm.disarm();
        if self.options.private && self.incognito_has_content(cx) {
            self.after_discard = Some(AfterDiscard::New(private));
        } else {
            self.reset_chat(private, window, cx);
            self.draft.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn start_inline_rename(
        &mut self,
        id: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete_confirm.disarm();
        self.rename_chat_id = Some(id);
        self.rename_chat.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn commit_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.rename_chat_id.take() else {
            return;
        };
        let title = self.rename_chat.read(cx).value().trim().to_owned();
        if !title.is_empty() {
            self.start(Job::Work(Command::Rename(id, title)));
        }
        self.draft.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_chat_id.take().is_some() {
            self.draft.read(cx).focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    pub fn show_picker(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.picker.is_none() {
            self.picker_return = window.focused(cx);
        }
        self.delete_confirm.disarm();
        self.picker = Some(picker);
        if picker == Picker::Models && self.page == Page::Chat {
            self.refresh_model_picker_profiles(cx);
        }
        self.filter.update(cx, |s, cx| {
            s.set_placeholder(
                if picker == Picker::Models {
                    "Search models, engines or capabilities"
                } else {
                    "Find a command"
                },
                window,
                cx,
            );
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        self.reset_highlight(cx);
        cx.notify();
    }

    pub fn dismiss_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker == Some(Picker::Settings) && self.chat_settings.saving {
            return;
        }
        if self.picker == Some(Picker::Inference) {
            if self.inference.as_ref().is_some_and(|state| state.saving) {
                return;
            }
            if self
                .inference
                .take()
                .is_some_and(|state| state.from_model_picker)
            {
                self.picker = Some(Picker::Models);
                self.filter.read(cx).focus_handle(cx).focus(window, cx);
                cx.notify();
                return;
            }
        }
        if self.picker == Some(Picker::Connections) {
            if self.busy {
                return;
            }
            self.restore_connections();
        }
        self.picker = None;
        self.confirm_delete = false;
        self.delete_confirm.disarm();
        if let Some(focus) = self.picker_return.take() {
            focus.focus(window, cx);
        } else if self.page == Page::Chat {
            self.draft.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn execute(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker == Some(Picker::Connections) && self.busy {
            return;
        }
        let picking_model = self.picker == Some(Picker::Models);
        if self.picker.is_some() {
            self.dismiss_picker(window, cx);
        }
        if !self.busy
            && let Page::Preferences(section) = self.page
            && matches!(
                entry,
                Entry::New
                    | Entry::Incognito
                    | Entry::Privacy
                    | Entry::Manage
                    | Entry::Visit(_)
                    | Entry::Refresh
                    | Entry::Search
                    | Entry::Chat(_)
                    | Entry::ChooseModel
                    | Entry::Model(_)
                    | Entry::Mode(_)
                    | Entry::CheckUpdates
                    | Entry::About
            )
            && !matches!(entry,Entry::Visit(page) if *page==self.page)
            && self.settings.dirty(section, cx)
        {
            self.settings.pending = Some(entry.clone());
            cx.notify();
            return;
        }
        match entry {
            Entry::Background => self.background(window, cx),
            Entry::Quit => cx.quit(),
            Entry::Stop => self.stop_response(),
            Entry::Sidebar => {
                self.delete_confirm.disarm();
                self.sidebar_visible = !self.sidebar_visible;
                self.persist_sidebar_preferences();
            }
            Entry::Downloads => self.open_downloads(window, cx),
            Entry::CheckUpdates if cfg!(sparkle) => self.updater.check(),
            Entry::About => self.navigate(Page::Support),
            Entry::Minimize => window.minimize_window(),
            Entry::Zoom => window.toggle_fullscreen(),
            Entry::Help => cx.open_url("https://github.com/dylancvdean/brazier#readme"),
            Entry::ReportIssue => cx.open_url("https://github.com/dylancvdean/brazier/issues"),
            _ if self.busy => return,
            Entry::Palette => self.show_picker(Picker::Commands, window, cx),
            Entry::CheckUpdates => {
                self.updater.check();
                self.navigate(Page::Customization);
            }
            Entry::ChooseModel => {
                self.navigate(Page::Chat);
                self.show_picker(Picker::Models, window, cx)
            }
            Entry::Connections => {
                self.picker_return = window.focused(cx);
                self.refresh_hosts(cx);
                self.open_connections(window, cx);
            }
            Entry::Welcome => self.open_welcome(window, cx),
            Entry::Mode(i) => {
                let page = enabled_modes(&self.modes).nth(*i);
                if let Some(page) = page {
                    self.execute(&Entry::Visit(page), window, cx);
                }
            }
            Entry::Manage => self.toggle_manage(cx),
            Entry::UnloadModel => {
                self.start(Job::Work(Command::Unload));
            }
            Entry::ExportChat => {
                if !self.chat.is_empty() && !self.options.private {
                    self.start(Job::Work(Command::Export(self.chat.clone())));
                } else {
                    self.status = "Open a saved conversation before exporting.".into();
                }
            }
            Entry::OpenInference => self.open_inference(window, cx),
            Entry::RunDream => self.trigger_dream_now(cx),
            Entry::New => self.new_chat(false, window, cx),
            Entry::Incognito => self.new_chat(true, window, cx),
            Entry::Privacy => self.new_chat(!self.options.private, window, cx),
            Entry::Search => {
                self.navigate(Page::Chat);
                self.sidebar_visible = true;
                self.search.read(cx).focus_handle(cx).focus(window, cx);
            }
            Entry::Refresh if self.page == Page::Host => self.refresh_hosts(cx),
            Entry::Refresh => self.start(match &self.page {
                Page::Chat if !self.chat.is_empty() && !self.options.private => {
                    Job::Sync(self.chat.clone())
                }
                Page::Chat | Page::Models | Page::Downloads => Job::Refresh,
                p => Job::Work(Command::Visit(p.clone())),
            }),
            Entry::Visit(p) => {
                if *p == Page::Host {
                    self.refresh_hosts(cx);
                }
                self.navigate(p.clone());
                if *p == Page::Chat {
                    self.draft.read(cx).focus_handle(cx).focus(window, cx);
                }
            }
            Entry::Chat(id) => self.start(Job::Open(id.clone())),
            Entry::Model(id) => {
                if picking_model && self.page == Page::Computer {
                    self.computer.model = id.clone();
                    self.remember();
                    cx.notify();
                    return;
                }
                if picking_model && let Page::Agent(session) = &self.page {
                    if id != self.picker_model() && self.can_change_agent_model() {
                        self.start(Job::Work(Command::SetAgentModel(
                            session.clone(),
                            id.clone(),
                        )));
                    }
                    return;
                }
                if !picking_model {
                    self.navigate(Page::Chat);
                }
                if self.page == Page::Chat && self.model_operation.is_none() {
                    if id != self.picker_model() {
                        self.start(Job::Work(Command::Load(id.clone())));
                    } else {
                        self.model = id.clone();
                        self.model_is_explicit = true;
                        self.remember();
                        self.refresh_residency(cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn entries(&self, cx: &App) -> Vec<(String, String, Entry)> {
        let mut items = vec![];
        let query = self.filter.read(cx).value().to_lowercase();
        let mut add = |label: &str, detail: &str, entry| {
            let haystack = format!("{label} {detail}").to_lowercase();
            if query.split_whitespace().all(|word| haystack.contains(word)) {
                items.push((label.to_owned(), detail.to_owned(), entry));
            }
        };
        let commands = self.picker == Some(Picker::Commands);
        if commands {
            add("New Chat", "Chat", Entry::New);
            add("Manage Connections…", "Switch host", Entry::Connections);
            add("Welcome to Brazier…", "Setup", Entry::Welcome);
            add("New Incognito Chat", "Chat", Entry::Incognito);
            add("Choose Model…", "Chat", Entry::ChooseModel);
            add("Check for Updates…", "Brazier", Entry::CheckUpdates);
            add("Quit Brazier", "Brazier", Entry::Quit);
            add(
                if self.options.private {
                    "Leave Incognito"
                } else {
                    "Enter Incognito"
                },
                "Chat",
                Entry::Privacy,
            );
            add("Search Conversations", "Chat", Entry::Search);
            add("Unload Model", "Model", Entry::UnloadModel);
            add("Export Conversation", "Chat JSON", Entry::ExportChat);
            add(
                "Open Inference Settings",
                "Chat and Agent",
                Entry::OpenInference,
            );
            add("Run Memory Dreaming", "Memory", Entry::RunDream);
            add("Toggle Sidebar", "View", Entry::Sidebar);
            add("Refresh", "View", Entry::Refresh);
            for page in enabled_modes(&self.modes) {
                add(page.label(), "Workspace", Entry::Visit(page));
            }
            for (label, _, page) in MANAGE {
                add(
                    label,
                    "Manage",
                    if *page == Page::Downloads {
                        Entry::Downloads
                    } else {
                        Entry::Visit(page.clone())
                    },
                );
            }
        }
        for model in self.picker_models() {
            let id = text(&model["id"]);
            add(&id, &model_detail(model), Entry::Model(id.clone()));
        }
        if commands {
            for chat in &self.chats {
                add(
                    &text(&chat["title"]),
                    "Conversation",
                    Entry::Chat(text(&chat["id"])),
                );
            }
        }
        items
    }

    fn submit_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        macro_rules! ready {
            ($field:expr) => {{
                let editor = $field.read(cx);
                editor.focus_handle(cx).is_focused(window) && !editor.is_composing()
            }};
        }
        match &self.page {
            Page::Chat if ready!(self.draft) => {
                if self.can_interrupt_chat(cx) {
                    self.interrupt_and_send(cx);
                } else {
                    self.send(window, cx);
                }
            }
            Page::Zots if self.zots.tab == zots::ZotTab::Chat && ready!(self.zots.draft) => {
                self.zot_send_message(window, cx)
            }
            Page::Generate if !self.busy && ready!(self.fields.generate) => {
                self.submit_generation(cx)
            }
            Page::Agents if !self.busy && ready!(self.fields.agent) => self.submit_agent(cx),
            Page::Agent(id)
                if ready!(self.fields.agent)
                    && panels::entries(&self.panel["runs"])
                        .iter()
                        .any(session::active_run) =>
            {
                self.queue_agent(id.clone(), None, window, cx)
            }
            _ => return false,
        }
        true
    }

    pub fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        self.delete_confirm.expire(std::time::Instant::now());
        if self.delete_confirm.suppress_repeat(event.is_held) {
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key.key == "escape" && self.delete_confirm.disarm() {
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.picker.is_none() && self.rename_chat_id.is_some() {
            if key.key == "escape" {
                self.cancel_inline_rename(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if key.key == "enter" && !key.modifiers.shift && !key.modifiers.alt {
                self.commit_inline_rename(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }
        if key.key == "escape" && self.confirm_delete {
            self.confirm_delete = false;
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if !cfg!(target_os = "macos")
            && key.key == "q"
            && key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.shift
        {
            cx.quit();
            cx.stop_propagation();
            return;
        }
        if self.picker.is_some() {
            if matches!(self.picker, Some(Picker::Models | Picker::Commands))
                && self.filter.read(cx).is_composing()
            {
                return;
            }
            match key.key.as_str() {
                "escape" => self.dismiss_picker(window, cx),
                // Root handles Tab/Shift-Tab through the active focus trap.
                "tab" => return,
                _ if !matches!(self.picker, Some(Picker::Commands | Picker::Models)) => return,
                "enter" => {
                    let items = self.entries(cx);
                    if let Some((_, _, entry)) =
                        items.get(self.selected_index).or_else(|| items.first())
                    {
                        self.execute(entry, window, cx);
                    }
                }
                "up" | "down" => {
                    self.selected_index = move_highlight(
                        self.selected_index,
                        self.entries(cx).len(),
                        key.key == "up",
                        self.picker == Some(Picker::Models),
                    );
                    self.picker_scroll.scroll_to_item(self.selected_index);
                    cx.notify();
                }
                _ => return,
            }
        } else if key.key == "enter"
            && !key.modifiers.shift
            && !key.modifiers.alt
            && (key.modifiers.control || key.modifiers.platform)
            && self.can_interrupt_chat(cx)
        {
            self.interrupt_and_send(cx);
        } else if key.key == "enter"
            && !key.modifiers.shift
            && !key.modifiers.alt
            && self.after_discard.is_none()
            && self.submit_focused(window, cx)
        {
            // Consume before the editor inserts a newline or emits another submit.
        } else if key.key == "escape" && self.after_discard.is_some() {
            self.after_discard = None;
        } else if key.key == "escape" && self.computer.fullscreen.is_some() {
            self.exit_computer_fullscreen(window);
        } else if key.key == "escape"
            && self.page == Page::Control
            && self.foreground_controls.is_some()
        {
            self.status = "Stopping desktop control…".into();
            self.cancel_foreground();
        } else if !key.modifiers.alt
            && (if cfg!(target_os = "macos") {
                key.modifiers.platform
            } else {
                key.modifiers.control
            })
        {
            if key.key == "enter" && !key.modifiers.shift && self.page == Page::Chat {
                self.send(window, cx);
            } else if let Some(entry) = shortcut(&key.key, key.modifiers.shift) {
                self.execute(&entry, window, cx);
            } else {
                return;
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub fn picker_overlay(&self, cx: &Context<Self>) -> impl IntoElement {
        let trigger = self
            .picker
            .and_then(|picker| self.composer_bounds.borrow().get(&picker).copied());
        let place = |popup: AnyElement| {
            if let Some(bounds) = trigger {
                anchored()
                    .attach(bounds, Anchor::TopCenter)
                    .anchor(Anchor::BottomCenter)
                    .offset(point(px(0.), px(-7.)))
                    .snap_to_window_with_margin(px(10.))
                    .child(popup)
                    .into_any_element()
            } else {
                popup
            }
        };
        let backdrop = div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_center()
            .occlude()
            .child(
                div()
                    .id("dismiss")
                    .absolute()
                    .inset_0()
                    .when(
                        matches!(
                            self.picker,
                            Some(
                                Picker::Commands
                                    | Picker::Downloads
                                    | Picker::Connections
                                    | Picker::Welcome,
                            )
                        ),
                        |d| d.bg(black().opacity(0.38)),
                    )
                    .on_click(cx.listener(|v, _, w, cx| v.dismiss_picker(w, cx))),
            );
        if self.picker == Some(Picker::Hosts) {
            return backdrop.child(
                div()
                    .id("hosts-popup-shell")
                    .focus_trap("hosts-focus-trap", &self.overlay_focus)
                    .role(Role::Dialog)
                    .aria_label("Hosts")
                    .child(self.host_popover(cx)),
            );
        }
        if self.picker == Some(Picker::Welcome) {
            return backdrop.child(
                div()
                    .id("welcome-popup-shell")
                    .focus_trap("welcome-focus-trap", &self.overlay_focus)
                    .role(Role::Dialog)
                    .aria_label("Welcome to Brazier")
                    .child(self.welcome_overlay(cx)),
            );
        }
        let popup = card(cx, 12.)
            .occlude()
            .flex()
            .flex_col()
            .w(px(460.))
            .p_5()
            .gap_3()
            .shadow_xl();
        if self.picker == Some(Picker::Connections) {
            return backdrop.child(
                popup
                    .w(px(600.))
                    .max_h(relative(0.88))
                    .track_focus(&self.overlay_focus)
                    .focus_trap("connections-focus-trap", &self.overlay_focus)
                    .role(Role::Dialog)
                    .aria_label("Connections")
                    .child(
                        row()
                            .justify_between()
                            .child(page_title("Connections"))
                            .child(
                                control("done-connections", "Done", false, cx)
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|v, _, w, cx| v.dismiss_picker(w, cx))),
                            ),
                    )
                    .child(
                        column()
                            .id("connection-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(self.connections_panel(cx)),
                    )
                    .when(self.busy, |d| d.child(caption(self.status.clone(), cx)))
                    .when_some(self.connections.error.as_ref(), |d, err| {
                        d.child(notice(err, cx))
                    }),
            );
        }
        if self.picker == Some(Picker::Downloads) {
            return backdrop.child(
                popup
                    .w(px(510.))
                    .max_h(relative(0.86))
                    .track_focus(&self.overlay_focus)
                    .focus_trap("downloads-focus-trap", &self.overlay_focus)
                    .role(Role::Dialog)
                    .aria_label("Downloads and Setup")
                    .child(
                        row()
                            .justify_between()
                            .child(page_title("Downloads & Setup"))
                            .child(
                                control("done-downloads", "Done", false, cx)
                                    .on_click(cx.listener(|v, _, w, cx| v.dismiss_picker(w, cx))),
                            ),
                    )
                    .child(
                        column()
                            .id("download-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(self.download_content(cx)),
                    )
                    .when_some(self.download_error.as_ref(), |d, err| {
                        d.child(notice(err, cx))
                    }),
            );
        }
        if let Some(picker @ (Picker::Settings | Picker::Tools | Picker::Inference)) = self.picker {
            let tools = picker == Picker::Tools;
            let title = if tools {
                "Tools and memory"
            } else if picker == Picker::Inference {
                if self
                    .inference
                    .as_ref()
                    .is_some_and(|state| state.from_model_picker)
                {
                    "Model settings"
                } else {
                    "Inference settings"
                }
            } else {
                "Chat settings"
            };
            let body = column().id(title).gap_3().flex_shrink_0();
            let contents = if tools && self.tools_request {
                body.child(caption("Loading tools…", cx))
            } else if tools {
                self.tools_panel(body, cx)
            } else if picker == Picker::Inference {
                self.inference_panel(body, cx)
            } else {
                self.settings_panel(body, cx)
            };
            return backdrop.child(place(
                popup
                    .w(px(if picker == Picker::Inference {
                        520.
                    } else {
                        392.
                    }))
                    .p_3()
                    .track_focus(&self.overlay_focus)
                    .focus_trap("panel-focus-trap", &self.overlay_focus)
                    .role(Role::Dialog)
                    .aria_label(title)
                    .max_h(px(410.))
                    .child(
                        row()
                            .justify_between()
                            .flex_shrink_0()
                            .pb_2()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        Icon::new(if tools {
                                            Glyph::Wrench
                                        } else {
                                            Glyph::SlidersHorizontal
                                        })
                                        .small()
                                        .text_color(cx.theme().primary),
                                    )
                                    .child(heading(title).mt_0()),
                            )
                            .child(
                                icon_button("close-panel", Glyph::X, "Close")
                                    .ghost()
                                    .on_click(cx.listener(|v, _, w, cx| v.dismiss_picker(w, cx))),
                            ),
                    )
                    .child(crate::observed(
                        column()
                            .id("panel-scroll")
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(contents),
                    ))
                    .when(picker == Picker::Inference, |popup| {
                        popup.child(
                            row()
                                .pt_2()
                                .justify_end()
                                .child(self.inference_save_button(cx)),
                        )
                    })
                    .into_any_element(),
            ));
        }
        let entries = self.entries(cx);
        let models = self.picker == Some(Picker::Models);
        let count = entries.len();
        let mut list = column()
            .id("matches")
            .track_scroll(&self.picker_scroll)
            .h(px(if models { 254. } else { 285. }))
            .overflow_y_scroll()
            .gap(px(3.));
        if entries.is_empty() {
            let filter_text = self.filter.read(cx).value().trim().to_owned();
            if models && filter_text.is_empty() && self.picker_models().is_empty() {
                if self.busy
                    || self.loading_page.is_some()
                    || (!self.models_loaded && self.status == "Loading…")
                {
                    list = list.child(
                        row()
                            .gap_2()
                            .p_2()
                            .child(crate::ember::spinner(cx))
                            .child(caption("Loading models…", cx)),
                    );
                } else {
                    list = list.child(
                        column()
                            .gap_1()
                            .p_2()
                            .child(caption("No models installed", cx))
                            .child(caption(
                                "Download a model or connect to a host with models already installed.",
                                cx,
                            )),
                    );
                }
            } else {
                list = list.child(
                    column()
                        .gap_1()
                        .p_2()
                        .child(caption(
                            if models {
                                "No matching models"
                            } else {
                                "No matches"
                            },
                            cx,
                        ))
                        .when(!filter_text.is_empty(), |d| {
                            d.child(caption(
                                format!("Nothing matches \"{filter_text}\"."),
                                cx,
                            ))
                        }),
                );
            }
        }
        for (i, (label, detail, entry)) in entries.into_iter().enumerate() {
            let highlighted = i
                == if self.selected_index < count {
                    self.selected_index
                } else {
                    0
                };
            let button = if let Entry::Model(id) = &entry {
                let selected = id
                    == if models {
                        self.picker_model()
                    } else {
                        &self.model
                    };
                let model = self
                    .picker_models()
                    .into_iter()
                    .find(|model| model["id"] == id.as_str())
                    .cloned()
                    .unwrap_or_else(|| json!({"id": id}));
                let loaded_id = text(&self.residency["model_id"]);
                let loaded = models && !loaded_id.is_empty() && loaded_id == *id;
                let preparing = matches!(
                    &self.model_operation,
                    Some(Command::Load(loading)) if loading == id
                );
                let size = picker_model_size(&model);
                let hardware = if self.hardware.is_object() {
                    &self.hardware
                } else {
                    &self.panel["hardware"]
                };
                let fit = picker_model_fit(&model, size, hardware);
                let dot_color: Hsla = if loaded {
                    match self.residency["placement"].as_str().unwrap_or_default() {
                        "gpu" => rgb(0x4ade80).into(),
                        "cpu_offload" => rgb(0xf59e0b).into(),
                        "ssd_streaming" => rgb(0xef4444).into(),
                        _ => cx.theme().success,
                    }
                } else {
                    cx.theme().muted_foreground
                };
                let caps = picker_model_capabilities(&model);
                let full_tip = format!("{}\n{}", model_name(id), id);
                crate::ember::button(("entry", i))
                    .ghost()
                    .h(px(56.))
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .accessibility_label(full_tip.clone())
                    .toggled(selected)
                    .when(selected, |b| b.bg(cx.theme().accent))
                    .when(highlighted, |b| b.border_1().border_color(cx.theme().ring))
                    .when(preparing, |b| b.child(crate::ember::spinner(cx)))
                    .when(!preparing, |b| {
                        let dot_tip = if loaded {
                            match self.residency["placement"].as_str().unwrap_or_default() {
                                "gpu" => "Loaded on GPU".to_owned(),
                                "cpu_offload" => "Loaded with CPU offload".to_owned(),
                                "ssd_streaming" => "Streaming from SSD".to_owned(),
                                _ => "Loaded".to_owned(),
                            }
                        } else {
                            "Not loaded".to_owned()
                        };
                        b.child(
                            div()
                                .id(("model-residency-dot", i))
                                .size(px(7.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(dot_color)
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(dot_tip.clone())
                                        .build(window, cx)
                                }),
                        )
                        .child(
                            Icon::new(if selected {
                                Glyph::CircleCheck
                            } else {
                                Glyph::Box
                            })
                            .small()
                            .text_color(cx.theme().primary),
                        )
                    })
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap(px(4.))
                                    .min_w_0()
                                    .child(
                                        crate::ember::ellipsis(
                                            ("model-picker-name", i),
                                            model_name(id),
                                            cx,
                                        )
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .when(loaded, |r| {
                                        r.child(crate::ember::badge(
                                            "Loaded",
                                            crate::ember::Tone::Success,
                                            cx,
                                        ))
                                    })
                                    .when_some(size, |r, bytes| {
                                        r.child(crate::ember::badge(
                                            picker_model_size_label(bytes),
                                            crate::ember::Tone::Neutral,
                                            cx,
                                        ))
                                    })
                                    .when_some(fit.clone(), |r, (fit_label, tone)| {
                                        r.child(crate::ember::badge(fit_label, tone, cx))
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(detail.clone()),
                            ),
                    )
                    .when(!caps.is_empty(), |b| {
                        b.child(
                            row().gap_1().children(caps.into_iter().enumerate().map(
                                |(cap_index, (glyph, tip))| {
                                    crate::observed(
                                        div()
                                            .id(("picker-capability", i * 10 + cap_index))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(glyph)
                                                    .with_size(px(13.))
                                                    .text_color(cx.theme().muted_foreground),
                                            )
                                            .tooltip(move |window, cx| {
                                                gpui_kit::component::tooltip::Tooltip::new(tip)
                                                    .build(window, cx)
                                            }),
                                    )
                                },
                            )),
                        )
                    })
                    .when(preparing, |b| {
                        b.child(caption("Preparing…", cx))
                    })
                    .when(selected && !preparing, |b| {
                        b.child(
                            Icon::new(Glyph::Check)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                    })
            } else {
                list_button(("entry", i), label.clone(), highlighted, cx).child(caption(detail, cx))
            };
            let shortcut = if self.picker == Some(Picker::Commands) {
                shortcut_for_entry(&entry)
            } else {
                None
            };
            let settings_model = match &entry {
                Entry::Model(id) if models && self.page == Page::Chat => Some(id.clone()),
                _ => None,
            };
            let picker_row_id = match &entry {
                Entry::Model(id) if models && self.page == Page::Chat => Some(id.clone()),
                _ => None,
            };
            let row_tooltip = match &entry {
                Entry::Model(id) if models => format!("{}\n{}", model_name(id), id),
                _ => label.clone(),
            };
            list = list.child(
                row()
                    .flex_shrink_0()
                    .on_mouse_move(cx.listener(move |v, _, _, cx| {
                        if v.selected_index != i {
                            v.selected_index = i;
                            cx.notify();
                        }
                    }))
                    .child(
                        div().flex_1().min_w_0().child(
                            button
                                .tooltip(row_tooltip)
                                .on_click(cx.listener(move |v, _, w, cx| v.execute(&entry, w, cx))),
                        ),
                    )
                    .when_some(shortcut, |row, hint| {
                        row.child(div().flex_shrink_0().px(px(space::XS)).child(Kbd::label(hint)))
                    })
                    .when_some(settings_model, |row, id| {
                        let count = model_override_count(&self.model_picker_profiles[&id]);
                        let tooltip = if count == 0 {
                            format!("Settings for {}", model_name(&id))
                        } else {
                            format!("Settings for {} · {count} overrides", model_name(&id))
                        };
                        row.child(
                            icon_button(("model-settings", i), Glyph::Settings, "Model settings")
                                .ghost()
                                .tooltip(tooltip.clone())
                                .accessibility_label(tooltip)
                                .when(count > 0, |button| {
                                    button
                                        .toggled(true)
                                        .child(div().text_size(px(11.)).child(count.to_string()))
                                })
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_model_inference(id.clone(), true, w, cx);
                                })),
                        )
                    })
                    .when_some(picker_row_id, |row, id| {
                        let loaded_id = text(&self.residency["model_id"]);
                        let loaded = !loaded_id.is_empty() && loaded_id == id;
                        let preparing = matches!(
                            &self.model_operation,
                            Some(Command::Load(loading)) if *loading == id
                        );
                        let busy = self.busy || self.model_operation.is_some();
                        if preparing {
                            row.child(caption("Loading…", cx).px(px(space::XS)))
                        } else if loaded {
                            let unload_id = id.clone();
                            row.child(
                                control(("picker-unload", i), "Unload", false, cx)
                                    .ghost()
                                    .disabled(busy)
                                    .tooltip(format!("Unload {}", model_name(&unload_id)))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if !v.busy && v.model_operation.is_none() {
                                            v.start(Job::Work(Command::Unload));
                                        }
                                        cx.notify();
                                    })),
                            )
                        } else {
                            let load_id = id.clone();
                            row.child(
                                control(("picker-load", i), "Load", false, cx)
                                    .ghost()
                                    .disabled(busy)
                                    .tooltip(format!("Load {}", model_name(&load_id)))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if !v.busy && v.model_operation.is_none() {
                                            v.start(Job::Work(Command::Load(load_id.clone())));
                                        }
                                        cx.notify();
                                    })),
                            )
                        }
                    }),
            );
        }
        backdrop.child(place(
            popup
                .track_focus(&self.overlay_focus)
                .focus_trap("picker-focus-trap", &self.overlay_focus)
                .role(Role::Dialog)
                .aria_label(if models {
                    "Choose a model"
                } else {
                    "Command palette"
                })
                .when(models, |d| {
                    d.w(px(412.)).p(px(14.)).gap_2().child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Choose a model"),
                    )
                })
                .child(
                    crate::ember::field(&self.filter, cx)
                        .prefix(Icon::new(Glyph::Search))
                        .cleanable(true),
                )
                .child(list)
                .when(models, |d| {
                    d.child(
                        row()
                            .pt_2()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .justify_between()
                            .child(
                                control("manage-models", "Manage Models…", false, cx).on_click(
                                    cx.listener(|v, _, w, cx| {
                                        v.execute(&Entry::Visit(Page::Models), w, cx)
                                    }),
                                ),
                            )
                            .child(caption(
                                format!("{count} of {} models", self.picker_models().len()),
                                cx,
                            )),
                    )
                })
                .into_any_element(),
        ))
    }

    pub fn set_modes(&mut self, modes: Value, cx: &mut Context<Self>) {
        if self.modes != modes {
            self.modes = modes;
            refresh_menus(&self.modes, cx);
            if let Some(menu_bar) = self.menu_bar.clone() {
                menu_bar.update(cx, |bar, cx| bar.reload(cx));
            }
        }
    }

    pub fn modes_panel(&self, mut body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        body =
            body.child("Choose which workspaces appear in the toolbar. Keep at least one enabled.");
        let count = enabled_modes(&self.modes).count();
        for page in MODES {
            let key = mode_key(page);
            let on = enabled_modes(&self.modes).any(|p| &p == page);
            let description = match key {
                "chat" => "Private conversations with local chat models.",
                "zots" => "Primary Zot and any named persistent agents allowed on this host.",
                "agent" => "Workspace tasks that edit files and run commands.",
                "generate" => "Image and video generation with sd.cpp models.",
                "voice" => "Realtime speech with vLLM-Omni or Fish MLX native-tool voice models.",
                "computer" => "Supervised browser and desktop tasks.",
                _ => "",
            };
            let unavailable = key == "computer" && cfg!(windows);
            body = body.child(
                column()
                    .gap_1()
                    .child(
                        crate::ember::toggle(key)
                            .label(page.label())
                            .disabled(self.busy || unavailable || (on && count == 1))
                            .when(unavailable, |toggle| {
                                toggle.tooltip("Not available on Windows yet.")
                            })
                            .checked(on)
                            .on_change(cx.listener(move |v, on, _, cx| {
                                let mut modes = v.modes.clone();
                                modes[key] = Value::Bool(*on);
                                v.start(Job::Work(Command::SetModes(modes)));
                                cx.notify()
                            })),
                    )
                    .when(!description.is_empty(), |column| {
                        column.child(caption(description, cx))
                    }),
            );
        }
        body
    }

    fn toggle_manage(&mut self, cx: &mut Context<Self>) {
        if MODES.contains(&self.page.section()) && self.manage_page == Page::Host {
            self.refresh_hosts(cx);
        }
        self.navigate(if MODES.contains(&self.page.section()) {
            self.manage_page.clone()
        } else {
            enabled_modes(&self.modes).next().unwrap_or(Page::Chat)
        });
    }

    fn visible_section(&self) -> Page {
        self.loading_page.as_ref().unwrap_or(&self.page).section()
    }

    pub fn toolbar(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let section = self.visible_section();
        let compact = window.viewport_size().width < px(ember::breakpoint::COMPACT)
            || window.viewport_size().height < px(ember::breakpoint::SHORT);
        let narrow = window.viewport_size().width < px(ember::breakpoint::NARROW);
        let docked = self.sidebar_visible && !narrow;
        let width = if docked {
            self.sidebar_width
        } else if cfg!(target_os = "macos") {
            // This slot also replaces the native traffic-light inset removed below.
            px(132.)
        } else {
            px(44.)
        };
        let mut modes = group(cx);
        for (i, page) in enabled_modes(&self.modes).enumerate() {
            let label = if page == Page::Computer {
                "Computer"
            } else {
                page.label()
            };
            modes = modes.child(
                segment(("mode", i), label, section == page, cx)
                    .when(compact, |b| b.px(px(space::XS + space::HAIR)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.execute(&Entry::Visit(page.clone()), w, cx)
                    })),
            );
        }
        let open_downloads = self
            .downloads
            .iter()
            .filter(|j| domains::models::downloads::is_open_job(j))
            .count();
        let active_downloads = self
            .downloads
            .iter()
            .filter(|j| domains::models::downloads::is_active_job(j))
            .count();
        let actions = group(cx)
            .child(
                icon_button(
                    "commands",
                    Glyph::Command,
                    format!("Command Palette ({})", ember::shortcut_label("k", false)),
                )
                .ghost()
                .on_click(cx.listener(|v, _, w, cx| v.show_picker(Picker::Commands, w, cx))),
            )
            .child(
                crate::ember::button("downloads")
                    .ghost()
                    .h(px(CONTROL_HEIGHT))
                    .px(px(if open_downloads > 0 { space::SM } else { 6. }))
                    .rounded(px(radius::CONTROL))
                    .accessibility_label("Downloads")
                    .tooltip(format!("Downloads ({})", ember::shortcut_label("j", false)))
                    .when(
                        active_downloads > 0 || open_downloads > 0 || section == Page::Downloads,
                        |d| d.text_color(cx.theme().primary),
                    )
                    .when(section == Page::Downloads, |d| d.bg(cx.theme().accent))
                    .child(
                        row()
                            .gap(px(5.))
                            .items_center()
                            .child(Icon::new(Glyph::Download).with_size(px(15.)).text_color(
                                if active_downloads > 0 || section == Page::Downloads {
                                    cx.theme().primary
                                } else {
                                    cx.theme().foreground
                                },
                            ))
                            .when(open_downloads > 0, |r| {
                                r.child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(if active_downloads > 0 {
                                            cx.theme().primary
                                        } else {
                                            cx.theme().secondary
                                        })
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if active_downloads > 0 {
                                            cx.theme().primary_foreground
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .child(open_downloads.to_string()),
                                )
                            }),
                    )
                    .on_click(cx.listener(|v, _, w, cx| v.open_downloads(w, cx))),
            )
            .child(
                icon_button(
                    "manage",
                    Glyph::SlidersHorizontal,
                    format!("Manage ({})", ember::shortcut_label(",", false)),
                )
                .ghost()
                    .when(!MODES.contains(&section), |b| {
                        b.text_color(cx.theme().primary).bg(cx.theme().accent)
                    })
                    .on_click(cx.listener(|v, _, w, cx| v.execute(&Entry::Manage, w, cx))),
            );
        let bar = row()
            .w_full()
            .h(px(ember::size::TOOLBAR))
            .flex_shrink_0()
            .bg(cx.theme().background.opacity(0.82))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                row()
                    .w(width)
                    .flex_shrink_0()
                    .h_full()
                    .justify_end()
                    .pr(px(space::SM))
                    .when(docked, |d| d.bg(cx.theme().sidebar))
                    .child(
                        icon_button(
                            "sidebar",
                            if self.sidebar_visible {
                                Glyph::PanelLeftClose
                            } else {
                                Glyph::PanelLeftOpen
                            },
                            format!(
                                "{} ({})",
                                if self.sidebar_visible {
                                    "Hide Sidebar"
                                } else {
                                    "Show Sidebar"
                                },
                                ember::shortcut_label("b", false)
                            ),
                        )
                        .ghost()
                        .on_click(cx.listener(|v, _, w, cx| v.execute(&Entry::Sidebar, w, cx))),
                    ),
            )
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .px(px(space::SM))
                    .gap(px(space::SM))
                    .child(modes)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(type_scale::HEADING))
                            .when(!compact, |d| d.child("Brazier")),
                    )
                    .child(actions),
            );
        if cfg!(target_os = "macos") {
            TitleBar::new()
                .pl_0()
                .h(px(ember::size::TOOLBAR))
                .border_0()
                .bg(transparent_black())
                .child(bar)
                .into_any_element()
        } else {
            bar.into_any_element()
        }
    }

    fn export_chat(&mut self, id: String, cx: &mut Context<Self>) {
        if self.options.private {
            self.status = "Export is unavailable for incognito chats.".into();
        } else {
            self.start(Job::Work(Command::Export(id)));
        }
        cx.notify();
    }

    fn history(&self, cx: &Context<Self>) -> Div {
        let raw_query = self.search.read(cx).value().trim().to_owned();
        let query = raw_query.to_lowercase();
        let content_results = self
            .matches
            .as_ref()
            .filter(|(q, _)| !query.is_empty() && *q == query);
        let searching = !query.is_empty()
            && (self.searching || content_results.is_none());
        let mut entries: Vec<(Value, Option<String>)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for chat in &self.chats {
            if !chat["agent_session_id"].is_null() {
                continue;
            }
            let title = text(&chat["title"]).to_lowercase();
            if query.is_empty() || title.contains(&query) {
                let id = text(&chat["id"]);
                seen.insert(id.clone());
                let snippet = content_results.and_then(|(_, rows)| {
                    rows.iter()
                        .find(|row| text(&row["id"]) == id)
                        .and_then(|row| {
                            row["matches"].as_array().and_then(|matches| {
                                matches
                                    .iter()
                                    .find_map(|hit| hit["snippet"].as_str().map(str::to_owned))
                            })
                        })
                });
                entries.push((chat.clone(), snippet));
            }
        }
        if let Some((_, rows)) = content_results {
            for row in rows {
                if !row["agent_session_id"].is_null() && row["agent_session_id"].is_string() {
                    continue;
                }
                let id = text(&row["id"]);
                if seen.contains(&id) {
                    continue;
                }
                let snippet = row["matches"].as_array().and_then(|matches| {
                    matches
                        .iter()
                        .find_map(|hit| hit["snippet"].as_str().map(str::to_owned))
                });
                seen.insert(id);
                entries.push((row.clone(), snippet));
            }
        }
        let mut list = column()
            .id("history")
            .flex_1()
            .min_h_0()
            .px(px(6.))
            .overflow_y_scroll()
            .gap(px(2.));
        let mut empty = true;
        for (i, (chat, snippet)) in entries.iter().enumerate() {
            empty = false;
            let title = text(&chat["title"]);
            let display_title = if title.trim().is_empty() {
                "New conversation".into()
            } else {
                title.replace(['\n', '\r'], " ")
            };
            let id = text(&chat["id"]);
            let active = self.page == Page::Chat && self.chat == id;
            let renaming = self.rename_chat_id.as_deref() == Some(id.as_str());
            let open_id = id.clone();
            let export_id = id.clone();
            let del_id = id.clone();
            let rename_id = id.clone();
            let rename_title = title.clone();
            let rename_title_click = rename_title.clone();
            let rename_title_action = rename_title.clone();
            let title_block: AnyElement = if renaming {
                row()
                    .id(("chat-rename", i))
                    .gap_1()
                    .capture_key_down(cx.listener(|v, event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if key.key == "enter" && !event.is_held && !key.modifiers.shift && !key.modifiers.alt {
                            window.prevent_default();
                            cx.stop_propagation();
                            v.commit_inline_rename(window, cx);
                        } else if key.key == "escape" {
                            window.prevent_default();
                            cx.stop_propagation();
                            v.cancel_inline_rename(window, cx);
                        }
                    }))
                    .child(
                        div().flex_1().min_w_0().child(
                            crate::ember::field(&self.rename_chat, cx)
                                .small()
                                .aria_label("Conversation title"),
                        ),
                    )
                    .child(
                        icon_button(("chat-rename-save", i), Glyph::Check, "Save name")
                            .ghost()
                            .size(px(ember::size::ICON_TARGET))
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.commit_inline_rename(window, cx);
                            })),
                    )
                    .child(
                        icon_button(("chat-rename-cancel", i), Glyph::X, "Cancel rename")
                            .ghost()
                            .size(px(ember::size::ICON_TARGET))
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.cancel_inline_rename(window, cx);
                            })),
                    )
                    .into_any_element()
            } else {
                list_button(("chat", i), display_title.clone(), active, cx)
                    .tooltip(display_title.clone())
                    .on_click(cx.listener(move |v, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            v.start_inline_rename(
                                open_id.clone(),
                                rename_title_click.clone(),
                                window,
                                cx,
                            );
                        } else {
                            v.delete_confirm.disarm();
                            v.rename_chat_id = None;
                            v.start(Job::Open(open_id.clone()));
                            cx.notify()
                        }
                    }))
                    .into_any_element()
            };
            let mut row_item = row()
                .id(("chat-history-row", i))
                .group(format!("chat-history-hover-{i}"))
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .rounded(px(radius::CONTROL))
                .when(active, |r| r.bg(cx.theme().accent.opacity(0.55)))
                .child(div().flex_1().min_w_0().child(title_block));
            if let Some(snippet) = snippet {
                row_item = row_item.child(
                    div()
                        .ml(px(10.))
                        .mr(px(6.))
                        .pb(px(3.))
                        .child(crate::observed(highlighted_snippet(cx, ("chat-snippet", i), snippet.clone(), &raw_query))),
                );
            }
            let armed = self.delete_confirm.is_armed_for(&id);
            if armed && !self.busy {
                row_item = row_item
                    .child(
                        control(("chat-del-confirm", i), "Delete?", true, cx)
                            .track_focus(&self.delete_confirm_focus)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.delete_confirm.take(&del_id) {
                                    v.start(Job::Work(Command::Remove(del_id.clone())));
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        control(("chat-del-cancel", i), "Cancel", false, cx).on_click(
                            cx.listener(|v, _, _, cx| {
                                v.delete_confirm.disarm();
                                cx.notify();
                            }),
                        ),
                    );
            } else if !self.busy && !renaming {
                let actions = row().gap_0().child(
                    icon_button(("chat-rename", i), Glyph::Pencil, "Rename chat")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.start_inline_rename(
                                rename_id.clone(),
                                rename_title_action.clone(),
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    icon_button(("chat-export", i), Glyph::Download, "Export chat JSON")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.delete_confirm.disarm();
                            v.export_chat(export_id.clone(), cx);
                        })),
                )
                .child(
                    icon_button(("chat-del", i), Glyph::Trash, "Delete chat")
                        .ghost()
                        .size(px(ember::size::ICON_TARGET))
                        .text_color(cx.theme().muted_foreground)
                        .on_click(cx.listener(move |v, _, window, cx| {
                            v.arm_delete_confirm(del_id.clone(), window, cx);
                        })),
                );
                row_item = row_item.child(
                    div()
                        .opacity(0.0)
                        .group_hover(format!("chat-history-hover-{i}"), |style| {
                            style.opacity(1.)
                        })
                        .child(actions),
                );
            }
            let menu_open = id.clone();
            let menu_export = id.clone();
            let menu_delete = id.clone();
            let menu_rename = id.clone();
            let menu_title = title.clone();
            let weak = cx.weak_entity();
            let weak_export = weak.clone();
            let weak_delete = weak.clone();
            let weak_rename = weak.clone();
            let row_item = row_item.context_menu(move |menu, _, _| {
                let open = menu_open.clone();
                let export = menu_export.clone();
                let delete = menu_delete.clone();
                let rename = menu_rename.clone();
                let rename_title = menu_title.clone();
                let weak_export = weak_export.clone();
                let weak_delete = weak_delete.clone();
                let weak_rename = weak_rename.clone();
                menu.item(PopupMenuItem::new("Open chat").on_click({
                    let weak = weak.clone();
                    move |_, _, cx| {
                        let open = open.clone();
                        let _ = weak.update(cx, |v, cx| {
                            v.delete_confirm.disarm();
                            v.start(Job::Open(open.clone()));
                            cx.notify();
                        });
                    }
                }))
                .item(PopupMenuItem::new("Rename chat").on_click(move |_, window, cx| {
                    let rename = rename.clone();
                    let rename_title = rename_title.clone();
                    let _ = weak_rename.update(cx, |v, cx| {
                        v.start_inline_rename(rename.clone(), rename_title.clone(), window, cx);
                    });
                }))
                .item(PopupMenuItem::new("Export chat JSON").on_click(move |_, _, cx| {
                    let export = export.clone();
                    let _ = weak_export.update(cx, |v, cx| {
                        v.delete_confirm.disarm();
                        v.export_chat(export.clone(), cx);
                    });
                }))
                .separator()
                .item(
                    PopupMenuItem::new("Delete chat")
                        .danger()
                        .on_click(move |_, window, cx| {
                            let delete = delete.clone();
                            let _ = weak_delete.update(cx, |v, cx| {
                                v.arm_delete_confirm(delete.clone(), window, cx);
                            });
                        }),
                )
            });
            list = list.child(row_item);
        }
        if searching {
            list = list.child(crate::observed(
                row()
                    .id("history-searching")
                    .gap_2()
                    .px(px(10.))
                    .py(px(6.))
                    .child(crate::ember::spinner(cx))
                    .child(caption("Searching…", cx)),
            ));
        }
        if empty && !searching {
            list = list.child(crate::observed(
                column()
                    .id("history-empty")
                    .px(px(10.))
                    .py(px(12.))
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .child(if query.is_empty() {
                                "No saved chats yet"
                            } else {
                                "No matches"
                            }),
                    )
                    .when(!query.is_empty(), |d| {
                        d.child(caption(
                            format!("No conversations match \"{raw_query}\". Search checks titles and message text."),
                            cx,
                        ))
                    }),
            ));
        }
        let mut container = column()
            .flex_1()
            .min_h_0()
            .child(
                column()
                    .p(px(space::SM + space::HAIR))
                    .gap(px(space::SM + space::HAIR))
                    .child(
                        crate::ember::button("new")
                            .h(px(ember::size::ROW))
                            .w_full()
                            .cursor_pointer()
                            .rounded(px(radius::CONTROL))
                            .border_color(cx.theme().border)
                            .accessibility_label("New chat")
                            .tooltip("New chat")
                            .child(
                                Icon::new(Glyph::Plus)
                                    .with_size(px(14.))
                                    .text_color(cx.theme().primary),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(type_scale::LABEL))
                                    .text_color(cx.theme().foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("New chat"),
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.new_chat(false, w, cx))),
                    )
                    .child(
                        crate::ember::field(&self.search, cx)
                            .small()
                            .aria_label("Search conversations")
                            .text_size(px(type_scale::LABEL))
                            .min_h(px(27.))
                            .prefix(
                                Icon::new(Glyph::Search)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .cleanable(true),
                    ),
            )
            .child(
                row()
                    .pl(px(14.))
                    .pr(px(4.))
                    .justify_between()
                    .child(caption("Recent", cx))
                    .child(
                        icon_button("history-import", Glyph::Upload, "Import Chat")
                            .ghost()
                            .tooltip("Import chat JSON")
                            .size(px(ember::size::ICON_TARGET))
                            .text_color(cx.theme().muted_foreground)
                            .disabled(self.busy || self.options.private)
                            .on_click(cx.listener(|v, _, _, cx| v.pick_file(true, cx))),
                    ),
            )
            .child(list);
        if !self.chat.is_empty() && !self.options.private {
            let history = &self.run_history;
            let count = history.runs.len();
            let toggle_label = if count > 0 {
                format!("Run history · {count}")
            } else {
                "Run history".to_owned()
            };
            let mut panel = column()
                .mx(px(8.))
                .mb(px(8.))
                .rounded(px(radius::GROUP))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().group_box)
                .child(crate::observed(
                    row()
                        .id("run-history-toggle")
                        .role(Role::Button)
                        .aria_label(toggle_label.clone())
                        .cursor_pointer()
                        .px(px(space::SM))
                        .py(px(6.))
                        .gap_2()
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.run_history.open = !v.run_history.open;
                            if v.run_history.open
                                && v.run_history.runs.is_empty()
                                && !v.run_history.loading
                            {
                                v.refresh_run_history(cx);
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(if history.open {
                                Glyph::ChevronDown
                            } else {
                                Glyph::ChevronRight
                            })
                            .small()
                            .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .child(toggle_label),
                        )
                        .when(history.loading, |r| r.child(crate::ember::spinner(cx))),
                ));
            if history.open {
                if let Some(error) = &history.error {
                    panel = panel.child(
                        column()
                            .px(px(space::SM))
                            .pb(px(space::SM))
                            .gap_1()
                            .child(caption(error.clone(), cx).text_color(cx.theme().danger))
                            .child(
                                control("run-history-retry", "Retry", false, cx).on_click(
                                    cx.listener(|v, _, _, cx| v.refresh_run_history(cx)),
                                ),
                            ),
                    );
                } else if history.loading && history.runs.is_empty() {
                    panel = panel.child(
                        row()
                            .px(px(space::SM))
                            .pb(px(space::SM))
                            .gap_2()
                            .child(crate::ember::spinner(cx))
                            .child(caption("Loading run history…", cx)),
                    );
                } else if history.runs.is_empty() {
                    panel = panel.child(
                        div()
                            .px(px(space::SM))
                            .pb(px(space::SM))
                            .child(caption("No recorded runs for this conversation.", cx)),
                    );
                } else {
                    for (i, run) in history.runs.iter().rev().take(12).enumerate() {
                        let model = text(&run["model"]);
                        let created = crate::ember::humanize_timestamp(&text(&run["created_at"]));
                        let error = run["error"].as_str().unwrap_or_default().to_owned();
                        let response = run["response_text"].as_str().unwrap_or_default().to_owned();
                        let status = if !error.is_empty() {
                            "Failed"
                        } else {
                            "Completed"
                        };
                        panel = panel.child(crate::observed(
                            column()
                                .id(("run-history-row", i))
                                .px(px(space::SM))
                                .py(px(6.))
                                .gap(px(2.))
                                .border_t_1()
                                .border_color(cx.theme().border)
                                .child(
                                    row()
                                        .gap_2()
                                        .child(
                                            crate::ember::ellipsis(
                                                ("run-history-model", i),
                                                if model.is_empty() {
                                                    "Run".to_owned()
                                                } else {
                                                    model_name(&model)
                                                },
                                                cx,
                                            )
                                            .flex_1()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM),
                                        )
                                        .child(crate::ember::badge(
                                            status,
                                            if error.is_empty() {
                                                crate::ember::Tone::Neutral
                                            } else {
                                                crate::ember::Tone::Danger
                                            },
                                            cx,
                                        )),
                                )
                                .when(!created.is_empty(), |d| {
                                    d.child(caption(created, cx))
                                })
                                .when(!error.is_empty(), |d| {
                                    d.child(
                                        crate::ember::clamped_text(
                                            ("run-history-error", i),
                                            error,
                                            2,
                                            cx,
                                        )
                                        .text_size(px(11.))
                                        .text_color(cx.theme().danger),
                                    )
                                })
                                .when(!response.is_empty(), |d| {
                                    d.child(crate::observed(
                                        crate::ember::clamped_text(
                                            ("run-history-response", i),
                                            response,
                                            2,
                                            cx,
                                        )
                                        .text_size(px(11.))
                                        .text_color(cx.theme().secondary_foreground),
                                    ))
                                }),
                        ));
                    }
                }
            }
            container = container.child(panel);
        }
        container
    }

    fn management(&self, cx: &Context<Self>) -> Stateful<Div> {
        let mut nav = column()
            .id("manage-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(space::MD))
            .pb(px(space::SM))
            .gap(px(space::HAIR));
        let section = self.visible_section();
        for (i, (label, glyph, page)) in MANAGE.iter().enumerate() {
            if let Some(header) = match page {
                Page::Models => Some("Models & Engine"),
                Page::Modes => Some("Workspace Modes"),
                Page::Knowledge => Some("Integrations & API"),
                Page::Devices => Some("Access"),
                Page::Customization => Some("App"),
                _ => None,
            } {
                nav = nav.child(
                    crate::ember::section_label(header, cx)
                        .px(px(space::SM))
                        .mt(px(space::SM))
                        .mb(px(space::HAIR)),
                );
            }
            nav = nav.child(
                list_button(("manage", i), label.to_string(), section == *page, cx)
                    .h(px(ember::size::ROW))
                    .px(px(space::SM))
                    .icon(Icon::new(*glyph).with_size(px(14.)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.execute(&Entry::Visit(page.clone()), w, cx)
                    })),
            );
        }
        nav
    }

    pub fn sidebar(&self, cx: &Context<Self>) -> Div {
        let online = self.queue_client.is_some() && self.sync_error.is_none();
        let status = if online {
            "Connected"
        } else if self.busy {
            "Connecting…"
        } else {
            "Offline"
        };
        let host = self.host_name();
        let content = match self.visible_section() {
            Page::Chat | Page::Voice => self.history(cx).into_any_element(),
            Page::Agents | Page::Generate | Page::Computer | Page::Zots => {
                self.workspace_history(cx).into_any_element()
            }
            _ => self.management(cx).into_any_element(),
        };
        column()
            .w(self.sidebar_width)
            .h_full()
            .relative()
            .flex_shrink_0()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .on_drag_move(
                cx.listener(|view, event: &DragMoveEvent<SidebarDrag>, _, cx| {
                    let width = (event.event.position.x - event.bounds.left())
                        .clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                    if view.sidebar_width != width {
                        view.sidebar_width = width;
                        cx.notify();
                    }
                }),
            )
            .child(content)
            .child(
                div()
                    .p(px(space::LG - space::XS))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        crate::ember::button("host")
                            .w_full()
                            .h(px(ember::size::HOST_ROW))
                            .rounded(px(ember::radius::CONTROL))
                            .border_color(cx.theme().border)
                            .cursor_pointer()
                            .accessibility_label(format!("{host}, {status}"))
                            .tooltip(format!("Switch host · {host}"))
                            .child(
                                div()
                                    .size(px(ember::size::STATUS_DOT))
                                    .rounded_full()
                                    .bg(if online {
                                        cx.theme().success
                                    } else {
                                        cx.theme().muted_foreground
                                    }),
                            )
                            .child(
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::NORMAL)
                                    .child(
                                        crate::ember::middle_ellipsis(
                                            "host-selector-name",
                                            host.to_owned(),
                                            cx,
                                        )
                                        .text_size(px(type_scale::LABEL))
                                        .text_color(cx.theme().foreground),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(type_scale::CAPTION))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(status),
                                    ),
                            )
                            .child(
                                Icon::new(Glyph::ChevronsUpDown)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.open_hosts(w, cx))),
                    ),
            )
            .child(
                resize_handle("sidebar-edge", Axis::Horizontal)
                    .inside(HandleEdge::Trailing)
                    .track_focus(&self.sidebar_resize_focus)
                    .tab_index(0)
                    .role(Role::Slider)
                    .aria_label("Resize sidebar")
                    .aria_numeric_value(self.sidebar_width.as_f32() as f64)
                    .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                        let key = event.keystroke.key.as_str();
                        let delta = match key {
                            "left" => -SIDEBAR_KEY_STEP,
                            "right" => SIDEBAR_KEY_STEP,
                            "home" => {
                                view.sidebar_width = SIDEBAR_IDEAL;
                                view.persist_sidebar_width();
                                cx.stop_propagation();
                                cx.notify();
                                return;
                            }
                            _ => return,
                        };
                        view.sidebar_width = px((view.sidebar_width.as_f32() + delta).clamp(
                            SIDEBAR_MIN.as_f32(),
                            SIDEBAR_MAX.as_f32(),
                        ));
                        view.persist_sidebar_width();
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|view, _, _, _| view.persist_sidebar_width()),
                    )
                    .on_drag(SidebarDrag, |_, _, _, cx| cx.new(|_| EmptyView))
                    .on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            view.sidebar_width = SIDEBAR_IDEAL;
                            view.persist_sidebar_width();
                            cx.notify();
                        }
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{MANAGE, MODES, Page};

    #[test]
    fn voice_requires_build_opt_in() {
        let modes = serde_json::json!({"voice":true});
        assert_eq!(
            super::enabled_modes(&modes).any(|p| p == Page::Voice),
            cfg!(voice_enabled)
        );
        assert_eq!(
            MANAGE.iter().any(|(label, _, _)| *label == "Voice"),
            cfg!(voice_enabled)
        );
        let only_voice = serde_json::json!({"voice":true,"chat":false,"agent":false,"zots":false,"computer":false,"generate":false});
        assert!(
            super::enabled_modes(&only_voice).next()
                == Some(if cfg!(voice_enabled) {
                    Page::Voice
                } else {
                    Page::Chat
                })
        );
    }
    #[test]
    fn detail_pages_keep_their_parent_selected() {
        for (page, expected) in [
            (Page::Agent("id".into()), Page::Agents),
            (Page::Steps("id".into()), Page::Computer),
            (Page::Control, Page::Computer),
            (Page::Files("org/repo".into()), Page::Discover),
            (Page::Profile("model".into()), Page::Models),
            (Page::Build, Page::Runtimes),
            (Page::Archives("kiwix"), Page::Knowledge),
        ] {
            assert!(page.section() == expected, "{}", page.label());
            assert!(MODES.contains(&expected) || MANAGE.iter().any(|(_, _, p)| *p == expected));
        }
    }
}
