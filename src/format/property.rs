//! Any value replaced by any other, in documents of every format and style.

use std::collections::BTreeMap;
use std::fmt::Write;

use super::{Document, Edit, Format, Notes, Step, edit, parse};
use crate::comment::Slot;
use crate::locate::value_at;
use crate::value::Value;

const FORMATS: [Format; 3] = [Format::Toml, Format::Json, Format::Yaml];

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % sides
    }

    fn scalar(&mut self) -> Value {
        match self.roll(6) {
            5 => Value::String("one\ntwo\n".to_owned()),
            0 => Value::Integer(i64::try_from(self.roll(3)).unwrap()),
            1 => Value::Boolean(true),
            2 => Value::String("two words: # no comment".to_owned()),
            _ => Value::String(["a", "b", "c", "--flag"][self.roll(4)].to_owned()),
        }
    }

    fn value(&mut self, depth: usize) -> Value {
        match self.roll(if depth == 0 { 1 } else { 4 }) {
            0 | 1 => self.scalar(),
            2 => Value::List((0..self.roll(4)).map(|_| self.value(depth - 1)).collect()),
            _ => self.map(depth - 1),
        }
    }

    fn map(&mut self, depth: usize) -> Value {
        Value::Map(
            (0..self.roll(4))
                .map(|_| {
                    let key = ["k", "l", "m", "n o"][self.roll(4)].to_owned();
                    (key, self.value(depth))
                })
                .collect(),
        )
    }

    fn changed(&mut self, value: &Value) -> Value {
        if self.roll(8) == 0 {
            return self.value(2);
        }
        match value {
            Value::Map(members) => {
                let mut members: BTreeMap<String, Value> = members
                    .iter()
                    .filter(|_| self.roll(6) > 0)
                    .map(|(key, member)| (key.clone(), member.clone()))
                    .collect();
                for member in members.values_mut() {
                    if self.roll(2) == 0 {
                        *member = self.changed(member);
                    }
                }
                if self.roll(3) == 0 {
                    members.insert("new".to_owned(), self.value(2));
                }
                Value::Map(members)
            }
            Value::List(elements) => {
                let mut elements: Vec<Value> = elements
                    .iter()
                    .filter(|_| self.roll(5) > 0)
                    .cloned()
                    .collect();
                if self.roll(3) == 0 {
                    elements.reverse();
                }
                for element in &mut elements {
                    if self.roll(4) == 0 {
                        *element = self.changed(element);
                    }
                }
                if self.roll(2) == 0 {
                    let place = self.roll(elements.len() + 1);
                    elements.insert(place, self.value(2));
                }
                Value::List(elements)
            }
            _ => self.scalar(),
        }
    }
}

/// Writes a document by hand: blank lines, comments, lists on one line or over several, and
/// any indentation.
struct Hand<'a> {
    dice: &'a mut Dice,
    format: Format,
    comments: usize,
}

