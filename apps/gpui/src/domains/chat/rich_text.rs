use crate::*;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::{
    MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView, TextViewStyle, markdown_ast::Node,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ratex_layout::{LayoutOptions, layout, to_display_list, validate_layout};
use ratex_parser::{ParseNode, parser::parse};
use ratex_render::{RenderOptions, render_to_png};
use ratex_types::{color::Color, math_style::MathStyle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Normalize LaTeX `\(...\)` and `\[...\]` math delimiters into `$...$` and
/// `$$...$$` outside fenced code blocks and inline code spans so models that
/// emit standard LaTeX delimiters render cleanly.
pub(crate) fn normalize_math_delimiters(input: &str) -> String {
    if !input.contains("\\(") && !input.contains("\\[") {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 16);
    let mut i = 0usize;
    let mut at_line_start = true;
    let mut fence: Option<(u8, usize)> = None;

    while i < len {
        if let Some((fence_char, fence_len)) = fence {
            if at_line_start {
                let mut j = i;
                while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                    j += 1;
                }
                let run_start = j;
                while j < len && bytes[j] == fence_char {
                    j += 1;
                }
                let run_len = j - run_start;
                if run_len >= fence_len {
                    let mut rest = j;
                    while rest < len && (bytes[rest] == b' ' || bytes[rest] == b'\t') {
                        rest += 1;
                    }
                    if rest == len || bytes[rest] == b'\n' || bytes[rest] == b'\r' {
                        fence = None;
                    }
                }
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            at_line_start = ch == '\n';
            i += ch.len_utf8();
            continue;
        }

        if at_line_start {
            let mut j = i;
            while j < len && bytes[j] == b' ' && j - i < 3 {
                j += 1;
            }
            if j < len && (bytes[j] == b'`' || bytes[j] == b'~') {
                let fc = bytes[j];
                let run_start = j;
                while j < len && bytes[j] == fc {
                    j += 1;
                }
                if j - run_start >= 3 {
                    fence = Some((fc, j - run_start));
                    out.push_str(&input[i..j]);
                    i = j;
                    at_line_start = false;
                    continue;
                }
            }
        }

        if bytes[i] == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let tick_len = i - start;
            out.push_str(&input[start..i]);
            at_line_start = false;
            while i < len {
                if bytes[i] == b'`' {
                    let close_start = i;
                    while i < len && bytes[i] == b'`' {
                        i += 1;
                    }
                    out.push_str(&input[close_start..i]);
                    if i - close_start == tick_len {
                        break;
                    }
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    out.push(ch);
                    at_line_start = ch == '\n';
                    i += ch.len_utf8();
                }
            }
            continue;
        }

        if i + 1 < len
            && bytes[i] == b'\\'
            && bytes[i + 1] == b'['
            && let Some(rel_end) = find_unescaped_close(&input[i + 2..], "\\]")
        {
            let inner = input[i + 2..i + 2 + rel_end].trim();
            if !inner.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("$$\n");
                out.push_str(inner);
                out.push_str("\n$$");
                i += 2 + rel_end + 2;
                if i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    out.push('\n');
                    at_line_start = true;
                } else {
                    at_line_start = false;
                }
                continue;
            }
        }

        if i + 1 < len
            && bytes[i] == b'\\'
            && bytes[i + 1] == b'('
            && let Some(rel_end) = find_unescaped_close(&input[i + 2..], "\\)")
        {
            let inner = input[i + 2..i + 2 + rel_end].trim();
            if !inner.is_empty() && !inner.contains('\n') {
                out.push('$');
                out.push_str(inner);
                out.push('$');
                i += 2 + rel_end + 2;
                at_line_start = false;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        at_line_start = ch == '\n';
        i += ch.len_utf8();
    }
    out
}

fn find_unescaped_close(haystack: &str, needle: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        let abs = offset + pos;
        let backslashes = haystack[..abs]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count();
        if backslashes % 2 == 0 {
            return Some(abs);
        }
        offset = abs + 1;
    }
    None
}

