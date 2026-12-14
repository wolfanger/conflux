//! Turns a message body (`teams_core::Span` tree) into Pango markup for a `GtkLabel`.
//! Colors from the message are dropped on purpose so text stays readable in light and dark style.

use teams_core::{FontSize, Span};

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Only links a browser can open safely become clickable.
fn linkable(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

/// Whether a `GtkLabel` accepts `markup`. Pango does not know `<a href>` (a GtkLabel extension),
/// so link tags are taken out before Pango checks the rest.
pub fn is_valid(markup: &str) -> bool {
    let mut stripped = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some(start) = [rest.find("<a "), rest.find("</a>")]
        .into_iter()
        .flatten()
        .min()
    {
        stripped.push_str(&rest[..start]);
        match rest[start..].find('>') {
            Some(end) => rest = &rest[start + end + 1..],
            None => return false,
        }
    }
    stripped.push_str(rest);
    gtk::pango::parse_markup(&stripped, '\0').is_ok()
}

pub fn spans_to_markup(spans: &[Span]) -> String {
    let mut out = String::new();
    push_spans(&mut out, spans);
    tidy(&out)
}

fn push_spans(out: &mut String, spans: &[Span]) {
    for span in spans {
        push_span(out, span);
    }
}

fn wrap(out: &mut String, open: &str, close: &str, children: &[Span]) {
    out.push_str(open);
    push_spans(out, children);
    out.push_str(close);
}

fn ensure_line_start(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push_span(out: &mut String, span: &Span) {
    match span {
        Span::Text(text) => out.push_str(&escape(text)),
        Span::Bold(children) => wrap(out, "<b>", "</b>", children),
        Span::Italic(children) => wrap(out, "<i>", "</i>", children),
        Span::Underline(children) => wrap(out, "<u>", "</u>", children),
        Span::Strike(children) => wrap(out, "<s>", "</s>", children),
        Span::Superscript(children) => wrap(out, "<sup>", "</sup>", children),
        Span::Subscript(children) => wrap(out, "<sub>", "</sub>", children),
        Span::Code(code) => {
            out.push_str("<tt>");
            out.push_str(&escape(code));
            out.push_str("</tt>");
        }
        Span::CodeBlock { code, .. } => {
            ensure_line_start(out);
            out.push_str("<tt>");
            out.push_str(&escape(code.trim_end_matches('\n')));
            out.push_str("</tt>\n");
        }
        Span::Link { url, children } => {
            if linkable(url) {
                out.push_str("<a href=\"");
                out.push_str(&escape(url.trim()));
                out.push_str("\">");
                if children.is_empty() {
                    out.push_str(&escape(url));
                } else {
                    push_spans(out, children);
                }
                out.push_str("</a>");
            } else {
                push_spans(out, children);
            }
        }
        Span::Mention { name, .. } => {
            out.push_str("<b>");
            out.push_str(&escape(name));
            out.push_str("</b>");
        }
        Span::Sized(size, children) => match size {
            FontSize::Hidden => {}
            FontSize::Small => wrap(out, "<small>", "</small>", children),
            FontSize::Large => wrap(out, "<big>", "</big>", children),
            FontSize::Pixels(pixels) if *pixels >= 20 => wrap(out, "<big>", "</big>", children),
            FontSize::Pixels(pixels) if *pixels <= 11 => wrap(out, "<small>", "</small>", children),
            FontSize::Pixels(_) => push_spans(out, children),
        },
        Span::Colored { children, .. } => push_spans(out, children),
        Span::Heading { level, children } => {
            ensure_line_start(out);
            let size = if *level <= 2 { "large" } else { "medium" };
            out.push_str(&format!("<span size=\"{size}\" weight=\"bold\">"));
            push_spans(out, children);
            out.push_str("</span>\n");
        }
        Span::LineBreak => out.push('\n'),
        Span::Rule => {
            ensure_line_start(out);
            out.push_str("<span alpha=\"50%\">────────</span>\n");
        }
        Span::List {
            ordered,
            start,
            items,
        } => {
            ensure_line_start(out);
            for (index, item) in items.iter().enumerate() {
                if *ordered {
                    out.push_str(&format!("{}. ", *start as usize + index));
                } else {
                    out.push_str("• ");
                }
                push_spans(out, item);
                ensure_line_start(out);
            }
        }
        Span::Table { rows, .. } => {
            ensure_line_start(out);
            for row in rows {
                for (index, cell) in row.iter().enumerate() {
                    if index > 0 {
                        out.push_str(" <span alpha=\"50%\">│</span> ");
                    }
                    push_spans(out, cell);
                }
                out.push('\n');
            }
        }
        // Pictures show below the text (ui/files.rs).
        Span::Image { .. } => {}
        Span::CustomEmoji { name, .. } => {
            out.push('(');
            out.push_str(&escape(name));
            out.push(')');
        }
        Span::Quote { children, .. } | Span::BlockQuote(children) => {
            ensure_line_start(out);
            let mut inner = String::new();
            push_spans(&mut inner, children);
            for line in tidy(&inner).lines() {
                out.push_str("<span alpha=\"70%\">▎ ");
                out.push_str(line);
                out.push_str("</span>\n");
            }
        }
        Span::Indent { children, .. } => {
            ensure_line_start(out);
            out.push_str("    ");
            push_spans(out, children);
        }
    }
}

/// Trims surrounding blank lines and collapses runs of more than one empty line.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0;
    for line in text.trim_matches('\n').split('\n') {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_escaped() {
        let spans = vec![Span::Text("a < b & c".into())];
        assert_eq!(spans_to_markup(&spans), "a &lt; b &amp; c");
    }

    #[test]
    fn unsafe_links_stay_text() {
        let spans = vec![Span::Link {
            url: "javascript:alert(1)".into(),
            children: vec![Span::Text("click".into())],
        }];
        assert_eq!(spans_to_markup(&spans), "click");
    }

    #[test]
    fn links_escape_their_url() {
        let spans = vec![Span::Link {
            url: "https://example.com/?a=1&b=\"2\"".into(),
            children: vec![],
        }];
        assert_eq!(
            spans_to_markup(&spans),
            "<a href=\"https://example.com/?a=1&amp;b=&quot;2&quot;\">https://example.com/?a=1&amp;b=&quot;2&quot;</a>"
        );
    }

    #[test]
    fn lists_put_each_item_on_its_own_line() {
        let spans = vec![
            Span::Text("Agenda".into()),
            Span::List {
                ordered: true,
                start: 1,
                items: vec![
                    vec![Span::Text("one".into())],
                    vec![Span::Text("two".into())],
                ],
            },
        ];
        assert_eq!(spans_to_markup(&spans), "Agenda\n1. one\n2. two");
    }

    #[test]
    fn markup_from_real_html_parses_in_pango() {
        let html = "<p>Hi <b>there</b> &amp; <a href=\"https://example.com\">link</a></p><ul><li>x</li></ul><blockquote>quoted</blockquote>";
        let markup = spans_to_markup(&teams_core::html_to_spans(html));
        assert!(markup.contains("<a href="), "{markup}");
        assert!(is_valid(&markup), "{markup}");
    }

    #[test]
    fn broken_markup_is_refused() {
        assert!(!is_valid("<b>open"));
        assert!(!is_valid("<a href=\"x\""));
        assert!(is_valid("<a href=\"https://a\">x</a> and <b>y</b>"));
    }

    #[test]
    fn blank_runs_collapse() {
        assert_eq!(tidy("\n\na\n\n\n\nb\n"), "a\n\nb");
    }
}
