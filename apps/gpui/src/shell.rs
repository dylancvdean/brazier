use super::*;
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
pub(crate) const MANAGE: &[(&str, Glyph, Page)] = &[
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
        "Chat Defaults & History",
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

/// State-dependent menu entries. Menus are refreshed when these change so an
/// inapplicable command is disabled instead of appearing to do nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuCapabilities {
    pub can_unload: bool,
    pub can_export: bool,
    pub can_run_dream: bool,
    pub can_stop: bool,
}

fn menu_definitions(modes: &Value, capabilities: MenuCapabilities) -> Vec<Menu> {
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
        MenuItem::action("Unload Model", Entry::UnloadModel).disabled(!capabilities.can_unload),
        MenuItem::action("Run Memory Dreaming", Entry::RunDream)
            .disabled(!capabilities.can_run_dream),
        MenuItem::separator(),
        MenuItem::action("Stop Response", Entry::Stop).disabled(!capabilities.can_stop),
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
            MenuItem::action("Export Conversation…", Entry::ExportChat)
                .disabled(!capabilities.can_export),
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
    let mut line = div()
        .id(id)
        .flex()
        .flex_wrap()
        .line_clamp(2)
        .min_w_0()
        .text_size(px(11.))
        .line_height(relative(1.35));
    let tip = snippet.clone();
    if query_lower.is_empty() {
        line = line.child(div().text_color(cx.theme().muted_foreground).child(snippet));
    } else {
        // Map lowercased byte offsets back to original char indices so
        // expanding/shrinking Unicode lowercases never slice mid-character.
        let chars: Vec<char> = snippet.chars().collect();
        let mut mapped_lower = String::with_capacity(snippet.len());
        let mut byte_to_char: Vec<usize> = Vec::with_capacity(snippet.len() + 1);
        for (idx, ch) in chars.iter().enumerate() {
            for lc in ch.to_lowercase() {
                mapped_lower.push(lc);
                byte_to_char.resize(mapped_lower.len(), idx);
            }
        }
        byte_to_char.push(chars.len());
        let mut cursor_byte = 0usize;
        let mut cursor_char = 0usize;
        while let Some(found) = mapped_lower[cursor_byte..].find(&query_lower) {
            let match_start_byte = cursor_byte + found;
            let match_end_byte = (match_start_byte + query_lower.len()).min(mapped_lower.len());
            let start_char = byte_to_char[match_start_byte].max(cursor_char);
            let end_char = byte_to_char[match_end_byte]
                .max(start_char)
                .min(chars.len());
            if start_char > cursor_char {
                line = line.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(chars[cursor_char..start_char].iter().collect::<String>()),
                );
            }
            if end_char > start_char {
                line = line.child(
                    div()
                        .text_color(cx.theme().primary)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(chars[start_char..end_char].iter().collect::<String>()),
                );
            }
            cursor_byte = match_end_byte;
            cursor_char = end_char;
            if cursor_byte >= mapped_lower.len() || cursor_char >= chars.len() {
                break;
            }
        }
        if cursor_char < chars.len() {
            line = line.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(chars[cursor_char..].iter().collect::<String>()),
            );
        }
    }
    line.tooltip(move |window, cx| {
        gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
    })
}

pub fn refresh_menus(modes: &Value, cx: &mut App) {
    refresh_menus_for(modes, MenuCapabilities::default(), cx);
}

/// Refresh the platform menu bar after workspace modes or capabilities change.
pub fn refresh_menus_for(modes: &Value, capabilities: MenuCapabilities, cx: &mut App) {
    let menus = menu_definitions(modes, capabilities);
    #[cfg(target_os = "macos")]
    {
        cx.set_menus(menus);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if cx.has_global::<gpui_kit::component::GlobalState>() {
            gpui_kit::component::GlobalState::global_mut(cx)
                .set_app_menus(menus.into_iter().map(Menu::owned).collect::<Vec<_>>());
        }
    }
}

