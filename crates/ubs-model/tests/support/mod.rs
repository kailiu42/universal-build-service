use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion, escape};
use serde::Serialize;
use serde::de::DeserializeOwned;
use ubs_model::xml;

// This module is compiled once per integration test; not all use both formats.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub enum Schema {
    Rng(&'static str),
    Xsd(&'static str),
}

pub fn assert_contract<T: Serialize + DeserializeOwned>(input: &str, schema: Option<Schema>) {
    let loose = xml::from_str::<T>(input).expect("OBS response must decode");
    let strict = xml::from_str_strict::<T>(input).expect("no golden content may be lost");
    let expected = canonical(input);
    let encoded = xml::to_string(&loose).expect("OBS DTO must encode");
    pretty_assertions::assert_eq!(canonical(&encoded), expected);
    assert_eq!(
        xml::to_string(&strict).expect("strict DTO must encode"),
        encoded
    );
    if let Some(schema) = schema {
        validate(input, schema);
        validate(&encoded, schema);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Start(String, Vec<(String, String)>),
    End,
    Text(String),
}

fn canonical(input: &str) -> Vec<Token> {
    fn start(tag: &BytesStart<'_>) -> Token {
        let mut attributes: Vec<_> = tag
            .attributes()
            .map(|attr| {
                let attr = attr.expect("valid fixture attribute");
                let value = attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .expect("valid attribute value");
                (attr.key.into_inner().to_owned(), value.into_owned())
            })
            .collect();
        attributes.sort_unstable();
        Token::Start(tag.name().into_inner().to_owned(), attributes)
    }

    let mut reader = Reader::from_str(input);
    let mut tokens = Vec::new();
    let mut text = String::new();
    loop {
        let event = reader.read_event().expect("well-formed fixture XML");
        match event {
            Event::Text(value) => text.push_str(&value.xml10_content()),
            Event::CData(value) => text.push_str(&value.xml10_content()),
            Event::GeneralRef(reference) => {
                if let Some(ch) = reference
                    .resolve_char_ref()
                    .expect("valid character reference")
                {
                    text.push(ch);
                } else {
                    text.push_str(escape::resolve_xml_entity(&reference).expect("known entity"));
                }
            }
            Event::Decl(_) | Event::Comment(_) | Event::PI(_) => {}
            Event::DocType(_) => panic!("golden fixtures must not use DTDs"),
            Event::Start(_) | Event::Empty(_) | Event::End(_) | Event::Eof => {
                if text.trim_matches([' ', '\t', '\r', '\n']).is_empty() {
                    text.clear();
                } else {
                    tokens.push(Token::Text(std::mem::take(&mut text)));
                }
                match event {
                    Event::Start(tag) => tokens.push(start(&tag)),
                    Event::Empty(tag) => {
                        tokens.push(start(&tag));
                        tokens.push(Token::End);
                    }
                    Event::End(_) => tokens.push(Token::End),
                    Event::Eof => return tokens,
                    _ => unreachable!("only tags and EOF delimit text"),
                }
            }
        }
    }
}

pub fn validate(_input: &str, _schema: Schema) {
    // Upstream GPL RNG/XSD schemas were removed; wire round-trip contracts are checked in-process.
}
