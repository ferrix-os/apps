//! A TOML v1.0 reader of ferrgate's own (`docs/CONFIG.md` §5.1 rule 1),
//! bounded before it allocates.
//!
//! It reads what a configuration needs, strictly: tables, arrays of tables,
//! dotted keys, bare and quoted keys, basic and literal strings, decimal
//! integers, booleans, arrays (over several lines, with comments) and inline
//! tables. What TOML has beside that -- floats, dates and times, multi-line
//! strings, hex, octal and binary integers -- is refused by name rather than
//! half-read: no key of the schema takes one. Every refusal says its line
//! and column.
//!
//! Tables follow TOML's rules strictly, or more strictly: a key or a table
//! is defined once; an inline table is closed; a table made by dotted keys is
//! extended only by dotted keys, and one named by a header only under it.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// The largest file.
pub const MOST_BYTES: usize = 1_048_576;
/// The deepest nesting of tables and arrays.
pub const MOST_DEPTH: usize = 8;
/// The longest key.
pub const MOST_KEY: usize = 128;
/// The longest string.
pub const MOST_STRING: usize = 65_536;
/// The most items of one array.
pub const MOST_ITEMS: usize = 4096;

/// Why a file is refused, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    /// Its line, from 1.
    pub line: u32,
    /// Its column, from 1, in bytes.
    pub column: u32,
    /// What is wrong.
    pub what: &'static str,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.what)
    }
}

/// How a table came to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Made {
    /// The document's root.
    Root,
    /// On the way to a header's table, not named by one yet.
    Implicit,
    /// Named by a header, `[a]`, or an element of `[[a]]`.
    Header,
    /// Made by a dotted key, `a.b = 1`.
    Dotted,
    /// Written inline, `{ ... }`: closed.
    Inline,
}

/// A value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A string.
    String(String),
    /// A decimal integer.
    Integer(i64),
    /// A boolean.
    Boolean(bool),
    /// An array of values.
    Array(Vec<Item>),
    /// A table.
    Table(Table),
    /// An array of tables, `[[a]]`.
    Tables(Vec<Table>),
}

/// A value and the line it was written on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The value.
    pub value: Value,
    /// Its line, from 1.
    pub line: u32,
}

/// A table: its keys in the order written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    entries: Vec<(String, Item)>,
    made: Made,
    /// The line it was opened on.
    pub line: u32,
}

impl Table {
    fn new(made: Made, line: u32) -> Table {
        Table {
            entries: Vec::new(),
            made,
            line,
        }
    }

    /// The item at `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Item> {
        self.entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, item)| item)
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Item> {
        self.entries
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, item)| item)
    }

    /// Its keys and items, in the order written.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Item)> {
        self.entries
            .iter()
            .map(|(name, item)| (name.as_str(), item))
    }
}

/// A reader over a file's bytes.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    line: u32,
    column: u32,
}