impl Hand<'_> {
    fn comment(&mut self) -> String {
        if self.dice.roll(4) > 0 {
            return String::new();
        }
        self.comments += 1;
        let marker = match self.format {
            Format::Json => "//",
            Format::Toml | Format::Yaml => "#",
        };
        format!(" {marker} h{}", self.comments)
    }

    fn between(&mut self, pad: &str) -> String {
        let blank = ["", "", "\n"][self.dice.roll(3)];
        match self.comment().trim() {
            "" => blank.to_owned(),
            comment => format!("{blank}{pad}{comment}\n"),
        }
    }

    fn key(&mut self, key: &str) -> String {
        let quoted = self.format == Format::Json || key.contains(' ');
        if quoted || self.dice.roll(4) == 0 {
            format!("\"{key}\"")
        } else {
            key.to_owned()
        }
    }

    fn scalar(&mut self, value: &Value) -> String {
        match value {
            Value::String(text) if self.format == Format::Yaml && !text.contains([':', '\n']) => {
                match self.dice.roll(3) {
                    0 => format!("'{text}'"),
                    1 => text.clone(),
                    _ => format!("\"{text}\""),
                }
            }
            Value::String(text) => format!("{text:?}"),
            Value::Integer(integer) => integer.to_string(),
            Value::Boolean(boolean) => boolean.to_string(),
            _ => unreachable!("only scalars"),
        }
    }

    fn bracketed(&mut self, value: &Value, pad: &str, lines: bool) -> String {
        let (open, close) = match value {
            Value::Map(_) => ("{", "}"),
            Value::List(_) => ("[", "]"),
            _ => return self.scalar(value),
        };
        let lines = lines && !(self.format == Format::Toml && open == "{");
        let lines = lines && self.dice.roll(2) == 0;
        let inner = format!("{pad}{}", ["  ", "    "][self.dice.roll(2)]);
        let entries: Vec<String> = match value {
            Value::Map(members) => members
                .iter()
                .map(|(key, member)| {
                    let equals = if self.format == Format::Toml {
                        " = "
                    } else {
                        ": "
                    };
                    let key = self.key(key);
                    format!("{key}{equals}{}", self.bracketed(member, &inner, lines))
                })
                .collect(),
            Value::List(elements) => elements
                .iter()
                .map(|element| self.bracketed(element, &inner, lines))
                .collect(),
            _ => Vec::new(),
        };
        if !lines {
            let space = ["", " "][self.dice.roll(2)];
            return format!("{open}{space}{}{space}{close}", entries.join(", "));
        }
        let trailing = self.dice.roll(2) == 0;
        let mut text = format!("{open}{}\n", self.comment());
        let count = entries.len();
        for (index, entry) in entries.into_iter().enumerate() {
            let comma = if trailing || index + 1 < count {
                ","
            } else {
                ""
            };
            text.push_str(&self.between(&inner));
            let _ = writeln!(text, "{inner}{entry}{comma}{}", self.comment());
        }
        text.push_str(&self.between(&inner));
        format!("{text}{pad}{close}")
    }

    fn lines(&mut self, value: &Value, pad: &str) -> String {
        let entries: Vec<(String, &Value)> = match value {
            Value::Map(members) => members
                .iter()
                .map(|(key, member)| (format!("{}:", self.key(key)), member))
                .collect(),
            Value::List(elements) => elements
                .iter()
                .map(|element| ("-".to_owned(), element))
                .collect(),
            _ => unreachable!("only containers"),
        };
        let mut text = String::new();
        for (head, value) in entries {
            text.push_str(&self.between(pad));
            if let Value::String(string) = value
                && let Some((one, two)) = string.trim_end().split_once('\n')
                && self.dice.roll(2) == 0
            {
                let (comment, blank) = (self.comment(), ["", "\n"][self.dice.roll(2)]);
                let _ = write!(
                    text,
                    "{pad}{head} |{comment}\n{pad}  {one}\n{pad}  {two}\n{blank}"
                );
                continue;
            }
            let empty = match value {
                Value::Map(members) => members.is_empty(),
                Value::List(elements) => elements.is_empty(),
                _ => true,
            };
            if empty || self.dice.roll(4) == 0 {
                let value = self.bracketed(value, &format!("{pad}  "), true);
                let _ = writeln!(text, "{pad}{head} {value}{}", self.comment());
                continue;
            }
            let indents: &[&str] = match (&*head, value) {
                ("-", _) => &["  "],
                (_, Value::List(_)) => &["", "  ", "    "],
                _ => &["  ", "    "],
            };
            let inner = format!("{pad}{}", indents[self.dice.roll(indents.len())]);
            let nested = self.lines(value, &inner);
            let compact = nested
                .strip_prefix(&inner)
                .filter(|nested| head == "-" && !nested.starts_with(['#', '\n']));
            if let Some(nested) = compact {
                let _ = write!(text, "{pad}- {nested}");
            } else {
                let _ = write!(text, "{pad}{head}{}\n{nested}", self.comment());
            }
        }
        text
    }

    fn document(&mut self, members: &BTreeMap<String, Value>) -> String {
        let whole = Value::Map(members.clone());
        let text = match self.format {
            Format::Json => format!("{}\n", self.bracketed(&whole, "", true)),
            Format::Yaml if self.dice.roll(8) == 0 => {
                format!("{}\n", self.bracketed(&whole, "", true))
            }
            Format::Yaml => {
                let start = ["", "---\n", "# top\n---\n"][self.dice.roll(3)];
                format!("{start}{}", self.lines(&whole, ""))
            }
            Format::Toml => {
                let mut text = String::new();
                for (key, member) in members {
                    let (key, above) = (self.key(key), self.between(""));
                    let member = self.bracketed(member, "", true);
                    let _ = writeln!(text, "{above}{key} = {member}{}", self.comment());
                }
                text
            }
        };
        match self.dice.roll(6) {
            0 => text.trim_end().to_owned(),
            1 if self.format == Format::Yaml => text.replace('\n', "\r\n"),
            _ => text,
        }
    }
}

