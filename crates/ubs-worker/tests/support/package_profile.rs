use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

pub(crate) fn write_kvm_rpm(root: &Path) -> std::io::Result<PathBuf> {
    let path = root.join("package-profile.yaml");
    fs::write(&path, "version: 1\nrpm: {boot: project}\n")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
    Ok(path)
}
