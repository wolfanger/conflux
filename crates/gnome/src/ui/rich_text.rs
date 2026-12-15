//! The message box's formatted text. The box keeps GTK text tags; sending turns them into
//! teams-core's `Draft`, as Rusty Teams' composer does, and the draft's HTML is what Teams gets.
//!
//! Lists keep their marker ("• ", "1. ") in the text, as the draft model does. A quote is a tag
//! on the whole line. A mention is an "@Name" run under the mention tag; it is sent with the
//! person it names, and teams-core turns it into a Teams mention.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

use gtk::prelude::*;
use gtk::{gdk, pango};
use teams_core::{Draft, DraftLine, LineKind, Mark, MarkKind, MentionInput};

use crate::backend::Body;

pub const BULLET: &str = "• ";
pub const QUOTE: &str = "quote";
pub const MENTION: &str = "mention";
const LINK_PREFIX: &str = "link-";

/// The inline formats the box offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
}

impl Format {
    pub const ALL: [Format; 5] = [
        Format::Bold,
        Format::Italic,
        Format::Underline,
        Format::Strike,
        Format::Code,
    ];

    pub fn tag(self) -> &'static str {
        match self {
            Format::Bold => "bold",
            Format::Italic => "italic",
            Format::Underline => "underline",
            Format::Strike => "strike",
            Format::Code => "code",
        }
    }

    fn mark(self) -> MarkKind {
        match self {
            Format::Bold => MarkKind::Bold,
            Format::Italic => MarkKind::Italic,
            Format::Underline => MarkKind::Underline,
            Format::Strike => MarkKind::Strike,
            Format::Code => MarkKind::Code,
        }
    }

    fn of(kind: &MarkKind) -> Option<Format> {
        Format::ALL
            .into_iter()
            .find(|format| format.mark() == *kind)
    }
}

/// One character's formatting in the box.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Style {
    pub formats: Vec<Format>,
    pub link: Option<String>,
}

/// A list line's kind, number and marker length in characters, from its text.
fn line_kind(text: &str, quote: bool) -> (LineKind, Option<u32>, usize) {
    if text.starts_with(BULLET) {
        let kind = if quote {
            LineKind::QuotedList {
                ordered: false,
                depth: 0,
            }
        } else {
            LineKind::Bullet(0)
        };
        return (kind, None, BULLET.chars().count());
    }
    if let Some((number, marker)) = numbered_marker(text) {
        let kind = if quote {
            LineKind::QuotedList {
                ordered: true,
                depth: 0,
            }
        } else {
            LineKind::Numbered(0)
        };
        return (kind, Some(number), marker);
    }
    let kind = if quote {
        LineKind::Quote
    } else {
        LineKind::Text
    };
    (kind, None, 0)
}

/// "12. " at the start: the number and the marker's length.
pub fn numbered_marker(text: &str) -> Option<(u32, usize)> {
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 3 || !text[digits..].starts_with(". ") {
        return None;
    }
    Some((text[..digits].parse().ok()?, digits + 2))
}

/// The list marker at the start of a line, in characters (0 when none).
pub fn marker_len(text: &str) -> usize {
    line_kind(text, false).2
}

/// One line of the box as the draft model has it: the marker split off, marks in bytes of the
/// content.
pub fn draft_line(text: &str, styles: &[Style], quote: bool) -> DraftLine {
    let (kind, number, marker) = line_kind(text, quote);
    let content: String = text.chars().skip(marker).collect();
    let styles = styles.get(marker..).unwrap_or_default();
    let bytes: Vec<usize> = content
        .char_indices()
        .map(|(at, _)| at)
        .chain([content.len()])
        .collect();
    let mut marks = Vec::new();
    let mut add = |runs: &[Range<usize>], kind: MarkKind| {
        for run in runs {
            marks.push(Mark {
                range: bytes[run.start]..bytes[run.end.min(bytes.len() - 1)],
                kind: kind.clone(),
            });
        }
    };
    for format in Format::ALL {
        add(
            &runs(styles, |style| style.formats.contains(&format)),
            format.mark(),
        );
    }
    let mut at = 0;
    while at < styles.len() {
        let Some(url) = styles[at].link.clone() else {
            at += 1;
            continue;
        };
        let end = (at..styles.len())
            .find(|index| styles[*index].link.as_deref() != Some(url.as_str()))
            .unwrap_or(styles.len());
        let link = at..end;
        add(std::slice::from_ref(&link), MarkKind::Link(url));
        at = end;
    }
    DraftLine {
        kind,
        number,
        content,
        marks,
    }
}