fn positions(value: &Value, at: &[Step]) -> Vec<Vec<Step>> {
    let children: Vec<(Step, &Value)> = match value {
        Value::Map(members) => members
            .iter()
            .map(|(key, member)| (Step::Key(key.clone()), member))
            .collect(),
        Value::List(elements) => elements
            .iter()
            .enumerate()
            .map(|(index, element)| (Step::Index(index), element))
            .collect(),
        _ => Vec::new(),
    };
    let mut found = vec![at.to_vec()];
    for (step, child) in children {
        found.extend(positions(child, &[at, &[step]].concat()));
    }
    found
}

fn texts(document: &Document) -> Vec<String> {
    let mut texts: Vec<String> = document
        .remarks(&[])
        .map(|remark| remark.text.to_owned())
        .collect();
    texts.sort();
    texts
}

#[test]
fn replacing_any_value_by_another_writes_it_and_keeps_every_comment() {
    let mut dice = Dice(0x2545_f491_4f6c_dd1d);
    for round in 0..500 {
        let held = Value::Map(BTreeMap::from([
            ("a".to_owned(), dice.map(3)),
            ("b".to_owned(), dice.value(3)),
            ("z".to_owned(), Value::Integer(0)),
        ]));
        let Value::Map(members) = &held else {
            unreachable!()
        };
        let creates: Vec<Edit> = members
            .iter()
            .map(|(key, member)| Edit::Create {
                at: vec![Step::Key(key.clone())],
                value: member.clone(),
            })
            .collect();
        let comments: Vec<Edit> = positions(&held, &[])
            .into_iter()
            .skip(1)
            .enumerate()
            .filter_map(|(number, at)| {
                let slot = *[Slot::Above, Slot::Trailing].get(dice.roll(6))?;
                let text = format!("c{number}");
                Some(Edit::Comment { at, slot, text })
            })
            .collect();
        let value = match dice.changed(&held) {
            Value::Map(members) => Value::Map(members),
            _ => held.clone(),
        };
        for format in FORMATS {
            let source = edit(format, b"", &[creates.clone(), comments.clone()].concat());
            let hand = Hand {
                dice: &mut dice,
                format,
                comments: 0,
            }
            .document(members);
            for source in [source.unwrap(), hand.into_bytes()] {
                check(format, &source, &held, &value, round);
                check_one_line(format, &source, &held, &mut dice);
            }
        }
    }
}

