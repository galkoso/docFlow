//! Reuse the shared GitHub connection cooldown for Admin policy observations.
use crate::provider_backoff::{self, ConnectionKey};
use sqlx::PgPool;
use uuid::Uuid;

pub async fn remaining(
    pool: &PgPool,
    organization: Uuid,
    repository: Uuid,
    remote_id: &str,
    installation_id: &str,
) -> Result<Option<u32>, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    provider_backoff::remaining(
        &mut connection,
        &ConnectionKey {
            organization,
            repository,
            remote_id,
            installation_id,
        },
    )
    .await
}

pub async fn defer(
    pool: &PgPool,
    organization: Uuid,
    repository: Uuid,
    remote_id: &str,
    installation_id: &str,
    seconds: u32,
) -> Result<(), sqlx::Error> {
    let mut connection = pool.acquire().await?;
    provider_backoff::defer(
        &mut connection,
        &ConnectionKey {
            organization,
            repository,
            remote_id,
            installation_id,
        },
        seconds,
    )
    .await
}