pub(crate) fn markdown(id: impl Into<ElementId>, body: &str) -> TextView {
    let id: ElementId = id.into();
    let id_key = id.to_string();
    let normalized = normalize_math_delimiters(body);
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);
    let style = TextViewStyle::default().table(table);
    TextView::markdown(id, normalized)
        .selectable(true)
        .style(style)
        .text_size(px(14.))
        .line_height(relative(1.6))
        .image_source(|_| ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
        .on_link_click(|link, _, _, cx| {
            if let Ok(url) = reqwest::Url::parse(link)
                && matches!(url.scheme(), "https" | "http" | "mailto")
            {
                cx.open_url(url.as_str())
            }
        })
        .code_block_actions(move |block, window, cx| {
            let code = block.code().to_string();
            let lang = block
                .lang()
                .map(|lang| lang.to_string())
                .unwrap_or_default();
            // Use the block's exact byte start offset so indented, quoted, or
            // nested fences never collide and existing copy buttons keep their
            // identity as streaming appends text below them.
            let block_index = block.span.map(|span| span.start).unwrap_or_default();
            let block_key = format!("copy-code-{id_key}-{block_index}");
            let control_id =
                ElementId::NamedInteger(format!("copy-code-{id_key}").into(), block_index as u64);
            let control = window.use_keyed_state(block_key, cx, |_, cx| {
                crate::ember::CopyControl::new(control_id, "Copy", code.clone(), cx)
            });
            control.update(cx, |control, _| control.update_value("Copy", code.clone()));
            let bar = div()
                .flex()
                .items_center()
                .gap_2()
                .when(!lang.is_empty(), |bar| {
                    bar.child(
                        div()
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .child(lang),
                    )
                });
            bar.child(control)
        })
        .plugin(Formula(false))
        .plugin(Formula(true))
        .plugin(SafeImages)
}

#[derive(Clone)]
struct MarkdownImage {
    url: String,
    alt: String,
}

struct SafeImages;

impl MarkdownPlugin for SafeImages {
    fn name(&self) -> &str {
        "safe-markdown-image"
    }

    fn parse(&self, node: &Node, _cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let Node::Image(raw) = node else {
            return None;
        };
        let alt = raw.alt.clone();
        let label = if alt.trim().is_empty() {
            "Image".to_owned()
        } else {
            format!("Image: {alt}")
        };
        Some(
            MarkdownNode::new(
                "safe-markdown-image",
                MarkdownImage {
                    url: raw.url.clone(),
                    alt: alt.clone(),
                },
            )
            .text(label.clone())
            .markdown(format!("![{alt}]({})", raw.url))
            .accessibility_label(label),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(image) = node.data::<MarkdownImage>() else {
            return div().child(node.as_text().to_owned()).into_any_element();
        };
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            image.url.hash(&mut hasher);
            image.alt.hash(&mut hasher);
            hasher.finish()
        };
        let control = window.use_keyed_state(
            format!("safe-image-{key}"),
            cx,
            |_, cx| SafeImageControl::new(key, image.url.clone(), image.alt.clone(), cx),
        );
        control.into_any_element()
    }
}

struct SafeImageControl {
    key: u64,
    url: String,
    alt: String,
    loaded: bool,
    decoded_data: Option<Arc<Image>>,
}

impl SafeImageControl {
    fn new(key: u64, url: String, alt: String, cx: &mut Context<Self>) -> Self {
        let _ = cx;
        let decoded_data = decode_data_image(&url);
        Self {
            key,
            url,
            alt,
            loaded: false,
            decoded_data,
        }
    }
}

fn decode_data_image(url: &str) -> Option<Arc<Image>> {
    let rest = url.strip_prefix("data:")?;
    let (meta, encoded) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::Webp,
        "image/gif" => ImageFormat::Gif,
        _ => return None,
    };
    if encoded.len() > session::MAX_ATTACHMENT_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    (bytes.len() <= session::MAX_ATTACHMENT_BYTES)
        .then(|| Arc::new(Image::from_bytes(format, bytes)))
}

fn remote_host(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    Some(
        parsed
            .host_str()
            .map(str::to_owned)
            .unwrap_or_else(|| "remote host".into()),
    )
}

