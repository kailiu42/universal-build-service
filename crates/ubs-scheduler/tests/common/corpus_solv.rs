use std::{fs, io::Read, path::Path};

use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use ubs_buildrecipe::prjconf::RepositoryFormat;
use ubs_solv::{DistType, Pool};

pub(super) fn snapshot_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if path.extension().is_some_and(|extension| extension == "b64") {
        bytes.retain(|byte| !byte.is_ascii_whitespace());
        let compressed = STANDARD
            .decode(bytes)
            .with_context(|| format!("decode {}", path.display()))?;
        let mut snapshot = Vec::new();
        GzDecoder::new(compressed.as_slice())
            .read_to_end(&mut snapshot)
            .with_context(|| format!("decompress {}", path.display()))?;
        return Ok(snapshot);
    }
    Ok(bytes)
}

pub(super) fn new_pool(format: RepositoryFormat) -> Pool {
    let mut pool = Pool::new();
    pool.set_disttype(match format {
        RepositoryFormat::Rpm => DistType::Rpm,
        RepositoryFormat::Debian => DistType::Deb,
        RepositoryFormat::Arch => DistType::Arch,
        RepositoryFormat::Apk => DistType::Apk,
    });
    pool
}
