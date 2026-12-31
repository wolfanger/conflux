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
use teams_core::{Draft, DraftLine, LineKind, Mark, MarkKind, MentionInput, Span};

use crate::backend::Body;

pub const BULLET: &str = "• ";
pub const QUOTE: &str = "quote";
pub const MENTION_PREFIX: &str = "mention-";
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
    // An empty list item is a marker left behind, not something to send.
    lines.retain(|line| {
        !(matches!(line.kind, LineKind::Bullet(_) | LineKind::Numbered(_))
            && line.content.trim().is_empty())
    });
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

/// A mention as the box holds it: its text, its person, its line and the character of that
/// line's content its "@" is.
pub struct MentionRun {
    pub text: String,
    pub input: MentionInput,
    pub line: usize,
    pub column: usize,
}

/// The people the mention runs name, in their order: Teams matches them in order. A run that
/// no longer spells its person's "@Name" (edited inside) is plain text.
///
/// While editing (`edited` holds the box's lines), each mention is tied to its own "@Name", so a
/// name also written as plain text cannot take its place, as Rusty Teams' composer does
/// (`MentionInput::at_offset`, #754).
pub fn mentions_of(runs: &[MentionRun], edited: Option<&[DraftLine]>) -> Vec<MentionInput> {
    let draft = edited.map(Draft::from_lines);
    runs.iter()
        .filter(|run| run.text.strip_prefix('@') == Some(run.input.text.as_str()))
        .filter_map(|run| {
            let Some(draft) = &draft else {
                return Some(run.input.clone());
            };
            let content = draft.content_range(run.line);
            let at = draft.text()[content.clone()]
                .char_indices()
                .nth(run.column)
                .map_or(content.end, |(at, _)| content.start + at);
            run.input.clone().at_offset(draft, at)
        })
        .collect()
}