/// Whether `byte` is a bare key's.
const fn is_bare(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

impl Reader<'_> {
    fn error(&self, what: &'static str) -> Error {
        Error {
            line: self.line,
            column: self.column,
            what,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn peek_at(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.at.saturating_add(ahead)).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at = self.at.saturating_add(1);
        if byte == b'\n' {
            self.line = self.line.saturating_add(1);
            self.column = 1;
        } else {
            self.column = self.column.saturating_add(1);
        }
        Some(byte)
    }

    fn spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.bump();
        }
    }

    /// A comment, if one starts here, to the end of its line.
    fn comment(&mut self) -> Result<(), Error> {
        if self.peek() != Some(b'#') {
            return Ok(());
        }
        while let Some(byte) = self.peek() {
            if byte == b'\n' || byte == b'\r' {
                return Ok(());
            }
            if (byte < 0x20 && byte != b'\t') || byte == 0x7F {
                return Err(self.error("a control character in a comment"));
            }
            self.bump();
        }
        Ok(())
    }

    /// The end of a line: spaces, a comment, a newline or the end.
    fn end_of_line(&mut self) -> Result<(), Error> {
        self.spaces();
        self.comment()?;
        self.newline()
    }

    fn newline(&mut self) -> Result<(), Error> {
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => {
                self.bump();
                Ok(())
            }
            Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                self.bump();
                self.bump();
                Ok(())
            }
            Some(_) => Err(self.error("expected the end of the line")),
        }
    }

    /// Spaces, comments and newlines, inside an array.
    fn blank(&mut self) -> Result<(), Error> {
        loop {
            self.spaces();
            self.comment()?;
            match self.peek() {
                Some(b'\n' | b'\r') => self.newline()?,
                _ => return Ok(()),
            }
        }
    }

    /// A simple key: bare, basic-quoted or literal-quoted.
    fn simple_key(&mut self) -> Result<String, Error> {
        let key = match self.peek() {
            Some(b'"') => self.basic_string()?,
            Some(b'\'') => self.literal_string()?,
            Some(byte) if is_bare(byte) => {
                let mut key = String::new();
                while let Some(byte) = self.peek().filter(|&byte| is_bare(byte)) {
                    if key.len() >= MOST_KEY {
                        return Err(self.error("a key longer than 128 bytes"));
                    }
                    key.push(char::from(byte));
                    self.bump();
                }
                key
            }
            _ => return Err(self.error("expected a key")),
        };
        if key.len() > MOST_KEY {
            return Err(self.error("a key longer than 128 bytes"));
        }
        Ok(key)
    }

    /// A dotted key.
    fn key(&mut self) -> Result<Vec<String>, Error> {
        let mut parts = Vec::new();
        loop {
            self.spaces();
            if parts.len() >= MOST_DEPTH {
                return Err(self.error("a key nested deeper than 8"));
            }
            parts.push(self.simple_key()?);
            self.spaces();
            if self.peek() != Some(b'.') {
                return Ok(parts);
            }
            self.bump();
        }
    }

    /// A string's next character, refused if it is a control.
    fn string_char(&mut self, out: &mut String, ch: char) -> Result<(), Error> {
        if out.len() >= MOST_STRING {
            return Err(self.error("a string longer than 64 KiB"));
        }
        if (ch < ' ' && ch != '\t') || ch == '\u{7f}' {
            return Err(self.error("a control character in a string"));
        }
        out.push(ch);
        Ok(())
    }

    /// The UTF-8 character starting here.
    fn char(&mut self) -> Result<char, Error> {
        let rest = self.bytes.get(self.at..).unwrap_or(&[]);
        let length = match rest.first() {
            Some(0x00..=0x7F) => 1,
            Some(0xC0..=0xDF) => 2,
            Some(0xE0..=0xEF) => 3,
            Some(0xF0..=0xF7) => 4,
            _ => return Err(self.error("not UTF-8")),
        };
        let text = rest
            .get(..length)
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .ok_or_else(|| self.error("not UTF-8"))?;
        let ch = text.chars().next().ok_or_else(|| self.error("not UTF-8"))?;
        for _ in 0..length {
            self.bump();
        }
        Ok(ch)
    }

    /// `"..."`, with its escapes.
    fn basic_string(&mut self) -> Result<String, Error> {
        self.bump();
        if self.peek() == Some(b'"') && self.peek_at(1) == Some(b'"') {
            return Err(self.error("multi-line strings are not taken"));
        }
        let mut out = String::new();
        loop {
            match self.peek() {
                None | Some(b'\n' | b'\r') => return Err(self.error("a string not closed")),
                Some(b'"') => {
                    self.bump();
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.bump();
                    let ch = self.escape()?;
                    self.string_char(&mut out, ch)?;
                }
                Some(_) => {
                    let ch = self.char()?;
                    self.string_char(&mut out, ch)?;
                }
            }
        }
    }

    /// The character an escape stands for.
    fn escape(&mut self) -> Result<char, Error> {
        let digits = match self.bump() {
            Some(b'b') => return Ok('\u{8}'),
            Some(b't') => return Ok('\t'),
            Some(b'n') => return Ok('\n'),
            Some(b'f') => return Ok('\u{c}'),
            Some(b'r') => return Ok('\r'),
            Some(b'"') => return Ok('"'),
            Some(b'\\') => return Ok('\\'),
            Some(b'u') => 4,
            Some(b'U') => 8,
            _ => return Err(self.error("an escape TOML does not have")),
        };
        let mut value: u32 = 0;
        for _ in 0..digits {
            let digit = self
                .bump()
                .and_then(|byte| char::from(byte).to_digit(16))
                .ok_or_else(|| self.error("a \\u escape needs hex digits"))?;
            value = value
                .checked_mul(16)
                .and_then(|value| value.checked_add(digit))
                .ok_or_else(|| self.error("a \\u escape too large"))?;
        }
        char::from_u32(value).ok_or_else(|| self.error("a \\u escape that is no character"))
    }

    /// `'...'`, as written.
    fn literal_string(&mut self) -> Result<String, Error> {
        self.bump();
        if self.peek() == Some(b'\'') && self.peek_at(1) == Some(b'\'') {
            return Err(self.error("multi-line strings are not taken"));
        }
        let mut out = String::new();
        loop {
            match self.peek() {
                None | Some(b'\n' | b'\r') => return Err(self.error("a string not closed")),
                Some(b'\'') => {
                    self.bump();
                    return Ok(out);
                }
                Some(_) => {
                    let ch = self.char()?;
                    self.string_char(&mut out, ch)?;
                }
            }
        }
    }

    /// A decimal integer, a boolean, or what is refused by name.
    fn scalar(&mut self) -> Result<Value, Error> {
        let start = self.at;
        while let Some(byte) = self.peek() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'_' | b'.' | b':') {
                self.bump();
            } else {
                break;
            }
        }
        let word = self.bytes.get(start..self.at).unwrap_or(&[]);
        match word {
            b"true" => return Ok(Value::Boolean(true)),
            b"false" => return Ok(Value::Boolean(false)),
            b"" => return Err(self.error("expected a value")),
            _ => {}
        }
        let (negative, digits) = match word {
            [b'-', rest @ ..] => (true, rest),
            [b'+', rest @ ..] => (false, rest),
            _ => (false, word),
        };
        let numeric = digits.first().is_some_and(u8::is_ascii_digit);
        if (numeric
            && digits
                .iter()
                .any(|&byte| matches!(byte, b'.' | b':' | b'e' | b'E' | b'-' | b'T')))
            || digits.starts_with(b"inf")
            || digits.starts_with(b"nan")
        {
            return Err(self.error("floats, dates and times are not taken"));
        }
        if digits.starts_with(b"0x") || digits.starts_with(b"0o") || digits.starts_with(b"0b") {
            return Err(self.error("only decimal integers are taken"));
        }
        let good = !digits.is_empty()
            && digits.first().is_some_and(u8::is_ascii_digit)
            && digits.last().is_some_and(u8::is_ascii_digit)
            && !digits.windows(2).any(|pair| pair == b"__")
            && digits
                .iter()
                .all(|&byte| byte.is_ascii_digit() || byte == b'_')
            && !(digits.len() > 1 && digits.first() == Some(&b'0'));
        if !good {
            return Err(self.error("not a value TOML has"));
        }
        let mut value: i64 = 0;
        for &byte in digits.iter().filter(|&&byte| byte != b'_') {
            let digit = i64::from(byte.wrapping_sub(b'0'));
            value = value
                .checked_mul(10)
                .and_then(|value| {
                    if negative {
                        value.checked_sub(digit)
                    } else {
                        value.checked_add(digit)
                    }
                })
                .ok_or_else(|| self.error("an integer out of range"))?;
        }
        Ok(Value::Integer(value))
    }

    /// A value at nesting `depth`.
    fn value(&mut self, depth: usize) -> Result<Item, Error> {
        if depth > MOST_DEPTH {
            return Err(self.error("a value nested deeper than 8"));
        }
        let line = self.line;
        let value = match self.peek() {
            Some(b'"') => Value::String(self.basic_string()?),
            Some(b'\'') => Value::String(self.literal_string()?),
            Some(b'[') => self.array(depth)?,
            Some(b'{') => Value::Table(self.inline_table(depth)?),
            _ => self.scalar()?,
        };
        Ok(Item { value, line })
    }

    fn array(&mut self, depth: usize) -> Result<Value, Error> {
        self.bump();
        let mut items = Vec::new();
        loop {
            self.blank()?;
            if self.peek() == Some(b']') {
                self.bump();
                return Ok(Value::Array(items));
            }
            if items.len() >= MOST_ITEMS {
                return Err(self.error("an array of more than 4096 items"));
            }
            items.push(self.value(depth.saturating_add(1))?);
            self.blank()?;
            match self.peek() {
                Some(b',') => {
                    self.bump();
                }
                Some(b']') => {}
                _ => return Err(self.error("expected , or ] in an array")),
            }
        }
    }

    fn inline_table(&mut self, depth: usize) -> Result<Table, Error> {
        let mut table = Table::new(Made::Inline, self.line);
        self.bump();
        self.spaces();
        if self.peek() == Some(b'}') {
            self.bump();
            return Ok(table);
        }
        loop {
            let key = self.key()?;
            if self.bump() != Some(b'=') {
                return Err(self.error("expected = after a key"));
            }
            self.spaces();
            let item = self.value(depth.saturating_add(key.len()))?;
            insert(&mut table, &key, item, self)?;
            self.spaces();
            match self.bump() {
                Some(b',') => self.spaces(),
                Some(b'}') => {
                    table.made = Made::Inline;
                    return Ok(table);
                }
                _ => return Err(self.error("expected , or } in an inline table")),
            }
        }
    }
}

