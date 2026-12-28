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

enum HistoryEntry {
    /// Library index and optional index of a matching message snippet.
    Saved(usize, Option<usize>),
    /// Host search result with no title match.
    Content(usize),
}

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
    ("Agent", Glyph::Bot, Page::Preferences(Section::Agent)),
    (
        "Skills",
        Glyph::BookOpen,
        Page::Preferences(Section::Skills),
    ),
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
        "Chat",
        Glyph::MessagesSquare,
        Page::Preferences(Section::Chat),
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
    fn new_command(&self) -> (&'static str, &'static str) {
        match self {
            Page::Agent(_) | Page::Agents => ("New Task", "Start an agent task"),
            Page::Generate => ("New Generation", "Start an image or video draft"),
            Page::Computer | Page::Steps(_) | Page::Control => {
                ("New Computer Task", "Start a computer task")
            }
            _ => ("New Chat", "Start a conversation"),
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
    LiveSidebar,
    Search,
    Refresh,
    Palette,
    ChooseModel,
    Downloads,
    Manage,
    OpenSettings,
    CopyApiCurl,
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
    ("l", true, Entry::LiveSidebar),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopTarget {
    Chat,
    Zot,
    Agent,
    Voice,
    Dictation,
    Desktop,
    Generation,
}

impl StopTarget {
    fn label(self) -> &'static str {
        match self {
            Self::Chat => "Stop Response",
            Self::Zot => "Stop Waiting for Zot",
            Self::Agent => "Stop Task",
            Self::Voice => "End Voice Call",
            Self::Dictation => "Cancel Dictation",
            Self::Desktop => "Stop Desktop Control",
            Self::Generation => "Stop Generation",
        }
    }
}

/// State-dependent menu entries. Menus are refreshed when these change so an
/// inapplicable command is disabled instead of appearing to do nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuCapabilities {
    pub can_unload: bool,
    pub can_export: bool,
    pub can_run_dream: bool,
    stop: Option<StopTarget>,
    new_label: Option<&'static str>,
}

