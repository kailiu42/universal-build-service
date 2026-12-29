use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use md5::{Digest, Md5};
use roxmltree::Document;
use sha2::Sha256;

use super::{
    Run,
    osc::{FILES, PACKAGE, PROJECT},
};
use crate::checksum::lowercase_hex;

const SNAPSHOT: [(&str, &[u8]); 7] = [
    (".osc/_apiurl", b"https://api.example.test\n"),
    (
        ".osc/_files",
        b"<directory name=\"demo\" rev=\"1\" vrev=\"1\" srcmd5=\"d41d8cd98f00b204e9800998ecf8427e\">\n  <entry name=\"nochange\" md5=\"acbd18db4cc2f85cedef654fccc4a4d8\" size=\"3\" mtime=\"1\"/>\n</directory>\n",
    ),
    (".osc/_osclib_version", b"2.0\n"),
    (".osc/_package", b"demo\n"),
    (".osc/_project", b"home:demo\n"),
    (".osc/sources/nochange", b"foo"),
    ("nochange", b"foo"),
];
const STATUS: &str = "";

fn snapshot_manifest() -> String {
    let mut out = String::new();
    for (path, bytes) in SNAPSHOT
        .iter()
        .copied()
        .chain([("status.txt", STATUS.as_bytes())])
    {
        out.push_str(path);
        out.push('\t');
        out.push_str(&lowercase_hex(&Sha256::digest(bytes)));
        out.push('\n');
    }
    out
}

fn verify_manifest(manifest: &str) -> Result<()> {
    let mut lines = manifest.lines();
    for (path, bytes) in SNAPSHOT
        .iter()
        .copied()
        .chain([("status.txt", STATUS.as_bytes())])
    {
        let (name, digest) = lines
            .next()
            .and_then(|line| line.split_once('\t'))
            .with_context(|| format!("missing frozen working-copy digest for {path}"))?;
        ensure!(
            path == name && lowercase_hex(&Sha256::digest(bytes)) == digest,
            "invalid frozen working-copy digest for {path}"
        );
    }
    ensure!(
        lines.next().is_none(),
        "unexpected frozen working-copy manifest entries"
    );
    Ok(())
}

fn verify_written(wc: &Path, api: &str) -> Result<()> {
    let store = wc.join(".osc");
    for (name, expected) in [
        ("_osclib_version", "2.0"),
        ("_apiurl", api),
        ("_project", PROJECT),
        ("_package", PACKAGE),
    ] {
        ensure!(
            fs::read_to_string(store.join(name))?.trim_end() == expected,
            "Rust working copy has unexpected {name}"
        );
    }
    let files = fs::read_to_string(store.join("_files"))?;
    let doc = Document::parse(&files)?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("directory") && root.attribute("rev") == Some("2"),
        "Rust working copy does not describe revision 2"
    );
    let entries = || root.children().filter(|node| node.has_tag_name("entry"));
    ensure!(
        entries().count() == FILES.len(),
        "wrong working-copy file count"
    );
    for name in FILES {
        let entry = entries()
            .find(|node| node.attribute("name") == Some(name))
            .with_context(|| format!("Rust working copy is missing {name} from _files"))?;
        let pristine = fs::read(store.join("sources").join(name))?;
        let digest = lowercase_hex(&Md5::digest(&pristine));
        ensure!(
            pristine == fs::read(wc.join(name))? && entry.attribute("md5") == Some(digest.as_str()),
            "Rust working copy has invalid pristine source for {name}"
        );
    }
    Ok(())
}

impl Run {
    pub(super) async fn working_copy(&self) -> Result<()> {
        verify_manifest(&snapshot_manifest())?;
        let frozen = self.private.join("frozen-wc");
        fs::create_dir_all(frozen.join(".osc/sources"))?;
        for (name, bytes) in SNAPSHOT {
            let path = frozen.join(name);
            if name == ".osc/_apiurl" {
                fs::write(path, format!("{}\n", self.api))?;
            } else {
                fs::write(path, bytes)?;
            }
        }
        let status = self.osc_args(&["status"], Some(&frozen)).await?;
        ensure!(
            status == STATUS,
            "Rust CLI status differs from the expected working-copy sample"
        );
        verify_written(&self.private.join(PROJECT).join(PACKAGE), &self.api)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_or_modified_snapshot_manifest_is_rejected() -> Result<()> {
        let manifest = snapshot_manifest();
        verify_manifest(&manifest)?;
        assert!(verify_manifest("").is_err());
        let modified = manifest.replacen('\t', "\t0", 1);
        assert!(verify_manifest(&modified).is_err());
        Ok(())
    }
}
