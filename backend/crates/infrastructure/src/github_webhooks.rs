//! Durable acceptance only. Authenticated bytes become a repository wake, never
//! a proposed head/target, PR state, review decision or Git mutation.
use specspace_git_adapter::webhooks::VerifiedWebhook;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;
#[derive(Debug, PartialEq, Eq)]
pub enum WebhookAdmission {
    Ignored,
    Accepted,
    Replayed,
}
#[derive(Debug, PartialEq, Eq)]
pub enum WebhookStoreError {
    Unavailable,
    Conflict,
    Quota,
}
impl From<sqlx::Error> for WebhookStoreError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
pub struct PgGitHubWebhooks {
    pool: PgPool,
}
#[derive(FromRow)]
struct Target {
    id: Uuid,
    organization_id: Uuid,
    ref_configuration_version: i64,
}
impl PgGitHubWebhooks {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn accept(
        &self,
        webhook: &VerifiedWebhook,
    ) -> Result<WebhookAdmission, WebhookStoreError> {
        let Some((remote, installation)) = webhook.repository_scope() else {
            return Ok(WebhookAdmission::Ignored);
        };
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='2s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='3s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("github-webhook:{}", webhook.delivery()))
            .execute(&mut *tx)
            .await?;
        let prior:Option<(String,i64,i64)>=sqlx::query_as("SELECT payload_hash,remote_id,installation_id FROM github_webhook_deliveries WHERE delivery_id=$1")
          .bind(webhook.delivery()).fetch_optional(&mut *tx).await?;
        if let Some((hash, old_remote, old_installation)) = prior {
            if hash != webhook.payload_hash()
                || remote != old_remote
                || installation != old_installation
            {
                return Err(WebhookStoreError::Conflict);
            }
            tx.commit().await?;
            return Ok(WebhookAdmission::Replayed);
        }
        let targets:Vec<Target>=sqlx::query_as("SELECT id,organization_id,ref_configuration_version FROM repositories WHERE provider='GITHUB' AND default_branch='main' AND ltrim(remote_id,'0+')=$1 AND ltrim(installation_id,'0+')=$2 ORDER BY id FOR UPDATE LIMIT 201")
          .bind(remote.to_string()).bind(installation.to_string()).fetch_all(&mut *tx).await?;
        if targets.is_empty() {
            tx.commit().await?;
            return Ok(WebhookAdmission::Ignored);
        }
        if targets.len() > 200 {
            return Err(WebhookStoreError::Quota);
        }
        for target in &targets {
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM github_webhook_targets t JOIN github_webhook_deliveries d USING(delivery_id) WHERE t.organization_id=$1 AND t.repository_id=$2 AND d.received_at>clock_timestamp()-interval '10 minutes'")
              .bind(target.organization_id).bind(target.id).fetch_one(&mut *tx).await?;
            if count >= 600 {
                return Err(WebhookStoreError::Quota);
            }
        }
        sqlx::query("INSERT INTO github_webhook_deliveries(delivery_id,remote_id,installation_id,payload_hash,event_type) VALUES($1,$2,$3,$4,$5)")
          .bind(webhook.delivery()).bind(remote).bind(installation).bind(webhook.payload_hash()).bind(webhook.event()).execute(&mut *tx).await?;
        for target in targets {
            let (audit, event) = (Uuid::new_v4(), Uuid::new_v4());
            let wake:i64=sqlx::query_scalar("INSERT INTO github_webhook_targets(delivery_id,organization_id,repository_id,configuration_version,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6) RETURNING wake_version")
              .bind(webhook.delivery()).bind(target.organization_id).bind(target.id).bind(target.ref_configuration_version).bind(audit).bind(event).fetch_one(&mut *tx).await?;
            sqlx::query("INSERT INTO audit_events(id,organization_id,action,entity_id,after_ref,result) VALUES($1,$2,'GITHUB_WEBHOOK_ACCEPTED',$3,$4,'QUEUED')")
              .bind(audit).bind(target.organization_id).bind(target.id).bind(webhook.delivery().to_string()).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'GITHUB_WEBHOOK_ACCEPTED',$3,$4)")
              .bind(event).bind(target.organization_id).bind(target.id).bind(serde_json::json!({"delivery_id":webhook.delivery(),"payload_hash":webhook.payload_hash(),"wake_version":wake})).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(WebhookAdmission::Accepted)
    }
}
