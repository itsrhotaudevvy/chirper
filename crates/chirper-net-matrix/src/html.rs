//! Sanitising Matrix `formatted_body` HTML down to the subset Chirper renders: `b i u s code pre a
//! blockquote br`. Everything else keeps its text and loses its tags; `script`, `style` and reply
//! fallbacks (`mx-reply`) go with their content. Output is always balanced: an element that is
//! still open at the end is closed, and a closing tag with no opener is dropped.

/// Elements that survive, mapped to the name they are written with.
const KEEP: &[(&str, &str)] = &[
    ("b", "b"),
    ("strong", "b"),
    ("i", "i"),
    ("em", "i"),
    ("u", "u"),
    ("ins", "u"),
    ("s", "s"),
    ("del", "s"),
    ("strike", "s"),
    ("code", "code"),
    ("pre", "pre"),
    ("blockquote", "blockquote"),
    ("a", "a"),
];

/// Elements removed together with everything inside them.
const DROP_CONTENT: &[&str] = &[
    "script", "style", "mx-reply", "iframe", "object", "embed", "head", "title",
];

/// URL schemes a link may point to. `javascript:`, `data:` and anything else is dropped.
const LINK_SCHEMES: &[&str] = &["https://", "http://", "mailto:", "matrix:"];

enum Token {
    Text(String),
    Open {
        name: String,
        attrs: Vec<(String, String)>,
    },
    Close(String),
}

/// Sanitise a `formatted_body`. An empty result means nothing renderable was left.
pub fn sanitize(html: &str) -> String {
    let mut out = String::new();
    let mut open: Vec<&'static str> = Vec::new();
    // The name of a dropped element and how deep its same-named children go.
    let mut dropping: Option<(String, usize)> = None;
    for token in tokens(html) {
        if let Some((name, depth)) = dropping.as_mut() {
            let mut finished = false;
            match &token {
                Token::Open { name: seen, .. } if seen.as_str() == name.as_str() => *depth += 1,
                Token::Close(seen) if seen.as_str() == name.as_str() => {
                    *depth = depth.saturating_sub(1);
                    finished = *depth == 0;
                }
                _ => {}
            }
            if finished {
                dropping = None;
            }
            continue;
        }
        match token {
            Token::Text(text) => out.push_str(&text),
            Token::Open { name, attrs } => {
                if DROP_CONTENT.contains(&name.as_str()) {
                    dropping = Some((name, 1));
                } else if name == "br" {
                    out.push_str("<br>");
                } else if let Some(canon) = canonical(&name) {
                    if canon == "a" {
                        if let Some(href) = safe_href(&attrs) {
                            out.push_str(&format!("<a href=\"{href}\">"));
                            open.push("a");
                        }
                    } else {
                        out.push_str(&format!("<{canon}>"));
                        open.push(canon);
                    }
                }
            }
            Token::Close(name) => {
                if let Some(canon) = canonical(&name)
                    && let Some(position) = open.iter().rposition(|o| *o == canon)
                {
                    while open.len() > position {
                        if let Some(top) = open.pop() {
                            out.push_str(&format!("</{top}>"));
                        }
                    }
                }
            }
        }
    }
    while let Some(top) = open.pop() {
        out.push_str(&format!("</{top}>"));
    }
    out
}

/// The reply body of a plain `body` without its quoted fallback (`> <@a:b> quote` then a blank
/// line). A body without a fallback is returned as it is.
pub fn strip_reply_body(body: &str) -> &str {
    if !body.starts_with("> ") {
        return body;
    }
    match body.find("\n\n") {
        Some(index) => body.get(index + 2..).unwrap_or_default(),
        None => body,
    }
}

fn canonical(name: &str) -> Option<&'static str> {
    KEEP.iter()
        .find(|(from, _)| *from == name)
        .map(|(_, to)| *to)
}

/// The `href` of a link, when its scheme is one Chirper follows.
fn safe_href(attrs: &[(String, String)]) -> Option<String> {
    let (_, value) = attrs.iter().find(|(name, _)| name == "href")?;
    let value = value.trim();
    let lower = value.to_ascii_lowercase();
    let scheme_ok = LINK_SCHEMES.iter().any(|scheme| lower.starts_with(scheme));
    let clean = value
        .chars()
        .all(|c| !c.is_control() && !c.is_whitespace() && !matches!(c, '"' | '<' | '>'));
    (scheme_ok && clean).then(|| value.to_owned())
}

