//! Turns loosely typed API responses into flat string maps.
//!
//! Gelbooru-family sites disagree on almost everything: JSON arrays or
//! wrapped objects, numbers as numbers or strings, XML attributes or child
//! elements. Reading every record into `field -> text` lets one normalizer
//! handle all of them.

use std::collections::HashMap;

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::Value;

/// One record: field name to text value.
pub(crate) type RawRecord = HashMap<String, String>;

/// Records from a JSON document that is either an array of objects or an
/// object holding them under `key`. A missing `key` means no results.
///
/// String values are HTML-unescaped, because Gelbooru escapes tags and
/// sources (`&#039;`) inside JSON. Nested lists and objects are kept as
/// JSON text.
pub(crate) fn json_records(value: &Value, key: &str) -> Result<Vec<RawRecord>, String> {
    let items: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(map) => match map.get(key) {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.iter().collect(),
            Some(single @ Value::Object(_)) => vec![single],
            Some(other) => return Err(format!("`{key}` is not a list: {}", kind(other))),
        },
        other => return Err(format!("expected a list or object, got {}", kind(other))),
    };

    items
        .into_iter()
        .map(|item| match item {
            Value::Object(fields) => Ok(fields
                .iter()
                .filter_map(|(name, v)| scalar_text(v).map(|text| (name.clone(), text)))
                .collect()),
            other => Err(format!(
                "expected an object in the list, got {}",
                kind(other)
            )),
        })
        .collect()
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(html_unescape(s)),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        // Kept as JSON text, e.g. `tag_info`; normalizers parse it if needed.
        Value::Array(_) | Value::Object(_) => Some(value.to_string()),
        Value::Null => None,
    }
}

const fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// Decodes HTML entities; returns the input unchanged if it has a bad one.
pub(crate) fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    quick_xml::escape::unescape(s).map_or_else(|_| s.to_owned(), |c| c.into_owned())
}

/// Why an XML document gave no records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum XmlError {
    /// The site answered `<response success="false" reason="…"/>`.
    Refused(String),
    /// The document is not well-formed.
    Malformed(String),
}