/// Shortcut label for a command palette entry, if it has one.
pub(crate) fn shortcut_for_entry(entry: &Entry) -> Option<String> {
    if let Entry::Mode(index) = entry {
        return Some(crate::ember::shortcut_label(
            &(index + 1).to_string(),
            false,
        ));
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
    let Some((label, _, _)) = MANAGE
        .iter()
        .find(|(_, _, candidate)| *candidate == section)
    else {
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

pub(crate) fn model_detail(model: &Value) -> String {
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

/// Keep restored window bounds on the visible display and above the minimum
/// size without changing the saved window size unnecessarily.
pub(crate) fn clamp_window_bounds(
    bounds: Bounds<Pixels>,
    display: Option<Bounds<Pixels>>,
    min_size: Size<Pixels>,
) -> Bounds<Pixels> {
    let Some(display) = display else {
        return Bounds::new(
            bounds.origin,
            size(
                bounds.size.width.max(min_size.width),
                bounds.size.height.max(min_size.height),
            ),
        );
    };
    let width = bounds
        .size
        .width
        .max(min_size.width)
        .min(display.size.width.max(min_size.width));
    let height = bounds
        .size
        .height
        .max(min_size.height)
        .min(display.size.height.max(min_size.height));
    let slack_x = (display.size.width - width).max(px(0.));
    let slack_y = (display.size.height - height).max(px(0.));
    let x = bounds
        .origin
        .x
        .max(display.origin.x)
        .min(display.origin.x + slack_x);
    let y = bounds
        .origin
        .y
        .max(display.origin.y)
        .min(display.origin.y + slack_y);
    Bounds::new(point(x, y), size(width, height))
}

pub(crate) fn access_allows_admin(access: &Value) -> bool {
    if !access.is_object() {
        return true;
    }
    let inner = access.get("access").filter(|value| value.is_object());
    if let Some(inner) = inner {
        if let Some(allowed) = inner["can_administer_users"].as_bool() {
            return allowed;
        }
        if let Some(allowed) = inner["admin"].as_bool() {
            return allowed;
        }
        if let Some(role) = inner["role"].as_str() {
            return role == "admin";
        }
    }
    if let Some(allowed) = access["can_administer_users"].as_bool() {
        return allowed;
    }
    if let Some(allowed) = access["admin"].as_bool() {
        return allowed;
    }
    if let Some(role) = access["role"].as_str() {
        return role == "admin";
    }
    true
}

fn page_keywords(page: &Page) -> &'static [&'static str] {
    match page {
        Page::Models => &["models", "library", "loaded", "vram", "gguf", "mlx"],
        Page::Recommendations => &["recommended", "hardware", "vram", "models", "suggestions"],
        Page::Discover => &["download models", "huggingface", "search", "gguf", "mlx"],
        Page::Runtimes => &[
            "runtimes",
            "ollama",
            "llama.cpp",
            "vllm",
            "install",
            "build",
            "vram",
        ],
        Page::Downloads => &["downloads", "queue", "models", "install"],
        Page::Modes => &[
            "modes",
            "workspace",
            "toolbar",
            "zots",
            "agent",
            "generate",
            "computer",
        ],
        Page::Preferences(Section::Engine) => &[
            "engine",
            "vram",
            "gpu",
            "context",
            "sampling",
            "temperature",
            "ollama",
            "inference",
        ],
        Page::Preferences(Section::Chat) => &[
            "chat",
            "default model",
            "memory",
            "reasoning",
            "title",
            "temperature",
        ],
        Page::Preferences(Section::Agent) => &[
            "agent",
            "tools",
            "permissions",
            "worktree",
            "sandbox",
            "folder",
            "ollama",
        ],
        Page::Preferences(Section::Computer) => &[
            "computer use",
            "computer",
            "browser",
            "desktop",
            "screen",
            "click",
            "permission",
        ],
        Page::Preferences(Section::Generate) => &["generate", "image", "video", "media", "sdcpp"],
        Page::Preferences(Section::Voice) => {
            &["voice", "speech", "microphone", "asr", "transcribe"]
        }
        Page::Preferences(Section::Automations) => &[
            "automations",
            "zot",
            "schedule",
            "automation",
            "dreaming",
            "background",
            "cron",
        ],
        Page::Preferences(Section::Web) => &[
            "web search",
            "search",
            "cors",
            "duckduckgo",
            "brave",
            "searxng",
            "internet",
        ],
        Page::Preferences(Section::Mcp) => &["mcp", "tools", "servers", "integrations"],
        Page::Preferences(Section::Remote) => &[
            "remote models",
            "remote",
            "models",
            "openai",
            "inference",
            "api",
        ],
        Page::Preferences(Section::Server) => &[
            "openai server",
            "openai",
            "server",
            "api",
            "cors",
            "port",
            "inference",
        ],
        Page::Preferences(Section::Advanced) => &[
            "advanced",
            "vram",
            "gpu",
            "threads",
            "cors",
            "engine",
            "debug",
            "experimental",
        ],
        Page::Settings => &[
            "conversation options",
            "chat settings",
            "temperature",
            "reasoning",
            "model",
        ],
        Page::Tools => &[
            "chat tools",
            "tools",
            "memory",
            "web search",
            "computer",
            "functions",
            "cors",
        ],
        Page::Memories => &["memory", "facts", "recall", "dreaming"],
        Page::Knowledge => &[
            "knowledge",
            "archives",
            "kiwix",
            "wikipedia",
            "search",
            "memory",
        ],
        Page::Devices => &[
            "pairing", "invite", "devices", "qr", "code", "access", "users",
        ],
        Page::Users => &[
            "users",
            "members",
            "devices",
            "permissions",
            "admin",
            "revoke",
            "access",
        ],
        Page::Host => &[
            "connections",
            "hosts",
            "connection",
            "remote",
            "pair",
            "switch host",
        ],
        Page::Customization => &[
            "customization",
            "appearance",
            "theme",
            "accent",
            "updates",
            "titles",
            "desktop",
            "settings",
        ],
        Page::Support => &[
            "support",
            "help",
            "version",
            "diagnostics",
            "bundle",
            "logs",
            "about",
        ],
        _ => &["manage", "settings"],
    }
}

fn manage_group_label(page: &Page) -> &'static str {
    match page {
        Page::Modes => "Workspace Modes",
        Page::Knowledge
        | Page::Preferences(Section::Web | Section::Mcp | Section::Remote | Section::Server) => {
            "Integrations & API"
        }
        Page::Devices | Page::Users | Page::Host => "Access",
        Page::Customization | Page::Support | Page::Preferences(Section::Advanced) => "App",
        Page::Preferences(
            Section::Chat
            | Section::Agent
            | Section::Computer
            | Section::Generate
            | Section::Voice
            | Section::Automations,
        )
        | Page::Settings
        | Page::Tools
        | Page::Memories => "Workspace & Chat",
        _ => "Models & Engine",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaletteGroup {
    Actions,
    Models,
    Conversations,
    Manage,
    Settings,
}

impl PaletteGroup {
    pub fn order(self) -> u8 {
        match self {
            Self::Actions => 0,
            Self::Models => 1,
            Self::Conversations => 2,
            Self::Manage => 3,
            Self::Settings => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Actions => "Actions",
            Self::Models => "Models",
            Self::Conversations => "Conversations",
            Self::Manage => "Manage",
            Self::Settings => "Settings",
        }
    }

    pub fn priority(self) -> i32 {
        match self {
            Self::Actions => 40,
            Self::Models => 30,
            Self::Conversations => 20,
            Self::Manage => 15,
            Self::Settings => 10,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PaletteEntry {
    pub label: String,
    pub detail: String,
    pub entry: Entry,
    pub group: PaletteGroup,
    pub active: bool,
    pub id_text: Option<String>,
}

struct PaletteCandidate {
    label: String,
    detail: String,
    keywords: Vec<String>,
    entry: Entry,
    group: PaletteGroup,
    active: bool,
    id_text: Option<String>,
}

fn is_word_boundary(chars: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let previous = chars[index - 1];
    let current = chars[index];
    !previous.is_alphanumeric() || (previous.is_lowercase() && current.is_uppercase())
}

fn is_word_prefix(haystack: &str, prefix: &str) -> bool {
    if prefix.is_empty() || haystack.starts_with(prefix) {
        return true;
    }
    let chars: Vec<char> = haystack.chars().collect();
    for (char_index, (byte_index, _)) in haystack.char_indices().enumerate() {
        if char_index > 0
            && is_word_boundary(&chars, char_index)
            && haystack[byte_index..].starts_with(prefix)
        {
            return true;
        }
    }
    false
}

/// Fuzzy subsequence score with bonuses for starts, word boundaries and
/// consecutive characters. Returns `None` when the query is not a subsequence.
pub(crate) fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    let query: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if query.is_empty() {
        return Some(0);
    }
    let target: Vec<char> = target.chars().flat_map(char::to_lowercase).collect();
    let mut matched = 0usize;
    let mut last: Option<usize> = None;
    let mut score = 0i32;
    for (index, ch) in target.iter().enumerate() {
        if matched < query.len() && *ch == query[matched] {
            let mut points = 8;
            if is_word_boundary(&target, index) {
                points += 18;
            }
            if let Some(previous) = last {
                if index == previous + 1 {
                    points += 14;
                } else {
                    points -= (index - previous - 1).min(8) as i32;
                }
            }
            score += points;
            last = Some(index);
            matched += 1;
        }
    }
    (matched == query.len()).then_some(score)
}

pub(crate) fn palette_match_score(
    query: &str,
    label: &str,
    detail: &str,
    keywords: &[String],
    group: PaletteGroup,
    active: bool,
    recent_rank: Option<usize>,
) -> Option<i32> {
    let query = query.trim().to_lowercase();
    let label_l = label.to_lowercase();
    let detail_l = detail.to_lowercase();
    let keyword_l: Vec<String> = keywords.iter().map(|k| k.to_lowercase()).collect();
    let mut score = group.priority();
    if active {
        score += 80;
    }
    if let Some(rank) = recent_rank {
        score += 170 - (rank.min(10) as i32 * 12);
    }
    if query.is_empty() {
        return Some(score);
    }
    if label_l == query {
        return Some(score + 2500);
    }
    if label_l.starts_with(&query) {
        let extra = label_l
            .chars()
            .count()
            .saturating_sub(query.chars().count()) as i32;
        score += 720 - extra.min(180);
    } else if is_word_prefix(&label_l, &query) {
        score += 380;
    } else if let Some(position) = label_l.find(&query) {
        score += 270 - position.min(120) as i32;
    }
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return Some(score);
    }
    let mut total = 0;
    for (token_index, token) in tokens.iter().enumerate() {
        let mut best: Option<i32> = None;
        let mut consider = |value: i32| {
            best = Some(best.map_or(value, |current| current.max(value)));
        };
        if label_l == *token {
            consider(1100);
        } else if label_l.starts_with(token) {
            let extra = label_l
                .chars()
                .count()
                .saturating_sub(token.chars().count()) as i32;
            consider(650 - extra.min(120));
        }
        if is_word_prefix(&label_l, token) {
            consider(440);
        }
        if let Some(position) = label_l.find(token) {
            consider(260 - position.min(100) as i32);
        } else if let Some(fuzzy) = fuzzy_score(token, &label_l) {
            consider(fuzzy);
        }
        for keyword in &keyword_l {
            if keyword == token {
                consider(840);
            } else if keyword.starts_with(token) {
                consider(540);
            } else if keyword.contains(token) {
                consider(310);
            } else if let Some(fuzzy) = fuzzy_score(token, keyword) {
                consider(fuzzy / 2);
            }
        }
        if detail_l == *token {
            consider(290);
        } else if detail_l.starts_with(token) {
            consider(200);
        } else if detail_l.contains(token) {
            consider(120);
        } else if let Some(fuzzy) = fuzzy_score(token, &detail_l) {
            consider(fuzzy / 3);
        }
        let value = best?;
        total += value + if token_index == 0 { 25 } else { 0 };
    }
    Some(score + total)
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
        self.load_setups(cx);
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
        if matches!(page, Page::Users | Page::Devices) && !access_allows_admin(&self.hosts.access) {
            self.status = "This device cannot manage users or invite devices on this host.".into();
            return;
        }
        self.delete_confirm.disarm();
        if !MODES.contains(&page.section()) {
            self.manage_page = page.section();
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

    fn arm_delete_confirm(&mut self, chat: String, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.guard_picker_dismiss(window, cx) {
            return;
        }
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
        if self.picker == Some(Picker::Commands) {
            self.remember_palette_entry(entry);
        }
        if self.guard_route_entry(entry, window, cx) {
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
                    | Entry::Quit
                    | Entry::Connections
                    | Entry::Welcome
                    | Entry::OpenInference
            )
            && !matches!(entry,Entry::Visit(page) if *page==self.page)
            && self.settings.dirty(section, cx)
        {
            self.settings.pending = Some(crate::settings::PendingLeave::Entry(entry.clone()));
            cx.notify();
            return;
        }
        match entry {
            Entry::Background => self.background(window, cx),
            Entry::Quit => self.request_quit(window, cx),
            Entry::Stop => {
                if self.streaming || self.watching {
                    self.stop_response();
                } else {
                    self.status = "Nothing is currently streaming.".into();
                }
            }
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
                if let Some(mut page) = page {
                    if page == Page::Agents
                        && let Some(last) = self.last_agent_session.clone()
                    {
                        page = Page::Agent(last);
                    }
                    self.execute(&Entry::Visit(page), window, cx);
                }
            }
            Entry::Manage => self.toggle_manage(cx),
            Entry::UnloadModel => {
                if self.residency["model_id"]
                    .as_str()
                    .is_none_or(str::is_empty)
                    && self.model_operation.is_none()
                {
                    self.status = "No model is loaded on this host.".into();
                } else {
                    self.start(Job::Work(Command::Unload));
                }
            }
            Entry::ExportChat => {
                if self.options.private {
                    self.status = "Incognito chats are not saved and cannot be exported.".into();
                } else if !self.chat.is_empty() {
                    self.start(Job::Work(Command::Export(self.chat.clone())));
                } else {
                    self.status = "Open a saved conversation before exporting.".into();
                }
            }
            Entry::OpenInference => self.open_inference(window, cx),
            Entry::RunDream => {
                if self.options.private {
                    self.status = "Incognito chats do not use long-term memory.".into();
                } else if self.queue_client.is_none() {
                    self.status = "Connect to a host before running memory dreaming.".into();
                } else {
                    self.trigger_dream_now(cx);
                }
            }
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
                if picking_model && self.page == Page::Agents {
                    self.model = id.clone();
                    self.model_is_explicit = true;
                    self.remember();
                    cx.notify();
                    return;
                }
                if picking_model && let Page::Agent(session) = &self.page {
                    if id != self.picker_model() {
                        if self.can_change_agent_model() {
                            self.start(Job::Work(Command::SetAgentModel(
                                session.clone(),
                                id.clone(),
                            )));
                        } else {
                            self.notice =
                                "Stop or finish the running task before changing its model.".into();
                        }
                    }
                    cx.notify();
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

    fn palette_key(&self, entry: &Entry) -> String {
        let fixed = match entry {
            Entry::New => "new",
            Entry::Incognito => "incognito",
            Entry::Privacy => "privacy",
            Entry::Sidebar => "sidebar",
            Entry::Search => "search",
            Entry::Refresh => "refresh",
            Entry::Palette => "palette",
            Entry::ChooseModel => "choose-model",
            Entry::Downloads => "downloads",
            Entry::Manage => "manage",
            Entry::CheckUpdates => "check-updates",
            Entry::Background => "background",
            Entry::Quit => "quit",
            Entry::Stop => "stop",
            Entry::Connections => "connections",
            Entry::Welcome => "welcome",
            Entry::UnloadModel => "unload-model",
            Entry::ExportChat => "export-chat",
            Entry::OpenInference => "open-inference",
            Entry::RunDream => "run-dream",
            Entry::About => "about",
            Entry::Minimize => "minimize",
            Entry::Zoom => "zoom",
            Entry::Help => "help",
            Entry::ReportIssue => "report-issue",
            _ => "",
        };
        if !fixed.is_empty() {
            return format!("cmd:{fixed}");
        }
        match entry {
            Entry::Mode(index) => format!("mode:{index}"),
            Entry::Visit(page) => format!(
                "page:{}:{}",
                page.label(),
                matches!(page, Page::Preferences(_))
            ),
            Entry::Model(id) => format!("model:{id}"),
            Entry::Chat(id) => format!("chat:{id}"),
            _ => String::new(),
        }
    }

    fn remember_palette_entry(&mut self, entry: &Entry) {
        let key = self.palette_key(entry);
        if key.is_empty() {
            return;
        }
        self.palette_recents.retain(|candidate| candidate != &key);
        self.palette_recents.insert(0, key);
        self.palette_recents.truncate(12);
    }

    fn palette_candidates(&self, _cx: &App) -> Vec<PaletteCandidate> {
        let commands = self.picker == Some(Picker::Commands);
        let mut out = vec![];
        if commands {
            let mut add = |label: &str,
                           detail: &str,
                           keywords: &[&str],
                           entry: Entry,
                           group: PaletteGroup,
                           active: bool,
                           id_text: Option<String>| {
                out.push(PaletteCandidate {
                    label: label.to_owned(),
                    detail: detail.to_owned(),
                    keywords: keywords.iter().map(|value| (*value).to_owned()).collect(),
                    entry,
                    group,
                    active,
                    id_text,
                });
            };
            add(
                "New Chat",
                "Start a conversation",
                &["new", "chat", "conversation", "create"],
                Entry::New,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "New Incognito Chat",
                "Private chat that is not saved",
                &["new", "incognito", "private", "secret", "chat"],
                Entry::Incognito,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                if self.options.private {
                    "Leave Incognito"
                } else {
                    "Enter Incognito"
                },
                "Toggle private mode",
                &["incognito", "private", "privacy", "toggle"],
                Entry::Privacy,
                PaletteGroup::Actions,
                self.options.private,
                None,
            );
            add(
                "Choose Model…",
                "Switch the chat model",
                &["model", "choose", "switch", "llm", "vram"],
                Entry::ChooseModel,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Manage Connections…",
                "Switch host or pair a device",
                &[
                    "host",
                    "connection",
                    "remote",
                    "pair",
                    "switch host",
                    "server",
                ],
                Entry::Connections,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Welcome to Brazier…",
                "Setup guide",
                &["setup", "onboarding", "getting started", "welcome"],
                Entry::Welcome,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Check for Updates…",
                "Desktop app updates",
                &["update", "upgrade", "version", "release"],
                Entry::CheckUpdates,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Search Conversations",
                "Find chats by title or message",
                &["search", "find", "history", "chat"],
                Entry::Search,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Toggle Sidebar",
                "Show or hide the sidebar",
                &["sidebar", "view", "layout", "history"],
                Entry::Sidebar,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Manage",
                "Open or close Manage",
                &["manage", "settings", "preferences"],
                Entry::Manage,
                PaletteGroup::Actions,
                !MODES.contains(&self.visible_section()),
                None,
            );
            add(
                "Refresh",
                "Reload this host",
                &["reload", "refresh", "sync"],
                Entry::Refresh,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Stop Response",
                "Cancel the active response",
                &["stop", "cancel", "abort"],
                Entry::Stop,
                PaletteGroup::Actions,
                self.streaming || self.watching,
                None,
            );
            add(
                "Unload Model",
                "Free the loaded model",
                &["unload", "free", "memory", "vram", "model"],
                Entry::UnloadModel,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Export Conversation",
                "Save the chat as JSON",
                &["export", "save", "json", "download", "chat"],
                Entry::ExportChat,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Open Inference Settings",
                "Sampling, context and model settings",
                &[
                    "inference",
                    "vram",
                    "gpu",
                    "context",
                    "temperature",
                    "sampling",
                    "model settings",
                    "ollama",
                ],
                Entry::OpenInference,
                PaletteGroup::Settings,
                false,
                None,
            );
            add(
                "Run Memory Dreaming",
                "Consolidate memories in the background",
                &["memory", "dream", "dreaming", "background", "consolidate"],
                Entry::RunDream,
                PaletteGroup::Actions,
                false,
                None,
            );
            add(
                "Quit Brazier",
                "Exit the app",
                &["quit", "exit", "close"],
                Entry::Quit,
                PaletteGroup::Actions,
                false,
                None,
            );
            for page in enabled_modes(&self.modes) {
                let mut keywords = vec!["workspace", "mode", "open", "page", "go"];
                keywords.extend_from_slice(page_keywords(&page));
                add(
                    page.label(),
                    "Workspace",
                    &keywords,
                    Entry::Visit(page.clone()),
                    PaletteGroup::Actions,
                    self.visible_section() == page,
                    None,
                );
            }
            let admin_allowed = access_allows_admin(&self.hosts.access);
            for (label, _, page) in MANAGE {
                if !page.available_in_build() {
                    continue;
                }
                if matches!(page, Page::Users | Page::Devices) && !admin_allowed {
                    continue;
                }
                let group = if matches!(
                    page,
                    Page::Preferences(_)
                        | Page::Settings
                        | Page::Customization
                        | Page::Tools
                        | Page::Support
                ) {
                    PaletteGroup::Settings
                } else {
                    PaletteGroup::Manage
                };
                let entry = if *page == Page::Downloads {
                    Entry::Downloads
                } else {
                    Entry::Visit(page.clone())
                };
                let mut keywords = vec!["manage", "settings"];
                keywords.extend_from_slice(page_keywords(page));
                let active = self.visible_section() == page.section()
                    || (*page == Page::Downloads && self.picker == Some(Picker::Downloads));
                add(label, group.label(), &keywords, entry, group, active, None);
            }
            for chat in &self.chats {
                if !chat["agent_session_id"].is_null() {
                    continue;
                }
                let id = text(&chat["id"]);
                let raw_title = text(&chat["title"]).replace(['\n', '\r'], " ");
                let title = raw_title.trim();
                let label = if title.is_empty() {
                    "Untitled chat".to_owned()
                } else {
                    title.to_owned()
                };
                let active = self.page == Page::Chat && self.chat == id;
                add(
                    &label,
                    "Conversation",
                    &["conversation", "chat", "history", "untitled chat"],
                    Entry::Chat(id.clone()),
                    PaletteGroup::Conversations,
                    active,
                    Some(id),
                );
            }
        }
        for model in self.picker_models() {
            let id = text(&model["id"]);
            let name = model_name(&id);
            let base_detail = model_detail(model);
            let detail = if base_detail.is_empty() {
                id.clone()
            } else if name == id {
                base_detail.clone()
            } else {
                format!("{base_detail} · {id}")
            };
            let mut keywords = vec![id.clone(), name.clone()];
            if let Some(engine) = model["engine"].as_str().filter(|engine| !engine.is_empty()) {
                keywords.push(engine.to_owned());
            }
            let caps = &model["capabilities"];
            for (enabled, word) in [
                (caps["tools"] == true, "tools"),
                (
                    caps["reasoning"] == true
                        || caps["reasoning_modes"]
                            .as_array()
                            .is_some_and(|modes| !modes.is_empty()),
                    "reasoning",
                ),
                (caps["computer_use"] == true, "computer use"),
                (
                    caps["input_modalities"]
                        .as_array()
                        .is_some_and(|modalities| modalities.iter().any(|m| m == "image")),
                    "vision image",
                ),
                (
                    caps["input_modalities"]
                        .as_array()
                        .is_some_and(|modalities| modalities.iter().any(|m| m == "audio"))
                        || !caps["audio_input"].is_null(),
                    "audio",
                ),
            ] {
                if enabled {
                    keywords.push(word.to_owned());
                }
            }
            if let Some(operations) = model["operations"].as_array() {
                for operation in operations.iter().filter_map(Value::as_str) {
                    keywords.push(operation.to_owned());
                }
            }
            let mut all_keywords = keywords;
            all_keywords.push(base_detail.clone());
            let active = id == self.picker_model();
            out.push(PaletteCandidate {
                label: name,
                detail,
                keywords: all_keywords,
                entry: Entry::Model(id.clone()),
                group: PaletteGroup::Models,
                active,
                id_text: Some(id),
            });
        }
        out
    }

    pub(crate) fn palette_entries(&self, cx: &App) -> Vec<PaletteEntry> {
        let commands = self.picker == Some(Picker::Commands);
        let query = self.filter.read(cx).value().to_string();
        let mut scored: Vec<(usize, PaletteCandidate, i32)> = self
            .palette_candidates(cx)
            .into_iter()
            .enumerate()
            .filter_map(|(order, candidate)| {
                let recent = self
                    .palette_recents
                    .iter()
                    .position(|key| *key == self.palette_key(&candidate.entry));
                let score = palette_match_score(
                    &query,
                    &candidate.label,
                    &candidate.detail,
                    &candidate.keywords,
                    candidate.group,
                    candidate.active,
                    recent,
                )?;
                Some((order, candidate, score))
            })
            .collect();
        if !commands && query.trim().is_empty() {
            scored.sort_by_key(|(order, _, _)| *order);
        } else {
            scored.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(&right.0)));
        }
        let conversation_limit = if query.trim().is_empty() { 8 } else { 20 };
        let mut conversations = 0usize;
        let mut entries: Vec<PaletteEntry> = vec![];
        for (_, candidate, score) in scored {
            if candidate.group == PaletteGroup::Conversations {
                if conversations >= conversation_limit {
                    continue;
                }
                conversations += 1;
            }
            let _ = score;
            entries.push(PaletteEntry {
                label: candidate.label,
                detail: candidate.detail,
                entry: candidate.entry,
                group: candidate.group,
                active: candidate.active,
                id_text: candidate.id_text,
            });
            if entries.len() >= 40 {
                break;
            }
        }
        if commands {
            entries.sort_by_key(|entry| entry.group.order());
        }
        entries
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
        if key.key == "q"
            && !key.modifiers.alt
            && !key.modifiers.shift
            && (if cfg!(target_os = "macos") {
                key.modifiers.platform
            } else {
                key.modifiers.control
            })
        {
            self.execute(&Entry::Quit, window, cx);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key.key == "escape" && self.settings.pending.is_some() {
            self.settings.pending = None;
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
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
        if self.generation.delete_target.is_some() && key.key == "escape" {
            self.cancel_delete_generation(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.page == Page::Generate && self.generation.fullscreen_image {
            if key.key == "escape" {
                self.close_generation_inspector(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if matches!(key.key.as_str(), "+" | "=" | "add") {
                self.generation.zoom_by(1.25);
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if matches!(key.key.as_str(), "-" | "_" | "subtract") {
                self.generation.zoom_by(1. / 1.25);
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if key.key == "0" {
                self.generation.reset_inspector();
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
                return;
            }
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
                "enter" if self.picker == Some(Picker::Hosts) => {
                    self.activate_selected_host(window, cx);
                }
                "up" | "down" if self.picker == Some(Picker::Hosts) => {
                    self.move_host_selection(key.key == "up");
                    cx.notify();
                }
                "t" if self.picker == Some(Picker::Hosts)
                    && !key.modifiers.control
                    && !key.modifiers.platform
                    && !key.modifiers.alt =>
                {
                    if let Some(option) = self
                        .host_options()
                        .into_iter()
                        .find(|option| option.index == self.hosts.selected)
                    {
                        self.probe_host_key(option.key, option.profile_id, cx);
                        self.picker = Some(Picker::Hosts);
                        self.overlay_focus.focus(window, cx);
                    }
                }
                _ if !matches!(self.picker, Some(Picker::Commands | Picker::Models)) => return,
                "enter" => {
                    let items = self.palette_entries(cx);
                    let selected = items
                        .get(self.selected_index)
                        .or_else(|| items.first())
                        .cloned();
                    if let Some(item) = selected {
                        if key.modifiers.shift
                            && let Entry::Model(id) = &item.entry
                        {
                            if self.options.private {
                                self.status =
                                    "Model settings are unavailable in incognito chats.".into();
                            } else {
                                let from_models = self.picker == Some(Picker::Models);
                                let commands = self.picker == Some(Picker::Commands);
                                if self.picker.is_some() {
                                    self.dismiss_picker(window, cx);
                                }
                                self.open_model_inference(
                                    id.clone(),
                                    from_models && self.page == Page::Chat && !commands,
                                    window,
                                    cx,
                                );
                            }
                        } else {
                            self.execute(&item.entry, window, cx);
                        }
                    }
                }
                "up" | "down" => {
                    self.selected_index = move_highlight(
                        self.selected_index,
                        self.palette_entries(cx).len(),
                        key.key == "up",
                        true,
                    );
                    self.picker_scroll.scroll_to_item(self.selected_index);
                    cx.notify();
                }
                _ => return,
            }
        } else if self
            .manage_filter
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            && matches!(key.key.as_str(), "up" | "down" | "enter" | "escape")
            && !key.modifiers.control
            && !key.modifiers.platform
            && !key.modifiers.alt
        {
            let query = self.manage_filter.read(cx).value().to_string();
            let entries = self.manage_visible_indices(&query);
            match key.key.as_str() {
                "escape" => {
                    self.manage_filter
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.manage_selected = 0;
                }
                "enter" => {
                    if let Some(index) = entries.get(self.manage_selected).copied()
                        && let Some((_, _, page)) = MANAGE.get(index)
                    {
                        self.execute(&Entry::Visit(page.clone()), window, cx);
                    }
                }
                "up" | "down" => {
                    if !entries.is_empty() {
                        self.manage_selected = move_highlight(
                            self.manage_selected,
                            entries.len(),
                            key.key == "up",
                            true,
                        );
                    }
                }
                _ => return,
            }
            cx.notify();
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
            && (self.page != Page::Generate || key.modifiers.control || key.modifiers.platform)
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
            } else if key.key == "enter"
                && !key.modifiers.shift
                && !key.modifiers.alt
                && self.page == Page::Generate
            {
                self.submit_generation(cx);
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

    pub fn picker_overlay(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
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
                    .absolute()
                    .inset_0()
                    .focus_trap("hosts-focus-trap", &self.overlay_focus)
                    .role(Role::Dialog)
                    .aria_label("Hosts")
                    .child(self.host_popover(window, cx)),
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
                        d.child(notice(&humanize_error(err), cx))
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
                        d.child(notice(&humanize_error(err), cx))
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
        let entries = self.palette_entries(cx);
        let models = self.picker == Some(Picker::Models);
        let commands = self.picker == Some(Picker::Commands);
        let query = self.filter.read(cx).value().trim().to_owned();
        let count = entries.len();
        let mut list = column()
            .id("matches")
            .track_scroll(&self.picker_scroll)
            .h(px(if models { 254. } else { 270. }))
            .overflow_y_scroll()
            .gap(px(3.));
        if entries.is_empty() {
            if models {
                let filter = self.filter.read(cx).value().trim().to_owned();
                if self.manage.models_loading || (self.models.is_empty() && self.busy) {
                    list = list.child(crate::ember::loading("Loading installed models…", cx));
                } else if self.picker_models().is_empty() {
                    list = list.child(crate::ember::empty_state(
                        Glyph::Box,
                        "No installed models",
                        "Download a model or choose another host with models installed.",
                        cx,
                    ));
                } else {
                    list = list.child(crate::ember::empty_state(
                        Glyph::Search,
                        "No matching models",
                        if filter.is_empty() {
                            "No models match the current filter.".to_owned()
                        } else {
                            format!("No models match “{filter}”. Try a name, engine or capability.")
                        },
                        cx,
                    ));
                }
            } else if query.is_empty() {
                list = list.child(caption("No matches", cx));
            } else {
                list = list.child(caption(format!("No results for “{query}”"), cx));
            }
        }
        let mut last_group: Option<PaletteGroup> = None;
        for (i, item) in entries.into_iter().enumerate() {
            let PaletteEntry {
                label,
                detail,
                entry,
                group,
                active,
                id_text,
                ..
            } = item;
            if commands && last_group != Some(group) {
                last_group = Some(group);
                list = list.child(
                    crate::ember::section_label(group.label(), cx)
                        .px(px(space::SM))
                        .pt(px(space::SM))
                        .pb(px(space::HAIR)),
                );
            }
            let highlighted = i
                == if self.selected_index < count {
                    self.selected_index
                } else {
                    0
                };
            let button = if let Entry::Model(id) = &entry {
                let selected = active;
                let accessible = if let Some(id_text) = &id_text {
                    if selected {
                        format!("{label} ({id_text}) · Active")
                    } else {
                        format!("{label} ({id_text})")
                    }
                } else {
                    label.clone()
                };
                let model = self.models.iter().find(|model| model["id"] == id.as_str());
                let size = model.and_then(|model| {
                    model["size_bytes"]
                        .as_u64()
                        .or_else(|| model["bytes"].as_u64())
                        .filter(|size| *size > 0)
                });
                let (fit_label, fit_tone) =
                    crate::domains::models::picker_fit(size, &self.manage.hardware);
                let loaded_id = text(&self.residency["model_id"]);
                let loaded = !loaded_id.is_empty() && loaded_id == *id;
                let placement = self.residency["placement"].as_str().unwrap_or_default();
                let dot_color = match (loaded, placement) {
                    (true, "gpu") => cx.theme().success,
                    (true, "cpu_offload") => cx.theme().warning,
                    (true, "ssd_streaming") => cx.theme().danger,
                    (true, _) => cx.theme().info,
                    _ => cx.theme().muted_foreground.opacity(0.45),
                };
                let loading_this = self
                    .model_operation
                    .as_ref()
                    .is_some_and(|command| matches!(command, Command::Load(load) if load == id));
                let mut model_button = crate::ember::button(("entry", i))
                    .ghost()
                    .when(models, |b| b.h(px(58.)))
                    .when(!models, |b| b.h(px(52.)))
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .accessibility_label(accessible)
                    .toggled(selected)
                    .when(selected, |b| b.bg(cx.theme().accent))
                    .when(highlighted, |b| b.border_1().border_color(cx.theme().ring))
                    .when(loading_this, |b| b.child(crate::ember::spinner(cx)))
                    .when(!loading_this, |b| {
                        b.child(
                            div()
                                .size(px(7.))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(dot_color),
                        )
                    })
                    .child(Icon::new(Glyph::Box).small().text_color(cx.theme().primary));
                if models {
                    model_button = model_button.child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                row()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        crate::ember::ellipsis(
                                            ("picker-model-name", i),
                                            model_name(id).to_owned(),
                                            cx,
                                        )
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .when_some(size, |r, size| {
                                        r.child(crate::ember::badge(
                                            crate::domains::models::downloads::format_bytes(size),
                                            crate::ember::Tone::Neutral,
                                            cx,
                                        ))
                                    })
                                    .child(crate::ember::badge(fit_label, fit_tone, cx)),
                            )
                            .child(
                                row()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(11.))
                                            .text_color(cx.theme().muted_foreground)
                                            .child(detail),
                                    )
                                    .when_some(model, |r, model| {
                                        r.child(crate::observed(
                                            div().id(("picker-capability", i)).child(
                                                crate::domains::models::hub_capability_icons(
                                                    &model["capabilities"],
                                                    cx,
                                                ),
                                            ),
                                        ))
                                    }),
                            ),
                    );
                } else {
                    model_button = model_button.child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(detail.clone()),
                            ),
                    );
                }
                model_button.when(selected, |b| {
                    b.child(crate::ember::badge("Active", Tone::Accent, cx).flex_shrink_0())
                        .child(
                            Icon::new(Glyph::Check)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                })
            } else {
                let mut button = list_button(("entry", i), label.clone(), highlighted, cx)
                    .child(caption(detail.clone(), cx));
                if active {
                    button = button
                        .child(crate::ember::badge("Active", Tone::Accent, cx).flex_shrink_0());
                }
                button
            };
            let shortcut = if commands {
                shortcut_for_entry(&entry)
            } else {
                None
            };
            let settings_model = match &entry {
                Entry::Model(id)
                    if !self.options.private
                        && (commands || (models && self.page == Page::Chat)) =>
                {
                    Some(id.clone())
                }
                _ => None,
            };
            let chat_model_row = if models { settings_model.clone() } else { None };
            let residency_loaded_id = text(&self.residency["model_id"]);
            let loading_operation = self.model_operation.is_some();
            let load_controls = chat_model_row.clone().map(|id| {
                let loaded = !residency_loaded_id.is_empty() && residency_loaded_id == id;
                let loading_this = self
                    .model_operation
                    .as_ref()
                    .is_some_and(|command| matches!(command, Command::Load(load) if load == &id));
                if loading_this {
                    row()
                        .gap_1()
                        .child(crate::ember::spinner(cx))
                        .child(caption("Loading…", cx))
                        .into_any_element()
                } else if loaded {
                    let target = id.clone();
                    control(("picker-unload", i), "Unload", false, cx)
                        .disabled(self.busy || loading_operation)
                        .tooltip(format!("Unload {} from host memory", model_name(&target)))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.start(Job::Work(Command::Unload));
                            cx.notify();
                        }))
                        .into_any_element()
                } else {
                    let target = id.clone();
                    control(("picker-load", i), "Load", false, cx)
                        .disabled(self.busy || loading_operation || self.streaming)
                        .tooltip(if loading_operation {
                            "Wait for the current model operation to finish".to_owned()
                        } else if self.streaming {
                            "Wait for the current reply to finish before loading another model"
                                .to_owned()
                        } else {
                            format!("Load {} on the host", model_name(&target))
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.model_operation.is_some() {
                                return;
                            }
                            v.model = target.clone();
                            v.model_is_explicit = true;
                            v.remember();
                            v.start(Job::Work(Command::Load(target.clone())));
                            cx.notify();
                        }))
                        .into_any_element()
                }
            });
            let row_id = ("palette-row", i);
            let click_entry = entry.clone();
            let row_item = row()
                .id(row_id)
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
                            .tooltip(match &id_text {
                                Some(id) => format!("{label} ({id})"),
                                None => label.clone(),
                            })
                            .on_click(
                                cx.listener(move |v, _, w, cx| v.execute(&click_entry, w, cx)),
                            ),
                    ),
                )
                .when_some(shortcut, |row, hint| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(space::XS))
                            .child(Kbd::label(hint)),
                    )
                })
                .when_some(load_controls, |row, control_div| {
                    row.child(div().flex_shrink_0().child(control_div))
                })
                .when_some(settings_model, |row, id| {
                    let count = model_override_count(&self.model_picker_profiles[&id]);
                    let settings_tooltip = if count == 0 {
                        format!("Settings for {}", model_name(&id))
                    } else {
                        format!("Settings for {} · {count} overrides", model_name(&id))
                    };
                    let tooltip = if commands {
                        format!("Configure model · {settings_tooltip}")
                    } else {
                        settings_tooltip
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
                                if commands && v.picker == Some(Picker::Commands) {
                                    v.dismiss_picker(w, cx);
                                    v.open_model_inference(id.clone(), false, w, cx);
                                } else {
                                    v.open_model_inference(id.clone(), true, w, cx);
                                }
                            })),
                    )
                });
            let menu_entry = entry.clone();
            let menu_label = label.clone();
            let menu_id = id_text.clone();
            let menu_commands = commands;
            let menu_private = self.options.private;
            let weak = cx.weak_entity();
            let has_menu = matches!(&entry, Entry::Model(_) | Entry::Chat(_));
            let row_element: AnyElement = if has_menu {
                row_item
                    .context_menu(move |menu, _, _| {
                        let mut menu = menu;
                        match &menu_entry {
                            Entry::Model(id) => {
                                let select = Entry::Model(id.clone());
                                menu = menu.item(PopupMenuItem::new("Choose Model").on_click({
                                    let weak = weak.clone();
                                    let select = select.clone();
                                    move |_, window, cx| {
                                        let _ = weak.update(cx, |v, cx| {
                                            v.execute(&select, window, cx);
                                        });
                                    }
                                }));
                                if !menu_private {
                                    let configure_id = id.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new("Configure Model Settings…").on_click({
                                            let weak = weak.clone();
                                            move |_, window, cx| {
                                                let _ = weak.update(cx, |v, cx| {
                                                    if menu_commands
                                                        && v.picker == Some(Picker::Commands)
                                                    {
                                                        v.dismiss_picker(window, cx);
                                                    }
                                                    v.open_model_inference(
                                                        configure_id.clone(),
                                                        !menu_commands,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        }),
                                    );
                                }
                                let manage = Entry::Visit(Page::Models);
                                menu = menu.item(PopupMenuItem::new("Manage Models…").on_click({
                                    let weak = weak.clone();
                                    let manage = manage.clone();
                                    move |_, window, cx| {
                                        let _ = weak.update(cx, |v, cx| {
                                            v.execute(&manage, window, cx);
                                        });
                                    }
                                }));
                            }
                            Entry::Chat(id) => {
                                let open = Entry::Chat(id.clone());
                                menu = menu.item(PopupMenuItem::new("Open Chat").on_click({
                                    let weak = weak.clone();
                                    let open = open.clone();
                                    move |_, window, cx| {
                                        let _ = weak.update(cx, |v, cx| {
                                            v.execute(&open, window, cx);
                                        });
                                    }
                                }));
                                let export_id = id.clone();
                                menu =
                                    menu.item(PopupMenuItem::new("Export Chat JSON").on_click({
                                        let weak = weak.clone();
                                        move |_, window, cx| {
                                            let id = export_id.clone();
                                            let _ = weak.update(cx, |v, cx| {
                                                if v.options.private {
                                                    v.status =
                                                        "Incognito chats cannot be exported."
                                                            .into();
                                                } else {
                                                    v.dismiss_picker(window, cx);
                                                    v.start(Job::Work(Command::Export(id.clone())));
                                                }
                                                cx.notify();
                                            });
                                        }
                                    }));
                                let copy_title = menu_label.clone();
                                let copy_key = format!(
                                    "palette-chat-title:{}",
                                    menu_id.as_deref().unwrap_or_default()
                                );
                                menu = menu.item(PopupMenuItem::new("Copy Title").on_click({
                                    let weak = weak.clone();
                                    move |_, _, cx| {
                                        let _ = weak.update(cx, |v, cx| {
                                            v.copy_to_clipboard(
                                                copy_key.clone(),
                                                copy_title.clone(),
                                                cx,
                                            );
                                        });
                                    }
                                }));
                                let _ = &menu_id;
                            }
                            _ => {}
                        }
                        menu
                    })
                    .into_any_element()
            } else {
                row_item.into_any_element()
            };
            list = list.child(row_element);
        }
        let overview = if commands {
            if query.is_empty() {
                row()
                    .px(px(space::HAIR))
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(caption(
                        "Overview · actions, models, conversations, Manage and Settings",
                        cx,
                    ))
                    .child(caption("↑↓ move · Enter run · ⇧Enter configure", cx))
            } else {
                row()
                    .px(px(space::HAIR))
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(caption(format!("Query “{query}”"), cx))
                    .child(caption(
                        format!("{count} result{}", if count == 1 { "" } else { "s" }),
                        cx,
                    ))
            }
        } else {
            row()
        };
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
                    d.w(px(520.)).p(px(14.)).gap_2().child(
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
                .when(commands, |d| d.child(overview))
                .child(list)
                .when(commands, |d| {
                    d.child(
                        row()
                            .pt_1()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .justify_between()
                            .items_center()
                            .child(caption(
                                "Type to search. Shift+Enter configures the selected model.",
                                cx,
                            ))
                            .child(caption("Esc closes", cx)),
                    )
                })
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

    pub(crate) fn menu_capabilities(&self) -> MenuCapabilities {
        MenuCapabilities {
            can_unload: self.residency["model_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
            can_export: !self.chat.is_empty() && !self.options.private,
            can_run_dream: !self.options.private && self.queue_client.is_some(),
            can_stop: self.streaming || self.watching,
        }
    }

    pub(crate) fn sync_menu_capabilities(&mut self, cx: &mut Context<Self>) {
        let capabilities = self.menu_capabilities();
        if capabilities != self.menu_capabilities {
            self.menu_capabilities = capabilities;
            refresh_menus_for(&self.modes, capabilities, cx);
            if let Some(menu_bar) = self.menu_bar.clone() {
                menu_bar.update(cx, |bar, cx| bar.reload(cx));
            }
        }
    }

    pub fn set_modes(&mut self, modes: Value, cx: &mut Context<Self>) {
        if self.modes != modes {
            self.modes = modes;
            refresh_menus_for(&self.modes, self.menu_capabilities, cx);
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

    fn background_indicators(&self, compact: bool, cx: &Context<Self>) -> Option<Div> {
        let section = self.visible_section();
        let mut tasks: Vec<(&'static str, Page)> = vec![];
        if self.streaming && section != Page::Chat {
            tasks.push(("Chat", Page::Chat));
        }
        let agent_running = self.agent_stream.is_some()
            || self.agent_sessions.iter().any(|session| {
                matches!(
                    session["last_run_status"].as_str(),
                    Some("running" | "awaiting-approval")
                )
            });
        if agent_running && section != Page::Agents {
            tasks.push(("Agent", Page::Agents));
        }
        if self.computer_stream.is_some() && section != Page::Computer {
            tasks.push(("Computer", Page::Computer));
        }
        if (self.generation.active.is_object() || self.generation.waiting_for_other_user)
            && section != Page::Generate
        {
            tasks.push(("Generate", Page::Generate));
        }
        if tasks.is_empty() {
            return None;
        }
        let mut indicators = row().gap(px(space::HAIR)).items_center();
        for (i, (label, page)) in tasks.into_iter().enumerate() {
            let message = format!(
                "{} is running in the background · Open {}",
                label,
                page.label()
            );
            let entry = Entry::Visit(page);
            indicators = indicators.child(
                crate::ember::button(("background-task", i))
                    .ghost()
                    .h(px(CONTROL_HEIGHT))
                    .px(px(if compact { 6. } else { space::SM }))
                    .rounded(px(radius::CONTROL))
                    .cursor_pointer()
                    .accessibility_label(message.clone())
                    .tooltip(message)
                    .child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .child(ember::spinner(cx))
                            .when(!compact, |row| {
                                row.child(
                                    div()
                                        .text_size(px(type_scale::CAPTION))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().primary)
                                        .child(label),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.execute(&entry, w, cx);
                    })),
            );
        }
        Some(indicators)
    }

    pub(crate) fn manage_visible_indices(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        let tokens: Vec<&str> = query.split_whitespace().collect();
        let can_manage = self.can_manage();
        let can_admin_users = self.can_administer_users();
        MANAGE
            .iter()
            .enumerate()
            .filter(|(_, (label, _, page))| {
                if !page.available_in_build() {
                    return false;
                }
                if *page == Page::Devices && !can_manage {
                    return false;
                }
                if *page == Page::Users && !can_admin_users {
                    return false;
                }
                if tokens.is_empty() {
                    return true;
                }
                let mut haystack = format!(
                    "{} manage settings {}",
                    label,
                    page_keywords(page).join(" ")
                )
                .to_lowercase();
                if let Page::Preferences(section) = page {
                    haystack.push(' ');
                    haystack.push_str(&section.label().to_lowercase());
                }
                tokens.iter().all(|token| haystack.contains(token))
            })
            .map(|(index, _)| index)
            .collect()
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
        let background = self.background_indicators(compact, cx);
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
                            .when(active_downloads > 0, |r| r.child(ember::spinner(cx)))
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
            .child({
                let weak = cx.weak_entity();
                row()
                    .id("toolbar-center")
                    .flex_1()
                    .min_w_0()
                    .px(px(space::SM))
                    .gap(px(space::SM))
                    .context_menu(move |menu, _, _| {
                        let mut menu = menu;
                        for (label, entry) in [
                            ("New Chat", Entry::New),
                            ("New Incognito Chat", Entry::Incognito),
                            ("Toggle Sidebar", Entry::Sidebar),
                            ("Command Palette…", Entry::Palette),
                            ("Manage", Entry::Manage),
                            ("Downloads…", Entry::Downloads),
                            ("Refresh", Entry::Refresh),
                        ] {
                            let entry = entry.clone();
                            let weak = weak.clone();
                            menu = menu.item(PopupMenuItem::new(label).on_click(
                                move |_, window, cx| {
                                    let entry = entry.clone();
                                    let _ = weak.update(cx, |view, cx| {
                                        view.execute(&entry, window, cx);
                                    });
                                },
                            ));
                        }
                        menu
                    })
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
                    .when_some(background, |row, indicators| row.child(indicators))
                    .child(actions)
            });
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
        let searching = !query.is_empty() && (self.searching || content_results.is_none());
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
                        if key.key == "enter"
                            && !event.is_held
                            && !key.modifiers.shift
                            && !key.modifiers.alt
                        {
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
            let mut main_col = column().flex_1().min_w_0().child(title_block);
            if let Some(snippet) = snippet {
                main_col = main_col.child(div().ml(px(10.)).mr(px(6.)).pb(px(3.)).child(
                    crate::observed(highlighted_snippet(
                        cx,
                        ("chat-snippet", i),
                        snippet.clone(),
                        &raw_query,
                    )),
                ));
            }
            let mut row_item = row()
                .id(("chat-history-row", i))
                .group(format!("chat-history-hover-{i}"))
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .rounded(px(radius::CONTROL))
                .when(active, |r| r.bg(cx.theme().accent.opacity(0.55)))
                .child(main_col);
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
                        control(("chat-del-cancel", i), "Cancel", false, cx).on_click(cx.listener(
                            |v, _, _, cx| {
                                v.delete_confirm.disarm();
                                cx.notify();
                            },
                        )),
                    );
            } else if !self.busy && !renaming {
                let actions = row()
                    .gap_0()
                    .child(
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
                        .group_hover(format!("chat-history-hover-{i}"), |style| style.opacity(1.))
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
                .item(
                    PopupMenuItem::new("Rename chat").on_click(move |_, window, cx| {
                        let rename = rename.clone();
                        let rename_title = rename_title.clone();
                        let _ = weak_rename.update(cx, |v, cx| {
                            v.start_inline_rename(rename.clone(), rename_title.clone(), window, cx);
                        });
                    }),
                )
                .item(
                    PopupMenuItem::new("Export chat JSON").on_click(move |_, _, cx| {
                        let export = export.clone();
                        let _ = weak_export.update(cx, |v, cx| {
                            v.delete_confirm.disarm();
                            v.export_chat(export.clone(), cx);
                        });
                    }),
                )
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
                        row()
                            .gap(px(space::HAIR))
                            .child(
                                crate::ember::button("new")
                                    .h(px(ember::size::ROW))
                                    .flex_1()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .rounded(px(radius::CONTROL))
                                    .border_color(cx.theme().border)
                                    .accessibility_label(format!(
                                        "New chat ({})",
                                        ember::shortcut_label("n", false)
                                    ))
                                    .tooltip(format!(
                                        "New chat ({})",
                                        ember::shortcut_label("n", false)
                                    ))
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
                                icon_button(
                                    "new-incognito",
                                    Glyph::EyeOff,
                                    format!(
                                        "New incognito chat ({})",
                                        ember::shortcut_label("n", true)
                                    ),
                                )
                                .ghost()
                                .size(px(ember::size::ROW))
                                .disabled(self.busy)
                                .on_click(cx.listener(|v, _, w, cx| v.new_chat(true, w, cx))),
                            ),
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
                                control("run-history-retry", "Retry", false, cx)
                                    .on_click(cx.listener(|v, _, _, cx| v.refresh_run_history(cx))),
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
                                .when(!created.is_empty(), |d| d.child(caption(created, cx)))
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
        let query = self.manage_filter.read(cx).value().to_string();
        let visible = self.manage_visible_indices(&query);
        let section = self.visible_section();
        let selected_pos = self.manage_selected.min(visible.len().saturating_sub(1));
        let roving_visible = self.manage_selected > 0 || !query.trim().is_empty();
        let mut nav = column()
            .id("manage-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(space::MD))
            .pb(px(space::SM))
            .gap(px(space::HAIR));
        let mut last_group: Option<&'static str> = None;
        for (position, index) in visible.iter().copied().enumerate() {
            let Some((label, glyph, page)) = MANAGE.get(index) else {
                continue;
            };
            if *page == Page::Devices && !self.can_manage() {
                continue;
            }
            if *page == Page::Users && !self.can_administer_users() {
                continue;
            }
            let group = manage_group_label(page);
            if last_group != Some(group) {
                last_group = Some(group);
                nav = nav.child(
                    crate::ember::section_label(group, cx)
                        .px(px(space::SM))
                        .mt(px(space::SM))
                        .mb(px(space::HAIR)),
                );
            }
            let roving = roving_visible && position == selected_pos;
            let page_for_click = (*page).clone();
            let page_for_menu = (*page).clone();
            let label_for_menu = (*label).to_owned();
            let nav_button = list_button(
                ("manage", index),
                (*label).to_string(),
                section == *page,
                cx,
            )
            .h(px(ember::size::ROW))
            .px(px(space::SM))
            .icon(Icon::new(*glyph).with_size(px(14.)))
            .when(roving, |button| {
                button.border_1().border_color(cx.theme().ring)
            })
            .on_click(cx.listener(move |v, _, w, cx| {
                v.manage_selected = position;
                v.execute(&Entry::Visit(page_for_click.clone()), w, cx);
            }));
            let weak = cx.weak_entity();
            nav = nav.child(
                div()
                    .id(("manage-menu", index))
                    .w_full()
                    .context_menu(move |menu, _, _| {
                        let mut menu = menu;
                        let open = Entry::Visit(page_for_menu.clone());
                        let label = label_for_menu.clone();
                        menu = menu.item(PopupMenuItem::new(format!("Open {label}")).on_click({
                            let weak = weak.clone();
                            let open = open.clone();
                            move |_, window, cx| {
                                let _ = weak.update(cx, |view, cx| {
                                    view.execute(&open, window, cx);
                                });
                            }
                        }));
                        let copy = label_for_menu.clone();
                        menu =
                            menu.item(PopupMenuItem::new("Copy Name").on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                    copy.clone(),
                                ));
                            }));
                        menu
                    })
                    .child(nav_button),
            );
        }
        if visible.is_empty() {
            nav = nav.child(
                div()
                    .px(px(space::SM))
                    .py(px(space::SM))
                    .text_size(px(type_scale::CAPTION))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("No Manage pages match “{}”.", query.trim())),
            );
        }
        column()
            .id("manage-nav")
            .flex_1()
            .min_h_0()
            .gap(px(space::XS))
            .child(
                div()
                    .px(px(space::MD))
                    .pt(px(space::MD))
                    .pb(px(space::SM))
                    .child(
                        crate::ember::field(&self.manage_filter, cx)
                            .small()
                            .text_size(px(type_scale::LABEL))
                            .min_h(px(27.))
                            .aria_label("Filter Manage")
                            .prefix(
                                Icon::new(Glyph::Search)
                                    .with_size(px(13.))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .cleanable(true),
                    ),
            )
            .child(nav)
    }

    pub fn sidebar(&self, cx: &Context<Self>) -> Div {
        let online = self.queue_client.is_some() && self.sync_error.is_none();
        let health = self.active_health().cloned().unwrap_or_default();
        let state = match health.state {
            hosts::HostState::Unknown => {
                if online {
                    hosts::HostState::Connected
                } else if self.busy {
                    hosts::HostState::Probing
                } else {
                    hosts::HostState::Unreachable
                }
            }
            other => other,
        };
        let status = match state {
            hosts::HostState::Connected => "Connected",
            hosts::HostState::Restarted => "Connected · restarted",
            hosts::HostState::Probing => "Checking…",
            hosts::HostState::IdentityChanged => "Identity changed",
            hosts::HostState::Unauthorized => "Access denied",
            hosts::HostState::Unreachable => {
                if online {
                    "Connected"
                } else {
                    "Offline"
                }
            }
            hosts::HostState::Unknown => "Offline",
        };
        let dot_color = match state {
            hosts::HostState::Connected if !online && self.busy => cx.theme().warning,
            hosts::HostState::Connected => cx.theme().success,
            hosts::HostState::Restarted | hosts::HostState::Probing => cx.theme().warning,
            hosts::HostState::IdentityChanged | hosts::HostState::Unauthorized => cx.theme().danger,
            hosts::HostState::Unreachable if online => cx.theme().success,
            _ => cx.theme().muted_foreground,
        };
        let mut host_tooltip = format!("Switch host · {} · {}", self.host_name(), status);
        if let Some(advice) = health.advice.as_ref().filter(|advice| !advice.is_empty()) {
            host_tooltip.push_str(&format!(" · {advice}"));
        }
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
            .when(self.loading_page.as_ref().is_some_and(instant_page), |d| {
                d.child(crate::ember::loading("Refreshing…", cx))
            })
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
                            .tooltip(host_tooltip)
                            .child(
                                div()
                                    .size(px(ember::size::STATUS_DOT))
                                    .rounded_full()
                                    .bg(dot_color),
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
                        view.sidebar_width = px((view.sidebar_width.as_f32() + delta)
                            .clamp(SIDEBAR_MIN.as_f32(), SIDEBAR_MAX.as_f32()));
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
    use super::{
        MANAGE, MODES, Page, PaletteGroup, access_allows_admin, clamp_window_bounds, fuzzy_score,
        palette_match_score,
    };

    #[test]
    fn palette_scores_exact_prefix_word_and_fuzzy_matches() {
        let keywords = vec!["vram".to_string(), "ollama".to_string()];
        let exact = palette_match_score(
            "engine",
            "Engine",
            "Settings",
            &keywords,
            PaletteGroup::Settings,
            false,
            None,
        )
        .unwrap();
        let prefix = palette_match_score(
            "eng",
            "Engine",
            "Settings",
            &keywords,
            PaletteGroup::Settings,
            false,
            None,
        )
        .unwrap();
        let keyword = palette_match_score(
            "vram",
            "Engine",
            "Settings",
            &keywords,
            PaletteGroup::Settings,
            false,
            None,
        )
        .unwrap();
        let fuzzy = palette_match_score(
            "enine",
            "Engine",
            "Settings",
            &keywords,
            PaletteGroup::Settings,
            false,
            None,
        )
        .unwrap();
        assert!(exact > prefix, "{exact} vs {prefix}");
        assert!(prefix > keyword, "{prefix} vs {keyword}");
        assert!(keyword > fuzzy, "{keyword} vs {fuzzy}");

        let word = palette_match_score(
            "search",
            "Web Search",
            "",
            &[],
            PaletteGroup::Settings,
            false,
            None,
        )
        .unwrap();
        let mid_word = palette_match_score(
            "sea",
            "Research",
            "",
            &[],
            PaletteGroup::Settings,
            false,
            None,
        )
        .unwrap();
        assert!(word > mid_word);

        let inactive = palette_match_score(
            "new",
            "New Chat",
            "",
            &[],
            PaletteGroup::Actions,
            false,
            None,
        )
        .unwrap();
        let active = palette_match_score(
            "new",
            "New Chat",
            "",
            &[],
            PaletteGroup::Actions,
            true,
            Some(0),
        )
        .unwrap();
        assert!(active > inactive);
        let recent = palette_match_score(
            "new",
            "New Chat",
            "",
            &[],
            PaletteGroup::Actions,
            false,
            Some(0),
        )
        .unwrap();
        assert!(recent > inactive);

        let actions =
            palette_match_score("open", "Open", "", &[], PaletteGroup::Actions, false, None)
                .unwrap();
        let settings =
            palette_match_score("open", "Open", "", &[], PaletteGroup::Settings, false, None)
                .unwrap();
        assert!(actions > settings);
        assert!(
            palette_match_score(
                "zzzz",
                "Engine",
                "Settings",
                &keywords,
                PaletteGroup::Settings,
                false,
                None
            )
            .is_none()
        );
        assert!(fuzzy_score("cmpl", "complete").is_some());
        assert!(fuzzy_score("zzz", "complete").is_none());
    }

    #[test]
    fn palette_aliases_cover_settings_concepts() {
        let settings_keywords = |keywords: &[&str]| -> Vec<String> {
            keywords.iter().map(|word| (*word).to_owned()).collect()
        };
        let matches = |query: &str, label: &str, keywords: &[&str]| {
            palette_match_score(
                query,
                label,
                "Settings",
                &settings_keywords(keywords),
                PaletteGroup::Settings,
                false,
                None,
            )
            .is_some()
        };
        assert!(matches("vram", "Engine", &["engine", "vram", "gpu"]));
        assert!(matches("ollama", "Runtimes", &["runtimes", "ollama"]));
        assert!(matches(
            "cors",
            "OpenAI Server",
            &["openai", "server", "cors"]
        ));
        assert!(matches(
            "web search",
            "Web Search",
            &["web search", "search"]
        ));
        assert!(matches("memory", "Memory", &["memory", "recall"]));
        assert!(!matches("cors", "Memory", &["memory", "recall"]));
    }

    #[test]
    fn admin_only_manage_entries_hide_for_non_admin_access() {
        assert!(access_allows_admin(&serde_json::Value::Null));
        assert!(!access_allows_admin(&serde_json::json!({
            "access": {"can_administer_users": false, "role": "member"}
        })));
        assert!(!access_allows_admin(&serde_json::json!({
            "role": "member"
        })));
        assert!(access_allows_admin(&serde_json::json!({
            "access": {"can_administer_users": true, "role": "admin"}
        })));
    }

    #[test]
    fn restored_window_bounds_stay_on_the_display() {
        let display = gpui_kit::Bounds::new(
            gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)),
            gpui_kit::size(gpui_kit::px(1440.), gpui_kit::px(900.)),
        );
        let min = gpui_kit::size(gpui_kit::px(560.), gpui_kit::px(540.));
        let offscreen = gpui_kit::Bounds::new(
            gpui_kit::point(gpui_kit::px(3000.), gpui_kit::px(-500.)),
            gpui_kit::size(gpui_kit::px(400.), gpui_kit::px(300.)),
        );
        let clamped = clamp_window_bounds(offscreen, Some(display), min);
        assert_eq!(
            clamped.origin.x,
            gpui_kit::px(0.).max(gpui_kit::px(1440.) - clamped.size.width)
        );
        assert_eq!(clamped.origin.y, gpui_kit::px(0.));
        assert_eq!(clamped.size.width, gpui_kit::px(560.));
        assert_eq!(clamped.size.height, gpui_kit::px(540.));

        let huge = gpui_kit::Bounds::new(
            gpui_kit::point(gpui_kit::px(100.), gpui_kit::px(100.)),
            gpui_kit::size(gpui_kit::px(3000.), gpui_kit::px(2000.)),
        );
        let clamped = clamp_window_bounds(huge, Some(display), min);
        assert_eq!(clamped.size.width, gpui_kit::px(1440.));
        assert_eq!(clamped.size.height, gpui_kit::px(900.));
        assert_eq!(clamped.origin.x, gpui_kit::px(0.));
        assert_eq!(clamped.origin.y, gpui_kit::px(0.));
    }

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