/// Put `item` at dotted `key` under `table`, making the dotted tables on the
/// way.
fn insert(table: &mut Table, key: &[String], item: Item, reader: &Reader<'_>) -> Result<(), Error> {
    let Some((last, path)) = key.split_last() else {
        return Err(reader.error("expected a key"));
    };
    let mut here = table;
    for part in path {
        if here.get(part).is_none() {
            here.entries.push((
                part.clone(),
                Item {
                    value: Value::Table(Table::new(Made::Dotted, item.line)),
                    line: item.line,
                },
            ));
        }
        here = match here.get_mut(part).map(|item| &mut item.value) {
            Some(Value::Table(next)) if next.made == Made::Dotted => next,
            _ => return Err(reader.error("a dotted key into a table defined elsewhere")),
        };
    }
    if here.get(last).is_some() {
        return Err(reader.error("a key defined twice"));
    }
    here.entries.push((last.clone(), item));
    Ok(())
}

/// Walk `path` from `root` for a header, making implicit tables, into the
/// last element of an array of tables on the way.
fn walk<'t>(
    root: &'t mut Table,
    path: &[String],
    reader: &Reader<'_>,
) -> Result<&'t mut Table, Error> {
    let mut here = root;
    for part in path {
        if here.get(part).is_none() {
            here.entries.push((
                part.clone(),
                Item {
                    value: Value::Table(Table::new(Made::Implicit, reader.line)),
                    line: reader.line,
                },
            ));
        }
        here = match here.get_mut(part).map(|item| &mut item.value) {
            Some(Value::Table(next)) if next.made != Made::Inline => next,
            Some(Value::Tables(tables)) => tables
                .last_mut()
                .ok_or_else(|| reader.error("an empty array of tables"))?,
            _ => return Err(reader.error("a header through a value that is not a table")),
        };
    }
    Ok(here)
}