impl Render for SafeImageControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = format!("safe-image-{}", self.key);
        if let Some(image) = &self.decoded_data {
            return div()
                .id(id)
                .w_full()
                .child(ember::image_preview(image.clone()))
                .into_any_element();
        }
        if let Some(host) = remote_host(&self.url) {
            if self.loaded {
                return div()
                    .id(id)
                    .w_full()
                    .child(ember::image_preview(self.url.clone()))
                    .into_any_element();
            }
            let alt = self.alt.trim();
            let label = if alt.is_empty() {
                format!("Load image from {host}")
            } else {
                format!("Load image: {alt}")
            };
            return column()
                .id(id)
                .gap(px(ember::space::XS))
                .child(
                    crate::ember::button(format!("load-image-{}", self.key))
                        .secondary()
                        .accessibility_label(label.clone())
                        .tooltip(format!("Remote image: {}", self.url))
                        .child(Icon::new(Glyph::Image).small())
                        .child(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.loaded = true;
                            cx.notify();
                        })),
                )
                .child(caption(
                    format!("Remote image from {host} · not loaded until you click."),
                    cx,
                ))
                .into_any_element();
        }
        div()
            .id(id)
            .child(caption(
                "Image blocked until its source is loaded explicitly.",
                cx,
            ))
            .into_any_element()
    }
}

struct Formula(bool);

type FormulaImage = (Arc<Image>, f32, f32);

type FormulaCacheKey = (String, bool, u32);
const FORMULA_CACHE_LIMIT: usize = 256;

fn formula_cache() -> &'static Mutex<HashMap<FormulaCacheKey, Option<FormulaImage>>> {
    static CACHE: OnceLock<Mutex<HashMap<FormulaCacheKey, Option<FormulaImage>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn color_key(color: Rgba) -> u32 {
    let pack = |c: f32| (c.clamp(0., 1.) * 255.).round() as u32;
    (pack(color.r) << 24) | (pack(color.g) << 16) | (pack(color.b) << 8) | pack(color.a)
}

struct ParsedFormula {
    source: String,
    ast: Vec<ParseNode>,
    image: Mutex<Option<(Rgba, Option<FormulaImage>)>>,
}

impl ParsedFormula {
    fn new(source: &str) -> Option<Self> {
        if source.len() > 8192 {
            return None;
        }
        Some(Self {
            source: source.to_owned(),
            ast: parse(source).ok()?,
            image: Mutex::default(),
        })
    }

    fn render(&self, display: bool, color: Rgba) -> Option<FormulaImage> {
        let mut cache = self.image.lock().ok()?;
        if let Some((previous, image)) = &*cache
            && *previous == color
        {
            return image.clone();
        }
        let global_key = (self.source.clone(), display, color_key(color));
        if let Ok(global) = formula_cache().lock()
            && let Some(cached) = global.get(&global_key)
        {
            *cache = Some((color, cached.clone()));
            return cached.clone();
        }
        let image = self.rasterize(display, color);
        if let Ok(mut global) = formula_cache().lock() {
            if global.len() >= FORMULA_CACHE_LIMIT {
                global.clear();
            }
            global.insert(global_key, image.clone());
        }
        *cache = Some((color, image.clone()));
        image
    }

    fn rasterize(&self, display: bool, color: Rgba) -> Option<FormulaImage> {
        let style = if display { MathStyle::Display } else { MathStyle::Text };
        let options = LayoutOptions::default()
            .with_style(style)
            .with_color(Color::new(color.r, color.g, color.b, color.a));
        let math = layout(&self.ast, &options);
        validate_layout(&math).ok()?;
        let display_list = to_display_list(&math);
        let font_size = ember::type_scale::MESSAGE;
        let width = display_list.width as f32 * font_size + 2.;
        let height = (display_list.height + display_list.depth) as f32 * font_size + 2.;
        if !(1.0..=4096.).contains(&width) || !(1.0..=1024.).contains(&height) {
            return None;
        }
        let png = render_to_png(&display_list, &RenderOptions {
            font_size,
            padding: 1.,
            background_color: Color::new(0., 0., 0., 0.),
            device_pixel_ratio: 2.,
            ..Default::default()
        }).ok()?;
        Some((Arc::new(Image::from_bytes(ImageFormat::Png, png)), width, height))
    }
}

