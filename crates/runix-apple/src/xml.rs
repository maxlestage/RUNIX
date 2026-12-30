//! An XML file as a tree, each element with its line.

use quick_xml::events::{BytesStart, Event};

/// An element.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    pub name: String,
    pub line: usize,
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    pub fn attribute(&self, name: &str) -> Option<&str> {
        (self.attributes.iter())
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Every element under this one of that name, however deep.
    pub fn all<'a>(&'a self, name: &str) -> Vec<&'a Element> {
        let mut out = Vec::new();
        let mut next = vec![self];
        while let Some(at) = next.pop() {
            if at.name == name {
                out.push(at);
            }
            next.extend(at.children.iter().rev());
        }
        out
    }
}

/// How deep the elements of a file may go: a real one goes to ten or so.
const DEEPEST: usize = 200;

/// The element of the whole file, or the line where it cannot be read, and why.
pub fn parse(text: &str) -> Result<Element, (usize, String)> {
    let mut reader = quick_xml::Reader::from_str(text);
    let mut lines = Lines::of(text);
    // The elements open, the outermost first.
    let mut open: Vec<Element> = vec![Element::default()];
    loop {
        let at = usize::try_from(reader.buffer_position()).unwrap_or(0);
        let event = reader.read_event();
        // What begins an element may follow blanks.
        let blanks = text
            .get(at..)
            .map_or(0, |rest| rest.len() - rest.trim_start().len());
        let line = lines.line(at + blanks);
        let event = event.map_err(|e| (line, e.to_string()))?;
        let last = open.len() - 1;
        match event {
            Event::Start(tag) => {
                if open.len() > DEEPEST {
                    return Err((line, "its elements are too deep".into()));
                }
                open.push(element(&tag, line)?);
            }
            Event::Empty(tag) => open[last].children.push(element(&tag, line)?),
            Event::End(_) => {
                if last == 0 {
                    return Err((line, "an element ends that did not begin".into()));
                }
                let ended = open.pop().unwrap_or_default();
                open[last - 1].children.push(ended);
            }
            Event::Text(text) => open[last].text.push_str(&text.xml10_content()),
            Event::CData(text) => open[last].text.push_str(&text.xml10_content()),
            Event::GeneralRef(entity) => {
                let whole = format!("&{};", entity.xml10_content());
                let said = quick_xml::escape::unescape(&whole);
                let said = said.map_err(|_| (line, format!("`{whole}` is not known")))?;
                open[last].text.push_str(&said);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if let Some(left) = open.get(1) {
        return Err((left.line, format!("`<{}>` is not closed", left.name)));
    }
    let whole = open.pop().unwrap_or_default();
    (whole.children.into_iter().next()).ok_or((1, "no element in it".into()))
}

fn element(tag: &BytesStart, line: usize) -> Result<Element, (usize, String)> {
    let mut attributes = Vec::new();
    for attribute in tag.attributes() {
        let attribute = attribute.map_err(|e| (line, e.to_string()))?;
        let value = (attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0))
            .map_err(|e| (line, e.to_string()))?;
        attributes.push((attribute.key.as_ref().to_owned(), value.into_owned()));
    }
    Ok(Element {
        name: tag.name().as_ref().to_owned(),
        line,
        attributes,
        ..Element::default()
    })
}

/// The lines of a text, asked in order.
pub struct Lines<'a> {
    bytes: &'a [u8],
    at: usize,
    line: usize,
}

impl<'a> Lines<'a> {
    pub fn of(text: &'a str) -> Lines<'a> {
        Lines {
            bytes: text.as_bytes(),
            at: 0,
            line: 1,
        }
    }

    /// The line of a byte, never before the last one asked.
    pub fn line(&mut self, at: usize) -> usize {
        let to = at.min(self.bytes.len());
        if to > self.at {
            let passed = &self.bytes[self.at..to];
            self.line += passed.iter().filter(|b| **b == b'\n').count();
            self.at = to;
        }
        self.line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_a_tree_with_its_lines() {
        let root = parse(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE x>\n<a>\n  <b c=\"1 &amp; 2\"/>\n  <d>x &lt; <![CDATA[<y>]]></d>\n</a>\n",
        )
        .unwrap();
        assert_eq!((root.name.as_str(), root.line), ("a", 3));
        let b = &root.children[0];
        assert_eq!((b.line, b.attribute("c")), (4, Some("1 & 2")));
        assert_eq!(root.all("d")[0].text, "x < <y>");
        assert_eq!(parse("<a>\n<b>\n</a>").unwrap_err().0, 3);
        assert!(parse("").is_err() && parse("<a>").is_err() && parse("</a>").is_err());
        assert!(parse(&"<a>".repeat(100_000)).is_err());
    }
}
