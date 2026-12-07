use async_trait::async_trait;
use specspace_application::{
    book::BookError,
    comparison_reader::{BoundProviderFactory, ComparisonReadError, RepositoryBinding},
    delivery::{
        DevelopmentRepositoryRegistrar, DevelopmentRepositoryResolver,
        RegisteredDevelopmentRepository,
    },
    native_enforcement::{EnforcementProviderError, EnforcementProviderFactory},
    pr_conversations::PrConversationProviderFactory,
    pr_lifecycle::PrLifecycleProviderFactory,
    pr_sync::{PrMergeProviderFactory, PrProviderError, PrProviderFactory},
    reader::BookProviderFactory,
    review_check_publication::{
        CheckProviderError, CheckProviderFactory, RequiredCheckProviderFactory,
    },
};
use specspace_git_adapter::{
    GitProvider,
    app_auth::GitHubAppKey,
    checks::{RequiredCheckProvider, ReviewCheckProvider},
    enforcement::NativeEnforcementProvider,
    github::GitHub,
    pull_requests::PullRequestConversationProvider,
    pull_requests::{PullRequestLifecycleProvider, PullRequestMergeProvider, PullRequestProvider},
};
use sqlx::{FromRow, PgPool};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(FromRow)]
struct RepositoryConnection {
    remote_id: String,
    installation_id: String,
    default_branch: String,
}

struct Connection {
    repository: Uuid,
    remote_id: u64,
    installation_id: u64,
    expires_at: u64,
    provider: Arc<GitHub>,
}

pub struct PgGitHubSource {
    pool: PgPool,
    key: Option<Arc<GitHubAppKey>>,
    connections: Mutex<VecDeque<Connection>>,
    connecting: Mutex<()>,
}

impl PgGitHubSource {
    pub fn new(pool: PgPool, key: Option<Arc<GitHubAppKey>>) -> Self {
        Self {
            pool,
            key,
            connections: Mutex::new(VecDeque::new()),
            connecting: Mutex::new(()),
        }
    }

    async fn cached(
        &self,
        repository: Uuid,
        remote_id: u64,
        installation_id: u64,
    ) -> Option<Arc<GitHub>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let mut connections = self.connections.lock().await;
        connections.retain(|entry| entry.expires_at > now.saturating_add(120));
        let index = connections.iter().position(|entry| {
            entry.repository == repository
                && entry.remote_id == remote_id
                && entry.installation_id == installation_id
        })?;
        let entry = connections.remove(index)?;
        let provider = entry.provider.clone();
        connections.push_back(entry);
        Some(provider)
    }
}

#[async_trait]
impl DevelopmentRepositoryRegistrar for PgGitHubSource {
    async fn register(
        &self,
        actor: Uuid,
        organization: Uuid,
        remote_id: u64,
        installation_id: u64,
        github_full_name: &str,
    ) -> Result<RegisteredDevelopmentRepository, &'static str> {
        if remote_id == 0
            || installation_id == 0
            || github_full_name.len() > 300
            || !github_full_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_./-".contains(&byte))
            || github_full_name.matches('/').count() != 1
        {
            return Err("INVALID");
        }
        let role: Option<String> = sqlx::query_scalar(
            "SELECT m.role FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=$1 AND m.user_id=$2 AND u.status='ACTIVE'",
        )
        .bind(organization)
        .bind(actor)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| "UNAVAILABLE")?;
        if role.as_deref() != Some("ADMIN") {
            return Err("FORBIDDEN");
        }
        let key = self.key.as_ref().ok_or("UNAVAILABLE")?;
        let verified_full_name = key
            .installation(installation_id, remote_id)
            .map_err(|_| "INVALID")?
            .verify_repository()
            .await
            .map_err(|_| "PROVIDER")?;
        if verified_full_name.to_lowercase() != github_full_name.to_lowercase() {
            return Err("MISMATCH");
        }

        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await.map_err(|_| "UNAVAILABLE")?;
        let current_role: Option<String> = sqlx::query_scalar(
            "SELECT m.role FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=$1 AND m.user_id=$2 AND u.status='ACTIVE' FOR SHARE OF m,u",
        )
        .bind(organization)
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| "UNAVAILABLE")?;
        if current_role.as_deref() != Some("ADMIN") {
            tx.rollback().await.map_err(|_| "UNAVAILABLE")?;
            return Err("FORBIDDEN");
        }
        let inserted = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO development_repositories(id,organization_id,provider,remote_id,installation_id,github_full_name) SELECT $1,$2,'GITHUB',$3,$4,$5 WHERE EXISTS (SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=$2 AND m.user_id=$6 AND m.role='ADMIN' AND u.status='ACTIVE') AND NOT EXISTS (SELECT 1 FROM repositories r WHERE r.organization_id=$2 AND r.installation_id=$4 AND r.remote_id=$3) ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(id)
        .bind(organization)
        .bind(remote_id.to_string())
        .bind(installation_id.to_string())
        .bind(&verified_full_name)
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| "UNAVAILABLE")?;
        let Some(id) = inserted else {
            let still_admin: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=$1 AND m.user_id=$2 AND m.role='ADMIN' AND u.status='ACTIVE')",
            )
            .bind(organization)
            .bind(actor)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| "UNAVAILABLE")?;
            tx.rollback().await.map_err(|_| "UNAVAILABLE")?;
            return Err(if still_admin { "CONFLICT" } else { "FORBIDDEN" });
        };
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,result) VALUES($1,$2,$3,'DEVELOPMENT_REPOSITORY_REGISTERED',$4,$5,'VERIFIED')")
            .bind(Uuid::new_v4())
            .bind(organization)
            .bind(actor)
            .bind(id)
            .bind(format!("{}:{}:{}", verified_full_name, remote_id, installation_id))
            .execute(&mut *tx)
            .await
            .map_err(|_| "UNAVAILABLE")?;
        tx.commit().await.map_err(|_| "UNAVAILABLE")?;
        Ok(RegisteredDevelopmentRepository {
            id,
            github_full_name: verified_full_name,
            remote_id,
            installation_id,
        })
    }
}

