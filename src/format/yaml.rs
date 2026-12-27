use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write};
use std::ops::Range;

use saphyr_parser::{Event, Parser, ScalarStyle, Span, StrInput, Tag};

use super::{Document, Edit, Notes, Step, body, places};
use crate::comment::Slot;
use crate::error::{FormatError, YamlFeature};
use crate::value::Value;

/// The document as a value with the compound values holding a comment inside them and the
/// values whose first line ends in a comment; duplicate keys make it unsupported, so it
/// marks none.
pub(crate) fn parse(bytes: &[u8]) -> Result<Document, FormatError> {
    let root = read(utf8(bytes)?)?;
    let mut commented = BTreeSet::new();
    let mut annotated = BTreeSet::new();
    mark(&root, &mut Vec::new(), &mut commented, &mut annotated);
    let mut notes = BTreeMap::new();
    note(&root, &mut Vec::new(), &mut notes);
    Ok(Document {
        value: root.node.into_value(),
        commented,
        annotated,
        duplicated: BTreeSet::new(),
        notes,
    })
}

pub(crate) fn edit<'a>(
    bytes: &[u8],
    edits: impl IntoIterator<Item = &'a Edit>,
) -> Result<Vec<u8>, FormatError> {
    let mut text = utf8(bytes)?.to_owned();
    for edit in edits {
        let root = read(&text)?;
        let page = Page::new(&text, &root, edit);
        let changes = page.changes(edit).ok_or(FormatError::UnfitEdit)?;
        text = page.with(changes);
    }
    Ok(text.into_bytes())
}

pub(crate) fn encodable(value: &Value) -> bool {
    flow(value).is_some()
}

fn utf8(bytes: &[u8]) -> Result<&str, FormatError> {
    std::str::from_utf8(bytes).map_err(syntax)
}

fn syntax(error: impl Display) -> FormatError {
    FormatError::Syntax {
        message: error.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Block,
    Flow,
    /// The one member of a flow list's element written without braces.
    Pair,
}

enum Node {
    Map(Vec<(Key, Entry)>, Style),
    List(Vec<Entry>, Style),
    /// A `|` or `>` scalar, whose header line may end in a comment.
    Block(String),
    Scalar(Value),
}

impl Node {
    fn into_value(self) -> Value {
        match self {
            Self::Map(members, _) => Value::Map(
                members
                    .into_iter()
                    .map(|(key, member)| (key.text, member.node.into_value()))
                    .collect(),
            ),
            Self::List(elements, _) => Value::List(
                elements
                    .into_iter()
                    .map(|element| element.node.into_value())
                    .collect(),
            ),
            Self::Block(text) => Value::String(text),
            Self::Scalar(value) => value,
        }
    }

    fn children(&self) -> Vec<(Step, &Entry)> {
        match self {
            Self::Map(members, _) => members
                .iter()
                .map(|(key, member)| (Step::Key(key.text.clone()), member))
                .collect(),
            Self::List(elements, _) => elements
                .iter()
                .enumerate()
                .map(|(index, element)| (Step::Index(index), element))
                .collect(),
            Self::Block(_) | Self::Scalar(_) => Vec::new(),
        }
    }

    fn entries(&self) -> Vec<&Entry> {
        match self {
            Self::Map(members, _) => members.iter().map(|(_, member)| member).collect(),
            Self::List(elements, _) => elements.iter().collect(),
            Self::Block(_) | Self::Scalar(_) => Vec::new(),
        }
    }

    fn style(&self) -> Option<Style> {
        match self {
            Self::Map(_, style) | Self::List(_, style) => Some(*style),
            Self::Block(_) | Self::Scalar(_) => None,
        }
    }

    fn is_block_collection(&self) -> bool {
        self.style() == Some(Style::Block)
    }
}

struct Key {
    text: String,
    plain: bool,
}

impl Key {
    fn written(&self) -> String {
        if self.plain {
            self.text.clone()
        } else {
            string(&self.text)
        }
    }
}

/// The document root, a map member or a list element, by its byte positions in the text.
struct Entry {
    /// Its key or the `?` before it, its `-`, or in a flow list its value.
    start: usize,
    /// The end of its `:` or `-`; `None` for a key without one.
    head: Option<usize>,
    /// Its value; empty for a null left out.
    span: Range<usize>,
    node: Node,
    comments: Comments,
}

#[derive(Clone)]
struct Comment {
    span: Range<usize>,
    text: String,
}

/// Comment lines above an entry, comments ending its first line, and those `below` its last
/// entry, before the closing bracket or the end of the document.
#[derive(Default)]
struct Comments {
    above: Vec<Comment>,
    trailing: Vec<Comment>,
    below: Vec<Comment>,
}

impl Comments {
    fn is_empty(&self) -> bool {
        self.above.is_empty() && self.trailing.is_empty() && self.below.is_empty()
    }
}

/// The single document of `text` with its comments; an empty stream is an empty map.
fn read(text: &str) -> Result<Entry, FormatError> {
    let mut reader = Reader {
        text,
        offsets: text
            .char_indices()
            .map(|(offset, _)| offset)
            .chain([text.len()])
            .collect(),
        events: Parser::new_from_str(text),
        scalars: Vec::new(),
        begun: Vec::new(),
        open: Vec::new(),
    };
    let mut root = reader.stream()?;
    assign(&mut root, &mut reader.attach().into_iter());
    Ok(root)
}

/// Hands out `comments` to `entry` and the entries inside it in document order.
fn assign(entry: &mut Entry, comments: &mut impl Iterator<Item = Comments>) {
    entry.comments = comments.next().unwrap_or_default();
    match &mut entry.node {
        Node::Map(members, _) => {
            for (_, member) in members {
                assign(member, comments);
            }
        }
        Node::List(elements, _) => {
            for element in elements {
                assign(element, comments);
            }
        }
        Node::Block(_) | Node::Scalar(_) => {}
    }
}

/// Whether `entry` holds a comment, marking each compound value at or below `at` that
/// holds one inside it, and each value whose first line ends in one as annotated.
fn mark(
    entry: &Entry,
    at: &mut Vec<Step>,
    commented: &mut BTreeSet<Vec<Step>>,
    annotated: &mut BTreeSet<Vec<Step>>,
) -> bool {
    let mut inside = false;
    for (step, child) in entry.node.children() {
        at.push(step);
        inside |= mark(child, at, commented, annotated);
        at.pop();
    }
    if inside {
        commented.insert(at.clone());
    }
    if !entry.comments.trailing.is_empty() {
        annotated.insert(at.clone());
    }
    inside || !entry.comments.is_empty()
}

/// Notes the comments of `entry` and of every entry inside it by position; comment lines
/// below an entry count as loose in it.
fn note(entry: &Entry, at: &mut Vec<Step>, notes: &mut BTreeMap<Vec<Step>, Notes>) {
    for (step, child) in entry.node.children() {
        at.push(step);
        note(child, at, notes);
        at.pop();
    }
    let texts = |comments: &[Comment]| -> Vec<String> {
        comments
            .iter()
            .map(|comment| comment.text.clone())
            .collect()
    };
    let mut trailing = texts(&entry.comments.trailing).into_iter();
    let found = Notes {
        above: texts(&entry.comments.above),
        trailing: trailing.next(),
        loose: trailing.chain(texts(&entry.comments.below)).collect(),
    };
    if found != Notes::default() {
        notes.insert(at.clone(), found);
    }
}

struct Reader<'input> {
    text: &'input str,
    /// The byte offset of each character position, and the text's length last.
    offsets: Vec<usize>,
    events: Parser<'input, StrInput<'input>>,
    /// Byte ranges of scalar content, where a `#` starts no comment.
    scalars: Vec<Range<usize>>,
    /// Each entry in document order, so with ascending starts.
    begun: Vec<Begun>,
    /// The entries whose brackets are open.
    open: Vec<usize>,
}

struct Begun {
    start: usize,
    brackets: Option<Range<usize>>,
    /// The entry whose brackets this one is in.
    within: Option<usize>,
}

impl<'input> Reader<'input> {
    fn next(&mut self) -> Result<(Event<'input>, Span), FormatError> {
        self.events
            .next_event()
            .ok_or_else(|| syntax("unexpected end of the stream"))?
            .map_err(syntax)
    }

    fn stream(&mut self) -> Result<Entry, FormatError> {
        self.next()?;
        let (event, span) = self.next()?;
        let after = match event {
            Event::StreamEnd => {
                let end = self.text.len();
                self.begin(end);
                return Ok(Entry {
                    start: end,
                    head: None,
                    span: end..end,
                    node: Node::Map(Vec::new(), Style::Block),
                    comments: Comments::default(),
                });
            }
            Event::DocumentStart(true) => self.offsets[span.end.index()],
            Event::DocumentStart(false) => 0,
            event => return Err(syntax(format_args!("unexpected {event:?}"))),
        };
        let start = self.skip(after, false);
        self.begin(start);
        let event = self.next()?;
        let (node, span) = self.node(event, after, false)?;
        self.next()?;
        match self.next()?.0 {
            Event::StreamEnd => Ok(Entry {
                start,
                head: None,
                span,
                node,
                comments: Comments::default(),
            }),
            _ => Err(FormatError::UnsupportedYaml(YamlFeature::MultipleDocuments)),
        }
    }