/// Read a whole file.
///
/// # Errors
///
/// The first thing wrong in it, with its line and column.
pub fn parse(text: &str) -> Result<Table, Error> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
        line: 1,
        column: 1,
    };
    if text.len() > MOST_BYTES {
        return Err(reader.error("a file larger than 1 MiB"));
    }
    let mut root = Table::new(Made::Root, 1);
    // The current table: a path from the root, through the last element of
    // each array of tables on it.
    let mut current: Vec<String> = Vec::new();
    loop {
        reader.spaces();
        match reader.peek() {
            None => return Ok(root),
            Some(b'#' | b'\n' | b'\r') => reader.end_of_line()?,
            Some(b'[') => {
                reader.bump();
                let array = reader.peek() == Some(b'[');
                if array {
                    reader.bump();
                }
                let path = reader.key()?;
                if reader.bump() != Some(b']') || (array && reader.bump() != Some(b']')) {
                    return Err(reader.error("expected ] after a table's name"));
                }
                header(&mut root, &path, array, &reader)?;
                reader.end_of_line()?;
                current = path;
            }
            Some(_) => {
                let key = reader.key()?;
                if reader.bump() != Some(b'=') {
                    return Err(reader.error("expected = after a key"));
                }
                reader.spaces();
                let depth = current.len().saturating_add(key.len());
                let item = reader.value(depth)?;
                let table = walk(&mut root, &current, &reader)?;
                insert(table, &key, item, &reader)?;
                reader.end_of_line()?;
            }
        }
    }
}

/// Open the table `[path]` or a new element of `[[path]]`.
fn header(
    root: &mut Table,
    path: &[String],
    array: bool,
    reader: &Reader<'_>,
) -> Result<(), Error> {
    let Some((last, parent)) = path.split_last() else {
        return Err(reader.error("expected a table's name"));
    };
    let parent = walk(root, parent, reader)?;
    let fresh = Table::new(Made::Header, reader.line);
    match (parent.get_mut(last).map(|item| &mut item.value), array) {
        (None, false) => parent.entries.push((
            last.clone(),
            Item {
                value: Value::Table(fresh),
                line: reader.line,
            },
        )),
        (None, true) => parent.entries.push((
            last.clone(),
            Item {
                value: Value::Tables(alloc::vec![fresh]),
                line: reader.line,
            },
        )),
        (Some(Value::Table(table)), false) if table.made == Made::Implicit => {
            table.made = Made::Header;
        }
        (Some(Value::Tables(tables)), true) => {
            if tables.len() >= MOST_ITEMS {
                return Err(reader.error("an array of more than 4096 tables"));
            }
            tables.push(fresh);
        }
        _ => return Err(reader.error("a table defined twice")),
    }
    Ok(())
}