impl PgGitHubSource {
    async fn settings(&self, repository: Uuid) -> Result<RepositoryConnection, BookError> {
        sqlx::query_as::<_,RepositoryConnection>("SELECT remote_id,installation_id,default_branch FROM repositories WHERE id=$1 AND provider='GITHUB'")
            .bind(repository).fetch_optional(&self.pool).await.map_err(|_|BookError::AuthorizationUnavailable)?.ok_or(BookError::NotFound)
    }
    async fn bound_settings(&self, repository: Uuid) -> Result<RepositoryConnection, BookError> {
        let rows = sqlx::query_as::<_, RepositoryConnection>(
            "SELECT remote_id,installation_id,default_branch FROM repositories WHERE id=$1 AND provider='GITHUB' UNION ALL SELECT remote_id,installation_id,default_branch FROM development_repositories WHERE id=$1 AND provider='GITHUB'",
        )
        .bind(repository)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| BookError::AuthorizationUnavailable)?;
        if rows.len() != 1 {
            return Err(if rows.is_empty() {
                BookError::NotFound
            } else {
                BookError::InvalidRepositoryConfiguration
            });
        }
        Ok(rows
            .into_iter()
            .next()
            .expect("exactly one repository setting"))
    }
    async fn connect(
        &self,
        repository: Uuid,
        settings: RepositoryConnection,
    ) -> Result<Arc<GitHub>, BookError> {
        let remote_id = settings
            .remote_id
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or(BookError::InvalidRepositoryConfiguration)?;
        let installation_id = settings
            .installation_id
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or(BookError::InvalidRepositoryConfiguration)?;
        if settings.default_branch != "main" {
            return Err(BookError::InvalidRepositoryConfiguration);
        }
        let key = self
            .key
            .as_ref()
            .ok_or(BookError::RepositoryNotConfigured)?;
        if let Some(provider) = self.cached(repository, remote_id, installation_id).await {
            return Ok(provider);
        }
        // Token issuance is serialized, without holding any database transaction.
        let _connecting = self.connecting.lock().await;
        if let Some(provider) = self.cached(repository, remote_id, installation_id).await {
            return Ok(provider);
        }
        let (provider, expires_at) = key
            .installation(installation_id, remote_id)
            .map_err(BookError::Provider)?
            .connect_repository()
            .await
            .map_err(BookError::Provider)?;
        let full_name = provider.full_name();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BookError::AuthorizationUnavailable)?;
        let recorded = sqlx::query(
            "UPDATE repositories SET github_full_name=$2 WHERE id=$1 AND (github_full_name IS NULL OR lower(github_full_name)=lower($2))",
        )
        .bind(repository)
        .bind(&full_name)
        .execute(&mut *tx)
        .await
        .map_err(|_| BookError::AuthorizationUnavailable)?;
        let affected = if recorded.rows_affected() == 1 {
            1
        } else {
            sqlx::query("UPDATE development_repositories SET github_full_name=$2 WHERE id=$1 AND lower(github_full_name)=lower($2)")
                .bind(repository)
                .bind(&full_name)
                .execute(&mut *tx)
                .await
                .map_err(|_| BookError::AuthorizationUnavailable)?
                .rows_affected()
        };
        if affected != 1 {
            tx.rollback()
                .await
                .map_err(|_| BookError::AuthorizationUnavailable)?;
            return Err(BookError::InvalidRepositoryConfiguration);
        }
        tx.commit()
            .await
            .map_err(|_| BookError::AuthorizationUnavailable)?;
        let provider = Arc::new(provider);
        let mut connections = self.connections.lock().await;
        connections.push_back(Connection {
            repository,
            remote_id,
            installation_id,
            expires_at,
            provider: provider.clone(),
        });
        while connections.len() > 16 {
            connections.pop_front();
        }
        Ok(provider)
    }

    async fn connect_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<GitHub>, PrProviderError> {
        if binding.repository.is_nil() || binding.remote_id == 0 || binding.installation_id == 0 {
            return Err(PrProviderError::BindingChanged);
        }
        let settings = self
            .bound_settings(binding.repository)
            .await
            .map_err(PrProviderError::Source)?;
        if settings.remote_id.parse::<u64>().ok() != Some(binding.remote_id)
            || settings.installation_id.parse::<u64>().ok() != Some(binding.installation_id)
            || settings.default_branch != "main"
        {
            return Err(PrProviderError::BindingChanged);
        }
        // These exact settings select the cache entry/token even if configuration
        // changes while connecting. The caller rechecks current actor authority.
        self.connect(binding.repository, settings)
            .await
            .map_err(PrProviderError::Source)
    }
}
#[async_trait]
impl BookProviderFactory for PgGitHubSource {
    async fn provider(&self, repository: Uuid) -> Result<Arc<dyn GitProvider>, BookError> {
        let provider = self
            .connect(repository, self.settings(repository).await?)
            .await?;
        Ok(provider)
    }
}
#[async_trait]
impl BoundProviderFactory for PgGitHubSource {
    async fn provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn GitProvider>, ComparisonReadError> {
        let provider = self
            .connect_bound(binding)
            .await
            .map_err(|error| match error {
                PrProviderError::BindingChanged => ComparisonReadError::ContextChanged,
                PrProviderError::Source(error) => ComparisonReadError::Source(error),
            })?;
        Ok(provider)
    }
}

