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
use std::sync::{Arc, Mutex};

pub(crate) fn markdown(id: impl Into<ElementId>, body: &str) -> TextView {
    markdown_view(id, body, None)
}

pub(crate) fn markdown_limited(id: impl Into<ElementId>, body: &str, lines: usize) -> TextView {
    markdown_view(id, body, Some(lines.max(1)))
}

fn markdown_view(id: impl Into<ElementId>, body: &str, max_lines: Option<usize>) -> TextView {
    let id: ElementId = id.into();
    let id_key = id.to_string();
    let body_key = body.to_owned();
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);
    let style = TextViewStyle::default().table(table);
    let mut view = TextView::markdown(id, body.to_owned())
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
            let block_index = block
                .span
                .map(|span| {
                    let prefix = body_key
                        .get(..span.start.min(body_key.len()))
                        .unwrap_or_default();
                    let fences = prefix
                        .lines()
                        .filter(|line| {
                            let trimmed = line.trim_start();
                            let mut chars = trimmed.chars();
                            matches!(chars.next(), Some('`' | '~'))
                                && trimmed
                                    .chars()
                                    .take_while(|c| matches!(c, '`' | '~'))
                                    .count()
                                    >= 3
                        })
                        .count();
                    fences / 2
                })
                .unwrap_or_default();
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
        .plugin(SafeImages);
    if let Some(lines) = max_lines {
        view = view.max_lines(lines);
    }
    view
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
}

impl SafeImageControl {
    fn new(key: u64, url: String, alt: String, cx: &mut Context<Self>) -> Self {
        let _ = cx;
        Self {
            key,
            url,
            alt,
            loaded: false,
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
        if let Some(image) = decode_data_image(&self.url) {
            return div()
                .id(id)
                .child(
                    img(image)
                        .max_w_full()
                        .max_h(px(ember::space::LG * 14.))
                        .rounded(px(ember::radius::GROUP))
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element();
        }
        if let Some(host) = remote_host(&self.url) {
            if self.loaded {
                return div()
                    .id(id)
                    .child(
                        img(self.url.clone())
                            .max_w_full()
                            .max_h(px(ember::space::LG * 14.))
                            .rounded(px(ember::radius::GROUP))
                            .object_fit(ObjectFit::Contain),
                    )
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

struct ParsedFormula {
    ast: Vec<ParseNode>,
    image: Mutex<Option<(Rgba, Option<FormulaImage>)>>,
}

impl ParsedFormula {
    fn new(source: &str) -> Option<Self> {
        if source.len() > 8192 {
            return None;
        }
        Some(Self {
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
        let image = self.rasterize(display, color);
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