/// Records from every `<element>` in `xml`. A record holds the element's
/// attributes and the text of its direct children, so both
/// `<post id="1" md5="…"/>` and `<post><id>1</id><md5>…</md5></post>` work.
/// See [`XmlError`] for failures.
pub(crate) fn xml_records(xml: &str, element: &str) -> Result<Vec<RawRecord>, XmlError> {
    let mut reader = Reader::from_str(xml);
    let mut records = Vec::new();
    let mut current: Option<RawRecord> = None;
    // Child element being read inside `current`, and its text so far.
    let mut child: Option<(String, String)> = None;

    loop {
        let event = reader
            .read_event()
            .map_err(|e| XmlError::Malformed(format!("bad XML: {e}")))?;
        match event {
            Event::Start(start) => {
                let name = local_name(&start);
                if name == "response" {
                    check_response(&start)?;
                }
                if name == element && current.is_none() {
                    current = Some(attributes(&start)?);
                } else if current.is_some() && child.is_none() {
                    child = Some((name, String::new()));
                }
            }
            Event::Empty(start) => {
                let name = local_name(&start);
                if name == "response" {
                    check_response(&start)?;
                }
                if name == element && current.is_none() {
                    records.push(attributes(&start)?);
                } else if let Some(record) = current.as_mut()
                    && child.is_none()
                {
                    record.insert(name, String::new());
                }
            }
            Event::Text(text) => {
                if let Some((_, buf)) = child.as_mut() {
                    buf.push_str(&text.xml10_content());
                }
            }
            Event::CData(data) => {
                if let Some((_, buf)) = child.as_mut() {
                    buf.push_str(&data.xml10_content());
                }
            }
            Event::GeneralRef(reference) => {
                if let Some((_, buf)) = child.as_mut() {
                    push_reference(buf, &reference);
                }
            }
            Event::End(end) => {
                let name = end.local_name().as_ref().to_owned();
                match (&mut current, child.take()) {
                    (Some(record), Some((child_name, text))) if child_name == name => {
                        record.insert(child_name, text.trim().to_owned());
                    }
                    (_, Some(other)) => child = Some(other),
                    (Some(_), None) if name == element => {
                        if let Some(record) = current.take() {
                            records.push(record);
                        }
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
    Ok(records)
}

fn local_name(start: &BytesStart<'_>) -> String {
    start.local_name().as_ref().to_owned()
}

fn attributes(start: &BytesStart<'_>) -> Result<RawRecord, XmlError> {
    let mut record = RawRecord::new();
    for attr in start.attributes() {
        let attr = attr.map_err(|e| XmlError::Malformed(format!("bad XML attribute: {e}")))?;
        let key = attr.key.local_name().as_ref().to_owned();
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|e| XmlError::Malformed(format!("bad XML attribute `{key}`: {e}")))?;
        record.insert(key, value.into_owned());
    }
    Ok(record)
}

/// `<response success="false" reason="…"/>` is how Gelbooru reports errors.
fn check_response(start: &BytesStart<'_>) -> Result<(), XmlError> {
    let attrs = attributes(start)?;
    if attrs.get("success").map(String::as_str) == Some("false") {
        let reason = attrs
            .get("reason")
            .cloned()
            .unwrap_or_else(|| "request failed".to_owned());
        return Err(XmlError::Refused(reason));
    }
    Ok(())
}

fn push_reference(buf: &mut String, reference: &BytesRef<'_>) {
    if let Ok(Some(c)) = reference.resolve_char_ref() {
        buf.push(c);
        return;
    }
    let name = reference.xml10_content();
    match name.as_ref() {
        "amp" => buf.push('&'),
        "lt" => buf.push('<'),
        "gt" => buf.push('>'),
        "quot" => buf.push('"'),
        "apos" => buf.push('\''),
        other => {
            buf.push('&');
            buf.push_str(other);
            buf.push(';');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_array_and_wrapped_object() {
        let bare: Value = serde_json::from_str(r#"[{"id":1,"tags":"a b","x":null}]"#).unwrap();
        let records = json_records(&bare, "post").unwrap();
        assert_eq!(records[0]["id"], "1");
        assert_eq!(records[0]["tags"], "a b");
        assert!(!records[0].contains_key("x"));

        let wrapped: Value =
            serde_json::from_str(r#"{"@attributes":{"count":1},"post":[{"id":"2"}]}"#).unwrap();
        assert_eq!(json_records(&wrapped, "post").unwrap()[0]["id"], "2");

        let empty: Value = serde_json::from_str(r#"{"@attributes":{"count":0}}"#).unwrap();
        assert!(json_records(&empty, "post").unwrap().is_empty());

        let single: Value = serde_json::from_str(r#"{"post":{"id":3}}"#).unwrap();
        assert_eq!(json_records(&single, "post").unwrap()[0]["id"], "3");
    }

    #[test]
    fn json_rejects_wrong_shapes() {
        let v: Value = serde_json::from_str(r#""hello""#).unwrap();
        assert!(json_records(&v, "post").is_err());
        let v: Value = serde_json::from_str(r#"[1, 2]"#).unwrap();
        assert!(json_records(&v, "post").is_err());
    }

    #[test]
    fn json_strings_are_html_unescaped() {
        let v: Value =
            serde_json::from_str(r#"[{"tags":"jeanne_d&#039;arc rock&amp;roll"}]"#).unwrap();
        assert_eq!(
            json_records(&v, "post").unwrap()[0]["tags"],
            "jeanne_d'arc rock&roll"
        );
        assert_eq!(html_unescape("a &bogus; b"), "a &bogus; b");
    }

    #[test]
    fn xml_attribute_style() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <posts count="2" offset="0">
              <post id="1" md5="aa" tags=" x y " rating="s"/>
              <post id="2" md5="bb" tags="d&amp;d"/>
            </posts>"#;
        let records = xml_records(xml, "post").unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["md5"], "aa");
        assert_eq!(records[1]["tags"], "d&d");
    }

    #[test]
    fn xml_child_element_style() {
        let xml = r#"<posts count="1"><post>
              <id>7</id><md5>cc</md5><tags>jeanne_d&#039;arc &amp; co</tags>
              <source><![CDATA[https://x.test/?a=1&b=2]]></source><empty/>
            </post></posts>"#;
        let records = xml_records(xml, "post").unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["id"], "7");
        assert_eq!(records[0]["tags"], "jeanne_d'arc & co");
        assert_eq!(records[0]["source"], "https://x.test/?a=1&b=2");
        assert_eq!(records[0]["empty"], "");
    }

    #[test]
    fn xml_error_response() {
        let xml = r#"<response success="false" reason="Missing authentication"/>"#;
        assert_eq!(
            xml_records(xml, "post").unwrap_err(),
            XmlError::Refused("Missing authentication".into())
        );
    }

    #[test]
    fn xml_without_matches_is_empty() {
        assert!(
            xml_records(r#"<posts count="0"/>"#, "post")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn broken_xml_is_an_error() {
        assert!(matches!(
            xml_records("<posts><post id=\"1\"></posts>", "post"),
            Err(XmlError::Malformed(_))
        ));
    }
}