#[async_trait]
impl DevelopmentRepositoryResolver for PgGitHubSource {
    async fn resolve(
        &self,
        organization: Uuid,
        installation_id: u64,
        owner: &str,
        repository_name: &str,
    ) -> Result<RepositoryBinding, PrProviderError> {
        if organization.is_nil() || installation_id == 0 {
            return Err(PrProviderError::BindingChanged);
        }
        let full_name = format!("{owner}/{repository_name}");
        let row = sqlx::query_as::<_, (Uuid, String, String)>(
            "SELECT id,remote_id,installation_id FROM development_repositories WHERE organization_id=$1 AND provider='GITHUB' AND installation_id=$2 AND lower(github_full_name)=lower($3)",
        )
        .bind(organization)
        .bind(installation_id.to_string())
        .bind(full_name)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| PrProviderError::Source(BookError::AuthorizationUnavailable))?
        .ok_or(PrProviderError::BindingChanged)?;
        let remote_id = row
            .1
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or(PrProviderError::BindingChanged)?;
        let recorded_installation = row
            .2
            .parse::<u64>()
            .ok()
            .filter(|id| *id == installation_id)
            .ok_or(PrProviderError::BindingChanged)?;
        Ok(RepositoryBinding {
            repository: row.0,
            remote_id,
            installation_id: recorded_installation,
        })
    }
}

#[async_trait]
impl PrProviderFactory for PgGitHubSource {
    async fn pr_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestProvider>, PrProviderError> {
        let provider = self.connect_bound(binding).await?;
        Ok(provider)
    }
}

#[async_trait]
impl PrMergeProviderFactory for PgGitHubSource {
    async fn pr_merge_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestMergeProvider>, PrProviderError> {
        Ok(self.connect_bound(binding).await?)
    }
}

#[async_trait]
impl PrLifecycleProviderFactory for PgGitHubSource {
    async fn pr_lifecycle_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestLifecycleProvider>, PrProviderError> {
        Ok(self.connect_bound(binding).await?)
    }
}

#[async_trait]
impl PrConversationProviderFactory for PgGitHubSource {
    async fn pr_conversation_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestConversationProvider>, PrProviderError> {
        Ok(self.connect_bound(binding).await?)
    }
}

#[async_trait]
impl EnforcementProviderFactory for PgGitHubSource {
    fn configured_app_id(&self) -> Option<u64> {
        self.key.as_ref()?.app_id()
    }

    async fn enforcement_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn NativeEnforcementProvider>, EnforcementProviderError> {
        Ok(self.connect_bound(binding).await.map_err(|e| match e {
            PrProviderError::BindingChanged => EnforcementProviderError::BindingChanged,
            PrProviderError::Source(e) => EnforcementProviderError::Source(e),
        })?)
    }
}

#[async_trait]
impl CheckProviderFactory for PgGitHubSource {
    async fn check_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn ReviewCheckProvider>, CheckProviderError> {
        let provider = self
            .connect_bound(binding)
            .await
            .map_err(|error| match error {
                PrProviderError::BindingChanged => CheckProviderError::BindingChanged,
                PrProviderError::Source(error) => CheckProviderError::Source(error),
            })?;
        Ok(provider)
    }
}

#[async_trait]
impl RequiredCheckProviderFactory for PgGitHubSource {
    async fn required_check_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn RequiredCheckProvider>, CheckProviderError> {
        let provider = self
            .connect_bound(binding)
            .await
            .map_err(|error| match error {
                PrProviderError::BindingChanged => CheckProviderError::BindingChanged,
                PrProviderError::Source(error) => CheckProviderError::Source(error),
            })?;
        Ok(provider)
    }
}

#[cfg(test)]
mod tests;
