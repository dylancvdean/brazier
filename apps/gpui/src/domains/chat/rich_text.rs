use crate::*;
use gpui_kit::component::text::{
    MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView, markdown_ast::Node,
};

pub(crate) fn markdown(id: impl Into<ElementId>, body: &str) -> TextView {
    TextView::markdown(id, body.to_owned())
        .selectable(true)
        .image_source(|_| ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
        .on_link_click(|link, _, _, cx| {
            if let Ok(url) = reqwest::Url::parse(link)
                && matches!(url.scheme(), "https" | "http")
            {
                cx.open_url(url.as_str())
            }
        })
        .code_block_actions(|block, _, _| {
            let code = block.code().to_string();
            icon_button("copy-code", Glyph::Copy, "Copy code")
                .ghost()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(code.clone()))
                })
        })
        .plugin(Formula(false))
        .plugin(Formula(true))
}

struct Formula(bool);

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
        let rendered = format_formula(source)?;
        Some(
            MarkdownNode::new(self.name(), ())
                .text(rendered)
                .markdown(markdown),
        )
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let formula = div().italic().child(node.as_text().to_owned());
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

fn format_formula(source: &str) -> Option<String> {
    if source.starts_with(|c: char| c.is_ascii_digit())
        && source.chars().any(|c| c.is_ascii_alphabetic())
        && !source.contains(['\\', '^', '_', '=', '+', '*', '/'])
    {
        return None;
    }
    let mut chars = source.chars().peekable();
    let mut result = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut command = String::new();
                while chars.peek().is_some_and(char::is_ascii_alphabetic) {
                    command.push(chars.next()?);
                }
                result.push_str(match command.as_str() {
                    "alpha" => "α",
                    "beta" => "β",
                    "gamma" => "γ",
                    "delta" => "δ",
                    "epsilon" => "ε",
                    "theta" => "θ",
                    "lambda" => "λ",
                    "mu" => "μ",
                    "pi" => "π",
                    "rho" => "ρ",
                    "sigma" => "σ",
                    "phi" => "φ",
                    "omega" => "ω",
                    "Delta" => "Δ",
                    "Sigma" => "Σ",
                    "Omega" => "Ω",
                    "cos" => "cos",
                    "sin" => "sin",
                    "tan" => "tan",
                    "log" => "log",
                    "ln" => "ln",
                    "exp" => "exp",
                    "pm" => "±",
                    "times" => "×",
                    "div" => "÷",
                    "cdot" => "·",
                    "le" | "leq" => "≤",
                    "ge" | "geq" => "≥",
                    "neq" => "≠",
                    "approx" => "≈",
                    "infty" => "∞",
                    "to" => "→",
                    "sum" => "∑",
                    "prod" => "∏",
                    "int" => "∫",
                    "partial" => "∂",
                    "nabla" => "∇",
                    "quad" => "　",
                    "qquad" => "　　",
                    _ => return None,
                });
            }
            '^' | '_' => {
                let first = chars.next()?;
                let grouped = first == '{';
                let mut script = if grouped { chars.next()? } else { first };
                let glyphs = if c == '^' {
                    "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ⁿ"
                } else {
                    "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₙ"
                };
                loop {
                    let index = "0123456789+-=()n".find(script)?;
                    result.push(glyphs.chars().nth(index)?);
                    if !grouped {
                        break;
                    }
                    script = chars.next()?;
                    if script == '}' {
                        break;
                    }
                }
            }
            '{' | '}' | '$' => return None,
            c => result.push(c),
        }
    }
    Some(result)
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
        assert_eq!(
            format_formula(r"x_{12}^2 = \cos(\theta)").as_deref(),
            Some("x₁₂² = cos(θ)")
        );
        assert_eq!(format_formula(r"\unknown{x}"), None);
        assert_eq!(format_formula("x^{12"), None);
        assert_eq!(format_formula("5 and $10"), None);
    }
}