fn runs(styles: &[Style], has: impl Fn(&Style) -> bool) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    for (index, style) in styles.iter().enumerate() {
        match (has(style), start) {
            (true, None) => start = Some(index),
            (false, Some(from)) => {
                runs.push(from..index);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        runs.push(from..styles.len());
    }
    runs
}

/// Teams HTML for the box's lines; empty when there is no text.
pub fn html_of(mut lines: Vec<DraftLine>) -> String {
    let blank = |line: &DraftLine| line.kind == LineKind::Text && line.content.trim().is_empty();
    while lines.last().is_some_and(blank) {
        lines.pop();
    }
    let leading = lines.iter().take_while(|line| blank(line)).count();
    lines.drain(..leading);
    if lines.is_empty() {
        return String::new();
    }
    Draft::from_lines(&lines).to_html()
}

/// The people the "@Name" runs name, in their order: Teams matches them in order. A run that
/// no longer spells someone (edited inside) is plain text.
pub fn mentions_of(runs: &[String], known: &[MentionInput]) -> Vec<MentionInput> {
    runs.iter()
        .filter_map(|run| {
            let name = run.strip_prefix('@')?;
            known.iter().find(|input| input.text == name).cloned()
        })
        .collect()
}

/// The lines the box shows for a body's HTML.
pub fn lines_of_html(html: &str) -> Vec<DraftLine> {
    if html.trim().is_empty() {
        return Vec::new();
    }
    // Not `from_pasted_html`: that gives nothing for text without formatting.
    Draft::from_spans(&teams_core::html_to_spans(html)).to_lines()
}

/// The box can show it all: no colors, sizes, headings, tables or nested lists, which an edit
/// here would lose.
pub fn supported(draft: &Draft) -> bool {
    let marks = draft
        .marks()
        .iter()
        .all(|mark| Format::of(&mark.kind).is_some() || matches!(mark.kind, MarkKind::Link(_)));
    let lines = draft.lines().iter().all(|kind| {
        matches!(
            kind,
            LineKind::Text
                | LineKind::Bullet(0)
                | LineKind::Numbered(0)
                | LineKind::Quote
                | LineKind::QuotedList { depth: 0, .. }
        )
    });
    marks && lines
}

/// One of your messages as the box edits it: its formatting, and its mentions as "@Name" with
/// the people they name. `None` when the box could not keep all of it.
pub fn body_of(record: &store::MessageRecord) -> Option<Body> {
    if record.deleted || !teams_core::quotes(record).is_empty() {
        return None;
    }
    let draft = Draft::from_spans(&teams_core::message_spans(record));
    if !supported(&draft) {
        return None;
    }
    let mentions = teams_core::mentions(record)
        .into_iter()
        .filter_map(|info| {
            let name = info.name.trim_start_matches('@');
            Some(MentionInput::user(info.user_id.as_deref()?, name))
        })
        .collect();
    Some(Body {
        html: draft.to_html(),
        mentions,
    })
}

/// The box's tags. Links get one tag each, made by [`link_tag`].
pub fn install_tags(buffer: &gtk::TextBuffer) {
    let table = buffer.tag_table();
    let accent = gdk::RGBA::new(0.21, 0.52, 0.89, 1.0);
    let bold = gtk::TextTag::new(Some(Format::Bold.tag()));
    bold.set_weight(700);
    let italic = gtk::TextTag::new(Some(Format::Italic.tag()));
    italic.set_style(pango::Style::Italic);
    let underline = gtk::TextTag::new(Some(Format::Underline.tag()));
    underline.set_underline(pango::Underline::Single);
    let strike = gtk::TextTag::new(Some(Format::Strike.tag()));
    strike.set_strikethrough(true);
    let code = gtk::TextTag::new(Some(Format::Code.tag()));
    code.set_family(Some("monospace"));
    code.set_background_rgba(Some(&gdk::RGBA::new(0.5, 0.5, 0.5, 0.18)));
    let mention = gtk::TextTag::new(Some(MENTION));
    mention.set_foreground_rgba(Some(&accent));
    mention.set_weight(600);
    let quote = gtk::TextTag::new(Some(QUOTE));
    quote.set_left_margin(28);
    quote.set_foreground_rgba(Some(&gdk::RGBA::new(0.5, 0.5, 0.5, 1.0)));
    for tag in [bold, italic, underline, strike, code, mention, quote] {
        table.add(&tag);
    }
}

/// A tag for one link, its address kept in `links` by the tag's name.
pub fn link_tag(
    buffer: &gtk::TextBuffer,
    links: &RefCell<HashMap<String, String>>,
    url: &str,
) -> gtk::TextTag {
    let name = format!("{LINK_PREFIX}{}", links.borrow().len());
    let tag = gtk::TextTag::new(Some(&name));
    tag.set_foreground_rgba(Some(&gdk::RGBA::new(0.21, 0.52, 0.89, 1.0)));
    tag.set_underline(pango::Underline::Single);
    buffer.tag_table().add(&tag);
    links.borrow_mut().insert(name, url.to_owned());
    tag
}

fn has(iter: &gtk::TextIter, name: &str) -> bool {
    iter.tags()
        .iter()
        .any(|tag| tag.name().as_deref() == Some(name))
}

/// The formats on the character at `iter`.
pub fn formats_at(iter: &gtk::TextIter) -> Vec<Format> {
    Format::ALL
        .into_iter()
        .filter(|format| has(iter, format.tag()))
        .collect()
}

pub fn is_quoted(iter: &gtk::TextIter) -> bool {
    has(iter, QUOTE)
}

pub fn is_mention(iter: &gtk::TextIter) -> bool {
    has(iter, MENTION)
}

/// What the box holds, as Teams HTML with its mentions.
pub fn read(
    buffer: &gtk::TextBuffer,
    links: &HashMap<String, String>,
    known: &[MentionInput],
) -> Body {
    let mut lines = Vec::new();
    let mut mention_runs = Vec::new();
    let mut run = String::new();
    for index in 0..buffer.line_count() {
        let Some(mut iter) = buffer.iter_at_line(index) else {
            continue;
        };
        let quote = is_quoted(&iter);
        let mut text = String::new();
        let mut styles = Vec::new();
        while !iter.ends_line() {
            let character = iter.char();
            let tags = iter.tags();
            let link = tags.iter().find_map(|tag| {
                tag.name()
                    .and_then(|name| links.get(name.as_str()).cloned())
            });
            if is_mention(&iter) {
                run.push(character);
            } else if !run.is_empty() {
                mention_runs.push(std::mem::take(&mut run));
            }
            text.push(character);
            styles.push(Style {
                formats: formats_at(&iter),
                link,
            });
            if !iter.forward_char() {
                break;
            }
        }
        if !run.is_empty() {
            mention_runs.push(std::mem::take(&mut run));
        }
        lines.push(draft_line(&text, &styles, quote));
    }
    Body {
        html: html_of(lines),
        mentions: mentions_of(&mention_runs, known),
    }
}

/// Puts a body in the box, with its formatting and mentions.
pub fn write(buffer: &gtk::TextBuffer, body: &Body, links: &RefCell<HashMap<String, String>>) {
    buffer.set_text("");
    let lines = lines_of_html(&body.html);
    let mut quoted = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            buffer.insert(&mut buffer.end_iter(), "\n");
        }
        let marker = match line.kind {
            LineKind::Bullet(_) | LineKind::QuotedList { ordered: false, .. } => BULLET.to_owned(),
            LineKind::Numbered(_) | LineKind::QuotedList { ordered: true, .. } => {
                format!("{}. ", line.number.unwrap_or(1))
            }
            _ => String::new(),
        };
        if line.kind.is_quoted() {
            quoted.push(index);
        }
        buffer.insert(&mut buffer.end_iter(), &marker);
        let start = buffer.end_iter().offset();
        buffer.insert(&mut buffer.end_iter(), &line.content);
        let offset = |byte: usize| start + line.content[..byte].chars().count() as i32;
        for mark in &line.marks {
            let tag = match &mark.kind {
                MarkKind::Link(url) => Some(link_tag(buffer, links, url)),
                kind => Format::of(kind).and_then(|format| buffer.tag_table().lookup(format.tag())),
            };
            if let Some(tag) = tag {
                let from = buffer.iter_at_offset(offset(mark.range.start));
                let to = buffer.iter_at_offset(offset(mark.range.end));
                buffer.apply_tag(&tag, &from, &to);
            }
        }
    }
    for index in quoted {
        tag_line(buffer, QUOTE, index as i32);
    }
    let mut from = buffer.start_iter();
    for input in &body.mentions {
        let spelled = format!("@{}", input.text);
        let Some((start, end)) =
            from.forward_search(&spelled, gtk::TextSearchFlags::TEXT_ONLY, None)
        else {
            continue;
        };
        buffer.apply_tag_by_name(MENTION, &start, &end);
        from = end;
    }
}

