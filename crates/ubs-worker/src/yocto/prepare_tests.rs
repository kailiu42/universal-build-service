use super::*;

#[test]
fn source_credentials_reject_links_and_copy_only_to_a_private_attempt_path() -> Result<()> {
    use std::io::Write as _;
    let root = tempfile::tempdir()?;
    let grant = root.path().join("configured");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&grant)?
        .write_all(b"[]")?;
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&grant, &link)?;
    let dest = root.path().join("attempt");
    assert!(credentials(&link, &dest).is_err());
    assert!(!dest.exists());
    credentials(&grant, &dest)?;
    assert_eq!(fs::read(dest.join("grants.json"))?, b"[]");
    assert_eq!(fs::metadata(&dest)?.mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(dest.join("grants.json"))?.mode() & 0o777,
        0o400
    );
    Ok(())
}

#[test]
fn plan_archive_round_trips_with_deterministic_order_and_long_task_names() -> Result<()> {
    let root = tempfile::tempdir()?;
    let unit = root.path().join("tmp/ubs-sigdata/app");
    fs::create_dir_all(&unit)?;
    let long = format!("do_z{}", "s".repeat(110));
    fs::write(unit.join(format!("{long}.sigdata")), b"second")?;
    fs::write(unit.join("do_a.sigdata"), b"first")?;
    let work = open(root.path(), DIR, Mode::empty())?;
    let dest = root.path().join("archive.tar");
    let mut limit = ARCHIVE_LIMIT as u64;
    assert!(archive(&work, AttributionKind::Sigdata, &dest, &mut limit)?);
    let mut found = Vec::new();
    read_archive(
        File::open(&dest)?,
        AttributionKind::Sigdata,
        archive_limits(ARCHIVE_LIMIT),
        |unit, task, _, file| {
            let mut data = String::new();
            file.read_to_string(&mut data)?;
            found.push((unit.to_owned(), task.to_owned(), data));
            Ok(())
        },
    )?;
    assert_eq!(
        found,
        vec![
            ("app".into(), "do_a".into(), "first".into()),
            ("app".into(), long, "second".into())
        ]
    );
    Ok(())
}

#[test]
fn fetch_receipt_cannot_publish_a_symlink() -> Result<()> {
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir_all(work.join("downloads"))?;
    fs::write(root.path().join("outside"), b"private")?;
    std::os::unix::fs::symlink(root.path().join("outside"), work.join("downloads/archive"))?;
    let receipt = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "downloads": [{
            "filename": "archive",
            "source_uri": "https://source.invalid/archive",
            "sha256": "a".repeat(64),
            "size": 7
        }],
    }))?;
    let dest = root.path().join("rejected");
    assert!(stage_files(Stage::Fetch, &work, &dest, &receipt, 4096).is_err());
    assert!(!dest.join(format!("download-{}", "a".repeat(64))).exists());
    fs::remove_file(work.join("downloads/archive"))?;
    fs::write(work.join("downloads/archive"), b"allowed")?;
    let dest = root.path().join("accepted");
    let files = stage_files(Stage::Fetch, &work, &dest, &receipt, 4096)?;
    assert_eq!(
        fs::read(&files[&format!("download-{}", "a".repeat(64))])?,
        b"allowed"
    );
    Ok(())
}