fn menu_definitions(modes: &Value, capabilities: MenuCapabilities) -> Vec<Menu> {
    use gpui_kit::component::input;
    let mut workspace = vec![
        MenuItem::action("Search Sidebar", Entry::Search),
        MenuItem::action("Toggle Sidebar", Entry::Sidebar),
        MenuItem::action("Toggle Live Device & Browser Sidebar", Entry::LiveSidebar),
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
        MenuItem::action(
            capabilities.stop.unwrap_or(StopTarget::Chat).label(),
            Entry::Stop,
        )
        .disabled(capabilities.stop.is_none()),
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
        MenuItem::action("Settings…", Entry::OpenSettings),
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
        MenuItem::action("Settings…", Entry::OpenSettings),
        MenuItem::action("Inference Settings…", Entry::OpenInference),
        MenuItem::separator(),
        MenuItem::action("Quit Brazier", Entry::Quit),
    ];

    vec![
        Menu::new("Brazier").items(app_items),
        Menu::new("File").items([
            MenuItem::action(capabilities.new_label.unwrap_or("New Chat"), Entry::New),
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

// StyledText ranges are byte offsets into the original string. A lowercase
// match may span only part of an expanded character, such as İ.
fn snippet_ranges(snippet: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut lower = String::with_capacity(snippet.len());
    let mut offsets = Vec::with_capacity(snippet.len());
    for (offset, ch) in snippet.char_indices() {
        lower.extend(ch.to_lowercase());
        offsets.resize(lower.len(), offset..offset + ch.len_utf8());
    }
    let mut end = 0;
    lower
        .match_indices(query)
        .filter_map(|(start, matched)| {
            let first = offsets[start].start;
            let last = offsets[start + matched.len() - 1].end;
            if first < end {
                return None;
            }
            end = last;
            Some(first..last)
        })
        .collect()
}

fn highlighted_snippet(
    cx: &App,
    id: impl Into<ElementId>,
    snippet: &str,
    query: &str,
) -> Stateful<Div> {
    let highlights = snippet_ranges(snippet, query).into_iter().map(|range| {
        (
            range,
            HighlightStyle {
                color: Some(cx.theme().primary),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )
    });
    div()
        .id(id)
        .min_w_0()
        .w_full()
        .cursor_pointer()
        .aria_label(format!("Open matching message: {snippet}"))
        .text_size(px(11.))
        .line_height(relative(1.35))
        .text_color(cx.theme().muted_foreground)
        .line_clamp(3)
        .overflow_hidden()
        .child(StyledText::new(snippet.to_owned()).with_highlights(highlights))
}

/// Refresh the platform menu bar after workspace modes change.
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
    Commands,
    Models,
    Settings,
    Inference,
    Tools,
    AgentTools,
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

fn select_history_result(
    targets: &[(usize, &str)],
    selected: Option<&str>,
    up: bool,
    scroll: &ListState,
) -> Option<String> {
    if targets.is_empty() {
        return None;
    }
    let index = targets
        .iter()
        .position(|(_, id)| Some(*id) == selected)
        .map_or(if up { targets.len() - 1 } else { 0 }, |i| {
            move_highlight(i, targets.len(), up, true)
        });
    let (row, id) = targets[index];
    if row < scroll.item_count() {
        if scroll.bounds_for_item(row).is_some() {
            scroll.scroll_to_reveal_item(row);
        } else {
            // Unmeasured rows have zero estimated height. Anchor by index when wrapping
            // to a distant result so it is measured in the next frame.
            scroll.scroll_to(ListOffset {
                item_ix: if row == 1 && index == 0 { 0 } else { row },
                offset_in_item: px(0.),
            });
        }
    }
    Some(id.to_owned())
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

fn palette_scroll_index(entries: &[PaletteEntry], selected: usize, grouped: bool) -> usize {
    if !grouped || entries.is_empty() {
        return selected;
    }
    let target = selected.min(entries.len().saturating_sub(1));
    let mut headers = 0usize;
    let mut last_group: Option<PaletteGroup> = None;
    for entry in entries.iter().take(target + 1) {
        if last_group != Some(entry.group) {
            last_group = Some(entry.group);
            headers += 1;
        }
    }
    target + headers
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
        Page::Preferences(Section::Skills) => {
            &["skills", "skill", "agent", "instructions", "commands"]
        }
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

// Sidebar names can be shorter than the stable names used for saved navigation.
fn manage_label(label: &'static str, page: &Page) -> &'static str {
    match page {
        Page::Preferences(Section::Chat) => "Model & prompt",
        Page::Settings => "Sampling & history",
        _ => label,
    }
}

/// The heading a conversation is listed under, from when it last changed.
fn history_period(updated_at: &str, today: chrono::NaiveDate) -> Option<&'static str> {
    // The host stores UTC, either as RFC 3339 or as SQLite writes it.
    let changed = chrono::DateTime::parse_from_rfc3339(updated_at)
        .map(|at| at.to_utc())
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(updated_at, "%Y-%m-%d %H:%M:%S")
                .map(|at| at.and_utc())
        })
        .ok()?;
    let day = changed.with_timezone(&chrono::Local).date_naive();
    Some(match (today - day).num_days() {
        ..=0 => "Today",
        1 => "Yesterday",
        2..=7 => "Previous 7 days",
        8..=30 => "Previous 30 days",
        _ => "Older",
    })
}

fn manage_group_label(page: &Page) -> &'static str {
    match page {
        Page::Modes
        | Page::Preferences(
            Section::Agent
            | Section::Skills
            | Section::Computer
            | Section::Generate
            | Section::Voice
            | Section::Automations,
        ) => "Workspace",
        Page::Preferences(Section::Chat) | Page::Settings | Page::Tools | Page::Memories => "Chat",
        Page::Knowledge | Page::Preferences(Section::Web | Section::Mcp) => "Knowledge & tools",
        Page::Preferences(Section::Remote | Section::Server)
        | Page::Devices
        | Page::Users
        | Page::Host => "Connections & access",
        Page::Customization | Page::Support | Page::Preferences(Section::Advanced) => "App",
        _ => "Models & engine",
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

    /// Change one's mind while a model loads: stop it, then load the other.
    fn switch_model_load(&mut self, id: String) {
        let same = matches!(&self.model_operation, Some(Command::Load(current)) if *current == id);
        if same && !self.model_load.stopping {
            return;
        }
        self.model_load.next = Some((id, self.page.clone()));
        self.stop_model_load();
    }

    pub(crate) fn cancel_model_load(&mut self) {
        self.model_load.next = None;
        self.stop_model_load();
    }

    fn stop_model_load(&mut self) {
        let Some(Command::Load(id)) = &self.model_operation else {
            return;
        };
        if !self.model_load.stopping {
            self.model_load.stopping = self
                .jobs
                .send(Job::Work(Command::CancelLoad(id.clone())))
                .is_ok();
        }
    }

    /// Load the model chosen during the last load, once that has ended.
    pub(crate) fn load_next_model(&mut self) {
        if self.busy || self.model_operation.is_some() {
            return;
        }
        if let Some((id, page)) = self.model_load.next.take() {
            self.start(Job::Work(Command::Load(id)));
            if self.model_operation.is_some() {
                self.model_load_page = Some(page);
            }
        }
    }

    pub(crate) fn apply_loaded_model(&mut self, destination: &Page, id: String) {
        match destination {
            Page::Computer => self.computer.model = id,
            Page::Agent(session) => {
                if self.page == *destination
                    && self.can_change_agent_model()
                    && self.panel["session"]["model"] != id.as_str()
                {
                    self.start(Job::Work(Command::SetAgentModel(session.clone(), id)));
                }
                return;
            }
            _ => {
                self.model = id;
                self.model_is_explicit = true;
            }
        }
        self.remember();
    }

    pub(crate) fn loaded_picker_model(&self) -> &str {
        if let Some(Command::Load(id)) = &self.model_operation {
            return id;
        }
        let loaded = self.residency["model_id"].as_str().unwrap_or_default();
        let selected = if self.page == Page::Chat {
            self.model.as_str()
        } else {
            self.picker_model()
        };
        if loaded == selected { loaded } else { "" }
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
                let selected = if self.page == Page::Chat
                    && !self.model.is_empty()
                    && self.model_operation.is_none()
                {
                    self.model.as_str()
                } else {
                    self.picker_model()
                };
                self.picker_models()
                    .into_iter()
                    .position(|m| m["id"] == selected)
                    .unwrap_or_default()
            } else {
                0
            };
        self.picker_scroll.set_offset(Point::default());
        if self.selected_index != 0 {
            let entries = self.palette_entries(cx);
            let grouped = self.picker == Some(Picker::Commands)
                && self.filter.read(cx).value().trim().is_empty();
            self.picker_scroll.scroll_to_item(palette_scroll_index(
                &entries,
                self.selected_index,
                grouped,
            ));
        }
    }

    fn toggle_downloads(&mut self, cx: &mut Context<Self>) {
        if self.download_tracker.expanded {
            self.download_tracker.expanded = false;
            cx.notify();
        } else {
            self.open_downloads(cx);
        }
    }

    pub(super) fn open_downloads(&mut self, cx: &mut Context<Self>) {
        self.download_tracker.expanded = true;
        self.download_tracker.show_details = false;
        self.download_error = None;
        self.load_extension_recipes(cx);
        self.load_setups(cx);
        if !self.busy && !self.polling {
            self.polling = self.jobs.send(Job::Poll(session::Poll::Downloads)).is_ok();
        }
        cx.notify();
    }

    pub fn navigate(&mut self, page: Page) {
        self.opening_chat = None;
        self.sidebar_overlay_open = false;
        let page = if page == Page::Updates {
            self.updater.check();
            Page::Customization
        } else {
            page
        };
        if self.busy || !page.available_in_build() {
            return;
        }
        if self.page == page {
            // The user can switch back before the cached page has rendered.
            if self.loading_page.as_ref().is_some_and(crate::instant_page) {
                self.loading_page = None;
            }
            return;
        }
        if matches!(page, Page::Users | Page::Devices) && !access_allows_admin(&self.hosts.access) {
            self.status = "This device cannot manage users or invite devices on this host.".into();
            return;
        }
        self.loading_page = None;
        self.computer.leave_task();
        self.delete_confirm.disarm();
        if !MODES.contains(&page.section()) {
            self.manage_page = page.section();
            self.persist_manage_page();
        }
        if matches!(page, Page::Models | Page::Downloads) && !self.options.private {
            self.page = page;
            self.sync_computer_stream_quiet();
            self.start(Job::Refresh);
        } else if page == Page::Chat {
            self.page = page;
            self.status.clear();
            self.notice.clear();
            self.sync_computer_stream_quiet();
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

    pub(crate) fn persist_live_sidebar_preferences(&mut self) {
        if cfg!(test) {
            return;
        }
        let mut prefs = self.appearance.clone();
        if !prefs.is_object() {
            prefs = serde_json::json!({});
        }
        prefs["live_sidebar_width"] = serde_json::json!(self.computer.live.width.as_f32());
        prefs["live_sidebar_side"] = serde_json::json!(self.computer.live.side.as_str());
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
            self.begin_new_chat(private, window, cx);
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
        self.last_palette_pointer = None;
        if matches!(picker, Picker::Models | Picker::Commands) && self.page == Page::Chat {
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
            if let Some(return_picker) = self.inference.take().and_then(|state| state.return_picker)
            {
                self.picker = Some(return_picker);
                if return_picker == Picker::Models {
                    self.filter.read(cx).focus_handle(cx).focus(window, cx);
                } else {
                    self.overlay_focus.focus(window, cx);
                }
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
        if self.picker == Some(Picker::Welcome) {
            self.welcome.dismissed_for_session = true;
        }
        self.picker = None;
        self.close_agent_tools();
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
        if self.has_blocking_modal() {
            return;
        }
        if self.picker == Some(Picker::Connections) && self.busy {
            return;
        }
        if self.picker == Some(Picker::Commands) {
            self.remember_palette_entry(entry);
        }
        if self.guard_route_entry(entry, window, cx) {
            return;
        }
        if matches!(entry, Entry::Chat(_) | Entry::New | Entry::Incognito) {
            self.sidebar_overlay_open = false;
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
                    | Entry::OpenSettings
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
            && !matches!(entry, Entry::Visit(page) if *page == self.page)
            && !matches!(entry, Entry::OpenSettings if !MODES.contains(&self.page.section()))
            && self.settings.dirty(section, cx)
        {
            self.confirm_focus.open(true, window, cx);
            self.settings.pending = Some(crate::settings::PendingLeave::Entry(entry.clone()));
            cx.notify();
            return;
        }
        match entry {
            Entry::Background => self.background(window, cx),
            Entry::Quit => self.request_quit(window, cx),
            Entry::Stop => match self.stop_target() {
                Some(StopTarget::Chat) => self.stop_response(window, cx),
                Some(StopTarget::Zot) => self.stop_zot_stream(window, cx),
                Some(StopTarget::Agent) => {
                    if let Page::Agent(id) = &self.page {
                        self.stop_agent_session(id.clone(), cx);
                    }
                }
                Some(StopTarget::Voice) => {
                    self.status = "Stopping voice…".into();
                    self.cancel_voice_control();
                }
                Some(StopTarget::Dictation) => {
                    self.cancel_dictate_control();
                    self.dictating = false;
                    self.dictation_finish_requested = false;
                }
                Some(StopTarget::Desktop) => {
                    self.status = "Stopping desktop control…".into();
                    self.cancel_desktop_control();
                }
                Some(StopTarget::Generation) => self.stop_generation(cx),
                None => self.status = "Nothing is currently running.".into(),
            },
            Entry::Sidebar => {
                self.delete_confirm.disarm();
                if self.sidebar_overlays(window) {
                    self.sidebar_overlay_open = !self.sidebar_overlay_open;
                } else {
                    self.sidebar_visible = !self.sidebar_visible;
                    self.persist_sidebar_preferences();
                }
            }
            Entry::LiveSidebar => {
                if !self.supports_live_sidebar() {
                    self.navigate(Page::Chat);
                }
                self.toggle_live_sidebar(window, cx);
            }
            Entry::Downloads => self.toggle_downloads(cx),
            Entry::CheckUpdates if cfg!(sparkle) => self.updater.check_manual(),
            Entry::About => self.navigate(Page::Support),
            Entry::Minimize => window.minimize_window(),
            Entry::Zoom => window.toggle_fullscreen(),
            Entry::Help => cx.open_url("https://github.com/dylancvdean/brazier#readme"),
            Entry::ReportIssue => cx.open_url("https://github.com/dylancvdean/brazier/issues"),
            _ if self.busy => return,
            Entry::Palette => self.show_picker(Picker::Commands, window, cx),
            Entry::CheckUpdates => {
                self.updater.check_manual();
                self.navigate(Page::Customization);
            }
            Entry::ChooseModel => {
                if !matches!(self.page, Page::Agent(_) | Page::Agents | Page::Computer) {
                    self.navigate(Page::Chat);
                }
                if matches!(self.page, Page::Agent(_)) && !self.can_change_agent_model() {
                    self.notice =
                        "Stop or finish the running task before changing its model.".into();
                    cx.notify();
                    return;
                }
                self.sidebar_overlay_open = false;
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
            Entry::OpenSettings => {
                if MODES.contains(&self.page.section()) {
                    if self.manage_page == Page::Host {
                        self.refresh_hosts(cx);
                    }
                    self.navigate(self.manage_page.clone());
                }
            }
            Entry::CopyApiCurl => {
                let base_url = self
                    .hosts
                    .current
                    .as_ref()
                    .map(|profile| profile.origin.as_str())
                    .filter(|url| !url.trim().is_empty())
                    .map(|url| format!("{}/v1", url.trim_end_matches('/')))
                    .unwrap_or_else(|| "http://127.0.0.1:7614/v1".to_owned());
                let model = self
                    .models
                    .iter()
                    .find(|model| model["id"] == self.model)
                    .or_else(|| self.models.iter().find(|model| chat_model(model)))
                    .map(|model| text(&model["id"]))
                    .unwrap_or_default();
                let snippet = settings::server::curl_snippet(&base_url, &model, true);
                self.copy_to_clipboard("palette-api-curl".to_owned(), snippet, cx);
                self.notice = "Copied API curl snippet to clipboard.".into();
            }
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
            Entry::New => match &self.page {
                Page::Agents => self
                    .fields
                    .agent
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx),
                Page::Agent(_) => {
                    self.navigate(Page::Agents);
                    if self.loading_page == Some(Page::Agents) {
                        self.workspace_focus.focus(window, cx);
                    }
                }
                Page::Computer | Page::Steps(_) | Page::Control => self.navigate(Page::Computer),
                Page::Generate => self.new_generation(window, cx),
                _ => self.new_chat(false, window, cx),
            },
            Entry::Incognito => self.new_chat(true, window, cx),
            Entry::Privacy => self.new_chat(!self.options.private, window, cx),
            Entry::Search => {
                if self.sidebar_search_input().is_none() {
                    self.navigate(Page::Chat);
                }
                let Some(field) = self.sidebar_search_input().cloned() else {
                    return;
                };
                if self.sidebar_overlays(window) {
                    self.sidebar_overlay_open = true;
                } else {
                    self.sidebar_visible = true;
                }
                field.read(cx).focus_handle(cx).focus(window, cx);
            }
            Entry::Refresh if self.page == Page::Host => self.refresh_hosts(cx),
            Entry::Refresh
                if self.page == Page::Discover
                    && self.manage.discover_source
                        == manage_extras::DiscoverSource::HuggingFace =>
            {
                self.load_library_extras(cx);
                if self.manage.discover_engine == "stable-diffusion.cpp" {
                    self.sdcpp_refresh_catalog(cx);
                } else {
                    self.discover_load(self.manage.discover_query.clone(), cx);
                }
            }
            Entry::Refresh => self.start(match &self.page {
                Page::Chat if !self.chat.is_empty() && !self.options.private => {
                    Job::Sync(self.chat.clone())
                }
                Page::Chat | Page::Models | Page::Downloads => Job::RescanModels {
                    reload_panel: self.page == Page::Models,
                },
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
            Entry::Chat(id) => {
                self.selected_search_chat = None;
                if self.chat == *id && self.streaming_this_chat() {
                    // Reloading this thread would clear the live reply.
                    self.navigate(Page::Chat);
                } else {
                    self.start(Job::Open(id.clone()));
                }
                if self.after_discard.is_none() {
                    self.draft.read(cx).focus_handle(cx).focus(window, cx);
                }
            }
            Entry::Model(id) => {
                if !self.can_manage() && self.residency["model_id"] != id.as_str() {
                    self.status = "This device cannot switch the loaded model on this host.".into();
                    cx.notify();
                    return;
                }
                if !picking_model && !matches!(self.page, Page::Agent(_) | Page::Agents) {
                    self.navigate(Page::Chat);
                }
                if self.busy
                    || self.streaming
                    || matches!(self.model_operation, Some(Command::Unload))
                {
                    return;
                }
                if matches!(self.page, Page::Agent(_)) && !self.can_change_agent_model() {
                    self.notice =
                        "Stop or finish the running task before changing its model.".into();
                    cx.notify();
                    return;
                }
                if matches!(self.model_operation, Some(Command::Load(_))) {
                    self.switch_model_load(id.clone());
                } else if self.residency["model_id"] != id.as_str() {
                    self.start(Job::Work(Command::Load(id.clone())));
                } else {
                    self.apply_loaded_model(&self.page.clone(), id.clone());
                }
                cx.notify();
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
            Entry::LiveSidebar => "live-sidebar",
            Entry::Search => "search",
            Entry::Refresh => "refresh",
            Entry::Palette => "palette",
            Entry::ChooseModel => "choose-model",
            Entry::Downloads => "downloads",
            Entry::Manage => "manage",
            Entry::OpenSettings => "open-settings",
            Entry::CopyApiCurl => "copy-api-curl",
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
            let (new_label, detail) = self.page.new_command();
            add(
                new_label,
                detail,
                &["new", "create"],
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
                match self.page {
                    Page::Agent(_) | Page::Agents => "Switch the task model",
                    Page::Computer => "Choose a computer use model",
                    _ => "Switch the chat model",
                },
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
            let (label, detail, keyword) = match self.page {
                Page::Agents | Page::Agent(_) => (
                    "Search Tasks",
                    "Find tasks by title, folder, model or status",
                    "agent",
                ),
                Page::Computer | Page::Steps(_) | Page::Control => (
                    "Search Computer Sessions",
                    "Find sessions by title, target, model, status or date",
                    "computer",
                ),
                Page::Generate => (
                    "Search Generations",
                    "Find a saved generation by prompt or filename",
                    "generate",
                ),
                _ => (
                    "Search Conversations",
                    "Find chats by title or message",
                    "chat",
                ),
            };
            add(
                label,
                detail,
                &["search", "find", "history", keyword],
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
                "Toggle Live Device & Browser Sidebar",
                "Show or hide live Browser, Android, iOS Simulator, or Isolated Desktop",
                &[
                    "live",
                    "sidebar",
                    "browser",
                    "android",
                    "ios",
                    "simulator",
                    "emulator",
                    "device",
                    "computer",
                ],
                Entry::LiveSidebar,
                PaletteGroup::Actions,
                self.computer.live.open,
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
            if let Some(target) = self.stop_target() {
                add(
                    target.label(),
                    "Cancel the active operation",
                    &["stop", "cancel", "abort"],
                    Entry::Stop,
                    PaletteGroup::Actions,
                    true,
                    None,
                );
            }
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
                "Copy API curl snippet",
                "Copy an OpenAI-compatible curl example",
                &["curl", "api", "openai", "snippet", "copy", "http", "server"],
                Entry::CopyApiCurl,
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
                    || (*page == Page::Downloads && self.download_tracker.expanded);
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
                let active = self
                    .opening_chat
                    .as_deref()
                    .map_or(self.page == Page::Chat && self.chat == id, |pending| {
                        pending == id
                    });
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
            let name = if id.starts_with("remote:") && model["name"].is_string() {
                text(&model["name"])
            } else {
                domains::models::picker_name(&id)
            };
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
            let active = id == self.loaded_picker_model();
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
        let empty_query = query.trim().is_empty();
        if !commands && empty_query {
            scored.sort_by_key(|(order, _, _)| *order);
        } else {
            scored.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(&right.0)));
        }
        let mut entries: Vec<PaletteEntry> = vec![];
        if commands && empty_query {
            // Balance every group within the 40-item budget so Manage & Settings
            // remain discoverable when browsing with an empty query.
            let mut counts = [0usize; 5];
            let limits = [14usize, 8, 6, 6, 6];
            for (_, candidate, _) in scored {
                let idx = candidate.group.order() as usize;
                if idx < limits.len() && counts[idx] >= limits[idx] {
                    continue;
                }
                if idx < counts.len() {
                    counts[idx] += 1;
                }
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
            entries.sort_by_key(|entry| entry.group.order());
        } else {
            let conversation_limit = if empty_query { 8 } else { 20 };
            let mut conversations = 0usize;
            for (_, candidate, _) in scored {
                if candidate.group == PaletteGroup::Conversations {
                    if conversations >= conversation_limit {
                        continue;
                    }
                    conversations += 1;
                }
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
        }
        entries
    }

    fn sidebar_search_input(&self) -> Option<&Entity<InputState>> {
        match self.page {
            Page::Agents | Page::Agent(_) => Some(&self.fields.agent_search),
            Page::Computer | Page::Steps(_) | Page::Control => Some(&self.fields.computer_search),
            Page::Generate => Some(&self.generation.history_search),
            Page::Chat | Page::Voice => Some(&self.search),
            _ => None,
        }
    }

    pub(super) fn open_agent_history(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.agent_rename_id = None;
        self.fields.agent_history.selected = None;
        self.execute(&Entry::Visit(Page::Agent(id)), window, cx);
        if self.loading_page.is_some() {
            // The loading panel temporarily unmounts the composer. Restore focus on arrival.
            self.workspace_focus.focus(window, cx);
        } else {
            self.fields
                .agent
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
    }

    fn submit_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        macro_rules! ready {
            ($field:expr) => {{
                let editor = $field.read(cx);
                editor.focus_handle(cx).is_focused(window) && !editor.is_composing()
            }};
        }
        match &self.page {
            Page::Chat | Page::Voice if ready!(self.search) => {
                let query = self.search.read(cx).value().to_string();
                if self.last_search_query == query
                    && let Some(id) = self.selected_search_chat.take()
                    && self
                        .search_chat_ids(&query.trim().to_lowercase())
                        .any(|candidate| candidate == id)
                {
                    self.execute(&Entry::Chat(id), window, cx);
                    return true;
                }
                if self.last_search_query != query {
                    self.selected_search_chat = None;
                    self.history_scroll.reset(0);
                    self.last_search_query = query.clone();
                }
                self.search_request = self.search_request.wrapping_add(1);
                self.search_messages(query.trim());
            }
            _ if self
                .sidebar_search_input()
                .is_some_and(|field| ready!(field)) =>
            {
                self.open_local_search_selection(window, cx);
            }
            Page::Chat if ready!(self.draft) => self.send(window, cx),
            Page::Zots if self.zots.tab == zots::ZotTab::Chat && ready!(self.zots.draft) => {
                self.zot_send_message(window, cx)
            }
            Page::Generate if !self.busy && ready!(self.fields.generate) => {
                self.submit_generation(cx)
            }
            Page::Agents if !self.busy && ready!(self.fields.agent) => {
                self.submit_agent(window, cx)
            }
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
        if key.key == "escape" && self.pending_confirm.is_some() {
            self.close_confirm(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key.key == "escape" && self.settings.pending.is_some() {
            self.confirm_focus.close(window, cx);
            self.settings.pending = None;
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key.key == "escape" && self.chat_media.has_fullscreen() {
            self.close_chat_image(window, cx);
            window.prevent_default();
            cx.stop_propagation();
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
            let rename_editor = self.rename_chat.read(cx);
            if key.key == "enter"
                && !event.is_held
                && !key.modifiers.shift
                && !key.modifiers.alt
                && rename_editor.focus_handle(cx).is_focused(window)
                && !rename_editor.is_composing()
            {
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
        if self.picker.is_none() && self.download_tracker.expanded && key.key == "escape" {
            self.toggle_downloads(cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.picker.is_none()
            && key.key == "escape"
            && let Some(field) = self.sidebar_search_input()
            && field.read(cx).focus_handle(cx).is_focused(window)
        {
            if field.read(cx).is_composing() {
                return;
            }
            field.update(cx, |s, cx| s.set_value("", window, cx));
            // Programmatic resets do not emit a user edit event.
            if let Some(history) = self.local_history_mut() {
                history.reset();
                self.agent_search_collapsed.clear();
            }
            self.sidebar_overlay_open = false;
            let focus = match self.page {
                Page::Chat => self.draft.read(cx).focus_handle(cx),
                Page::Agents | Page::Agent(_) => self.fields.agent.read(cx).focus_handle(cx),
                Page::Generate => self.fields.generate.read(cx).focus_handle(cx),
                _ => self.workspace_focus.clone(),
            };
            focus.focus(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.picker.is_none() && self.sidebar_overlay_open && key.key == "escape" {
            self.sidebar_overlay_open = false;
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.picker.is_none()
            && self.page == Page::Chat
            && self.edit_parent.is_some()
            && key.key == "escape"
        {
            self.cancel_edit_message(window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.picker.is_some() {
            let primary_mod = !key.modifiers.alt
                && (if cfg!(target_os = "macos") {
                    key.modifiers.platform
                } else {
                    key.modifiers.control
                });
            if primary_mod && shortcut(&key.key, key.modifiers.shift).is_some() {
                // Swallow workspace shortcuts so key bindings cannot navigate
                // behind an open picker or modal dialog while preserving Edit keys.
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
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
                                let return_picker = (self.picker == Some(Picker::Models)
                                    && self.page == Page::Chat)
                                    .then_some(Picker::Models);
                                if self.picker.is_some() {
                                    self.dismiss_picker(window, cx);
                                }
                                self.open_model_inference(id.clone(), return_picker, window, cx);
                            }
                        } else {
                            self.execute(&item.entry, window, cx);
                        }
                    }
                }
                "up" | "down" => {
                    let entries = self.palette_entries(cx);
                    self.selected_index =
                        move_highlight(self.selected_index, entries.len(), key.key == "up", true);
                    let grouped = self.picker == Some(Picker::Commands)
                        && self.filter.read(cx).value().trim().is_empty();
                    self.picker_scroll.scroll_to_item(palette_scroll_index(
                        &entries,
                        self.selected_index,
                        grouped,
                    ));
                    cx.notify();
                }
                _ => return,
            }
        } else if matches!(key.key.as_str(), "up" | "down")
            && !key.modifiers.shift
            && !key.modifiers.control
            && !key.modifiers.platform
            && !key.modifiers.alt
            && let Some(field) = self.sidebar_search_input()
            && field.read(cx).focus_handle(cx).is_focused(window)
            && !field.read(cx).is_composing()
            && !field.read(cx).value().trim().is_empty()
        {
            let query = field.read(cx).value().trim().to_lowercase();
            if matches!(self.page, Page::Chat | Page::Voice) {
                self.move_search_selection(&query, key.key == "up");
            } else {
                self.move_local_search_selection(&query, key.key == "up");
            }
            cx.notify();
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
            && self.draft.read(cx).focus_handle(cx).is_focused(window)
            && !self.draft.read(cx).is_composing()
            && self.streaming_here()
        {
            if self.can_interrupt_chat(cx) {
                self.interrupt_and_send(cx);
            } else if !self.stream_ready && self.can_submit_follow_up(cx) {
                self.notice = "The reply is starting. Press Enter to queue your message.".into();
                cx.notify();
            }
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
            if let Some(entry) = shortcut(&key.key, key.modifiers.shift) {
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
                            Some(Picker::Commands | Picker::Connections | Picker::Welcome,)
                        ),
                        |d| d.bg(cx.theme().overlay),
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
                    .max_w(relative(0.95))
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
        if let Some(
            picker @ (Picker::Settings | Picker::Tools | Picker::AgentTools | Picker::Inference),
        ) = self.picker
        {
            let tools = matches!(picker, Picker::Tools | Picker::AgentTools);
            let title = if picker == Picker::AgentTools {
                "Agent tools"
            } else if tools {
                "Tools and memory"
            } else if picker == Picker::Inference {
                if self
                    .inference
                    .as_ref()
                    .is_some_and(|state| state.return_picker.is_some())
                {
                    "Model settings"
                } else {
                    "Inference settings"
                }
            } else {
                "Chat settings"
            };
            let body = column().id(title).gap_3().flex_shrink_0();
            let contents = if picker == Picker::AgentTools {
                self.agent_tools_panel(body, cx)
            } else if tools && self.tools_request {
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
                        "No compatible models",
                        if self.can_manage() {
                            "Download a compatible model or connect to another host."
                        } else {
                            "Ask the host administrator to install a model, or connect to another host."
                        },
                        cx,
                    )).child(
                        row().gap_2().justify_center().flex_wrap()
                            .when(self.can_manage(), |r| r.child(
                                control("picker-download", "Download Models", true, cx)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.execute(&Entry::Visit(Page::Discover), w, cx);
                                    })),
                            ))
                            .child(control("picker-connect", "Connect to a Host…", !self.can_manage(), cx)
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.execute(&Entry::Connections, w, cx);
                                }))),
                    );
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
        let show_group_headers = commands && query.is_empty();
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
            if show_group_headers && last_group != Some(group) {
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
                    .custom(crate::ember::ghost_variant(selected, cx))
                    .disabled(!self.can_manage() && self.residency["model_id"] != id.as_str())
                    .when(models, |b| b.h(px(58.)))
                    .when(!models, |b| b.h(px(52.)))
                    .cursor_pointer()
                    .w_full()
                    .min_w_0()
                    .accessibility_label(accessible)
                    .toggled(selected)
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
                                crate::ember::middle_ellipsis(
                                    ("picker-model-name", i),
                                    label.clone(),
                                    cx,
                                )
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(
                                row()
                                    .gap_2()
                                    .min_w_0()
                                    .when_some(size, |r, size| {
                                        r.child(crate::ember::badge(
                                            crate::domains::models::downloads::format_bytes(size),
                                            crate::ember::Tone::Neutral,
                                            cx,
                                        ))
                                    })
                                    .child(crate::ember::badge(fit_label, fit_tone, cx))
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
            let eject = id_text
                .as_ref()
                .filter(|id| {
                    models
                        && self.can_manage()
                        && !self.options.private
                        && self.residency["model_id"].as_str() == Some(id.as_str())
                })
                .map(|_| {
                    icon_button(
                        ("picker-unload", i),
                        Glyph::Eject,
                        format!("Unload {label} from host memory"),
                    )
                    .disabled(
                        self.busy
                            || self.model_operation.is_some()
                            || self.streaming
                            || matches!(self.page, Page::Agent(_))
                                && !self.can_change_agent_model(),
                    )
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.start(Job::Work(Command::Unload));
                        cx.notify();
                    }))
                });
            let row_id = ("palette-row", i);
            let click_entry = entry.clone();
            let row_item = row()
                .id(row_id)
                .flex_shrink_0()
                .on_mouse_move(cx.listener(move |v, event: &MouseMoveEvent, _, cx| {
                    if v.last_palette_pointer == Some(event.position) {
                        return;
                    }
                    v.last_palette_pointer = Some(event.position);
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
                .when_some(eject, |row, control_div| {
                    row.child(div().flex_shrink_0().child(control_div))
                })
                .when_some(settings_model, |row, id| {
                    let count = model_override_count(&self.model_picker_profiles[&id]);
                    let settings_tooltip = if count == 0 {
                        format!("Settings for {label}")
                    } else {
                        format!("Settings for {label} · {count} overrides")
                    };
                    let tooltip = if commands {
                        format!("Configure model · {settings_tooltip}")
                    } else {
                        settings_tooltip
                    };
                    row.child(
                        icon_button(
                            ("model-settings", i),
                            Glyph::SlidersHorizontal,
                            "Model settings",
                        )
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
                                v.open_model_inference(id.clone(), None, w, cx);
                            } else {
                                v.open_model_inference(id.clone(), Some(Picker::Models), w, cx);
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
                                                        (!menu_commands).then_some(Picker::Models),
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
                        "Search actions, models, conversations and settings",
                        cx,
                    ))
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
                            .child(caption("↑↓ move · Enter run · ⇧Enter configure model", cx))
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
                                control("manage-models", "Model Library", false, cx).on_click(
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

    // Global Stop should target the same operation as the visible Stop
    // button. A chat, a voice session and a generation may overlap.
    fn stop_target(&self) -> Option<StopTarget> {
        match &self.page {
            _ if self.dictating => Some(StopTarget::Dictation),
            Page::Control if self.foreground_controls.is_some() => Some(StopTarget::Desktop),
            Page::Generate if self.generation_running() => Some(StopTarget::Generation),
            Page::Voice if self.voice_live => Some(StopTarget::Voice),
            Page::Zots if self.zots.selected_streaming() => Some(StopTarget::Zot),
            Page::Agent(id)
                if self.agent_running_live(id)
                    || panels::entries(&self.panel["runs"])
                        .iter()
                        .any(session::active_run) =>
            {
                Some(StopTarget::Agent)
            }
            Page::Chat if self.streaming || self.watching => Some(StopTarget::Chat),
            _ if self.voice_live => Some(StopTarget::Voice),
            _ if self.streaming => Some(StopTarget::Chat),
            _ if self.generation.running => Some(StopTarget::Generation),
            _ => None,
        }
    }

    pub(crate) fn menu_capabilities(&self) -> MenuCapabilities {
        MenuCapabilities {
            can_unload: self.residency["model_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
            can_export: !self.chat.is_empty() && !self.options.private,
            can_run_dream: !self.options.private && self.queue_client.is_some(),
            stop: self.stop_target(),
            new_label: Some(self.page.new_command().0),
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

    pub fn modes_panel(&self, body: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let mut card = body
            .child(heading("Shown in the toolbar"))
            .child(caption("Keep at least one enabled.", cx));
        let mut first = true;
        let count = enabled_modes(&self.modes).count();
        for page in MODES {
            let key = mode_key(page);
            let on = enabled_modes(&self.modes).any(|p| &p == page);
            let description = match key {
                "chat" => "Private conversations with local chat models.",
                "zots" => "Agents that keep their own memory and can work in the background.",
                "agent" => "Workspace tasks that edit files and run commands.",
                "generate" => "Create images and videos with local models.",
                "voice" => "Talk with a realtime voice model.",
                "computer" => "Supervised browser, device, and desktop tasks.",
                _ => "",
            };
            let unavailable = false;
            let toggle = crate::ember::toggle(key)
                .accessibility_label(page.label())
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
                }));
            card = card.child(settings::divided(
                settings::setting_row(
                    page.label(),
                    (!description.is_empty()).then_some(description),
                    toggle,
                    cx,
                ),
                &mut first,
                cx,
            ));
        }
        card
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
            || self
                .agent_sessions
                .iter()
                .any(panels::agent_session_running);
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
                    "{} manage settings {} {} {}",
                    label,
                    manage_label(label, page),
                    manage_group_label(page),
                    page_keywords(page).join(" ")
                )
                .to_lowercase();
                if let Page::Preferences(section) = page {
                    haystack.push(' ');
                    haystack.push_str(&section.label().to_lowercase());
                    for field in settings::schema::fields(*section) {
                        use settings::schema::Field;
                        let label = match field {
                            Field::Heading(label)
                            | Field::Flag(_, label)
                            | Field::Choice(_, label, _)
                            | Field::Model(_, label)
                            | Field::Input(_, label, _)
                            | Field::Multiline(_, label) => label,
                            _ => continue,
                        };
                        haystack.push(' ');
                        haystack.push_str(&label.to_lowercase());
                    }
                }
                tokens.iter().all(|token| haystack.contains(token))
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub(crate) fn sidebar_overlays(&self, window: &Window) -> bool {
        // Reserve enough room for the entire resize range to avoid undocking mid-drag.
        window.viewport_size().width < px(ember::breakpoint::MIN_WORKSPACE) + SIDEBAR_MAX
    }

    pub(crate) fn workspace_width(&self, window: &Window) -> Pixels {
        let width = window.viewport_size().width;
        if self.sidebar_visible && !self.sidebar_overlays(window) {
            width - self.sidebar_width
        } else {
            width
        }
    }

    pub fn toolbar(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let section = self.visible_section();
        let docked = self.sidebar_visible && !self.sidebar_overlays(window);
        let visible = docked || self.sidebar_overlay_open;
        let width = if docked {
            self.sidebar_width
        } else if cfg!(target_os = "macos") {
            // This slot also replaces the native traffic-light inset removed below.
            px(132.)
        } else {
            px(44.)
        };
        let available = window.viewport_size().width - width;
        let compact = available < px(ember::breakpoint::COMPACT)
            || window.viewport_size().height < px(ember::breakpoint::SHORT);
        let icons = available < px(700.);
        let mut modes = group(cx);
        for (i, page) in enabled_modes(&self.modes).enumerate() {
            let label = if page == Page::Computer {
                "Computer"
            } else {
                page.label()
            };
            let mode = if icons {
                let glyph = match page {
                    Page::Chat => Glyph::MessagesSquare,
                    Page::Zots => Glyph::Sparkles,
                    Page::Agents => Glyph::Bot,
                    Page::Generate => Glyph::Image,
                    Page::Voice => Glyph::Mic,
                    Page::Computer => Glyph::Monitor,
                    _ => unreachable!(),
                };
                icon_button(("mode", i), glyph, label)
                    .custom(ember::ghost_variant(section == page, cx))
            } else {
                segment(("mode", i), label, section == page, cx)
                    .when(compact, |b| b.px(px(space::XS + space::HAIR)))
            };
            modes = modes.child(mode.on_click(
                cx.listener(move |v, _, w, cx| v.execute(&Entry::Visit(page.clone()), w, cx)),
            ));
        }
        let recent_activity = !self
            .download_tracker
            .visible_tray_jobs(&self.downloads, std::time::Instant::now())
            .is_empty();
        let open_downloads =
            domains::models::downloads::groups(&self.downloads, &self.manage.setups)
                .iter()
                .filter(|group| domains::models::downloads::is_open_status(group.status()))
                .count();
        let active_downloads = self
            .downloads
            .iter()
            .filter(|j| domains::models::downloads::is_active_job(j))
            .count();
        let background = (available >= px(500.))
            .then(|| self.background_indicators(compact, cx))
            .flatten();
        let actions = group(cx)
            .when(self.supports_live_sidebar(), |g| {
                g.child(self.live_sidebar_toolbar_button(cx))
            })
            .child(
                crate::ember::button("downloads")
                    .custom(crate::ember::ghost_variant(
                        self.download_tracker.expanded,
                        cx,
                    ))
                    .h(px(CONTROL_HEIGHT))
                    .px(px(if open_downloads > 0 { space::SM } else { 6. }))
                    .rounded(px(radius::CONTROL))
                    .accessibility_label("Downloads")
                    .tooltip(format!("Downloads ({})", ember::shortcut_label("j", false)))
                    .when(recent_activity || section == Page::Downloads, |d| {
                        d.text_color(cx.theme().primary)
                    })
                    .child(
                        row()
                            .gap(px(5.))
                            .items_center()
                            .when(active_downloads > 0, |r| r.child(ember::spinner(cx)))
                            .child(Icon::new(Glyph::Download).with_size(px(15.)).text_color(
                                if recent_activity || section == Page::Downloads {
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
                    .on_click(cx.listener(|v, _, _, cx| v.toggle_downloads(cx))),
            )
            .child(
                icon_button(
                    "commands",
                    Glyph::Command,
                    format!("Command Palette ({})", ember::shortcut_label("k", false)),
                )
                .custom(crate::ember::ghost_variant(false, cx))
                .on_click(cx.listener(|v, _, w, cx| v.show_picker(Picker::Commands, w, cx))),
            )
            .child(
                icon_button(
                    "manage",
                    Glyph::SlidersHorizontal,
                    format!("Manage ({})", ember::shortcut_label(",", false)),
                )
                .custom(crate::ember::ghost_variant(!MODES.contains(&section), cx))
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
                            if visible {
                                Glyph::PanelLeftClose
                            } else {
                                Glyph::PanelLeftOpen
                            },
                            format!(
                                "{} ({})",
                                if visible {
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
                let new_label = self.page.new_command().0;
                row()
                    .id("toolbar-center")
                    .flex_1()
                    .min_w_0()
                    .px(px(space::SM))
                    .gap(px(space::SM))
                    .context_menu(move |menu, _, _| {
                        let mut menu = menu;
                        for (label, entry) in [
                            (new_label, Entry::New),
                            ("New Incognito Chat", Entry::Incognito),
                            ("Toggle Sidebar", Entry::Sidebar),
                            ("Toggle Live Device & Browser Sidebar", Entry::LiveSidebar),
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
                    .child(div().flex_1().min_w_0())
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

    fn history_results(&self, query: &str) -> &[Value] {
        self.matches
            .as_ref()
            .filter(|(q, _)| q == query)
            .map(|(_, rows)| rows.as_slice())
            .unwrap_or_default()
    }

    // Keep title matches in library order, adding snippets where available,
    // then append content-only matches in the host's ranking.
    fn history_matches(&self, query: &str) -> Vec<HistoryEntry> {
        let results = self.history_results(query);
        let mut hits = std::collections::HashMap::new();
        for (index, row) in results.iter().enumerate() {
            if row["agent_session_id"].is_null()
                && let Some(id) = row["id"].as_str()
            {
                hits.entry(id).or_insert(index);
            }
        }
        let mut entries = Vec::new();
        for (index, chat) in self.chats.iter().enumerate() {
            if chat["agent_session_id"].is_null()
                && chat["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains(query)
            {
                let hit = chat["id"].as_str().and_then(|id| hits.remove(id));
                entries.push(HistoryEntry::Saved(index, hit));
            }
        }
        for row in results {
            if let Some(index) = row["id"].as_str().and_then(|id| hits.remove(id)) {
                entries.push(HistoryEntry::Content(index));
            }
        }
        entries
    }

    fn search_chat_ids<'a>(&'a self, query: &str) -> impl Iterator<Item = &'a str> {
        let results = self.history_results(query);
        self.history_matches(query)
            .into_iter()
            .filter_map(move |entry| {
                let row = match entry {
                    HistoryEntry::Saved(index, _) => self.chats.get(index)?,
                    HistoryEntry::Content(index) => results.get(index)?,
                };
                row["id"].as_str()
            })
    }

    fn local_history_mut(&mut self) -> Option<&mut panels::HistoryList> {
        match self.page {
            Page::Agents | Page::Agent(_) => Some(&mut self.fields.agent_history),
            Page::Computer | Page::Steps(_) | Page::Control => {
                Some(&mut self.fields.computer_history)
            }
            Page::Generate => Some(&mut self.generation.history_list),
            _ => None,
        }
    }

    fn local_history_targets(&self, query: &str) -> Vec<(usize, &str)> {
        let (rows, sources) = match self.page {
            Page::Agents | Page::Agent(_) => return self.agent_search_targets(query),
            Page::Computer | Page::Steps(_) | Page::Control => (
                panels::entries(&self.panel["sessions"]),
                self.computer_history_sources(query),
            ),
            Page::Generate => (
                panels::entries(&self.panel["data"]),
                self.generation_history_sources(query),
            ),
            _ => return vec![],
        };
        sources
            .into_iter()
            .enumerate()
            .filter_map(|(index, source)| Some((index, rows.get(source)?["id"].as_str()?)))
            .collect()
    }

    fn move_local_search_selection(&mut self, query: &str, up: bool) {
        let Some(history) = self.local_history_mut() else {
            return;
        };
        let scroll = history.scroll.clone();
        let selected = history.selected.take();
        let targets = self.local_history_targets(query);
        let next = select_history_result(&targets, selected.as_deref(), up, &scroll);
        if let Some(history) = self.local_history_mut() {
            history.selected = next;
        }
    }

    fn open_local_search_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || (self.page == Page::Generate && self.generation_locked()) {
            return;
        }
        let Some(input) = self.sidebar_search_input() else {
            return;
        };
        let query = input.read(cx).value().trim().to_lowercase();
        if query.is_empty() {
            return;
        }
        let selected = self
            .local_history_mut()
            .and_then(|history| history.selected.take());
        let matches = self.local_history_targets(&query);
        // A refresh can remove a highlighted result. Never silently open its neighbor.
        let choice = match selected {
            Some(id) => matches.iter().find(|(_, candidate)| *candidate == id),
            None => matches.first(),
        };
        let Some((_, id)) = choice else { return };
        let id = (*id).to_owned();
        match self.page {
            Page::Agents | Page::Agent(_) => self.open_agent_history(id, window, cx),
            Page::Computer | Page::Steps(_) | Page::Control => {
                self.open_computer_history(id, window, cx)
            }
            Page::Generate => self.open_generation_history(&id, window, cx),
            _ => {}
        }
    }

    fn move_search_selection(&mut self, query: &str, up: bool) {
        // Host results may arrive after the user has selected a title.
        // Keep the highlighted chat by ID, even if its row moves.
        let targets: Vec<_> = self.search_chat_ids(query).enumerate().collect();
        let selected = self.selected_search_chat.as_deref();
        self.selected_search_chat =
            select_history_result(&targets, selected, up, &self.history_scroll);
    }

    fn history(&self, window: &Window, cx: &Context<Self>) -> Div {
        let raw_query = self.search.read(cx).value().trim().to_owned();
        let query = raw_query.to_lowercase();
        let filtering = !query.is_empty();
        let search_focused = filtering && self.search.read(cx).focus_handle(cx).is_focused(window);
        let searching = filtering && self.searching;
        // A normal library is already filtered in Event::Library. Index it
        // directly, without scanning titles or formatting offscreen dates.
        let entries = filtering.then(|| self.history_matches(&query));
        let count = entries.as_ref().map_or(self.chats.len(), Vec::len);
        let old = self.history_scroll.item_count();
        if old == 0 && count > 0 {
            self.history_scroll
                .reset_with_uniform_height(count, px(ember::size::ROW + 2.));
        } else if old != count {
            let common = old.min(count);
            self.history_scroll.splice(common..old, count - common);
        }

        let today = chrono::Local::now().date_naive();
        let allow_tooltips = window.is_window_hovered() && window.is_window_active();
        let render_row = cx.processor(move |view, i: usize, _, cx| {
            let mut item = column().w_full().pb(px(2.));
            let (chat, snippet) = if let Some(entries) = &entries {
                let results = view.history_results(&query);
                let (chat, hit) = match entries.get(i) {
                    Some(HistoryEntry::Saved(index, hit)) => (view.chats.get(*index), *hit),
                    Some(HistoryEntry::Content(index)) => (results.get(*index), Some(*index)),
                    None => return item.into_any_element(),
                };
                let snippet = hit
                    .and_then(|index| results.get(index))
                    .and_then(|row| row["matches"].as_array())
                    .and_then(|hits| hits.iter().find_map(|hit| hit["snippet"].as_str()));
                (chat, snippet)
            } else {
                let period_at = |index: usize| {
                    let chat = view.chats.get(index)?;
                    history_period(chat["updated_at"].as_str()?, today)
                };
                if let Some(period) = period_at(i)
                    && (i == 0 || period_at(i - 1) != Some(period))
                {
                    item = item.child(
                        crate::ember::section_label(period, cx)
                            .px(px(space::SM))
                            .when(i > 0, |label| label.pt(px(space::SM)))
                            .pb(px(space::HAIR)),
                    );
                }
                (view.chats.get(i), None)
            };
            let Some(chat) = chat else {
                return item.into_any_element();
            };
            let title = text(&chat["title"]);
            let display_title = if title.trim().is_empty() {
                "New conversation".into()
            } else {
                title.replace(['\n', '\r'], " ")
            };
            let id = text(&chat["id"]);
            let active = view
                .selected_search_chat
                .as_deref()
                .filter(|_| search_focused)
                .or(view.opening_chat.as_deref())
                .map_or(view.page == Page::Chat && view.chat == id, |pending| {
                    pending == id
                });
            let renaming = view.rename_chat_id.as_deref() == Some(id.as_str());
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
                            crate::ember::field(&view.rename_chat, cx)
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
                crate::ember::list_button_content(("chat", i), display_title.clone(), active, cx)
                    .when(!active, |b| {
                        let theme = cx.theme();
                        b.custom(
                            gpui_kit::component::button::ButtonCustomVariant::new(cx)
                                .color(theme.transparent)
                                .foreground(theme.foreground)
                                .hover(theme.transparent)
                                .active(theme.foreground.opacity(0.14)),
                        )
                    })
                    .when(allow_tooltips, |b| b.tooltip(display_title.clone()))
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
                            v.execute(&Entry::Chat(open_id.clone()), window, cx);
                            cx.notify()
                        }
                    }))
                    .into_any_element()
            };
            let mut main_col = column().flex_1().min_w_0().child(title_block);
            if !renaming && let Some(snippet) = snippet {
                let selected = id.clone();
                main_col = main_col.child(div().ml(px(10.)).mr(px(6.)).pb(px(3.)).child(
                    crate::observed(
                        highlighted_snippet(cx, ("chat-snippet", i), snippet, &query).on_click(
                            cx.listener(move |v, _, window, cx| {
                                v.delete_confirm.disarm();
                                v.rename_chat_id = None;
                                v.execute(&Entry::Chat(selected.clone()), window, cx);
                            }),
                        ),
                    ),
                ));
            }
            let mut row_item = row()
                .id(("chat-history-row", i))
                .group(format!("chat-history-hover-{i}"))
                .w_full()
                .min_w_0()
                .gap(px(2.))
                .rounded(px(radius::CONTROL))
                .when(!active, |r| {
                    let hover_bg = cx.theme().foreground.opacity(0.08);
                    r.hover(move |style| style.bg(hover_bg))
                })
                .child(main_col);
            let armed = view.delete_confirm.is_armed_for(&id);
            if armed && !view.busy {
                row_item = row_item
                    .child(
                        control(("chat-del-confirm", i), "Delete?", true, cx).on_click(
                            cx.listener(move |v, _, _, cx| {
                                if v.delete_confirm.take(&del_id) {
                                    v.start(Job::Work(Command::Remove(del_id.clone())));
                                }
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        control(("chat-del-cancel", i), "Cancel", false, cx)
                            .track_focus(&view.delete_confirm_focus)
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.delete_confirm.disarm();
                                cx.notify();
                            })),
                    );
            } else if !view.busy && !renaming {
                let actions = row()
                    .gap_0()
                    .child(
                        icon_button(("chat-rename", i), Glyph::Pencil, "Rename chat")
                            .custom(crate::ember::ghost_variant(false, cx))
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
                            .custom(crate::ember::ghost_variant(false, cx))
                            .size(px(ember::size::ICON_TARGET))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.delete_confirm.disarm();
                                v.export_chat(export_id.clone(), cx);
                            })),
                    )
                    .child(
                        icon_button(("chat-del", i), Glyph::Trash, "Delete chat")
                            .custom(crate::ember::ghost_variant(false, cx))
                            .size(px(ember::size::ICON_TARGET))
                            .text_color(cx.theme().muted_foreground)
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.arm_delete_confirm(del_id.clone(), window, cx);
                            })),
                    );
                // Overlay the hover actions so hidden buttons do not reserve
                // width and truncate every title early.
                let shade = crate::ember::sidebar_row_shade(active, cx);
                row_item = row_item.relative().child(
                    div()
                        .absolute()
                        .occlude()
                        .top_0()
                        .h(px(ember::size::ROW))
                        .right_0()
                        .flex()
                        .items_center()
                        .pl(px(18.))
                        .pr(px(2.))
                        .rounded_r(px(radius::CONTROL))
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(shade.opacity(0.), 0.),
                            linear_color_stop(shade, 0.28),
                        ))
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
                    move |_, window, cx| {
                        let open = open.clone();
                        let _ = weak.update(cx, |v, cx| {
                            v.delete_confirm.disarm();
                            v.execute(&Entry::Chat(open.clone()), window, cx);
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
            item.child(row_item).into_any_element()
        });
        let mut list = column()
            .id("history")
            .flex_1()
            .min_h_0()
            .px(px(6.))
            .when(count > 0, |d| {
                d.child(
                    gpui_kit::list(self.history_scroll.clone(), render_row)
                        .flex_1()
                        .min_h_0()
                        .w_full(),
                )
            });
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
        if search_focused && count > 0 && !searching {
            let hint = if self.selected_search_chat.is_some() {
                "↑ ↓ Select · Enter to open"
            } else {
                "↑ ↓ Select a conversation"
            };
            list = list.child(caption(hint, cx).px(px(space::SM)).py_1());
        }
        // Until the first load finishes, an empty list says nothing about the chats.
        if let Some(error) = &self.search_error
            && filtering
        {
            list = list.child(
                caption(error.clone(), cx)
                    .px(px(space::SM))
                    .text_color(cx.theme().danger),
            );
        } else if count == 0 && !searching && (self.models_loaded || filtering) {
            list = list.child(crate::observed(
                column()
                    .id("history-empty")
                    .child(crate::ember::sidebar_empty(
                        if !filtering { "No saved chats yet" } else { "No matches" },
                        if !filtering {
                            String::new()
                        } else {
                            format!("No conversations match \"{raw_query}\". Search checks titles and message text.")
                        },
                        cx,
                    )),
            ));
        }
        column()
            .flex_1()
            .min_h_0()
            .child(
                crate::ember::sidebar_head()
                    .child(
                        row()
                            .gap(px(space::HAIR))
                            .child(
                                crate::ember::sidebar_new("new", "New chat", cx)
                                    .accessibility_label(format!(
                                        "New chat ({})",
                                        ember::shortcut_label("n", false)
                                    ))
                                    .tooltip(format!(
                                        "New chat ({})",
                                        ember::shortcut_label("n", false)
                                    ))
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
                    .child(crate::ember::sidebar_search(
                        &self.search,
                        "Search conversations",
                        cx,
                    )),
            )
            .child(
                crate::ember::sidebar_label("Chats", cx).child(
                    icon_button("history-import", Glyph::Upload, "Import Chat")
                        .ghost()
                        .tooltip("Import chat JSON")
                        .size(px(ember::size::ICON_TARGET))
                        .text_color(cx.theme().muted_foreground)
                        .disabled(self.busy || self.options.private)
                        .on_click(cx.listener(|v, _, _, cx| v.pick_file(true, cx))),
                ),
            )
            .child(list)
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
            .px(px(space::SM))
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
            let label = manage_label(label, page);
            let label_for_menu = label.to_owned();
            let nav_button =
                list_button_content(("manage", index), label.to_string(), section == *page, cx)
                    .h(px(26.))
                    .text_size(px(type_scale::LABEL))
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

    pub fn sidebar(&self, window: &Window, cx: &Context<Self>) -> Div {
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
        // Shown in place of the status so a refresh never moves the list.
        let status =
            if status == "Connected" && self.loading_page.as_ref().is_some_and(instant_page) {
                "Refreshing…"
            } else {
                status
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
            Page::Chat | Page::Voice => self.history(window, cx).into_any_element(),
            Page::Agents | Page::Generate | Page::Computer | Page::Zots => {
                self.workspace_history(window, cx).into_any_element()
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
        history_period, palette_match_score,
    };

    #[test]
    fn snippet_highlights_keep_original_unicode_boundaries() {
        let line = "🌎 İSTANBUL — İstanbul";
        let hits = super::snippet_ranges(line, "i");
        assert_eq!(
            hits.iter().map(|r| &line[r.clone()]).collect::<Vec<_>>(),
            ["İ", "İ"]
        );
        assert_eq!(super::snippet_ranges("Café café", "café"), [0..5, 6..11]);
        assert!(super::snippet_ranges(line, "").is_empty());
    }

    #[test]
    fn conversations_group_by_the_local_day_they_changed() {
        use chrono::{Days, Local, NaiveDate, TimeZone as _, Utc};
        let today = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap();
        // Noon local time stays on its own day in every timezone.
        let stored = |days| {
            let noon = (today - Days::new(days)).and_hms_opt(12, 0, 0).unwrap();
            Local
                .from_local_datetime(&noon)
                .unwrap()
                .with_timezone(&Utc)
        };
        for (days, expected) in [
            (0, "Today"),
            (1, "Yesterday"),
            (2, "Previous 7 days"),
            (7, "Previous 7 days"),
            (8, "Previous 30 days"),
            (30, "Previous 30 days"),
            (31, "Older"),
        ] {
            let at = stored(days);
            let sqlite = at.format("%Y-%m-%d %H:%M:%S").to_string();
            assert_eq!(history_period(&sqlite, today), Some(expected));
            assert_eq!(history_period(&at.to_rfc3339(), today), Some(expected));
        }
        assert_eq!(history_period("", today), None);
        assert_eq!(history_period("yesterday", today), None);
    }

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