    fn begin(&mut self, start: usize) {
        self.begun.push(Begun {
            start,
            brackets: None,
            within: self.open.last().copied(),
        });
    }

    fn open(&mut self, style: Style) {
        if style == Style::Flow {
            self.open.push(self.begun.len() - 1);
        }
    }

    /// The end of a collection that starts at `start` and whose last entry ends at `last`; the
    /// parser reports a closing bracket after a comma at the comma.
    fn close(&mut self, style: Style, start: usize, last: usize) -> usize {
        if style != Style::Flow {
            return last;
        }
        let end = self.skip(last, true) + 1;
        if let Some(entry) = self.open.pop() {
            self.begun[entry].brackets = Some(start..end);
        }
        end
    }

    /// The first byte from `at` on that is neither white space nor in a comment, nor a comma
    /// between `flow` entries.
    fn skip(&self, at: usize, flow: bool) -> usize {
        let mut comment = false;
        self.text[at..]
            .char_indices()
            .find(|(_, char)| {
                match char {
                    '\n' => comment = false,
                    '#' => comment = true,
                    _ => {}
                }
                !(comment || char.is_whitespace() || flow && *char == ',')
            })
            .map_or(self.text.len(), |(offset, _)| at + offset)
    }

    /// The node of `event` in a value starting after `after`, and its byte range.
    fn node(
        &mut self,
        (event, span): (Event<'input>, Span),
        after: usize,
        in_flow: bool,
    ) -> Result<(Node, Range<usize>), FormatError> {
        match event {
            Event::Scalar(text, style, anchor, tag) => {
                bare(anchor, tag.as_deref())?;
                if style == ScalarStyle::Plain && text.is_empty() {
                    return Ok((Node::Scalar(Value::Null), after..after));
                }
                let span = self.cover(span, style);
                let node = match style {
                    ScalarStyle::Plain => Node::Scalar(resolve(&text)),
                    ScalarStyle::Literal | ScalarStyle::Folded => Node::Block(text.into_owned()),
                    ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                        Node::Scalar(Value::String(text.into_owned()))
                    }
                };
                Ok((node, span))
            }
            Event::SequenceStart(anchor, tag) => {
                bare(anchor, tag.as_deref())?;
                let style = Self::style(span, in_flow);
                self.elements(self.skip(after, in_flow), style)
            }
            Event::MappingStart(anchor, tag) => {
                bare(anchor, tag.as_deref())?;
                let style = Self::style(span, in_flow);
                self.members(self.skip(after, in_flow), style)
            }
            Event::Alias(_) => Err(FormatError::UnsupportedYaml(YamlFeature::Alias)),
            event => Err(syntax(format_args!("unexpected {event:?}"))),
        }
    }

    /// The parser reports an empty range where a collection has no bracket.
    fn style(span: Span, in_flow: bool) -> Style {
        match (span.start.index() == span.end.index(), in_flow) {
            (false, _) => Style::Flow,
            (true, true) => Style::Pair,
            (true, false) => Style::Block,
        }
    }

    fn elements(
        &mut self,
        start: usize,
        style: Style,
    ) -> Result<(Node, Range<usize>), FormatError> {
        let in_flow = style != Style::Block;
        let mut elements: Vec<Entry> = Vec::new();
        let mut end = start + usize::from(style == Style::Flow);
        self.open(style);
        loop {
            let (event, span) = self.next()?;
            if event == Event::SequenceEnd {
                let end = self.close(style, start, end);
                return Ok((Node::List(elements, style), start..end));
            }
            let start = self.skip(end, in_flow);
            let head = start + usize::from(!in_flow);
            self.begin(start);
            let (node, span) = self.node((event, span), head, in_flow)?;
            end = span.end;
            elements.push(Entry {
                start,
                head: Some(head),
                span,
                node,
                comments: Comments::default(),
            });
        }
    }

    fn members(&mut self, start: usize, style: Style) -> Result<(Node, Range<usize>), FormatError> {
        let in_flow = style != Style::Block;
        let mut members = Vec::new();
        let mut texts = BTreeSet::new();
        let mut values = BTreeSet::new();
        let mut end = start + usize::from(style == Style::Flow);
        self.open(style);
        loop {
            let (key, key_end) = match self.next()? {
                (Event::MappingEnd, _) => {
                    let end = self.close(style, start, end);
                    return Ok((Node::Map(members, style), start..end));
                }
                (Event::Scalar(key, style, anchor, tag), span) => {
                    bare(anchor, tag.as_deref())?;
                    let span = self.cover(span, style);
                    let plain = style == ScalarStyle::Plain;
                    let text = key.into_owned();
                    (Key { text, plain }, span.end)
                }
                (Event::Alias(_), _) => {
                    return Err(FormatError::UnsupportedYaml(YamlFeature::Alias));
                }
                _ => return Err(syntax("a mapping key that is no scalar")),
            };
            let value = if key.plain {
                resolve(&key.text)
            } else {
                Value::String(key.text.clone())
            };
            let value =
                render(&value).ok_or_else(|| syntax(format_args!("unwritable key {value:?}")))?;
            if !texts.insert(key.text.clone()) || !values.insert(value) {
                return Err(FormatError::UnsupportedYaml(YamlFeature::DuplicateKey));
            }
            let start = self.skip(end, in_flow);
            self.begin(start);
            let colon = self.skip(key_end, false);
            let head = self.text[colon..].starts_with(':').then_some(colon + 1);
            let event = self.next()?;
            let (node, span) = self.node(event, head.unwrap_or(key_end), in_flow)?;
            end = span.end;
            members.push((
                key,
                Entry {
                    start,
                    head,
                    span,
                    node,
                    comments: Comments::default(),
                },
            ));
        }
    }

    /// Whether the byte position `index` is inside a scalar's content; scalars are recorded in
    /// document order.
    fn in_scalar(&self, index: usize) -> bool {
        let after = self.scalars.partition_point(|scalar| scalar.start <= index);
        after
            .checked_sub(1)
            .is_some_and(|last| self.scalars[last].contains(&index))
    }

    /// Records a scalar's content, where a block scalar's header line and the rest of a quoted
    /// scalar's last line may end in a comment; the scalar's byte range, without the line
    /// break ending it and the blank lines a block scalar drops.
    fn cover(&mut self, span: Span, style: ScalarStyle) -> Range<usize> {
        let start = self.offsets[span.start.index()];
        let end = self.offsets[span.end.index()];
        let source = &self.text[start..end];
        let (content, end) = match style {
            ScalarStyle::Literal | ScalarStyle::Folded => {
                let header = source.find('\n').unwrap_or(source.len());
                let keeps = source[..header]
                    .split('#')
                    .next()
                    .is_some_and(|indicators| indicators.contains('+'));
                let last = if keeps {
                    source.strip_suffix('\n').unwrap_or(source).len()
                } else {
                    let filled = source.trim_end().len();
                    source[filled..]
                        .find('\n')
                        .map_or(source.len(), |line| filled + line)
                };
                (start + header, start + last)
            }
            ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                (start, start + quoted(source, style))
            }
            ScalarStyle::Plain => (start, end),
        };
        self.scalars.push(content..end.max(content));
        start..end
    }

    /// Each entry's comments: a comment alone on its line goes above the next entry in the same
    /// brackets, any other trails the entry that ends before it; one with neither goes below
    /// the entry around it.
    fn attach(&self) -> Vec<Comments> {
        let mut comments: Vec<Comments> = self.begun.iter().map(|_| Comments::default()).collect();
        for (alone, comment) in self.comments() {
            let at = comment.span.start;
            let next = self.begun.partition_point(|entry| entry.start < at);
            let ended = |entry: usize| {
                let brackets = self.begun[entry].brackets.as_ref();
                brackets.is_some_and(|brackets| brackets.end <= at)
            };
            let before = next.checked_sub(1).map(|mut entry| {
                while let Some(around) = self.begun[entry].within.filter(|around| ended(*around)) {
                    entry = around;
                }
                entry
            });
            let opened = before.filter(|entry| {
                let brackets = self.begun[*entry].brackets.as_ref();
                brackets.is_some_and(|brackets| brackets.contains(&at))
            });
            let around = opened.or_else(|| before.and_then(|entry| self.begun[entry].within));
            let next = match (next, self.begun.get(1)) {
                (0, Some(first)) if first.start == self.begun[0].start => 1,
                _ => next,
            };
            let above = self.begun.get(next).is_some_and(|entry| {
                let brackets = around.and_then(|around| self.begun[around].brackets.as_ref());
                brackets.is_none_or(|brackets| entry.start < brackets.end)
            });
            match (alone, before) {
                (false, Some(entry)) if opened.is_none() => comments[entry].trailing.push(comment),
                (true, _) if above => comments[next].above.push(comment),
                _ => comments[around.unwrap_or(0)].below.push(comment),
            }
        }
        comments
    }

    /// Each comment and whether it stands alone on its line: a `#` outside every scalar starts
    /// one, as anchors, aliases and tags are refused.
    fn comments(&self) -> Vec<(bool, Comment)> {
        let mut comments = Vec::new();
        let mut alone = true;
        let mut chars = self.text.char_indices();
        while let Some((start, char)) = chars.next() {
            match char {
                '\n' => alone = true,
                '#' if !self.in_scalar(start) => {
                    let line = self.text[start..].lines().next().unwrap_or_default();
                    let line = line.trim_end();
                    let span = start..start + line.len();
                    let text = body(line, "#").to_owned();
                    comments.push((alone, Comment { span, text }));
                    chars.by_ref().find(|(_, char)| *char == '\n');
                    alone = true;
                }
                char if !char.is_whitespace() => alone = false,
                _ => {}
            }
        }
        comments
    }
}