/// Another scalar in the place of one leaves every other line as it is.
fn check_one_line(format: Format, source: &[u8], held: &Value, dice: &mut Dice) {
    let on_line = |value: &Value| match value {
        Value::Map(_) | Value::List(_) => false,
        Value::String(text) => !text.contains('\n'),
        _ => true,
    };
    let scalars: Vec<Vec<Step>> = positions(held, &[])
        .into_iter()
        .filter(|at| value_at(held, at).is_some_and(on_line))
        .collect();
    let replace = Edit::Replace {
        at: scalars[dice.roll(scalars.len())].clone(),
        value: Value::Float(1.5),
    };
    let before = String::from_utf8(source.to_vec()).unwrap();
    let after = String::from_utf8(edit(format, source, &[replace]).unwrap()).unwrap();
    let lines = |text: &'_ str| text.trim_end().split('\n').map(str::to_owned).collect();
    let (old, new): (Vec<String>, Vec<String>) = (lines(&before), lines(&after));
    let changed = old.iter().zip(&new).filter(|(old, new)| old != new).count();
    let shown = format!("{format:?}\n{before}\n---\n{after}");
    assert_eq!((new.len(), changed), (old.len(), 1), "{shown}");
}

fn check(format: Format, source: &[u8], held: &Value, value: &Value, round: usize) {
    let text = String::from_utf8(source.to_vec()).unwrap();
    let read =
        parse(format, source).unwrap_or_else(|error| panic!("{round} {format:?} {error}\n{text}"));
    assert_eq!(read.value, *held, "{round} {format:?}\n{text}");
    let replace = Edit::Replace {
        at: Vec::new(),
        value: value.clone(),
    };
    let written = edit(format, source, &[replace])
        .unwrap_or_else(|error| panic!("{round} {format:?} {error}\n{text}\n{value:?}"));
    let after = String::from_utf8(written.clone()).unwrap();
    let shown = format!("{round} {format:?}\n{text}\n---\n{after}\n{value:?}");
    let reread = parse(format, &written).unwrap_or_else(|error| panic!("{error} {shown}"));
    assert_eq!(reread.value, *value, "{shown}");
    assert_eq!(texts(&reread), texts(&read), "{shown}");
}

#[test]
fn every_format_leaves_the_comments_on_the_same_entries() {
    let text = |text: &str| Value::String(text.to_owned());
    let table = |members: &[(&str, Value)]| {
        let members = members.iter().cloned();
        Value::Map(
            members
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    };
    let value = table(&[
        ("l", Value::List(["x", "c", "a", "d"].map(text).to_vec())),
        ("t", table(&[("k", text("new")), ("n", text("n"))])),
    ]);
    let key = |key: &str| Step::Key(key.to_owned());
    let notes = |above: &[&str], trailing: Option<&str>| Notes {
        above: above.iter().map(|text| (*text).to_owned()).collect(),
        trailing: trailing.map(str::to_owned),
        loose: Vec::new(),
    };
    let expected = BTreeMap::from([
        (vec![key("l"), Step::Index(1)], notes(&["on c"], None)),
        (vec![key("l"), Step::Index(2)], notes(&[], Some("on a"))),
        (vec![key("l"), Step::Index(3)], notes(&[], Some("on b"))),
        (vec![key("t"), key("k")], notes(&["on k", "in k"], None)),
        (vec![key("t"), key("n")], notes(&["on m"], None)),
    ]);
    for (format, source) in [
        (
            Format::Toml,
            r#"l = [
  "a", # on a
  "b", # on b
  # on c
  "c",
]
[t]
# on k
k = [
  1, # in k
]
m = 2 # on m
"#,
        ),
        (
            Format::Json,
            r#"{
  "l": [
    "a", // on a
    "b", // on b
    // on c
    "c"
  ],
  "t": {
    // on k
    "k": [
      1 // in k
    ],
    "m": 2 // on m
  }
}
"#,
        ),
        (
            Format::Yaml,
            r"l:
  - a # on a
  - b # on b
  # on c
  - c
t:
  # on k
  k:
    - 1 # in k
  m: 2 # on m
",
        ),
    ] {
        let replace = Edit::Replace {
            at: Vec::new(),
            value: value.clone(),
        };
        let written = edit(format, source.as_bytes(), &[replace]).unwrap();
        let read = parse(format, &written).unwrap();
        let written = String::from_utf8(written).unwrap();
        assert_eq!(read.value, value, "{written}");
        assert_eq!(read.notes, expected, "{written}");
    }
}
