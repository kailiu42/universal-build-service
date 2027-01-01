use sqlx::{PgPool, PgTransaction};
use ubs_db::yocto::{domains, hashequiv};

/// A hash lookup whose ancestry and evidence are pinned to one database snapshot.
pub struct ReadMappings {
    tx: PgTransaction<'static>,
    domain: i64,
}

/// A hash lookup could not be authorized or run.
#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    #[error("cache domain is outside the read grant")]
    Forbidden,
    #[error("could not inspect cache ancestry")]
    Domains(#[from] domains::DomainError),
    #[error("could not read cache mappings")]
    Database(#[from] sqlx::Error),
}

impl ReadMappings {
    /// Opens the current lineage only if the caller grants all of its domains.
    ///
    /// # Errors
    ///
    /// Returns an error if a grant is missing or the snapshot cannot be read.
    pub async fn begin(
        pool: &PgPool,
        domain: i64,
        can_read: impl Fn(i64) -> bool,
    ) -> Result<Self, LookupError> {
        if !can_read(domain) {
            return Err(LookupError::Forbidden);
        }
        let mut tx = pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await?;
        let parents = domains::ancestors(&mut tx, domain).await?;
        if parents.iter().any(|entry| !can_read(entry.id)) {
            return Err(LookupError::Forbidden);
        }
        Ok(Self { tx, domain })
    }

    /// Returns the first equivalent task signature in the authorized lineage.
    ///
    /// # Errors
    ///
    /// Returns an error if PostgreSQL cannot read the snapshot.
    pub async fn task(
        &mut self,
        method: &str,
        taskhash: &str,
    ) -> Result<Option<String>, LookupError> {
        Ok(hashequiv::get(&mut self.tx, self.domain, method, taskhash).await?)
    }

    /// Returns the canonical equivalent signature for an output in that lineage.
    ///
    /// # Errors
    ///
    /// Returns an error if PostgreSQL cannot read the snapshot.
    pub async fn output(
        &mut self,
        method: &str,
        outhash: &str,
    ) -> Result<Option<String>, LookupError> {
        Ok(
            hashequiv::get_outhash(&mut self.tx, self.domain, method, outhash)
                .await?
                .map(|row| row.unihash),
        )
    }

    /// Releases the read-only snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if PostgreSQL cannot end the transaction.
    pub async fn finish(self) -> Result<(), LookupError> {
        Ok(self.tx.commit().await?)
    }
}