/// The length of the quoted scalar `source` starts with; the parser's range runs on to the end
/// of the line.
fn quoted(source: &str, style: ScalarStyle) -> usize {
    let quote = if style == ScalarStyle::SingleQuoted {
        '\''
    } else {
        '"'
    };
    let mut chars = source.char_indices().skip(1).peekable();
    while let Some((offset, char)) = chars.next() {
        if quote == '"' && char == '\\' {
            chars.next();
        } else if char == quote {
            if quote == '\'' && chars.next_if(|(_, next)| *next == '\'').is_some() {
                continue;
            }
            return offset + 1;
        }
    }
    source.len()
}

/// Refuses a node carrying an anchor or a tag.
fn bare(anchor: usize, tag: Option<&Tag>) -> Result<(), FormatError> {
    if anchor != 0 {
        return Err(FormatError::UnsupportedYaml(YamlFeature::Anchor));
    }
    if tag.is_some() {
        return Err(FormatError::UnsupportedYaml(YamlFeature::Tag));
    }
    Ok(())
}

/// A plain scalar's value under the YAML 1.2 core schema.
fn resolve(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => Value::Null,
        "true" | "True" | "TRUE" => Value::Boolean(true),
        "false" | "False" | "FALSE" => Value::Boolean(false),
        ".nan" | ".NaN" | ".NAN" => Value::Float(f64::NAN),
        _ => integer(text)
            .or_else(|| float(text).map(Value::Float))
            .unwrap_or_else(|| Value::String(text.to_owned())),
    }
}

fn integer(text: &str) -> Option<Value> {
    let (digits, radix) = if let Some(digits) = text.strip_prefix("0o") {
        (digits, 8)
    } else if let Some(digits) = text.strip_prefix("0x") {
        (digits, 16)
    } else {
        (text.strip_prefix(['-', '+']).unwrap_or(text), 10)
    };
    if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
        return None;
    }
    let integer = if radix == 10 {
        text.parse()
    } else {
        i64::from_str_radix(digits, radix)
    };
    Some(integer.map_or_else(|_| Value::BigInteger(text.to_owned()), Value::Integer))
}

fn float(text: &str) -> Option<f64> {
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") {
        return Some(if text.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let (mantissa, exponent) = unsigned
        .split_once(['e', 'E'])
        .map_or((unsigned, None), |(mantissa, exponent)| {
            (mantissa, Some(exponent))
        });
    let mantissa = match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            digits(whole) && digits(fraction) && !(whole.is_empty() && fraction.is_empty())
        }
        None => !mantissa.is_empty() && digits(mantissa),
    };
    let exponent = exponent.is_none_or(|exponent| {
        let exponent = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        !exponent.is_empty() && digits(exponent)
    });
    if mantissa && exponent {
        text.parse().ok()
    } else {
        None
    }
}

/// A scalar `value` as YAML text that reads back as that value.
fn render(value: &Value) -> Option<String> {
    Some(match value {
        Value::String(text) => string(text),
        Value::Integer(integer) => integer.to_string(),
        Value::BigInteger(text) => text.clone(),
        Value::Float(float) if float.is_nan() => ".nan".to_owned(),
        Value::Float(float) if float.is_infinite() => if float.is_sign_negative() {
            "-.inf"
        } else {
            ".inf"
        }
        .to_owned(),
        Value::Float(float) => format!("{float:?}"),
        Value::Boolean(boolean) => boolean.to_string(),
        Value::Null => "null".to_owned(),
        Value::Map(_) | Value::List(_) | Value::Datetime(_) => return None,
    })
}

/// `text` plain when every YAML 1.1 or 1.2 reader takes it as that string, else double-quoted.
fn string(text: &str) -> String {
    let plain = text.starts_with(|char: char| char.is_ascii_alphabetic())
        && text.chars().all(|char| {
            char.is_ascii_alphanumeric() || matches!(char, '_' | '-' | '.' | '/' | '@')
        })
        && matches!(resolve(text), Value::String(_))
        && !matches!(
            text.to_ascii_lowercase().as_str(),
            "y" | "n" | "yes" | "no" | "on" | "off"
        );
    if plain {
        return text.to_owned();
    }
    let mut quoted = String::from('"');
    for char in text.chars() {
        match char {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            _ if char.is_control() || matches!(char, '\u{feff}' | '\u{fffe}' | '\u{ffff}') => {
                let _ = write!(quoted, "\\U{:08X}", u32::from(char));
            }
            _ => quoted.push(char),
        }
    }
    quoted.push('"');
    quoted
}

/// `value` on one line, in flow style where it is compound.
fn flow(value: &Value) -> Option<String> {
    Some(match value {
        Value::Map(members) => {
            let members: Option<Vec<String>> = members
                .iter()
                .map(|(key, member)| Some(format!("{}: {}", string(key), flow(member)?)))
                .collect();
            format!("{{{}}}", members?.join(", "))
        }
        Value::List(elements) => {
            let elements: Option<Vec<String>> = elements.iter().map(flow).collect();
            format!("[{}]", elements?.join(", "))
        }
        scalar => render(scalar)?,
    })
}

fn flow_entry(step: &Step, value: &Value) -> Option<String> {
    let value = flow(value)?;
    Some(match step {
        Step::Key(key) => format!("{}: {value}", string(key)),
        Step::Index(_) => value,
    })
}

fn fills_lines(value: &Value) -> bool {
    match value {
        Value::Map(members) => !members.is_empty(),
        Value::List(elements) => !elements.is_empty(),
        Value::String(_)
        | Value::Integer(_)
        | Value::BigInteger(_)
        | Value::Float(_)
        | Value::Boolean(_)
        | Value::Datetime(_)
        | Value::Null => false,
    }
}

/// How far a table and a list go in under their key.
#[derive(Clone, Copy)]
struct Indents {
    map: usize,
    list: usize,
}

impl Indents {
    /// Those of the first table and the first list in block style under a key in the innermost
    /// of `path` that has one.
    fn along(path: &[&Entry], column: impl Fn(usize) -> usize) -> Self {
        let mut found = (None, None);
        let mut entries = path.to_vec();
        while let Some(entry) = entries.pop() {
            if let (Some(map), Some(list)) = found {
                return Self { map, list };
            }
            if let Node::Map(members, Style::Block) = &entry.node {
                for (_, member) in members {
                    let first = member
                        .node
                        .entries()
                        .first()
                        .map(|first| column(first.start));
                    let indent = first.and_then(|first| first.checked_sub(column(member.start)));
                    match &member.node {
                        Node::Map(_, Style::Block) => found.0 = found.0.or(indent),
                        Node::List(_, Style::Block) => found.1 = found.1.or(indent),
                        Node::Map(..) | Node::List(..) | Node::Block(_) | Node::Scalar(_) => {}
                    }
                }
            }
            entries.extend(entry.node.entries().into_iter().rev());
        }
        Self {
            map: found.0.unwrap_or(2),
            list: found.1.unwrap_or(2),
        }
    }

    /// The lines of a compound `value` in block style at the column `indent`.
    fn block(self, value: &Value, indent: usize) -> Option<String> {
        let line = |head: &str, value: &Value| {
            let entry = self.entry(head, value, "", indent)?;
            Some(format!("{}{entry}", " ".repeat(indent)))
        };
        match value {
            Value::Map(members) => members
                .iter()
                .map(|(key, member)| line(&format!("{}:", string(key)), member))
                .collect(),
            Value::List(elements) => elements.iter().map(|element| line("-", element)).collect(),
            _ => None,
        }
    }