/// Where each mention goes in `lines`: its line and the characters of that line's content it
/// takes. A mention from an edit ([`body_of`]) finds its own "@Name" even after the same name in
/// plain text; any other takes the first "@Name" after the mention before (Rusty Teams #754).
pub fn place_mentions<'a>(
    lines: &[DraftLine],
    mentions: &'a [MentionInput],
) -> Vec<(usize, Range<usize>, &'a MentionInput)> {
    let draft = Draft::from_lines(lines);
    let mut cursor = 0;
    let mut placed = Vec::new();
    for input in mentions {
        let Some(range) = input.draft_range(&draft, cursor) else {
            continue;
        };
        cursor = range.end;
        let Some((line, content)) = (0..lines.len())
            .map(|line| (line, draft.content_range(line)))
            .find(|(_, content)| content.start <= range.start && range.end <= content.end)
        else {
            continue;
        };
        let chars = |byte: usize| draft.text()[content.start..byte].chars().count();
        placed.push((line, chars(range.start)..chars(range.end), input));
    }
    placed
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
/// the people they name. `None` when the box could not keep all of it. A reply's quote stays out
/// of the box: saving puts it back (`teams_core::edit_preserved`), as Rusty Teams'
/// `message_draft` (#748).
pub fn body_of(record: &store::MessageRecord) -> Option<Body> {
    if record.deleted {
        return None;
    }
    let all_spans = teams_core::message_spans(record);
    // Saving puts back only quotes that name the quoted message (`inline_quotes` needs a
    // non-empty `itemid`): one without would vanish, so such a reply is not edited here.
    if all_spans.iter().any(|span| {
        matches!(span, Span::Quote { message_id, .. }
            if message_id.as_deref().is_none_or(str::is_empty))
    }) {
        return None;
    }
    let spans: Vec<Span> = all_spans
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    // A quote inside the text and an org's own emoji have no place in the box: saving would
    // drop them.
    if spans.iter().any(lost_in_the_box) {
        return None;
    }
    // Everyone, a channel, a team or a tag: the box can only name people.
    if teams_core::mentions(record)
        .iter()
        .any(|info| info.user_id.is_none())
    {
        return None;
    }
    // Each mention keeps which "@Name" it is (Rusty Teams #754).
    let (draft, mentions) = Draft::from_spans_with_mentions(&spans, &teams_core::mentions(record));
    if !supported(&draft) {
        return None;
    }
    Some(Body {
        html: draft.to_html(),
        mentions,
    })
}

fn lost_in_the_box(span: &Span) -> bool {
    match span {
        Span::Quote { .. } | Span::CustomEmoji { .. } => true,
        Span::Bold(children)
        | Span::Italic(children)
        | Span::Strike(children)
        | Span::Superscript(children)
        | Span::Subscript(children)
        | Span::Sized(_, children)
        | Span::Underline(children)
        | Span::Colored { children, .. }
        | Span::Indent { children, .. }
        | Span::Heading { children, .. }
        | Span::BlockQuote(children)
        | Span::Link { children, .. } => children.iter().any(lost_in_the_box),
        Span::List { items, .. } => items.iter().flatten().any(lost_in_the_box),
        _ => false,
    }
}

/// The box's tags. Links and mentions get one tag each, made by [`link_tag`] and
/// [`mention_tag`].
pub fn install_tags(buffer: &gtk::TextBuffer) {
    let table = buffer.tag_table();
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

    let quote = gtk::TextTag::new(Some(QUOTE));
    quote.set_left_margin(28);
    for tag in [bold, italic, underline, strike, code, quote] {
        table.add(&tag);
    }
    restyle(buffer);
    // Colours follow the accent colour and dark mode when they change.
    let weak = buffer.downgrade();
    let style = adw::StyleManager::default();
    let handler = style.connect_notify_local(None, move |_, property| {
        if matches!(property.name(), "dark" | "accent-color" | "high-contrast")
            && let Some(buffer) = weak.upgrade()
        {
            restyle(&buffer);
        }
    });
    // The style manager lives on; the handler goes with the box.
    buffer.add_weak_ref_notify_local(move || style.disconnect(handler));
}

/// The accent colour as text: libadwaita's standalone accent, readable on the background.
fn accent_text() -> gdk::RGBA {
    let style = adw::StyleManager::default();
    style.accent_color().to_standalone_rgba(style.is_dark())
}

/// Text or a background at some strength of the foreground: grey that works light and dark.
fn faded(alpha: f32) -> gdk::RGBA {
    let level = if adw::StyleManager::default().is_dark() {
        1.0
    } else {
        0.0
    };
    gdk::RGBA::new(level, level, level, alpha)
}

/// Sets the colours of the box's tags: links and mentions in the accent colour, quotes and code
/// in the foreground faded.
pub fn restyle(buffer: &gtk::TextBuffer) {
    let accent = accent_text();
    buffer.tag_table().foreach(|tag| {
        let name = tag.name().unwrap_or_default();
        if name.starts_with(LINK_PREFIX) || name.starts_with(MENTION_PREFIX) {
            tag.set_foreground_rgba(Some(&accent));
        } else if name == QUOTE {
            tag.set_foreground_rgba(Some(&faded(0.6)));
        } else if name == Format::Code.tag() {
            tag.set_background_rgba(Some(&faded(0.1)));
        }
    });
}

/// A tag for one link, its address kept in `links` by the tag's name.
pub fn link_tag(
    buffer: &gtk::TextBuffer,
    links: &RefCell<HashMap<String, String>>,
    url: &str,
) -> gtk::TextTag {
    let name = format!("{LINK_PREFIX}{}", links.borrow().len());
    let tag = gtk::TextTag::new(Some(&name));
    tag.set_foreground_rgba(Some(&accent_text()));
    tag.set_underline(pango::Underline::Single);
    buffer.tag_table().add(&tag);
    links.borrow_mut().insert(name, url.to_owned());
    tag
}

/// A tag for one mention, the person kept in `mentions` by the tag's name.
pub fn mention_tag(
    buffer: &gtk::TextBuffer,
    mentions: &RefCell<HashMap<String, MentionInput>>,
    input: &MentionInput,
) -> gtk::TextTag {
    let table = buffer.tag_table();
    let mut number = mentions.borrow().len();
    while table.lookup(&format!("{MENTION_PREFIX}{number}")).is_some() {
        number += 1;
    }
    let name = format!("{MENTION_PREFIX}{number}");
    let tag = gtk::TextTag::new(Some(&name));
    tag.set_foreground_rgba(Some(&accent_text()));
    tag.set_weight(600);
    table.add(&tag);
    mentions.borrow_mut().insert(name, input.clone());
    tag
}

/// Drops the link and mention tags: for a new text in the box.
pub fn forget(
    buffer: &gtk::TextBuffer,
    links: &RefCell<HashMap<String, String>>,
    mentions: &RefCell<HashMap<String, MentionInput>>,
) {
    let table = buffer.tag_table();
    let names: Vec<String> = links
        .borrow_mut()
        .drain()
        .map(|(name, _)| name)
        .chain(mentions.borrow_mut().drain().map(|(name, _)| name))
        .collect();
    for name in names {
        if let Some(tag) = table.lookup(&name) {
            table.remove(&tag);
        }
    }
}

/// The name of the mention tag on the character at `iter`.
pub fn mention_at(iter: &gtk::TextIter) -> Option<String> {
    iter.tags().iter().find_map(|tag| {
        tag.name()
            .filter(|name| name.starts_with(MENTION_PREFIX))
            .map(|name| name.to_string())
    })
}

/// A mention edited so it no longer spells its person's "@Name" stops looking like one, since
/// it is sent as plain text.
pub fn prune_mentions(buffer: &gtk::TextBuffer, mentions: &RefCell<HashMap<String, MentionInput>>) {
    let table = buffer.tag_table();
    for (name, input) in mentions.borrow().iter() {
        let Some(tag) = table.lookup(name) else {
            continue;
        };
        let spelled = format!("@{}", input.text);
        // Collected first: changing tags invalidates the iterators.
        let mut wrong = Vec::new();
        let mut at = buffer.start_iter();
        while at.starts_tag(Some(&tag))
            || (at.forward_to_tag_toggle(Some(&tag)) && at.starts_tag(Some(&tag)))
        {
            let mut end = at;
            end.forward_to_tag_toggle(Some(&tag));
            if buffer.text(&at, &end, false) != spelled {
                wrong.push((at.offset(), end.offset()));
            }
            at = end;
        }
        for (start, end) in wrong {
            buffer.remove_tag(
                &tag,
                &buffer.iter_at_offset(start),
                &buffer.iter_at_offset(end),
            );
        }
    }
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
    mention_at(iter).is_some()
}

/// What the box holds, as Teams HTML with its mentions.
pub fn read(
    buffer: &gtk::TextBuffer,
    links: &HashMap<String, String>,
    mentions: &HashMap<String, MentionInput>,
    editing: bool,
) -> Body {
    let mut lines: Vec<DraftLine> = Vec::new();
    // The list marker's characters on each line.
    let mut markers = Vec::new();
    let mut mention_runs: Vec<MentionRun> = Vec::new();
    // The mention being read: its tag, its text, the formats of its first character, and the
    // character of the line it starts at.
    let mut run: Option<(String, String, Vec<Format>, usize)> = None;
    let mut flush = |run: &mut Option<(String, String, Vec<Format>, usize)>, line: usize| {
        if let Some((tag, text, _, column)) = run.take()
            && let Some(input) = mentions.get(&tag)
        {
            mention_runs.push(MentionRun {
                text,
                input: input.clone(),
                line,
                column,
            });
        }
    };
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
            let mention = mention_at(&iter);
            if run.as_ref().map(|(tag, ..)| tag) != mention.as_ref() {
                flush(&mut run, lines.len());
                let column = text.chars().count();
                run = mention.map(|tag| (tag, String::new(), formats_at(&iter), column));
            }
            // A mention is sent as plain "@Name" in one format (Teams matches the text), so it
            // takes the formats of its first character and no link.
            let style = match run.as_mut() {
                Some((_, text, formats, _)) => {
                    text.push(character);
                    Style {
                        formats: formats.clone(),
                        link: None,
                    }
                }
                None => Style {
                    formats: formats_at(&iter),
                    link,
                },
            };
            text.push(character);
            styles.push(style);
            if !iter.forward_char() {
                break;
            }
        }
        flush(&mut run, lines.len());
        let line = draft_line(&text, &styles, quote);
        markers.push(text.chars().count() - line.content.chars().count());
        lines.push(line);
    }
    // Columns count from the line's content, after a list marker.
    for run in &mut mention_runs {
        run.column = run.column.saturating_sub(markers[run.line]);
    }
    let mentions = mentions_of(&mention_runs, editing.then_some(lines.as_slice()));
    Body {
        html: html_of(lines),
        mentions,
    }
}

