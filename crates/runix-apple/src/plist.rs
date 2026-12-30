//! Property lists, as Apple's tools write them: the old text format (a `project.pbxproj`,
//! a `.strings`) and XML (`Info.plist`, `.entitlements`, `.stringsdict`), each value with
//! its line.

use crate::xml;

/// A value, and the line it starts at.
#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub line: usize,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// A string, a number or a date, as it is written.
    Text(String),
    Bool(bool),
    Array(Vec<Value>),
    /// In the order of the file, a key given twice included, with the line of each.
    Dict(Vec<Entry>),
    Data,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    pub line: usize,
    pub value: Value,
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries()
            .iter()
            .find(|e| e.key == key)
            .map(|e| &e.value)
    }

    pub fn entries(&self) -> &[Entry] {
        match &self.what {
            What::Dict(entries) => entries,
            _ => &[],
        }
    }

    pub fn items(&self) -> &[Value] {
        match &self.what {
            What::Array(items) => items,
            _ => &[],
        }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.what {
            What::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The text of a key, if it is one.
    pub fn say(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::text)
    }

    /// True, in any of the ways Apple's tools take it.
    pub fn yes(&self) -> bool {
        match &self.what {
            What::Bool(yes) => *yes,
            What::Text(text) => matches!(text.as_str(), "YES" | "true" | "1"),
            _ => false,
        }
    }
}

/// Why a file is not read, and where.
pub type Wrong = (usize, String);

/// The text of a file: UTF-8, or UTF-16 as the old `.strings` are.
pub fn decoded(bytes: &[u8]) -> Result<String, Wrong> {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|b| unit(*b)).collect();
        String::from_utf16(&units).map_err(|_| (1, "it is not UTF-16".to_owned()))
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        [b'b', b'p', b'l', b'i', b's', b't', ..] => Err((1, "it is in the binary format".into())),
        _ => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            String::from_utf8(bytes.to_vec()).map_err(|e| {
                let before = &bytes[..e.utf8_error().valid_up_to()];
                let line = 1 + before.iter().filter(|b| **b == b'\n').count();
                (line, "it is not UTF-8".into())
            })
        }
    }
}

/// A property list, in either format.
pub fn parse(bytes: &[u8]) -> Result<Value, Wrong> {
    let text = decoded(bytes)?;
    if text.trim_start().starts_with('<') && !text.trim_start().starts_with("<<") {
        of_xml(&text)
    } else {
        let mut old = Old::of(&text);
        old.blanks()?;
        let value = old.value(0)?;
        old.blanks()?;
        match old.peek() {
            None => Ok(value),
            Some(c) => Err((old.line, format!("`{c}` after its end"))),
        }
    }
}

/// The pairs of a `.strings` file: a dictionary without its braces.
pub fn strings(bytes: &[u8]) -> Result<Value, Wrong> {
    let text = decoded(bytes)?;
    if text.trim_start().starts_with("<?xml") || text.trim_start().starts_with("<plist") {
        return of_xml(&text);
    }
    let mut old = Old::of(&text);
    old.blanks()?;
    if old.peek() == Some('{') {
        return old.value(0);
    }
    Ok(Value {
        line: 1,
        what: What::Dict(old.pairs(None, 0)?),
    })
}

const DEEPEST: usize = 100;

fn of_xml(text: &str) -> Result<Value, Wrong> {
    let root = xml::parse(text)?;
    if root.name != "plist" {
        return Err((
            root.line,
            format!("`<{}>` is not a property list", root.name),
        ));
    }
    let Some(first) = root.children.first() else {
        return Err((root.line, "it is empty".into()));
    };
    of_element(first)
}

fn of_element(element: &xml::Element) -> Result<Value, Wrong> {
    let line = element.line;
    let what = match element.name.as_str() {
        "string" | "integer" | "real" | "date" => What::Text(element.text.clone()),
        "true" => What::Bool(true),
        "false" => What::Bool(false),
        "data" => What::Data,
        "array" => {
            let items: Result<_, _> = element.children.iter().map(of_element).collect();
            What::Array(items?)
        }
        "dict" => {
            let mut entries = Vec::new();
            let mut children = element.children.iter();
            while let Some(key) = children.next() {
                if key.name != "key" {
                    return Err((key.line, format!("`<{}>` where a key is due", key.name)));
                }
                let Some(value) = children.next().filter(|v| v.name != "key") else {
                    return Err((key.line, format!("the key `{}` has no value", key.text)));
                };
                entries.push(Entry {
                    key: key.text.clone(),
                    line: key.line,
                    value: of_element(value)?,
                });
            }
            What::Dict(entries)
        }
        other => return Err((line, format!("`<{other}>` is no value of a property list"))),
    };
    Ok(Value { line, what })
}

