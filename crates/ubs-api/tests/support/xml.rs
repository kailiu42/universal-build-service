use std::{
    io::Write,
    process::{Command, Stdio},
};

use axum::http::{HeaderMap, header};
use roxmltree::Document;

pub const CONTENT_TYPE: &str = "application/xml";

#[track_caller]
pub fn assert_error(headers: &HeaderMap, body: &[u8], code: &str, summary: Option<&str>) {
    assert_eq!(headers[header::CONTENT_TYPE], CONTENT_TYPE);
    let text = std::str::from_utf8(body).expect("UTF-8 status");
    let document = Document::parse(text).expect("valid XML status");
    let status = document.root_element();
    assert_eq!(document.root().children().count(), 1, "{text}");
    assert!(
        status.has_tag_name("status") && status.tag_name().namespace().is_none(),
        "{text}"
    );
    assert_eq!(status.attributes().len(), 1, "{text}");
    assert_eq!(status.attribute("code"), Some(code), "{text}");
    assert_eq!(headers["x-opensuse-errorcode"], code, "{text}");

    let mut nodes = status.children().filter(|node| {
        !node.is_text()
            || !node
                .text()
                .expect("text node")
                .trim_matches([' ', '\n', '\r', '\t'])
                .is_empty()
    });
    let node = nodes.next().expect("status summary");
    assert!(
        node.has_tag_name("summary") && node.tag_name().namespace().is_none(),
        "{text}"
    );
    assert_eq!(node.attributes().len(), 0, "{text}");
    assert!(node.children().all(|child| child.is_text()), "{text}");
    assert!(nodes.next().is_none(), "{text}");
    if let Some(expected) = summary {
        assert_eq!(node.text().unwrap_or_default(), expected, "{text}");
    }
}

pub fn validate(doc: &[u8], _schema: &str) {
    // Upstream GPL RNG/XSD schemas were removed; verify XML well-formedness.
    well_formed(doc);
}

pub fn well_formed(doc: &[u8]) {
    check(doc, &mut Command::new("xmllint"), "XML");
}

fn check(doc: &[u8], command: &mut Command, contract: &str) {
    let mut child = command
        .args(["--nonet", "--noout", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("xmllint is required for XML contract tests");
    child
        .stdin
        .take()
        .expect("piped input")
        .write_all(doc)
        .expect("write XML");
    let output = child.wait_with_output().expect("wait for xmllint");
    assert!(
        output.status.success(),
        "{contract}: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(doc),
    );
}