    /// The lines of an entry at the column `indent` from its `head`, a key with its colon or a
    /// dash, on; `comment` ends its first line.
    fn entry(self, head: &str, value: &Value, comment: &str, indent: usize) -> Option<String> {
        if !fills_lines(value) {
            return Some(format!("{head} {}{comment}\n", flow(value)?));
        }
        let inner = indent
            + match value {
                _ if head == "-" => 2,
                Value::List(_) => self.list,
                _ => self.map,
            };
        let lines = self.block(value, inner)?;
        Some(if head == "-" && comment.is_empty() {
            format!("- {}", &lines[inner..])
        } else {
            format!("{head}{comment}\n{lines}")
        })
    }
}

fn comment_line(text: &str) -> String {
    if text.is_empty() {
        "#".to_owned()
    } else {
        format!("# {text}")
    }
}

type Change = (Range<usize>, String);

struct Page<'text> {
    text: &'text str,
    root: &'text Entry,
    line_break: &'static str,
    indents: Indents,
}

impl<'text> Page<'text> {
    fn new(text: &'text str, root: &'text Entry, edit: &Edit) -> Self {
        let line_start = |at: usize| text[..at].rfind('\n').map_or(0, |end| end + 1);
        let path = held_path(root, edit.at());
        Self {
            text,
            root,
            line_break: if text.contains("\r\n") { "\r\n" } else { "\n" },
            indents: Indents::along(&path, |at| at - line_start(at)),
        }
    }

    /// The text with every range of `changes`, none overlapping another, replaced.
    fn with(&self, mut changes: Vec<Change>) -> String {
        changes.sort_by_key(|(range, _)| (range.start, range.end));
        let mut text = self.text.to_owned();
        for (range, new) in changes.into_iter().rev() {
            text.replace_range(range, &new.replace('\n', self.line_break));
        }
        text
    }

    fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |end| end + 1)
    }

    fn next_line(&self, at: usize) -> usize {
        let end = self.text[at..].find('\n');
        end.map_or(self.text.len(), |end| at + end + 1)
    }

    fn rest_of_line(&self, at: usize) -> &'text str {
        self.text[at..self.next_line(at)].trim_end()
    }

    fn column(&self, at: usize) -> usize {
        at - self.line_start(at)
    }

    fn starts_line(&self, at: usize) -> bool {
        self.text[self.line_start(at)..at].trim().is_empty()
    }

    fn before_space(&self, at: usize) -> usize {
        self.text[..at].trim_end().len()
    }

    /// Where a line goes in above `entry` and the comment lines that stand on it.
    fn above(&self, entry: &Entry) -> usize {
        let mut top = self.line_start(entry.start);
        for comment in entry.comments.above.iter().rev() {
            if self.next_line(comment.span.end) != top {
                break;
            }
            top = self.line_start(comment.span.start);
        }
        top
    }

    fn comma_after(&self, entry: &Entry, list: &Entry) -> Option<usize> {
        let mut comment = false;
        self.text[entry.span.end..list.span.end]
            .char_indices()
            .find(|(_, char)| {
                match char {
                    '\n' => comment = false,
                    '#' => comment = true,
                    _ => {}
                }
                !comment && !char.is_whitespace()
            })
            .filter(|(_, char)| *char == ',')
            .map(|(offset, _)| entry.span.end + offset)
    }

    fn changes(&self, edit: &Edit) -> Option<Vec<Change>> {
        let root = self.root;
        match edit {
            Edit::Replace { at, value } => {
                let path = path(root, at)?;
                self.replace(&path, value)
            }
            Edit::Create { at, value } => self.create(at, value),
            Edit::Remove { at } => self.remove(&path(root, at)?),
            Edit::Uncomment { at, slot, text } => {
                Some(self.uncomment(&path(root, at)?, *slot, text))
            }
            Edit::Comment { at, slot, text } => Some(self.comment(&path(root, at)?, *slot, text)),
            Edit::Carry { at, slot, text } => Some(
                places(at, *slot)
                    .filter_map(|(at, slot)| Some(self.comment(&path(root, at)?, slot, text)))
                    .find(|changes| !changes.is_empty())
                    .unwrap_or_default(),
            ),
        }
    }

    fn replace(&self, path: &[&Entry], value: &Value) -> Option<Vec<Change>> {
        let (entry, around) = path.split_last()?;
        let Some(parent) = around.last() else {
            return self.replace_root(entry, value);
        };
        if parent.node.is_block_collection() {
            return self.replace_line(entry, key_of(parent, entry), value);
        }
        let text = flow(value)?;
        Some(vec![match entry.head {
            None => (entry.span.clone(), format!(": {text}")),
            Some(_) if entry.span.is_empty() => (entry.span.clone(), format!(" {text}")),
            Some(_) => (entry.span.clone(), text),
        }])
    }

    fn replace_root(&self, root: &Entry, value: &Value) -> Option<Vec<Change>> {
        let comment = root.comments.trailing.first();
        let comment = comment.map(|comment| &self.text[comment.span.clone()]);
        let lines = match (fills_lines(value), comment) {
            (true, Some(comment)) => format!("{comment}\n{}", self.indents.block(value, 0)?),
            (true, None) => self.indents.block(value, 0)?,
            (false, Some(comment)) => format!("{} {comment}\n", flow(value)?),
            (false, None) => format!("{}\n", flow(value)?),
        };
        Some(vec![(root.start..self.next_line(root.span.end), lines)])
    }

    fn replace_line(&self, entry: &Entry, key: Option<&Key>, value: &Value) -> Option<Vec<Change>> {
        let on_line = !matches!(entry.node, Node::Block(_)) && !entry.node.is_block_collection();
        let explicit = key.is_some() && self.text[entry.start..].starts_with("? ");
        if on_line && !explicit && !fills_lines(value) {
            let space = if entry.span.is_empty() { " " } else { "" };
            return Some(vec![(
                entry.span.clone(),
                format!("{space}{}", flow(value)?),
            )]);
        }
        let indent = self.column(entry.start);
        let head = match (entry.head, key) {
            (Some(head), _) if !explicit => self.text[entry.start..head].to_owned(),
            (_, Some(key)) => format!("{}:", key.written()),
            (_, None) => "-".to_owned(),
        };
        let mut trailing = entry.comments.trailing.iter();
        let comment = trailing.next().map_or("", |comment| {
            let start = self.before_space(comment.span.start);
            &self.text[start..comment.span.end]
        });
        let mut lines = String::new();
        for comment in trailing {
            lines.push_str(&self.text[comment.span.clone()]);
            lines.push('\n');
            lines.push_str(&" ".repeat(indent));
        }
        lines.push_str(&self.indents.entry(&head, value, comment, indent)?);
        Some(vec![(entry.start..self.next_line(entry.span.end), lines)])
    }

    fn create(&self, at: &[Step], value: &Value) -> Option<Vec<Change>> {
        let mut path = vec![self.root];
        for (depth, step) in at.iter().enumerate() {
            let parent = *path.last()?;
            let last = depth + 1 == at.len();
            match child(parent, step) {
                Some((_, next)) if !last => path.push(next),
                Some(_) if matches!(step, Step::Key(_)) => return None,
                Some(_) | None => {
                    return self.insert(&path, step, &nest(&at[depth + 1..], value));
                }
            }
        }
        None
    }

    fn insert(&self, path: &[&Entry], step: &Step, value: &Value) -> Option<Vec<Change>> {
        let parent = *path.last()?;
        let entries = parent.node.entries();
        let index = match (&parent.node, step) {
            (Node::Map(..), Step::Key(_)) => entries.len(),
            (Node::List(..), Step::Index(index)) => (*index).min(entries.len()),
            _ => return None,
        };
        let block_style = parent.node.is_block_collection();
        let Some(first) = entries.first() else {
            let filled = nest(std::slice::from_ref(step), value);
            return if block_style {
                Some(vec![
                    self.at_end(self.text.len(), self.indents.block(&filled, 0)?),
                ])
            } else if parent.comments.below.is_empty() {
                self.replace(path, &filled)
            } else {
                let bracket = parent.span.end - 1;
                Some(vec![(bracket..bracket, flow_entry(step, value)?)])
            };
        };
        if !block_style {
            return self.insert_in_flow(parent, &entries, index, step, value);
        }
        let indent = self.column(first.start);
        let head = match step {
            Step::Key(key) => format!("{}:", string(key)),
            Step::Index(_) => "-".to_owned(),
        };
        let lines = self.indents.entry(&head, value, "", indent)?;
        let pad = " ".repeat(indent);
        Some(vec![match (index, entries.get(index)) {
            (0, Some(next)) if !self.starts_line(next.start) => {
                (next.start..next.start, format!("{lines}{pad}"))
            }
            (0, Some(next)) => {
                let above = self.above(next);
                (above..above, format!("{pad}{lines}"))
            }
            _ => {
                let end = self.next_line(entries[index - 1].span.end);
                self.at_end(end, format!("{pad}{lines}"))
            }
        }])
    }

    /// `lines` put in at `at`, the start of a line or the end of a last line without a break.
    fn at_end(&self, at: usize, lines: String) -> Change {
        let ended = self.text[..at].is_empty() || self.text[..at].ends_with('\n');
        (at..at, if ended { lines } else { format!("\n{lines}") })
    }

    fn insert_in_flow(
        &self,
        parent: &Entry,
        entries: &[&Entry],
        index: usize,
        step: &Step,
        value: &Value,
    ) -> Option<Vec<Change>> {
        let new = flow_entry(step, value)?;
        if parent.node.style() == Some(Style::Pair) {
            let Range { start, end } = parent.span;
            return Some(vec![
                (start..start, "{".to_owned()),
                (end..end, format!(", {new}}}")),
            ]);
        }
        if let Some(next) = entries.get(index) {
            return Some(vec![if self.starts_line(next.start) {
                let above = self.above(next);
                let pad = " ".repeat(self.column(next.start));
                (above..above, format!("{pad}{new},\n"))
            } else {
                (next.start..next.start, format!("{new}, "))
            }]);
        }
        let last = entries.last()?;
        let comma = self.comma_after(last, parent);
        let after = comma.map_or(last.span.end, |comma| comma + 1);
        let rest = self.rest_of_line(after).trim_start();
        if !self.starts_line(last.start) || !(rest.is_empty() || rest.starts_with('#')) {
            let end = last.span.end;
            return Some(vec![(end..end, format!(", {new}"))]);
        }
        let below = self.next_line(after);
        let pad = " ".repeat(self.column(last.start));
        let mut changes = Vec::new();
        if comma.is_none() {
            changes.push((after..after, ",".to_owned()));
        }
        let closing = if comma.is_some() { "," } else { "" };
        changes.push((below..below, format!("{pad}{new}{closing}\n")));
        Some(changes)
    }

    fn remove(&self, path: &[&Entry]) -> Option<Vec<Change>> {
        let [around @ .., parent, entry] = path else {
            return None;
        };
        let entries = parent.node.entries();
        let index = entries.iter().position(|it| std::ptr::eq(*it, *entry))?;
        let empty = match parent.node {
            Node::Map(..) => "{}",
            Node::List(..) => "[]",
            Node::Block(_) | Node::Scalar(_) => return None,
        };
        let block = parent.node.is_block_collection();
        if entries.len() > 1 {
            return Some(if block {
                self.cut_line(entry, entries.get(index + 1).copied())
            } else {
                self.cut_in_flow(parent, &entries, index)
            });
        }
        if !block {
            if entry.comments.is_empty() && parent.comments.below.is_empty() {
                return Some(vec![(parent.span.clone(), empty.to_owned())]);
            }
            let end = self
                .comma_after(entry, parent)
                .map_or(entry.span.end, |comma| comma + 1);
            return Some(vec![self.cut(entry.start, end)]);
        }
        if !self.starts_line(entry.start) {
            let (end, after) = match entry.comments.trailing.first() {
                Some(comment) => (comment.span.start, " "),
                None => (self.next_line(entry.span.end), "\n"),
            };
            let mut changes = self.cut_lines_below(entry);
            changes.push((entry.start..end, format!("{empty}{after}")));
            return Some(changes);
        }
        let mut changes = self.cut_line(entry, None);
        changes.push(if around.is_empty() {
            let start = self.line_start(entry.start);
            (start..start, format!("{empty}\n"))
        } else {
            let head = parent.head?;
            (head..head, format!(" {empty}"))
        });
        Some(changes)
    }

    /// Takes out the text from `start` to `end`, and its line when that leaves none.
    fn cut(&self, start: usize, end: usize) -> Change {
        if self.starts_line(start) && self.rest_of_line(end).trim().is_empty() {
            (self.line_start(start)..self.next_line(end), String::new())
        } else {
            let rest = &self.text[end..];
            let space = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            (start..end + space, String::new())
        }
    }

    /// The lines of `entry` below the one its trailing comment ends.
    fn cut_lines_below(&self, entry: &Entry) -> Vec<Change> {
        let comment = entry.comments.trailing.first();
        comment
            .map(|comment| {
                let below = self.next_line(comment.span.end);
                (
                    below..self.next_line(entry.span.end).max(below),
                    String::new(),
                )
            })
            .into_iter()
            .collect()
    }

    /// Takes out the lines of `entry` and leaves the comment ending its first one on a line of
    /// its own.
    fn cut_line(&self, entry: &Entry, next: Option<&Entry>) -> Vec<Change> {
        let comment = entry.comments.trailing.first();
        let mut changes = self.cut_lines_below(entry);
        if self.starts_line(entry.start) {
            let start = self.line_start(entry.start);
            changes.push(match comment {
                Some(comment) => (entry.start..comment.span.start, String::new()),
                None => (start..self.next_line(entry.span.end), String::new()),
            });
            return changes;
        }
        let pad = " ".repeat(self.column(entry.start));
        let dash = self.before_space(entry.start);
        changes.push(match (comment, next) {
            (Some(comment), _) => (dash..comment.span.start, format!("\n{pad}")),
            (None, Some(next)) if next.comments.above.is_empty() => {
                (entry.start..next.start, String::new())
            }
            (None, _) => (dash..self.next_line(entry.span.end), "\n".to_owned()),
        });
        changes
    }

    fn cut_in_flow(&self, parent: &Entry, entries: &[&Entry], index: usize) -> Vec<Change> {
        let entry = entries[index];
        let comma = self.comma_after(entry, parent);
        if let Some(next) = entries.get(index + 1) {
            let between = &self.text[entry.span.end..next.start];
            let end = comma.map_or(entry.span.end, |comma| comma + 1);
            return vec![if between.contains('\n') {
                self.cut(entry.start, end)
            } else {
                (entry.start..next.start, String::new())
            }];
        }
        let previous = entries[index - 1];
        let mut changes = Vec::new();
        match (comma, self.comma_after(previous, parent)) {
            (Some(comma), _) => changes.push(self.cut(entry.start, comma + 1)),
            (None, Some(comma)) if !self.text[comma..entry.start].contains('\n') => {
                changes.push((comma..entry.span.end, String::new()));
            }
            (None, Some(comma)) => {
                changes.push((comma..comma + 1, String::new()));
                changes.push(self.cut(entry.start, entry.span.end));
            }
            (None, None) => changes.push(self.cut(entry.start, entry.span.end)),
        }
        changes
    }

    fn uncomment(&self, path: &[&Entry], slot: Slot, text: &str) -> Vec<Change> {
        let Some((entry, around)) = path.split_last() else {
            return Vec::new();
        };
        let held = match slot {
            Slot::Above => &entry.comments.above,
            Slot::Trailing => &entry.comments.trailing,
        };
        let Some(comment) = held.iter().find(|comment| comment.text == text) else {
            return Vec::new();
        };
        let (range, below) = match slot {
            Slot::Above => (
                self.line_start(comment.span.start)..self.next_line(comment.span.end),
                around.last().copied().zip(Some(*entry)),
            ),
            Slot::Trailing => (
                self.before_space(comment.span.start)..comment.span.end,
                Some(*entry).zip(entry.node.entries().first().copied()),
            ),
        };
        if let Some((element, first)) = below
            && element.node.is_block_collection()
            && let Some(head) = element.head
            && self.text[..head].ends_with('-')
            && head <= range.start
            && range.end <= first.start
            && self.text[head..range.start].trim().is_empty()
            && self.text[range.end..first.start].trim().is_empty()
        {
            return vec![(head..first.start, " ".to_owned())];
        }
        vec![(range, String::new())]
    }

    fn comment(&self, path: &[&Entry], slot: Slot, text: &str) -> Vec<Change> {
        let Some((entry, around)) = path.split_last() else {
            return Vec::new();
        };
        let in_block = around
            .last()
            .is_none_or(|parent| parent.node.is_block_collection());
        let comment = comment_line(text);
        match slot {
            Slot::Above => {
                let pad = " ".repeat(self.column(entry.start));
                if self.starts_line(entry.start) {
                    let line = self.line_start(entry.start);
                    vec![(line..line, format!("{pad}{comment}\n"))]
                } else if in_block {
                    let dash = self.before_space(entry.start);
                    vec![(dash..entry.start, format!("\n{pad}{comment}\n{pad}"))]
                } else {
                    Vec::new()
                }
            }
            Slot::Trailing if !entry.comments.trailing.is_empty() => Vec::new(),
            Slot::Trailing => self.trail(entry, around.last().copied(), &comment),
        }
    }

    fn trail(&self, entry: &Entry, parent: Option<&Entry>, comment: &str) -> Vec<Change> {
        let first = entry.node.entries().first().copied();
        if entry.node.is_block_collection()
            && let Some(first) = first
        {
            return match entry.head {
                Some(head) if self.starts_line(first.start) => {
                    vec![(head..head, format!(" {comment}"))]
                }
                Some(head) => {
                    let pad = " ".repeat(self.column(first.start));
                    vec![(head..first.start, format!(" {comment}\n{pad}"))]
                }
                None => Vec::new(),
            };
        }
        let end = if matches!(entry.node, Node::Block(_)) {
            entry.span.start + self.rest_of_line(entry.span.start).len()
        } else {
            let in_flow = parent.filter(|parent| !parent.node.is_block_collection());
            in_flow
                .and_then(|parent| self.comma_after(entry, parent))
                .map_or(entry.span.end, |comma| comma + 1)
        };
        if self.rest_of_line(end).trim().is_empty() {
            vec![(end..end, format!(" {comment}"))]
        } else {
            Vec::new()
        }
    }
}

