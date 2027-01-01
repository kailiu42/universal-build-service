//! Observed resource high-water marks for exact build destinations.

use sqlx::{PgConnection, PgTransaction};
use ubs_model::types::{Arch, MultibuildName, ResourceProfile};

use super::{BuildError, Target};

#[derive(sqlx::FromRow)]
struct ProfileRow {
    memory_peak: Option<i64>,
    disk_peak: Option<i64>,
}

/// Looks up exact package profiles in input order, returning `None` for missing rows.
///
/// # Errors
///
/// Returns an error if the lookup fails.
pub async fn load_batch(
    conn: &mut PgConnection,
    arch: &Arch,
    keys: &[(i64, &MultibuildName)],
) -> Result<Vec<Option<ResourceProfile>>, BuildError> {
    load_pricing_batch(
        conn,
        "package",
        keys.iter()
            .map(|&(repository, package)| (repository, arch.as_str(), package.as_str())),
    )
    .await
}

pub(super) async fn load_pricing_batch<'a>(
    conn: &mut PgConnection,
    kind: &str,
    keys: impl ExactSizeIterator<Item = (i64, &'a str, &'a str)>,
) -> Result<Vec<Option<ResourceProfile>>, BuildError> {
    let len = keys.len();
    if len == 0 {
        return Ok(Vec::new());
    }
    let mut repositories = Vec::with_capacity(len);
    let mut arches = Vec::with_capacity(len);
    let mut packages = Vec::with_capacity(len);
    for (repository, arch, package) in keys {
        repositories.push(repository);
        arches.push(arch);
        packages.push(package);
    }
    sqlx::query_as::<_, ProfileRow>(
        "SELECT p.memory_peak, p.disk_peak
         FROM unnest($1::bigint[], $2::text[], $3::text[]) WITH ORDINALITY k(repository_id, arch, package_name, ord)
         LEFT JOIN package_resource_profiles p ON p.kind = $4
             AND (p.repository_id, p.arch, p.package_name) = (k.repository_id, k.arch, k.package_name)
         ORDER BY k.ord",
    )
    .bind(&repositories)
    .bind(&arches)
    .bind(&packages)
    .bind(kind)
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        if row.memory_peak.is_none() && row.disk_peak.is_none() {
            return Ok(None);
        }
        let unsigned = |value: Option<i64>| {
            value.map(u64::try_from).transpose().map_err(|_| BuildError::InvalidInput)
        };
        Ok(Some(ResourceProfile {
            memory_peak: unsigned(row.memory_peak)?,
            disk_peak: unsigned(row.disk_peak)?,
        }))
    })
    .collect()
}

/// Resets a package's high-water marks without deleting its attempt history.
///
/// # Errors
///
/// Returns an error if the profile cannot be deleted.
pub async fn reset(
    tx: &mut PgTransaction<'_>,
    target: &Target,
    package: &MultibuildName,
) -> Result<(), BuildError> {
    sqlx::query(
        "DELETE FROM package_resource_profiles
         WHERE repository_id = $1 AND arch = $2 AND package_name = $3 AND kind = 'package'",
    )
    .bind(target.repository_id)
    .bind(target.arch.as_str())
    .bind(package.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(())
}
