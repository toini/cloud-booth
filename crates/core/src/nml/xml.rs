//! A minimal element tree over quick-xml: just enough `XDocument` to port the
//! NML readers line by line (elements and attributes; text is never read).

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use super::NmlError;

#[derive(Debug, Default)]
pub(crate) struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
}

impl Element {
    /// `(string?)element.Attribute(name)`.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// `element.Element(name)`: the first child of that name.
    pub fn element(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    /// `element.Elements(name)`: every child of that name, in order.
    pub fn elements<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// `element.Descendants(name)`: every element of that name below this one, in document order.
    pub fn descendants<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        for child in &self.children {
            if child.name == name {
                out.push(child);
            }
            child.descendants(name, out);
        }
    }
}

/// `XDocument.Parse(text).Root`.
pub(crate) fn parse(text: &str) -> Result<Element, NmlError> {
    let mut reader = Reader::from_str(text);
    let config = reader.config_mut();
    config.expand_empty_elements = true;
    config.check_end_names = true;

    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                if root.is_some() && stack.is_empty() {
                    return Err(NmlError::Xml("more than one root element".into()));
                }
                stack.push(element_of(&start)?);
            }
            Ok(Event::End(_)) => {
                let done = stack
                    .pop()
                    .ok_or_else(|| NmlError::Xml("unbalanced end tag".into()))?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(done),
                    None => root = Some(done),
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => return Err(NmlError::Xml(e.to_string())),
        }
    }
    if !stack.is_empty() {
        return Err(NmlError::Xml("unexpected end of document".into()));
    }
    root.ok_or(NmlError::MissingRoot)
}

fn element_of(start: &BytesStart<'_>) -> Result<Element, NmlError> {
    let name = utf8(start.name().as_ref())?.to_owned();
    let mut attrs = Vec::new();
    for attr in start.attributes() {
        let attr = attr.map_err(|e| NmlError::Xml(e.to_string()))?;
        let key = utf8(attr.key.as_ref())?.to_owned();
        attrs.push((key, attribute_value(utf8(&attr.value)?)?));
    }
    Ok(Element {
        name,
        attrs,
        children: Vec::new(),
    })
}

/// XML attribute-value normalisation, as `XDocument` applies it: a literal line
/// break or tab becomes a space, while one written as a character reference stays.
fn attribute_value(raw: &str) -> Result<String, NmlError> {
    let spaced = raw.replace("\r\n", " ").replace(['\r', '\n', '\t'], " ");
    quick_xml::escape::unescape(&spaced)
        .map(std::borrow::Cow::into_owned)
        .map_err(|e| NmlError::Xml(e.to_string()))
}

fn utf8(bytes: &[u8]) -> Result<&str, NmlError> {
    std::str::from_utf8(bytes).map_err(|_| NmlError::InvalidUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_elements_attributes_and_character_references() {
        let root = parse("<A X=\"Caf&#xE9;&#10;b\tc\"><B/><C><B N=\"1\"/></C></A>").unwrap();
        assert_eq!(root.attr("X"), Some("Café\nb c"));
        assert_eq!(root.elements("B").count(), 1);
        let mut all = Vec::new();
        root.descendants("B", &mut all);
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].attr("N"), Some("1"));
    }

    #[test]
    fn malformed_documents_are_errors() {
        assert!(parse("<A><B></A>").is_err());
        assert!(parse("<A/><B/>").is_err());
        assert!(parse("").is_err());
        assert!(parse("<A X=\"&bogus;\"/>").is_err());
    }
}