/// `value` inside the containers that the steps `below` it lead through.
fn nest(below: &[Step], value: &Value) -> Value {
    below
        .iter()
        .rev()
        .fold(value.clone(), |inner, step| match step {
            Step::Key(key) => Value::Map(BTreeMap::from([(key.clone(), inner)])),
            Step::Index(_) => Value::List(vec![inner]),
        })
}

fn child<'a>(entry: &'a Entry, step: &Step) -> Option<(Option<&'a Key>, &'a Entry)> {
    match (&entry.node, step) {
        (Node::Map(members, _), Step::Key(key)) => members
            .iter()
            .find(|(name, _)| name.text == *key)
            .map(|(name, member)| (Some(name), member)),
        (Node::List(elements, _), Step::Index(index)) => {
            elements.get(*index).map(|element| (None, element))
        }
        _ => None,
    }
}

/// The entries from `root` towards the one at `at`, as far as the document holds them.
fn held_path<'a>(root: &'a Entry, at: &[Step]) -> Vec<&'a Entry> {
    let below = at.iter().scan(root, |entry, step| {
        *entry = child(entry, step)?.1;
        Some(*entry)
    });
    std::iter::once(root).chain(below).collect()
}

fn path<'a>(root: &'a Entry, at: &[Step]) -> Option<Vec<&'a Entry>> {
    Some(held_path(root, at)).filter(|path| path.len() == at.len() + 1)
}

