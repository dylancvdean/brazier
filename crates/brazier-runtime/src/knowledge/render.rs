//! HTML to plain text that keeps hyperlinks.
//!
//! The model reads `[label](target)`. A target without a scheme is another
//! document in the same archive, so the model can follow it with
//! `knowledge_read`. Absolute URLs are kept for citation only.

use brazier_knowledge::Link;

use crate::zim::{
    Tag, class_is_chrome, decode_entity, element_inner_at_marker, is_block, matching_close,
    push_break, read_tag, tidy_plain,
};

const MAX_LINKS: usize = 400;

pub struct Rendered {
    pub text: String,
    pub links: Vec<Link>,
}

/// Render one stored page. `document` is the page's own path, used to resolve
/// relative links.
pub fn render(bytes: &[u8], mime: &str, document: &str) -> Rendered {
    let raw = String::from_utf8_lossy(bytes);
    let looks_html =
        mime.to_ascii_lowercase().contains("html") || raw.trim_start().starts_with('<');
    if !looks_html {
        return Rendered {
            text: tidy_plain(&raw),
            links: Vec::new(),
        };
    }
    let focused = focus(&raw);
    html_to_text(focused.as_deref().unwrap_or(&raw), document)
}

/// The part of the page that is the document, without site navigation.
/// MediaWiki dumps mark it `mw-parser-output`; Stack Exchange dumps use
/// `id="content"`.
fn focus(html: &str) -> Option<String> {
    for marker in [
        "mw-parser-output",
        "mw-content-text",
        "id=\"content\"",
        "<main",
        "<body",
    ] {
        let inner = if marker.starts_with('<') {
            element_inner_at_tag(html, marker)
        } else {
            element_inner_at_marker(html, marker)
        };
        if inner.is_some() {
            return inner;
        }
    }
    None
}

fn element_inner_at_tag(html: &str, open: &str) -> Option<String> {
    let start = html.find(open)?;
    let tag = read_tag(&html[start..])?;
    let inner_start = start + tag.consumed;
    let inner_end = matching_close(html, inner_start, &tag.name)?;
    Some(html[inner_start..inner_end].to_owned())
}

fn html_to_text(html: &str, document: &str) -> Rendered {
    let mut out = String::new();
    let mut links: Vec<Link> = Vec::new();
    // Open `<a>` elements: where their label starts in `out`, and the target.
    let mut anchors: Vec<(usize, Option<(String, bool)>)> = Vec::new();
    let mut cursor = 0;
    while cursor < html.len() {
        let Some(rel) = html[cursor..].find(['<', '&']) else {
            out.push_str(&html[cursor..]);
            break;
        };
        let at = cursor + rel;
        out.push_str(&html[cursor..at]);
        if html[at..].starts_with('&') {
            let (ch, next) = decode_entity(&html[at..]);
            out.push(ch);
            cursor = at + next;
            continue;
        }
        let Some(tag) = read_tag(&html[at..]) else {
            out.push('<');
            cursor = at + 1;
            continue;
        };
        if !tag.closing
            && !tag.self_closing
            && is_skipped(&tag)
            && let Some(end) = matching_close(html, at + tag.consumed, &tag.name)
            && let Some(close) = read_tag(&html[end..])
        {
            cursor = end + close.consumed;
            if is_block(&tag.name) {
                push_break(&mut out);
            }
            continue;
        }
        cursor = at + tag.consumed;
        if tag.name == "a" {
            if tag.closing {
                if let Some((start, target)) = anchors.pop() {
                    close_anchor(&mut out, start, target, &mut links);
                }
            } else if !tag.self_closing {
                let target = attribute(&tag.raw, "href").and_then(|href| resolve(document, &href));
                anchors.push((out.len(), target));
            }
            continue;
        }
        if tag.closing {
            continue;
        }
        if is_block(&tag.name) {
            push_break(&mut out);
            match tag.name.as_str() {
                "h1" => out.push_str("# "),
                "h2" => out.push_str("## "),
                "h3" => out.push_str("### "),
                "h4" | "h5" | "h6" => out.push_str("#### "),
                "li" => out.push_str("- "),
                _ => {}
            }
        } else if tag.name == "td" || tag.name == "th" {
            if !out.ends_with('\n') && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push_str("| ");
        }
    }
    Rendered {
        text: tidy_plain(&out),
        links,
    }
}

fn close_anchor(
    out: &mut String,
    start: usize,
    target: Option<(String, bool)>,
    links: &mut Vec<Link>,
) {
    let Some((target, external)) = target else {
        return;
    };
    if start > out.len() || !out.is_char_boundary(start) {
        return;
    }
    let label = out[start..]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['[', ']'], "");
    if label.is_empty() {
        return;
    }
    out.truncate(start);
    let needs_brackets = target.contains([' ', '(', ')']);
    if needs_brackets {
        out.push_str(&format!("[{label}](<{target}>)"));
    } else {
        out.push_str(&format!("[{label}]({target})"));
    }
    if links.len() < MAX_LINKS && !links.iter().any(|link| link.target == target) {
        links.push(Link {
            label,
            target,
            external,
        });
    }
}

