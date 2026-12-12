use std::{
    io::Write,
    process::{Command, Stdio},
};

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