/// Puts a tag on a whole line, its line break included, so it holds for an empty line too.
pub fn tag_line(buffer: &gtk::TextBuffer, name: &str, index: i32) {
    let Some(start) = buffer.iter_at_line(index) else {
        return;
    };
    let mut end = start;
    end.forward_line();
    buffer.apply_tag_by_name(name, &start, &end);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(text: &str, bold: Range<usize>) -> (String, Vec<Style>) {
        let styles = text
            .chars()
            .enumerate()
            .map(|(index, _)| Style {
                formats: if bold.contains(&index) {
                    vec![Format::Bold]
                } else {
                    Vec::new()
                },
                link: None,
            })
            .collect();
        (text.to_owned(), styles)
    }

    #[test]
    fn a_bullet_line_loses_its_marker_and_keeps_its_marks_in_bytes() {
        let (text, styles) = styled("• Grüße an alle", 2..7);
        let line = draft_line(&text, &styles, false);
        assert_eq!(line.kind, LineKind::Bullet(0));
        assert_eq!(line.content, "Grüße an alle");
        assert_eq!(line.marks.len(), 1);
        assert_eq!(&line.content[line.marks[0].range.clone()], "Grüße");
    }

    #[test]
    fn numbered_and_quoted_lines_are_recognised() {
        let (text, styles) = styled("12. Rollback", 0..0);
        let line = draft_line(&text, &styles, false);
        assert_eq!((line.kind, line.number), (LineKind::Numbered(0), Some(12)));
        let quoted = draft_line("As agreed", &styled("As agreed", 0..0).1, true);
        assert_eq!(quoted.kind, LineKind::Quote);
        assert_eq!(numbered_marker("2024 was"), None);
    }

    #[test]
    fn formatted_lines_come_back_from_their_html() {
        let (first, first_styles) = styled("Ship it now", 0..4);
        let (second, second_styles) = styled("• Freeze schema", 0..0);
        let (third, third_styles) = styled("• Dry run", 0..0);
        let html = html_of(vec![
            draft_line(&first, &first_styles, false),
            draft_line(&second, &second_styles, false),
            draft_line(&third, &third_styles, false),
            draft_line("", &[], false),
        ]);
        let lines = lines_of_html(&html);
        let shown: Vec<(&LineKind, &str)> = lines
            .iter()
            .map(|line| (&line.kind, line.content.as_str()))
            .collect();
        assert_eq!(
            shown,
            vec![
                (&LineKind::Text, "Ship it now"),
                (&LineKind::Bullet(0), "Freeze schema"),
                (&LineKind::Bullet(0), "Dry run"),
            ]
        );
        assert_eq!(&lines[0].content[lines[0].marks[0].range.clone()], "Ship");
        assert_eq!(
            html_of(vec![draft_line(" ", &styled(" ", 0..0).1, false)]),
            ""
        );
    }

    #[test]
    fn mentions_follow_the_runs_that_still_spell_a_name() {
        let ana = MentionInput::user("demo-ana", "Ana Costa");
        let runs = vec!["@Ana Costa".to_owned(), "@Ana Cos".to_owned()];
        assert_eq!(mentions_of(&runs, std::slice::from_ref(&ana)), vec![ana]);
    }

    #[test]
    fn plain_text_is_a_message_and_comes_back_into_the_box() {
        let body = crate::backend::Body {
            html: html_of(vec![draft_line("plain hello", &[], false)]),
            mentions: Vec::new(),
        };
        assert!(!body.is_empty());
        assert_eq!(body.plain_text().trim(), "plain hello");
        let lines = lines_of_html(&body.html);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].content, "plain hello");
    }

    #[test]
    fn a_mention_reaches_the_sent_html_with_the_text_after_it() {
        let mei = MentionInput::user("demo-mei", "Mei Lin");
        let line = draft_line("@Mei Lin ramen at noon", &[], false);
        let body = crate::backend::Body {
            html: html_of(vec![line]),
            mentions: vec![mei],
        };
        let shown = body.shown_html();
        assert!(shown.contains("<at id=\"0\">Mei Lin</at>"), "{shown}");
        assert!(shown.contains("ramen at noon"), "{shown}");
    }
}