fn is_skipped(tag: &Tag) -> bool {
    matches!(
        tag.name.as_str(),
        "script" | "style" | "noscript" | "sup" | "nav" | "header" | "footer" | "form" | "svg"
    ) || class_is_chrome(&tag.raw)
        || class_has(&tag.raw, &["left-sidebar", "s-topbar", "site-header"])
}

fn class_has(raw: &str, wanted: &[&str]) -> bool {
    attribute(raw, "class").is_some_and(|class| {
        class
            .split_whitespace()
            .any(|token| wanted.contains(&token))
    })
}

fn attribute(raw: &str, name: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(name) {
        let at = from + rel;
        from = at + name.len();
        let before = lower[..at].chars().next_back();
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = raw[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next()? {
            quote @ ('"' | '\'') => {
                let body = &rest[1..];
                &body[..body.find(quote)?]
            }
            _ => rest
                .split(|ch: char| ch.is_whitespace() || ch == '>')
                .next()
                .unwrap_or(""),
        };
        return Some(decode_entities(value));
    }
    None
}

fn decode_entities(text: &str) -> String {
    let mut out = String::new();
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find('&') {
        let at = cursor + rel;
        out.push_str(&text[cursor..at]);
        let (ch, next) = decode_entity(&text[at..]);
        out.push(ch);
        cursor = at + next;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Turn an `href` into a link target: `(target, external)`. In-page anchors and
/// script links are not links a reader can follow.
pub fn resolve(document: &str, href: &str) -> Option<(String, bool)> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some((href.to_owned(), true));
    }
    if let Some(rest) = href.strip_prefix("//") {
        return Some((format!("https://{rest}"), true));
    }
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
    {
        return None;
    }
    let path = href.split('#').next().unwrap_or("");
    let decoded = percent_decode(path);
    let mut parts: Vec<&str> = if decoded.starts_with('/') {
        Vec::new()
    } else {
        let mut base: Vec<&str> = document.split('/').collect();
        base.pop();
        base
    };
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let target = parts.join("/");
    (!target.is_empty() && target != document).then_some((target, false))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Some(value) = text
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_internal_and_external_links_and_drops_navigation() {
        let html = r##"<html><body><nav><a href="Main_page">Home</a></nav>
            <div class="mw-parser-output"><h2>Usage</h2>
            <p>See <a href="./Arch_User_Repository" title="AUR">the AUR</a>,
            <a href="Pacman/Tips_and_tricks#Cache">tips</a>,
            <a href="Category:About_Arch_(Rom%C3%A2n%C4%83)">about</a> and
            <a href="https://example.org/a?b=1&amp;c=2">upstream</a>.
            <a href="#top">top</a> <a href="Empty"><img src="x.png"></a></p>
            <ul><li>one</li></ul></div></body></html>"##;
        let rendered = render(html.as_bytes(), "text/html", "Pacman");
        assert_eq!(
            rendered.text,
            "## Usage\n\nSee [the AUR](Arch_User_Repository),\n[tips](Pacman/Tips_and_tricks),\n\
             [about](<Category:About_Arch_(Română)>) and\n\
             [upstream](https://example.org/a?b=1&c=2).\ntop\n\n- one"
        );
        assert_eq!(rendered.links.len(), 4);
        assert!(!rendered.links[0].external);
        assert!(rendered.links[3].external);
        assert!(!rendered.text.contains("Home"));
    }

    #[test]
    fn resolves_links_relative_to_the_document() {
        assert_eq!(
            resolve("questions/30579/slug", "../../questions/tagged/business"),
            Some(("questions/tagged/business".to_owned(), false))
        );
        assert_eq!(resolve("A/B", "../C"), Some(("C".to_owned(), false)));
        assert_eq!(resolve("A", "A#section"), None);
        assert_eq!(resolve("A", "javascript:void(0)"), None);
        assert_eq!(
            resolve("A", "//example.org/x"),
            Some(("https://example.org/x".to_owned(), true))
        );
    }

    #[test]
    fn stack_exchange_pages_lose_their_sidebar() {
        let html = r##"<body><header class="s-topbar"><a href="../../tags">Tags</a></header>
            <div id="left-sidebar" class="left-sidebar"><a href="../../users">Users</a></div>
            <div id="content"><h1><a href="../../questions/1/q">Is it legal?</a></h1>
            <div class="s-prose"><p>Body text.</p></div></div></body>"##;
        let rendered = render(html.as_bytes(), "text/html", "questions/1/q");
        assert_eq!(rendered.text, "# Is it legal?\n\nBody text.");
    }
}