impl MarkdownPlugin for Formula {
    fn name(&self) -> &str {
        if self.0 {
            "display-math"
        } else {
            "inline-math"
        }
    }

    fn is_block(&self) -> bool {
        self.0
    }

    fn parse(&self, node: &Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let (source, markdown) = match (self.0, node) {
            (true, Node::Math(math)) => (&math.value, format!("$$\n{}\n$$", math.value)),
            (false, Node::InlineMath(math)) => {
                let original = cx.node_source(node)?;
                let after = cx.source().get(node.position()?.end.offset..)?;
                if !valid_inline_delimiters(original, after) {
                    return None;
                }
                (&math.value, original.to_owned())
            }
            _ => return None,
        };
        if !self.0 && source.starts_with(|c: char| c.is_ascii_digit())
            && source.chars().any(|c| c.is_ascii_alphabetic())
            && !source.contains(['\\', '^', '_', '=', '+', '*', '/'])
        {
            return None;
        }
        Some(
            MarkdownNode::new(self.name(), ParsedFormula::new(source)?)
                .text(markdown.clone())
                .accessibility_label(source.to_owned())
                .markdown(markdown),
        )
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut formula = div();
        if let Some((image, width, height)) = node.data::<ParsedFormula>()
            .and_then(|parsed| parsed.render(self.0, cx.theme().foreground.into()))
        {
            let image = img(image).w(px(width)).h(px(height));
            if self.0 {
                formula = formula.child(
                    div()
                        .w_full()
                        .overflow_x_scrollbar()
                        .child(image),
                );
            } else {
                formula = formula.child(image.max_w_full().object_fit(ObjectFit::Contain));
            }
        } else {
            formula = formula.child(node.as_text().to_owned());
        }
        if self.0 {
            formula
                .w_full()
                .px(px(ember::space::MD))
                .py(px(ember::space::SM))
                .rounded(px(ember::radius::GROUP))
                .bg(cx.theme().group_box)
        } else {
            formula
        }
    }
}

fn valid_inline_delimiters(original: &str, after: &str) -> bool {
    let inner = original.trim_matches('$');
    !inner.starts_with(char::is_whitespace)
        && !inner.ends_with(char::is_whitespace)
        && !after.starts_with(|ch: char| ch.is_ascii_digit())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn inline_math_delimiters_leave_currency_and_padded_prose_literal() {
        assert!(!valid_inline_delimiters("$10–$", "20"));
        assert!(!valid_inline_delimiters("$ x$", ""));
        assert!(!valid_inline_delimiters("$x $", ""));
        assert!(valid_inline_delimiters("$x^2$", "."));
    }

    #[::core::prelude::v1::test]
    fn normalizes_latex_delimiters_outside_code_only() {
        assert_eq!(
            normalize_math_delimiters(r"Area is \( \pi r^2 \) and \[a^2 + b^2 = c^2\]"),
            "Area is $\\pi r^2$ and \n$$\na^2 + b^2 = c^2\n$$"
        );
        assert_eq!(
            normalize_math_delimiters("Keep `\\(code\\)` and\n```\n\\[block\\]\n```"),
            "Keep `\\(code\\)` and\n```\n\\[block\\]\n```"
        );
    }

    #[::core::prelude::v1::test]
    fn formulas_render_commands_and_scripts_and_preserve_unsupported_input() {
        let black = Rgba { r: 0., g: 0., b: 0., a: 1. };
        for (formula, display) in [
            (r"x_{12}^2 = \cos(\theta)", false),
            (r"\frac{1}{\sqrt{2}}+\begin{pmatrix}a&b\\c&d\end{pmatrix}", true),
            (r"\begin{aligned} f(x)&=x^2\\ f'(x)&=2x\end{aligned}", true),
        ] {
            let (_, width, height) = ParsedFormula::new(formula)
                .and_then(|f| f.render(display, black))
                .expect("valid formula rasterizes");
            assert!(width > ember::type_scale::BODY && height > 1.);
        }
        assert!(ParsedFormula::new(r"\unknown{x}").is_none());
        assert!(ParsedFormula::new("x^{12").is_none());
        assert!(ParsedFormula::new("5 and $10").is_none());
    }
}