/// The old text format.
struct Old<'a> {
    rest: std::iter::Peekable<std::str::Chars<'a>>,
    line: usize,
}

impl<'a> Old<'a> {
    fn of(text: &'a str) -> Old<'a> {
        Old {
            rest: text.chars().peekable(),
            line: 1,
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.rest.peek().copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.rest.next();
        if c == Some('\n') {
            self.line += 1;
        }
        c
    }

    /// The blanks and the comments.
    fn blanks(&mut self) -> Result<(), Wrong> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.next();
                }
                Some('/') => {
                    let mut ahead = self.rest.clone();
                    ahead.next();
                    match ahead.peek() {
                        Some('/') => while !matches!(self.next(), None | Some('\n')) {},
                        Some('*') => {
                            let begun = self.line;
                            self.next();
                            self.next();
                            let mut last = ' ';
                            loop {
                                match self.next() {
                                    Some('/') if last == '*' => break,
                                    Some(c) => last = c,
                                    None => return Err((begun, "a comment is not closed".into())),
                                }
                            }
                        }
                        // A path, without quotes.
                        _ => return Ok(()),
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, Wrong> {
        let line = self.line;
        if depth > DEEPEST {
            return Err((line, "its values are too deep".into()));
        }
        let what = match self.peek() {
            Some('{') => {
                self.next();
                What::Dict(self.pairs(Some('}'), depth + 1)?)
            }
            Some('(') => {
                self.next();
                let mut items = Vec::new();
                loop {
                    self.blanks()?;
                    match self.peek() {
                        Some(')') => {
                            self.next();
                            break;
                        }
                        None => return Err((line, "a list is not closed".into())),
                        _ => {}
                    }
                    items.push(self.value(depth + 1)?);
                    self.blanks()?;
                    match self.peek() {
                        Some(',') => {
                            self.next();
                        }
                        Some(')') => {}
                        other => return Err(self.unexpected(other, "`,` or `)`")),
                    }
                }
                What::Array(items)
            }
            Some('<') if self.is_data() => {
                while !matches!(self.next(), None | Some('>')) {}
                What::Data
            }
            _ => What::Text(self.word()?),
        };
        Ok(Value { line, what })
    }

    /// Bytes, as `<0fbd 77>`, not the mark of a merge left undone.
    fn is_data(&self) -> bool {
        let inside = self.rest.clone().skip(1);
        (inside.take_while(|c| *c != '>')).all(|c| c.is_ascii_hexdigit() || c.is_whitespace())
    }

    /// `key = value;`, up to `end`.
    fn pairs(&mut self, end: Option<char>, depth: usize) -> Result<Vec<Entry>, Wrong> {
        let begun = self.line;
        let mut out = Vec::new();
        loop {
            self.blanks()?;
            let line = self.line;
            match (self.peek(), end) {
                (Some(c), Some(end)) if c == end => {
                    self.next();
                    return Ok(out);
                }
                (None, None) => return Ok(out),
                (None, Some(_)) => return Err((begun, "a dictionary is not closed".into())),
                _ => {}
            }
            let key = self.word()?;
            self.blanks()?;
            let value = match self.peek() {
                Some('=') => {
                    self.next();
                    self.blanks()?;
                    self.value(depth)?
                }
                // A `.strings` may name a key alone, which is its own text.
                Some(';') if end.is_none() => Value {
                    line,
                    what: What::Text(key.clone()),
                },
                other => return Err(self.unexpected(other, &format!("`=` after `{key}`"))),
            };
            self.blanks()?;
            match self.peek() {
                Some(';') => {
                    self.next();
                }
                other => {
                    let wrong = self.unexpected(other, &format!("`;` after the value of `{key}`"));
                    return Err((line, wrong.1));
                }
            }
            out.push(Entry { key, line, value });
        }
    }

    fn unexpected(&self, found: Option<char>, due: &str) -> Wrong {
        let found = found.map_or("its end".to_owned(), |c| format!("`{c}`"));
        (self.line, format!("{found} where {due} is due"))
    }

    /// A string, between quotes or not.
    fn word(&mut self) -> Result<String, Wrong> {
        let begun = self.line;
        let mut out = String::new();
        if let Some(quote @ ('"' | '\'')) = self.peek() {
            self.next();
            loop {
                match self.next() {
                    Some(c) if c == quote => return Ok(out),
                    Some('\\') => self.escaped(&mut out),
                    Some(c) => out.push(c),
                    None => return Err((begun, "a text between quotes is not closed".into())),
                }
            }
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || "_$/:.-+@~".contains(c) || !c.is_ascii() {
                out.push(c);
                self.next();
            } else {
                break;
            }
        }
        if out.is_empty() {
            let found = self.peek();
            return Err(self.unexpected(found, "a value"));
        }
        Ok(out)
    }

    /// What follows a `\`.
    fn escaped(&mut self, out: &mut String) {
        match self.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('U' | 'u') => {
                let mut unit = 0;
                for _ in 0..4 {
                    let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) else {
                        break;
                    };
                    unit = unit * 16 + digit;
                    self.next();
                }
                out.push(char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_a_project_is_read_with_its_lines() {
        let value = parse(
            b"// !$*UTF8*$!\n{\n\tarchiveVersion = 1;\n\tobjects = {\n/* Begin */\n\t\t13B0 /* a.m in Sources */ = {isa = PBXBuildFile; path = ../a-b/$X; };\n\t\tE = {\"A[sdk=iphoneos*]\" = \"say \\\"hi\\\"\\n\"; list = (one, \"two three\", ); empty = \"\"; };\n\t};\n}\n",
        )
        .unwrap();
        let objects = value.get("objects").unwrap();
        let file = &objects.entries()[0];
        assert_eq!((file.key.as_str(), file.line), ("13B0", 6));
        assert_eq!(file.value.say("path"), Some("../a-b/$X"));
        let other = &objects.entries()[1].value;
        assert_eq!(other.say("A[sdk=iphoneos*]"), Some("say \"hi\"\n"));
        assert_eq!(other.get("list").unwrap().items().len(), 2);
        assert_eq!(other.say("empty"), Some(""));
    }

    #[test]
    fn what_is_wrong_is_said_with_its_line() {
        let wrong = |text: &str| parse(text.as_bytes()).unwrap_err();
        assert_eq!(wrong("{\n a = 1;\n b = 2\n c = 3;\n}").0, 3);
        assert_eq!(wrong("{\n a = (1, 2;\n}").0, 2);
        assert_eq!(wrong("{\n<<<<<<< HEAD\n a = 1;\n}").0, 2);
        assert_eq!(wrong("{\n a = \"b;\n}\n").0, 2);
        assert_eq!(wrong("{").1, "a dictionary is not closed");
        assert!(wrong(&"(".repeat(100_000)).1.contains("too deep"));
        assert!(wrong("bplist00").1.contains("binary"));
    }

    #[test]
    fn xml_and_strings_are_read() {
        let xml = parse(
            b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n<key>A</key>\n<true/>\n<key>B</key>\n<array><string>x &amp; y</string><integer>3</integer></array>\n</dict>\n</plist>\n",
        )
        .unwrap();
        assert!(xml.get("A").unwrap().yes());
        assert_eq!(xml.get("B").unwrap().items()[0].text(), Some("x & y"));
        assert_eq!(xml.entries()[1].line, 7);
        assert_eq!(
            parse(b"<plist><dict><key>A</key></dict></plist>")
                .unwrap_err()
                .1,
            "the key `A` has no value"
        );
        let mut wide = vec![0xff, 0xfe];
        for unit in "/* c */\n\"a b\" = \"\\U00e9 %@\";\nalone;\n".encode_utf16() {
            wide.extend(unit.to_le_bytes());
        }
        let pairs = strings(&wide).unwrap();
        assert_eq!(pairs.say("a b"), Some("é %@"));
        assert_eq!(
            (pairs.say("alone"), pairs.entries()[1].line),
            (Some("alone"), 3)
        );
    }
}
