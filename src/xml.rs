//! Konwersja XML ⇄ drzewo `serde_json::Value`.
//!
//! Odwzorowanie (podobne do popularnego `xmltodict`):
//! - dokument to obiekt z jednym polem — elementem głównym: `<a/>` → `{"a": null}`,
//! - element z samym tekstem → tekst: `<a>x</a>` → `{"a": "x"}`,
//! - atrybuty → pola `@nazwa`, tekst obok atrybutów/dzieci → pole `#text`,
//! - powtarzające się elementy o tej samej nazwie → tablica.
//!
//! Komentarze, instrukcje przetwarzania i DOCTYPE są pomijane; kolejność
//! przeplatających się elementów o różnych nazwach (`<a/><b/><a/>`) nie jest
//! zachowywana — elementy o tej samej nazwie są grupowane.

use quick_xml::events::Event;
use quick_xml::Reader;
use serde_json::{Map, Value};

pub const ATTR_PREFIX: char = '@';
pub const TEXT_KEY: &str = "#text";

/// Sposób zapisu XML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XmlStyle {
    /// Wcięcia i nowe linie.
    pub pretty: bool,
    /// Nagłówek `<?xml version="1.0" encoding="UTF-8"?>`.
    pub declaration: bool,
}

impl XmlStyle {
    /// Styl odpowiadający istniejącemu tekstowi XML.
    pub fn like(text: &str) -> Self {
        Self {
            pretty: text.trim().contains('\n'),
            declaration: text.trim_start().starts_with("<?xml"),
        }
    }
}

impl Default for XmlStyle {
    fn default() -> Self {
        Self {
            pretty: true,
            declaration: true,
        }
    }
}

/// Czy tekst wygląda na XML (tania heurystyka, bez parsowania).
pub fn looks_like_xml(s: &str) -> bool {
    let t = s.trim();
    t.starts_with('<') && t.ends_with('>')
}

// ---------------------------------------------------------------------------
// Parsowanie

struct Frame {
    name: String,
    map: Map<String, Value>,
    text: String,
}

impl Frame {
    fn finish(self) -> Value {
        let text = self.text.trim();
        if self.map.is_empty() {
            if text.is_empty() {
                Value::Null
            } else {
                Value::String(text.to_owned())
            }
        } else {
            let mut map = self.map;
            if !text.is_empty() {
                map.insert(TEXT_KEY.to_owned(), Value::String(text.to_owned()));
            }
            Value::Object(map)
        }
    }
}

fn insert_child(map: &mut Map<String, Value>, name: String, value: Value) {
    match map.get_mut(&name) {
        // Wartości elementów nigdy nie są tablicami, więc tablica oznacza powtórzenia.
        Some(Value::Array(items)) => items.push(value),
        Some(existing) => {
            let first = std::mem::take(existing);
            *existing = Value::Array(vec![first, value]);
        }
        None => {
            map.insert(name, value);
        }
    }
}

fn start_frame(e: &quick_xml::events::BytesStart) -> Result<Frame, String> {
    let name = String::from(e.name().as_ref());
    let mut map = Map::new();
    for attr in e.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        let key = String::from(attr.key.as_ref());
        let value = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| e.to_string())?;
        map.insert(format!("{ATTR_PREFIX}{key}"), Value::String(value.into_owned()));
    }
    Ok(Frame {
        name,
        map,
        text: String::new(),
    })
}

/// Parsuje dokument XML do drzewa.
pub fn parse(input: &str) -> Result<Value, String> {
    parse_inner(input.trim_start_matches('\u{feff}')).map_err(|e| format!("Niepoprawny XML: {e}"))
}

fn parse_inner(input: &str) -> Result<Value, String> {
    let mut reader = Reader::from_str(input);
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Value> = None;

    let mut close = |frame: Frame, stack: &mut Vec<Frame>| -> Result<(), String> {
        let name = frame.name.clone();
        let value = frame.finish();
        match stack.last_mut() {
            Some(parent) => insert_child(&mut parent.map, name, value),
            None if root.is_none() => {
                let mut doc = Map::new();
                doc.insert(name, value);
                root = Some(Value::Object(doc));
            }
            None => return Err("więcej niż jeden element główny".to_owned()),
        }
        Ok(())
    };

    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => stack.push(start_frame(&e)?),
            Event::Empty(e) => {
                let frame = start_frame(&e)?;
                close(frame, &mut stack)?;
            }
            Event::End(_) => {
                let frame = stack.pop().ok_or("nieoczekiwany znacznik zamykający")?;
                close(frame, &mut stack)?;
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.xml10_content());
                } else if !t.xml10_content().trim().is_empty() {
                    return Err("tekst poza elementem głównym".to_owned());
                }
            }
            Event::CData(c) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&c.into_inner());
                }
            }
            Event::GeneralRef(r) => {
                let Some(top) = stack.last_mut() else {
                    continue;
                };
                if r.is_char_ref() {
                    let ch = r.resolve_char_ref().map_err(|e| e.to_string())?;
                    if let Some(ch) = ch {
                        top.text.push(ch);
                    }
                } else {
                    let raw = format!("&{};", r.into_inner());
                    // Encje predefiniowane (&amp; &lt; …) — pozostałe zostają dosłownie.
                    match quick_xml::escape::unescape(&raw) {
                        Ok(s) => top.text.push_str(&s),
                        Err(_) => top.text.push_str(&raw),
                    }
                }
            }
            Event::Eof => break,
            // Deklaracja, komentarze, PI, DOCTYPE — pomijane.
            _ => {}
        }
    }

    if let Some(open) = stack.last() {
        return Err(format!("niezamknięty element <{}>", open.name));
    }
    root.ok_or_else(|| "brak elementu głównego".to_owned())
}