/// Puts a body in the box, with its formatting and mentions.
pub fn write(
    buffer: &gtk::TextBuffer,
    body: &Body,
    links: &RefCell<HashMap<String, String>>,
    mentions: &RefCell<HashMap<String, MentionInput>>,
) {
    buffer.set_text("");
    let lines = lines_of_html(&body.html);
    let mut quoted = Vec::new();
    // Where each line's content starts in the box, after its list marker.
    let mut starts = Vec::with_capacity(lines.len());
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
        starts.push(start);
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
    for (line, range, input) in place_mentions(&lines, &body.mentions) {
        let at = |column: usize| buffer.iter_at_offset(starts[line] + column as i32);
        let tag = mention_tag(buffer, mentions, input);
        buffer.apply_tag(&tag, &at(range.start), &at(range.end));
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

    /// A reply is edited without its quote, which saving puts back (Rusty Teams #748): the
    /// quote in the text and the one in an attachment alike.
    #[test]
    fn a_reply_is_edited_without_its_quote() {
        let inline = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"><strong itemprop="mri" itemid="8:orgid:ada">Ada</strong><p itemprop="preview">Lunch?</p></blockquote><p>Yes, at noon</p>"#;
        let reference = r#"[{"content_type":"messageReference","id":"42","content":"{\"messageId\":\"42\",\"messagePreview\":\"Lunch?\",\"messageSender\":{\"user\":{\"id\":\"ada\",\"displayName\":\"Ada\"}}}","quote":{"message_id":"42","preview":"Lunch?","sender_name":"Ada"}}]"#;
        for (html, attachments) in [
            (inline, "[]"),
            (
                r#"<attachment id="42"></attachment><p>Yes, at noon</p>"#,
                reference,
            ),
        ] {
            let record = store::MessageRecord {
                body_html: html.into(),
                attachments_json: attachments.into(),
                ..Default::default()
            };
            assert!(teams_core::message_quote(&record).is_some());
            let body = body_of(&record).expect("a reply can be edited");
            assert_eq!(body.html, "<p>Yes, at noon</p>");
        }
    }

    /// A quote that doesn't name the quoted message can't be put back on save, so the reply
    /// isn't offered for editing rather than losing its quote.
    #[test]
    fn a_reply_whose_quote_names_no_message_is_not_edited() {
        for itemid in ["", r#" itemid="""#] {
            let record = store::MessageRecord {
                body_html: format!(
                    r#"<blockquote itemtype="http://schema.skype.com/Reply"{itemid}><strong itemprop="mri" itemid="8:orgid:ada">Ada</strong><p itemprop="preview">Lunch?</p></blockquote><p>Yes, at noon</p>"#
                ),
                ..Default::default()
            };
            assert!(body_of(&record).is_none(), "itemid: {itemid:?}");
        }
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
        let run = |text: &str, column| MentionRun {
            text: text.to_owned(),
            input: ana.clone(),
            line: 0,
            column,
        };
        let runs = vec![run("@Ana Costa", 0), run("@Ana Cos", 14)];
        assert_eq!(mentions_of(&runs, None), vec![ana]);
    }

    fn own_message(html: &str, mentions: &str) -> store::MessageRecord {
        store::MessageRecord {
            body_html: html.into(),
            mentions_json: mentions.into(),
            ..Default::default()
        }
    }

    /// Rusty Teams #754: "@Ada" typed as plain text before the real mentions does not take
    /// their place, in the box and in what is sent.
    #[test]
    fn an_edit_keeps_each_mention_on_its_own_name() {
        let record = own_message(
            r#"<p>@Ada asked <at id="0">Ada</at> and @Bo asked <at id="1">Bo</at></p>"#,
            r#"[{"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
                {"user_id":"U2","name":"Bo","id":1,"target_id":"U2"}]"#,
        );
        let body = body_of(&record).expect("editable");
        let lines = lines_of_html(&body.html);
        let placed: Vec<_> = place_mentions(&lines, &body.mentions)
            .into_iter()
            .map(|(line, range, input)| (line, range, input.text.clone()))
            .collect();
        // "@Ada asked @Ada and @Bo asked @Bo": the second of each.
        assert_eq!(
            placed,
            vec![(0, 11..15, "Ada".to_owned()), (0, 30..33, "Bo".to_owned())]
        );

        // The box saves what it holds: "@Ada " typed in front shifts everything.
        let mut line = lines[0].clone();
        line.content.insert_str(0, "@Ada ");
        let run = |input: &MentionInput, column| MentionRun {
            text: format!("@{}", input.text),
            input: input.clone(),
            line: 0,
            column,
        };
        let runs = [run(&body.mentions[0], 16), run(&body.mentions[1], 35)];
        let saved = mentions_of(&runs, Some(std::slice::from_ref(&line)));
        let html = html_of(vec![line]);
        let (sent, placed) = teams_core::apply_mentions(&html, &saved);
        assert_eq!(
            sent,
            r#"<p>@Ada @Ada asked <at id="0">Ada</at> and @Bo asked <at id="1">Bo</at></p>"#
        );
        assert_eq!(placed.len(), 2);
    }

    /// A mention taken out while editing leaves the same name in plain text alone.
    #[test]
    fn a_mention_taken_out_leaves_the_plain_name_alone() {
        let record = own_message(
            r#"<p>@Ada asked <at id="0">Ada</at> and @Bo asked <at id="1">Bo</at></p>"#,
            r#"[{"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
                {"user_id":"U2","name":"Bo","id":1,"target_id":"U2"}]"#,
        );
        let body = body_of(&record).expect("editable");
        let mut line = lines_of_html(&body.html)[0].clone();
        line.content.truncate(line.content.len() - " @Bo".len());
        let runs = [MentionRun {
            text: "@Ada".to_owned(),
            input: body.mentions[0].clone(),
            line: 0,
            column: 11,
        }];
        let saved = mentions_of(&runs, Some(std::slice::from_ref(&line)));
        let (sent, placed) = teams_core::apply_mentions(&html_of(vec![line]), &saved);
        assert_eq!(
            sent,
            r#"<p>@Ada asked <at id="0">Ada</at> and @Bo asked</p>"#
        );
        assert_eq!(placed.len(), 1);
    }

    /// A mention in a list item is placed after the item's marker.
    #[test]
    fn mentions_in_list_items_are_placed_in_the_item() {
        let record = own_message(
            r#"<ul><li>ask <at id="0">Ada</at></li><li>@Ada again <at id="1">Ada</at></li></ul>"#,
            r#"[{"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
                {"user_id":"U1","name":"Ada","id":1,"target_id":"U1"}]"#,
        );
        let body = body_of(&record).expect("editable");
        let lines = lines_of_html(&body.html);
        let placed: Vec<_> = place_mentions(&lines, &body.mentions)
            .into_iter()
            .map(|(line, range, _)| (line, range))
            .collect();
        assert_eq!(placed, vec![(0, 4..8), (1, 11..15)]);
    }

    #[test]
    fn an_empty_list_item_is_not_sent() {
        let empty = |text: &str| draft_line(text, &[], false);
        assert_eq!(html_of(vec![empty("\u{2022} ")]), "");
        assert_eq!(html_of(vec![empty("1. ")]), "");
        let html = html_of(vec![empty("\u{2022} milk"), empty("\u{2022} ")]);
        assert_eq!(html.matches("<li>").count(), 1, "{html}");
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