fn key_of<'a>(parent: &'a Entry, entry: &Entry) -> Option<&'a Key> {
    match &parent.node {
        Node::Map(members, _) => members
            .iter()
            .find(|(_, member)| std::ptr::eq(member, entry))
            .map(|(key, _)| key),
        Node::List(..) | Node::Block(_) | Node::Scalar(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::comment::Slot;
    use crate::error::{FormatError, YamlFeature};
    use crate::format::{self, Edit, Format, Notes, Step};
    use crate::value::{Datetime, Value};

    fn at(keys: &[&str]) -> Vec<Step> {
        keys.iter()
            .map(|key| Step::Key((*key).to_owned()))
            .collect()
    }

    fn element(keys: &[&str], index: usize) -> Vec<Step> {
        let mut steps = at(keys);
        steps.push(Step::Index(index));
        steps
    }

    fn text(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn map<const N: usize>(members: [(&str, Value); N]) -> Value {
        Value::Map(
            members
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    fn parsed(source: &str) -> Value {
        format::parse(Format::Yaml, source.as_bytes())
            .unwrap()
            .value
    }

    fn edited(source: &str, edits: &[Edit]) -> String {
        String::from_utf8(format::edit(Format::Yaml, source.as_bytes(), edits).unwrap()).unwrap()
    }

    #[test]
    fn parse_refuses_anchors_aliases_tags_duplicate_keys_and_multiple_documents() {
        for (source, feature) in [
            ("a: &x 1\n", YamlFeature::Anchor),
            ("# note\na: &x 1 # here\n", YamlFeature::Anchor),
            ("a: &x\n  b: 1\n", YamlFeature::Anchor),
            ("a: !!str 1\n", YamlFeature::Tag),
            ("a: !local x\n", YamlFeature::Tag),
            ("a: !!map\n  b: 1\n", YamlFeature::Tag),
            ("# note\na: !!str 1 # here\n", YamlFeature::Tag),
            ("a: 1\na: 2\n", YamlFeature::DuplicateKey),
            ("a: 1 # first\n# between\na: 2\n", YamlFeature::DuplicateKey),
            ("a: 1\n\"a\": 1\n", YamlFeature::DuplicateKey),
            ("o:\n  - {k: 1, k: 2}\n", YamlFeature::DuplicateKey),
            ("a: 1\n---\nb: 2\n", YamlFeature::MultipleDocuments),
            (
                "# one\na: 1\n---\n# two\nb: 2\n",
                YamlFeature::MultipleDocuments,
            ),
            (
                "---\na: 1\n...\n---\na: 1\n",
                YamlFeature::MultipleDocuments,
            ),
        ] {
            assert_eq!(
                format::parse(Format::Yaml, source.as_bytes()).err(),
                Some(FormatError::UnsupportedYaml(feature)),
                "{source:?}",
            );
        }
        let aliased = format::parse(Format::Yaml, b"a: &x 1\nb: *x\n").err();
        assert!(
            matches!(
                aliased,
                Some(FormatError::UnsupportedYaml(
                    YamlFeature::Anchor | YamlFeature::Alias
                ))
            ),
            "{aliased:?}",
        );
        assert!(matches!(
            format::parse(Format::Yaml, b"a: [1\n"),
            Err(FormatError::Syntax { .. })
        ));

        let lookalikes = format::parse(
            Format::Yaml,
            br"---
hashed: 'x # y'
glued: x#y
quoted: 'it''s &a *b !c'
literal: |
  # kept
  line
...
",
        )
        .unwrap();
        assert_eq!(
            lookalikes.value,
            map([
                ("hashed", text("x # y")),
                ("glued", text("x#y")),
                ("quoted", text("it's &a *b !c")),
                ("literal", text("# kept\nline\n")),
            ]),
        );
        assert!(lookalikes.commented.is_empty());
        assert!(lookalikes.duplicated.is_empty());
    }

    #[test]
    fn parse_reads_commented_documents_marking_compound_values_holding_a_comment() {
        let document = format::parse(
            Format::Yaml,
            br"# leading
title: x # trailing
args:
  - a # pinned
  - b
server:
  # about on
  on: true
# above quiet
quiet:
  - 1
  - 2
plain:
  off: false
flow: [1, # inside
  2]
# last
",
        )
        .unwrap();
        assert_eq!(
            document.value,
            map([
                ("title", text("x")),
                ("args", Value::List(vec![text("a"), text("b")])),
                ("server", map([("on", Value::Boolean(true))])),
                (
                    "quiet",
                    Value::List(vec![Value::Integer(1), Value::Integer(2)])
                ),
                ("plain", map([("off", Value::Boolean(false))])),
                (
                    "flow",
                    Value::List(vec![Value::Integer(1), Value::Integer(2)])
                ),
            ]),
        );
        for commented in [at(&["args"]), at(&["server"]), at(&["flow"])] {
            assert!(
                document.commented.contains(&commented),
                "{commented:?} holds a comment inside",
            );
        }
        for quiet in [at(&["title"]), at(&["quiet"]), at(&["plain"])] {
            assert!(
                !document.commented.contains(&quiet),
                "{quiet:?} holds no comment inside",
            );
        }
        assert!(document.duplicated.is_empty());
    }

    #[test]
    fn parse_resolves_core_schema_scalars_keeping_timestamps_as_strings() {
        let empty = format::parse(Format::Yaml, b"").unwrap();
        assert_eq!(empty.value, map([]));
        assert!(empty.commented.is_empty());
        assert!(empty.duplicated.is_empty());

        assert_eq!(
            parsed(
                r#"stamp: 2001-12-14t21:59:43.10-05:00
day: 2002-12-14
int: 42
negative: -17
octal: 0o14
hex: 0x1A
max: 9223372036854775807
big: 9223372036854775808
small: -9223372036854775809
float: 1.5
exponent: 1e3
yes: yes
off: False
on: TRUE
none: null
tilde: ~
blank:
quoted: "42"
single: '1.5'
escaped: "q\"\u00e9"
"q k": hello world
flow: [1, two, {k: v}]
block:
  - - nested
"#
            ),
            map([
                ("stamp", text("2001-12-14t21:59:43.10-05:00")),
                ("day", text("2002-12-14")),
                ("int", Value::Integer(42)),
                ("negative", Value::Integer(-17)),
                ("octal", Value::Integer(12)),
                ("hex", Value::Integer(26)),
                ("max", Value::Integer(i64::MAX)),
                ("big", Value::BigInteger("9223372036854775808".to_owned())),
                (
                    "small",
                    Value::BigInteger("-9223372036854775809".to_owned())
                ),
                ("float", Value::Float(1.5)),
                ("exponent", Value::Float(1000.0)),
                ("yes", text("yes")),
                ("off", Value::Boolean(false)),
                ("on", Value::Boolean(true)),
                ("none", Value::Null),
                ("tilde", Value::Null),
                ("blank", Value::Null),
                ("quoted", text("42")),
                ("single", text("1.5")),
                ("escaped", text("q\"\u{e9}")),
                ("q k", text("hello world")),
                (
                    "flow",
                    Value::List(vec![
                        Value::Integer(1),
                        text("two"),
                        map([("k", text("v"))])
                    ]),
                ),
                (
                    "block",
                    Value::List(vec![Value::List(vec![text("nested")])])
                ),
            ]),
        );

        let Value::Map(special) = parsed("nan: .NaN\ninf: .inf\nfloor: -.Inf\n") else {
            panic!("a mapping parses as a map");
        };
        assert!(matches!(special.get("nan"), Some(Value::Float(nan)) if nan.is_nan()));
        assert_eq!(special.get("inf"), Some(&Value::Float(f64::INFINITY)));
        assert_eq!(special.get("floor"), Some(&Value::Float(f64::NEG_INFINITY)));

        let datetime = Value::Datetime(Datetime::parse("1979-05-27").unwrap());
        assert!(format::encodable(
            Format::Yaml,
            &map([
                ("none", Value::Null),
                ("list", Value::List(vec![Value::Float(1.5), text("x")])),
            ]),
        ));
        assert!(!format::encodable(Format::Yaml, &datetime));
        assert!(!format::encodable(
            Format::Yaml,
            &map([("deep", Value::List(vec![map([("when", datetime)])]))]),
        ));
    }

    const SOURCE: &str = r#"alpha: meros
owner: me
gone: 1
listing:
  - a
  - b
  - c
nested:
  keep: "42"
  stamp: 2001-12-14
  ratio: 1.5
  big: 9223372036854775808
  odd: "null"
  spaced: ' lead'
  multi: "one\ntwo"
hollow:
  only: x
"#;

    #[test]
    fn edit_rebuilds_the_document_changing_only_the_edited_units() {
        let output = edited(
            SOURCE,
            &[
                Edit::Replace {
                    at: at(&["owner"]),
                    value: text("you"),
                },
                Edit::Remove { at: at(&["gone"]) },
                Edit::Remove {
                    at: at(&["hollow", "only"]),
                },
                Edit::Remove {
                    at: element(&["listing"], 1),
                },
                Edit::Replace {
                    at: element(&["listing"], 2),
                    value: text("true"),
                },
                Edit::Create {
                    at: element(&["listing"], 3),
                    value: Value::Float(2.0),
                },
                Edit::Create {
                    at: at(&["nested", "zed"]),
                    value: map([("deep", Value::Null), ("empty", Value::List(vec![]))]),
                },
                Edit::Create {
                    at: at(&["fresh", "inner"]),
                    value: text("# not a comment"),
                },
            ],
        );
        assert_eq!(
            parsed(&output),
            map([
                ("alpha", text("meros")),
                ("owner", text("you")),
                (
                    "listing",
                    Value::List(vec![text("a"), text("true"), Value::Float(2.0)])
                ),
                (
                    "nested",
                    map([
                        ("keep", text("42")),
                        ("stamp", text("2001-12-14")),
                        ("ratio", Value::Float(1.5)),
                        ("big", Value::BigInteger("9223372036854775808".to_owned())),
                        ("odd", text("null")),
                        ("spaced", text(" lead")),
                        ("multi", text("one\ntwo")),
                        (
                            "zed",
                            map([("deep", Value::Null), ("empty", Value::List(vec![]))])
                        ),
                    ]),
                ),
                ("hollow", map([])),
                ("fresh", map([("inner", text("# not a comment"))])),
            ]),
        );
        let position = |key: &str| output.find(key).unwrap();
        for (before, after) in [
            ("alpha", "owner"),
            ("owner", "listing"),
            ("listing", "nested"),
            ("nested", "hollow"),
            ("hollow", "fresh"),
            ("multi", "zed"),
        ] {
            assert!(
                position(before) < position(after),
                "{before} precedes {after} in {output}"
            );
        }

        let created = [Edit::Create {
            at: at(&["a", "b"]),
            value: Value::Integer(1),
        }];
        assert_eq!(
            parsed(&edited("", &created)),
            map([("a", map([("b", Value::Integer(1))]))])
        );
        for unfit in [
            Edit::Replace {
                at: at(&["missing", "x"]),
                value: Value::Integer(1),
            },
            Edit::Create {
                at: at(&["alpha", "x"]),
                value: Value::Integer(1),
            },
        ] {
            assert_eq!(
                format::edit(Format::Yaml, SOURCE.as_bytes(), &[unfit]),
                Err(FormatError::UnfitEdit),
            );
        }
    }

    #[test]
    fn edit_writes_plain_keys_back_plain_and_quotes_new_keys_as_needed() {
        assert_eq!(
            edited(
                "404: x\n0x1A: y\n~: z\ntrue: w\nresponses:\n  404: missing\ngone: 1\n",
                &[
                    Edit::Remove { at: at(&["gone"]) },
                    Edit::Create {
                        at: at(&["responses", "500"]),
                        value: text("failed"),
                    },
                ],
            ),
            "404: x\n0x1A: y\n~: z\ntrue: w\nresponses:\n  404: missing\n  \"500\": failed\n",
        );
    }

    #[test]
    fn edit_keeps_comments_trailing_quoted_scalars() {
        let created = [Edit::Create {
            at: at(&["zz"]),
            value: text("new"),
        }];
        for (source, expected) in [
            ("b: \"q\" # y\n", "b: \"q\" # y\nzz: new\n"),
            ("b: 'q' # y\n", "b: 'q' # y\nzz: new\n"),
            ("l:\n  - \"q\" # y\n", "l:\n  - \"q\" # y\nzz: new\n"),
            (
                "b: \"a # \\\" b\" # y\n",
                "b: \"a # \\\" b\" # y\nzz: new\n",
            ),
            ("b: 'it''s # x' # y\n", "b: 'it''s # x' # y\nzz: new\n"),
        ] {
            assert_eq!(edited(source, &created), expected, "{source:?}");
        }
        let document = format::parse(Format::Yaml, b"l:\n  - \"q\" # y\n").unwrap();
        assert!(document.commented.contains(&at(&["l"])));
    }

    #[test]
    fn edit_replacing_a_compound_value_keeps_the_comments_inside_it() {
        let steps = Value::List(vec![
            map([("uses", text("actions/checkout@bbb"))]),
            map([("run", text("new"))]),
            map([("run", text("extra"))]),
        ]);
        assert_eq!(
            edited(
                "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@aaa # v4.3.0\n      - run: old # old step\n",
                &[Edit::Replace {
                    at: at(&["jobs", "gate", "steps"]),
                    value: steps,
                }],
            ),
            "jobs:\n  gate:\n    steps:\n      # check out\n      - uses: actions/checkout@bbb # v4.3.0\n      - run: new # old step\n      - run: extra\n",
        );

        assert_eq!(
            edited(
                "server:\n  # the port\n  port: 80\n  # legacy\n  old: true\n",
                &[Edit::Replace {
                    at: at(&["server"]),
                    value: map([("port", Value::Integer(81)), ("host", text("x"))]),
                }],
            ),
            "server:\n  # the port\n  port: 81\n  # legacy\n  host: x\n",
        );

        assert_eq!(
            edited(
                "l:\n  - a # pin a\n  - b # pin b\n",
                &[Edit::Replace {
                    at: at(&["l"]),
                    value: Value::List(vec![text("b"), text("a")]),
                }],
            ),
            "l:\n  - b # pin b\n  - a # pin a\n",
        );

        assert_eq!(
            edited(
                "l:\n  - a # pin a\nz: 1\n",
                &[Edit::Replace {
                    at: at(&["l"]),
                    value: text("flat"),
                }],
            ),
            "# pin a\nl: flat\nz: 1\n",
        );
    }

    #[test]
    fn parse_notes_the_comments_beside_each_value() {
        let document = format::parse(
            Format::Yaml,
            b"steps:\n  # check out\n  - uses: a@1 # v1\n    with:\n      depth: 1\n  - run: x\n  # stray\nl:\n  - b #pin\n",
        )
        .unwrap();
        let notes = |above: &[&str], trailing: Option<&str>, loose: &[&str]| Notes {
            above: above.iter().map(|line| (*line).to_owned()).collect(),
            trailing: trailing.map(str::to_owned),
            loose: loose.iter().map(|line| (*line).to_owned()).collect(),
        };
        assert_eq!(
            document.notes,
            BTreeMap::from([
                (element(&["steps"], 0), notes(&["check out"], None, &[])),
                (
                    [element(&["steps"], 0), at(&["uses"])].concat(),
                    notes(&[], Some("v1"), &[])
                ),
                (at(&["l"]), notes(&["stray"], None, &[])),
                (element(&["l"], 0), notes(&[], Some("pin"), &[])),
            ])
        );
        let leading = format::parse(Format::Yaml, b"# the name\nname: x\n").unwrap();
        assert_eq!(
            leading.notes,
            BTreeMap::from([(at(&["name"]), notes(&["the name"], None, &[]))]),
            "a comment above the first key is the key's"
        );
    }

    #[test]
    fn edit_takes_out_and_puts_in_comments_beside_values() {
        let uses = [element(&["steps"], 0), at(&["uses"])].concat();
        let comment = |at: &[Step], slot, text: &str| Edit::Comment {
            at: at.to_vec(),
            slot,
            text: text.to_owned(),
        };
        let uncomment = |at: &[Step], slot, text: &str| Edit::Uncomment {
            at: at.to_vec(),
            slot,
            text: text.to_owned(),
        };
        let source = "steps:\n  # mine\n  - uses: a@1 # v1\n";
        assert_eq!(
            edited(
                source,
                &[
                    uncomment(&uses, Slot::Trailing, "v1"),
                    comment(&uses, Slot::Trailing, "v2"),
                    comment(&element(&["steps"], 0), Slot::Above, "check out"),
                ],
            ),
            "steps:\n  # mine\n  # check out\n  - uses: a@1 # v2\n",
        );
        assert_eq!(
            edited(source, &[comment(&uses, Slot::Trailing, "v2")]),
            source,
            "a held trailing comment stays",
        );
        assert_eq!(
            edited(
                source,
                &[uncomment(&element(&["steps"], 0), Slot::Above, "mine")]
            ),
            "steps:\n  - uses: a@1 # v1\n",
        );
    }

    #[test]
    fn parse_refuses_keys_equal_under_the_core_schema() {
        for source in [
            "0x1A: a\n26: b\n",
            "~: a\nnull: b\n",
            "true: a\nTrue: b\n",
            "m: {1e3: a, 1000.0: b}\n",
            "\"404\": a\n404: b\n",
        ] {
            assert_eq!(
                format::parse(Format::Yaml, source.as_bytes()).err(),
                Some(FormatError::UnsupportedYaml(YamlFeature::DuplicateKey)),
                "{source:?}",
            );
        }
    }

    #[test]
    fn edit_keeps_the_source_text_of_untouched_scalars() {
        let created = [Edit::Create {
            at: at(&["zz"]),
            value: text("new"),
        }];
        for (source, expected) in [
            ("on: yes\nn: 1_000\n", "on: yes\nn: 1_000\nzz: new\n"),
            (
                "l: [\"a\", 'b', 0x1F]\n",
                "l: [\"a\", 'b', 0x1F]\nzz: new\n",
            ),
            ("s: \"one\n  two\"\n", "s: \"one\n  two\"\nzz: new\n"),
            (
                "steps:\n- run: | # build\n    make\n      all\n\n    done\n- run: >-\n    a\n    b\n",
                "steps:\n- run: | # build\n    make\n      all\n\n    done\n- run: >-\n    a\n    b\nzz: new\n",
            ),
            ("k: |+\n  x\n\nl: 1\n", "k: |+\n  x\n\nl: 1\nzz: new\n"),
            ("k: |2\n    x\n", "k: |2\n    x\nzz: new\n"),
        ] {
            let written = edited(source, &created);
            assert_eq!(written, expected, "{source:?}");
            let mut held = parsed(source);
            if let Value::Map(members) = &mut held {
                members.insert("zz".to_owned(), text("new"));
            }
            assert_eq!(parsed(&written), held, "{source:?}");
        }
    }

    #[test]
    fn edit_keeps_the_source_text_of_equal_scalars_in_a_replaced_value() {
        assert_eq!(
            edited(
                "m:\n  a: 'x'\n  b: |\n    text\n",
                &[Edit::Replace {
                    at: at(&["m"]),
                    value: map([("a", text("x")), ("b", text("text\n")), ("c", text("new"))]),
                }],
            ),
            "m:\n  a: 'x'\n  b: |\n    text\n  c: new\n",
        );
    }

    fn create(at: Vec<Step>, value: Value) -> Edit {
        Edit::Create { at, value }
    }

    fn replace(at: Vec<Step>, value: Value) -> Edit {
        Edit::Replace { at, value }
    }

    fn remove(at: Vec<Step>) -> Edit {
        Edit::Remove { at }
    }

    #[test]
    fn edit_leaves_every_line_it_does_not_name() {
        let source = r#"---
# the gate
name:   "CI"

on:
  push: { branches: [ main, "release/**" ] }   # both
  pull_request:

jobs:
    gate:
        runs-on: 'ubuntu-latest'

        strategy:
            matrix:
                os: [linux,
                     macos]   # no windows
        steps:
        - uses: actions/checkout@aaa   #v4

        # the checks
        - run: |
            cargo test

            cargo clippy
"#;
        let steps = |index, key: &str| {
            [
                element(&["jobs", "gate", "steps"], index),
                vec![Step::Key(key.to_owned())],
            ]
            .concat()
        };
        let written = edited(
            source,
            &[
                replace(steps(0, "uses"), text("actions/checkout@bbb")),
                create(element(&["on", "push", "branches"], 2), text("next")),
                create(
                    at(&["jobs", "gate", "permissions", "contents"]),
                    text("read"),
                ),
                create(
                    at(&["jobs", "docs", "needs"]),
                    Value::List(vec![text("gate")]),
                ),
            ],
        );
        assert_eq!(
            written,
            source
                .replace("@aaa", "@bbb")
                .replace(r#""release/**" ]"#, r#""release/**", next ]"#)
                + "        permissions:
            contents: read
    docs:
        needs:
        - gate
"
        );
        assert_eq!(
            edited(&source.replace('\n', "\r\n"), &[remove(at(&["name"]))]),
            source.replace("name:   \"CI\"\n", "").replace('\n', "\r\n"),
        );
    }

    #[test]
    fn edit_takes_every_form_yaml_writes_an_entry_in() {
        let one = || Value::Integer(1);
        let inner = |key: &str| [element(&["a"], 0), at(&[key])].concat();
        let comment = |at, slot| Edit::Comment {
            at,
            slot,
            text: "c".to_owned(),
        };
        for (source, edits, written) in [
            (
                "? a\n: b # x\nc: 1\n",
                vec![replace(at(&["a"]), one())],
                "a: 1 # x\nc: 1\n",
            ),
            (
                "? a\n: b # x\nc: 1\n",
                vec![remove(at(&["a"]))],
                "# x\nc: 1\n",
            ),
            ("? a\n", vec![replace(at(&["a"]), one())], "a: 1\n"),
            (
                "a:\nb:   # x\nc:\n",
                vec![
                    replace(at(&["b"]), one()),
                    replace(at(&["c"]), Value::List(vec![one()])),
                    remove(at(&["a"])),
                ],
                "b: 1   # x\nc:\n  - 1\n",
            ),
            (
                "a: {b, c: }\n",
                vec![
                    replace(at(&["a", "b"]), one()),
                    replace(at(&["a", "c"]), one()),
                ],
                "a: {b: 1, c: 1 }\n",
            ),
            (
                "a: [b: 1, c]\n",
                vec![create(inner("d"), one())],
                "a: [{b: 1, d: 1}, c]\n",
            ),
            (
                "a: [ # x\n  ]\n",
                vec![create(element(&["a"], 0), one())],
                "a: [ # x\n  1]\n",
            ),
            ("{}\n", vec![create(at(&["b"]), one())], "b: 1\n"),
            (
                "a: 1\n...\n",
                vec![create(at(&["b"]), one())],
                "a: 1\nb: 1\n...\n",
            ),
            (
                "a: |\n  x",
                vec![create(at(&["b"]), one())],
                "a: |\n  x\nb: 1\n",
            ),
            (
                "a: |\n  x\n\n\nb: >- # y\n  t\n",
                vec![replace(at(&["a"]), one()), replace(at(&["b"]), one())],
                "a: 1\n\n\nb: 1 # y\n",
            ),
            (
                "a: \"x\n  y\" # z\n",
                vec![replace(at(&["a"]), Value::List(vec![one()]))],
                "a: # z\n  - 1\n",
            ),
            (
                "a:\n  - b: 1\n    c: 2\n",
                vec![comment(inner("b"), Slot::Above)],
                "a:\n  -\n    # c\n    b: 1\n    c: 2\n",
            ),
            (
                "a:\n  - b: 1\n    c: 2\n",
                vec![comment(element(&["a"], 0), Slot::Trailing)],
                "a:\n  - # c\n    b: 1\n    c: 2\n",
            ),
            (
                "a:\n  - b: 1\n    c: 2\n",
                vec![remove(inner("b"))],
                "a:\n  - c: 2\n",
            ),
            (
                "a:\n  - b: 1 # x\n    c: 2\n",
                vec![remove(inner("b"))],
                "a:\n  -\n    # x\n    c: 2\n",
            ),
            (
                "a:\n  - b: 1 # x\n",
                vec![remove(inner("b"))],
                "a:\n  - {} # x\n",
            ),
            (
                "a: # h\n  # y\n  b: 1 # x\nz: 1\n",
                vec![remove(at(&["a", "b"]))],
                "a: {} # h\n  # y\n  # x\nz: 1\n",
            ),
        ] {
            assert_eq!(edited(source, &edits), written, "{source}");
        }
    }
}