// ---------------------------------------------------------------------------
// Zapis

/// Zamienia drzewo na tekst XML.
pub fn to_string(root: &Value, style: XmlStyle) -> Result<String, String> {
    const ROOT_ERR: &str = "Aby zapisać jako XML, korzeń musi być obiektem z dokładnie \
                            jednym polem — elementem głównym";
    let Value::Object(doc) = root else {
        return Err(ROOT_ERR.to_owned());
    };
    let mut entries = doc.iter();
    let (Some((name, value)), None) = (entries.next(), entries.next()) else {
        return Err(ROOT_ERR.to_owned());
    };
    if name.starts_with(ATTR_PREFIX) || name == TEXT_KEY || value.is_array() {
        return Err(ROOT_ERR.to_owned());
    }

    let mut out = String::new();
    if style.declaration {
        out.push_str(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
        if style.pretty {
            out.push('\n');
        }
    }
    write_element(&mut out, name, value, 0, style.pretty)?;
    Ok(out)
}

fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid_first = chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == ':');
    let valid_rest = chars.all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    if valid_first && valid_rest {
        Ok(())
    } else {
        Err(format!("„{name}” nie jest poprawną nazwą XML"))
    }
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some(String::new()),
        _ => None,
    }
}

fn write_element(
    out: &mut String,
    name: &str,
    value: &Value,
    depth: usize,
    pretty: bool,
) -> Result<(), String> {
    use quick_xml::escape::escape;

    check_name(name)?;
    let indent = if pretty { "  ".repeat(depth) } else { String::new() };
    let nl = if pretty { "\n" } else { "" };

    match value {
        // Tablica = powtórzony element.
        Value::Array(items) => {
            for item in items {
                write_element(out, name, item, depth, pretty)?;
            }
        }
        Value::Null => out.push_str(&format!("{indent}<{name}/>{nl}")),
        Value::Object(map) => {
            let mut attrs = String::new();
            let mut text = None;
            let mut children = Vec::new();
            for (key, v) in map {
                if let Some(attr) = key.strip_prefix(ATTR_PREFIX) {
                    check_name(attr)?;
                    let value = scalar_text(v)
                        .ok_or_else(|| format!("Atrybut „{key}” musi mieć wartość prostą"))?;
                    attrs.push_str(&format!(" {attr}=\"{}\"", escape(value.as_str())));
                } else if key == TEXT_KEY {
                    text = Some(
                        scalar_text(v)
                            .ok_or_else(|| format!("Pole „{TEXT_KEY}” musi mieć wartość prostą"))?,
                    );
                } else {
                    children.push((key, v));
                }
            }

            match (children.is_empty(), text) {
                (true, None) => out.push_str(&format!("{indent}<{name}{attrs}/>{nl}")),
                (true, Some(t)) => out.push_str(&format!(
                    "{indent}<{name}{attrs}>{}</{name}>{nl}",
                    escape(t.as_str())
                )),
                (false, text) => {
                    out.push_str(&format!("{indent}<{name}{attrs}>{nl}"));
                    if let Some(t) = text {
                        let inner = if pretty { "  ".repeat(depth + 1) } else { String::new() };
                        out.push_str(&format!("{inner}{}{nl}", escape(t.as_str())));
                    }
                    for (key, v) in children {
                        write_element(out, key, v, depth + 1, pretty)?;
                    }
                    out.push_str(&format!("{indent}</{name}>{nl}"));
                }
            }
        }
        scalar => {
            let text = scalar_text(scalar).unwrap_or_default();
            out.push_str(&format!("{indent}<{name}>{}</{name}>{nl}", escape(text.as_str())));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_structure() {
        let v = parse(
            r#"<?xml version="1.0"?>
            <!-- komentarz -->
            <lib id="7" xmlns:x="urn:x">
              <book lang="pl">Lalka &amp; inne</book>
              <book><![CDATA[<surowe>]]></book>
              <x:empty/>
              <n>&#65;&#x42;</n>
              mieszany
            </lib>"#,
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"lib": {
                "@id": "7",
                "@xmlns:x": "urn:x",
                "book": [{"@lang": "pl", "#text": "Lalka & inne"}, "<surowe>"],
                "x:empty": null,
                "n": "AB",
                "#text": "mieszany"
            }})
        );
    }

    #[test]
    fn roundtrip() {
        let src = r#"<a k="1 &lt; 2"><b>x</b><b/><c>t &amp; u</c></a>"#;
        let v = parse(src).unwrap();
        let compact = XmlStyle { pretty: false, declaration: false };
        assert_eq!(to_string(&v, compact).unwrap(), src.replace("<b/>", "<b/>"));
        let pretty = to_string(&v, XmlStyle::default()).unwrap();
        assert_eq!(parse(&pretty).unwrap(), v);
        assert!(pretty.starts_with("<?xml"));
    }

    #[test]
    fn errors() {
        assert!(parse("<a><b></a>").is_err());
        assert!(parse("<a>").is_err());
        assert!(parse("<a/><b/>").is_err());
        assert!(parse("").is_err());
        assert!(to_string(&json!({"a": 1, "b": 2}), XmlStyle::default()).is_err());
        assert!(to_string(&json!({"zła nazwa": 1}), XmlStyle::default()).is_err());
        assert!(to_string(&json!({"a": {"@x": {"y": 1}}}), XmlStyle::default()).is_err());
    }

    #[test]
    fn style_detection() {
        assert_eq!(
            XmlStyle::like("<?xml version=\"1.0\"?>\n<a/>"),
            XmlStyle { pretty: true, declaration: true }
        );
        assert_eq!(XmlStyle::like("<a/>"), XmlStyle { pretty: false, declaration: false });
    }
}