/// Split HTML into text and tags. A `<` that does not start a tag is text, escaped.
fn tokens(html: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        let Some(position) = rest.find('<') else {
            out.push(Token::Text(rest.to_owned()));
            break;
        };
        if position > 0 {
            out.push(Token::Text(rest[..position].to_owned()));
            rest = &rest[position..];
            continue;
        }
        if rest.starts_with("<!--") {
            match rest.find("-->") {
                Some(end) => rest = &rest[end + 3..],
                None => break,
            }
            continue;
        }
        let starts_tag = rest[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!');
        match rest.find('>') {
            Some(end) if starts_tag => {
                if let Some(token) = parse_tag(&rest[1..end]) {
                    out.push(token);
                }
                rest = &rest[end + 1..];
            }
            _ => {
                out.push(Token::Text("&lt;".to_owned()));
                rest = &rest[1..];
            }
        }
    }
    out
}

/// One tag's inside (between `<` and `>`). Declarations such as `<!DOCTYPE>` give nothing.
fn parse_tag(inner: &str) -> Option<Token> {
    if inner.starts_with('!') {
        return None;
    }
    if let Some(closing) = inner.strip_prefix('/') {
        let name = tag_name(closing);
        return (!name.is_empty()).then_some(Token::Close(name));
    }
    let name = tag_name(inner);
    if name.is_empty() {
        return None;
    }
    let rest = inner.get(name.len()..).unwrap_or_default();
    Some(Token::Open {
        attrs: parse_attrs(rest),
        name,
    })
}

fn tag_name(text: &str) -> String {
    let end = text
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(text.len());
    text[..end].to_ascii_lowercase()
}

/// The attributes of a tag: `name`, `name=value`, `name="value"` or `name='value'`.
fn parse_attrs(mut text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if text.is_empty() {
            break;
        }
        let name_end = text
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(text.len());
        let name = text[..name_end].to_ascii_lowercase();
        let after_name = text[name_end..].trim_start();
        let Some(after_eq) = after_name.strip_prefix('=') else {
            out.push((name, String::new()));
            text = after_name;
            continue;
        };
        let value_text = after_eq.trim_start();
        let (value, remainder) = match value_text.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                let body = &value_text[1..];
                match body.find(quote) {
                    Some(end) => (body[..end].to_owned(), &body[end + 1..]),
                    None => (body.to_owned(), ""),
                }
            }
            _ => {
                let end = value_text
                    .find(char::is_whitespace)
                    .unwrap_or(value_text.len());
                (value_text[..end].to_owned(), &value_text[end..])
            }
        };
        out.push((name, value));
        text = remainder;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_and_styles_go_with_their_content() {
        assert_eq!(sanitize("a<script>alert(1)</script>b"), "ab");
        assert_eq!(sanitize("<style>p{}</style>x"), "x");
    }

    #[test]
    fn only_safe_links_survive() {
        assert_eq!(sanitize(r#"<a href="javascript:alert(1)">x</a>"#), "x");
        assert_eq!(sanitize(r#"<a href="data:text/html,hi">x</a>"#), "x");
        assert_eq!(
            sanitize(r#"<a href="https://example.org/?a=1&amp;b=2" target="_blank">l</a>"#),
            r#"<a href="https://example.org/?a=1&amp;b=2">l</a>"#
        );
    }

    #[test]
    fn synonyms_map_onto_the_subset() {
        assert_eq!(sanitize("<strong>b</strong><em>i</em>"), "<b>b</b><i>i</i>");
        assert_eq!(sanitize("<del>gone</del>"), "<s>gone</s>");
    }

    #[test]
    fn unknown_elements_keep_their_text() {
        assert_eq!(
            sanitize(r##"<span data-mx-bg-color="#f00">t</span> <font color="red">u</font>"##),
            "t u"
        );
        assert_eq!(sanitize("<p>one</p><p>two</p>"), "onetwo");
    }

    #[test]
    fn reply_fallbacks_are_removed() {
        assert_eq!(
            sanitize("<mx-reply><blockquote>q</blockquote></mx-reply>reply"),
            "reply"
        );
        assert_eq!(
            strip_reply_body("> <@a:x> quoted\n> more\n\nthe reply"),
            "the reply"
        );
        assert_eq!(strip_reply_body("no fallback here"), "no fallback here");
    }

    #[test]
    fn output_is_balanced() {
        assert_eq!(sanitize("<b>x"), "<b>x</b>");
        assert_eq!(sanitize("<b><i>x</b>y</i>"), "<b><i>x</i></b>y");
        assert_eq!(sanitize("a<br/>b"), "a<br>b");
        assert_eq!(sanitize("<!-- hidden -->shown"), "shown");
    }

    #[test]
    fn a_bare_less_than_is_escaped() {
        assert_eq!(sanitize("a < b"), "a &lt; b");
        assert_eq!(sanitize("<b>x"), "<b>x</b>");
    }
}
