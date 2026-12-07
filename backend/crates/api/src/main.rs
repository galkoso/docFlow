use specspace_api::auth::CookiePolicy;
use specspace_api::{AppState, router};
use specspace_application::pr_sync::PrSiteOrigin;
use specspace_git_adapter::app_auth::GitHubAppKey;
use specspace_infrastructure::oidc::{Deployment, Oidc};
use specspace_infrastructure::pr_sync::PrSyncDispatcher;
use specspace_infrastructure::review_checks::{
    ReviewCheckDispatcher, ReviewCheckRevocationDispatcher,
};
use specspace_infrastructure::secrets;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use std::{net::SocketAddr, time::Duration};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let role = match std::env::var("APP_PROCESS_ROLE")
        .unwrap_or_else(|_| "all".into())
        .as_str()
    {
        "all" => ProcessRole::All,
        "api" => ProcessRole::Api,
        "worker" => ProcessRole::Worker,
        _ => return Err("APP_PROCESS_ROLE must be all, api, or worker".into()),
    };
    let address: SocketAddr = std::env::var("APP_LISTEN_ADDRESS")
        .unwrap_or_else(|_| "127.0.0.1:3000".into())
        .parse()?;
    let database_url = std::env::var("DATABASE_URL")?;
    let development = match std::env::var("APP_ENV")
        .unwrap_or_else(|_| "production".into())
        .as_str()
    {
        "production" => false,
        "development" => true,
        _ => return Err("APP_ENV must be production or development".into()),
    };
    if role.serves_api() && development && !address.ip().is_loopback() {
        return Err("Development mode must bind to loopback".into());
    }
    let database = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy(&database_url)?;
    let listener = if role.serves_api() {
        Some(tokio::net::TcpListener::bind(address).await?)
    } else {
        None
    };
    let mut state = AppState::new(database);
    if let Ok(days) = std::env::var("DRAFT_RETENTION_DAYS") {
        let retention = specspace_application::draft::DraftRetention::new(days.parse()?)
            .map_err(|_| "DRAFT_RETENTION_DAYS must be between 1 and 365")?;
        state.configure_draft_retention(retention);
        state
            .drafts
            .enforce_retention()
            .await
            .map_err(|_| "Unable to apply the configured draft retention policy")?;
    }
    if let Ok(provider) = std::env::var("GIT_PROVIDER")
        && !provider.eq_ignore_ascii_case("github")
    {
        return Err("Only GitHub is supported in v1".into());
    }
    match (
        std::env::var("GITHUB_APP_ID").ok(),
        std::env::var("GITHUB_PRIVATE_KEY_SECRET_REF").ok(),
    ) {
        (None, None) => {}
        (Some(issuer), Some(reference)) => {
            let secret = secrets::resolve(&reference)
                .map_err(|_| "Unable to resolve the configured GitHub App key")?;
            let key = GitHubAppKey::from_pem(&issuer, secret.as_bytes())
                .map_err(|_| "Invalid GitHub App key configuration")?;
            state.configure_github(key);
        }
        _ => {
            return Err(
                "GITHUB_APP_ID and GITHUB_PRIVATE_KEY_SECRET_REF must be configured together"
                    .into(),
            );
        }
    }
    let storage_configured = std::env::var("OBJECT_STORAGE_BUCKET").is_ok();
    if storage_configured {
        let storage = specspace_infrastructure::bundle_storage::BundleStorage::from_environment()
            .map_err(|_| "Invalid private object storage configuration")?;
        state.configure_bundle_storage(storage);
    }
    let public_url = std::env::var("APP_PUBLIC_URL").ok();
    if let Ok(reference) = std::env::var("GITHUB_WEBHOOK_SECRET_REF") {
        let secret = secrets::resolve(&reference)
            .map_err(|_| "Unable to resolve the GitHub webhook secret")?;
        state
            .configure_github_webhooks(secret.as_bytes())
            .map_err(|_| "Invalid GitHub webhook secret configuration")?;
    }
    let github_webhooks_configured = state.github_webhooks_configured();
    if let Some(public_url) = &public_url {
        state.cookies = CookiePolicy::new(public_url, development)?;
    }
    let pr_dispatcher=public_url.as_deref().map(|origin| {
        PrSiteOrigin::parse(origin,development).map(|site|PrSyncDispatcher::new(state.pr_sync.clone(),site))
    }).transpose().map_err(|_|"APP_PUBLIC_URL must be an HTTPS root origin (loopback HTTP is allowed in development)")?;
    if let Ok(issuer) = std::env::var("OIDC_ISSUER") {
        let public_url = public_url.ok_or("APP_PUBLIC_URL is required for OIDC")?;
        let client_id = std::env::var("OIDC_CLIENT_ID")?;
        let client_secret = std::env::var("OIDC_CLIENT_SECRET")?;
        let redirect = format!("{}/api/v1/auth/callback", public_url.trim_end_matches('/'));
        let deployment = if development {
            Deployment::LocalDevelopment
        } else {
            Deployment::Production
        };
        state.oidc = Some(Arc::new(
            Oidc::new(&issuer, &client_id, &client_secret, &redirect, deployment)
                .map_err(|_| "Invalid OIDC configuration")?,
        ));
    }
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let shutdown_stop = stop.clone();
    let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    if role.runs_workers() {
        let index_timeout = std::env::var("INDEX_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "900".into())
            .parse::<u64>()?;
        let workers = (0..2)
            .map(|_| state.index_worker(Duration::from_secs(index_timeout)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "INDEX_WORKER_TIMEOUT_SECONDS must be between 30 and 3600")?;
        let proposal_timeout = std::env::var("PROPOSAL_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        let proposal_worker = state
            .proposal_worker(Duration::from_secs(proposal_timeout))
            .map_err(|_| "PROPOSAL_WORKER_TIMEOUT_SECONDS must be between 30 and 3600")?;
        let restoration_timeout = std::env::var("RESTORATION_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        let restoration_worker = state
            .restoration_worker(Duration::from_secs(restoration_timeout))
            .map_err(|_| "RESTORATION_WORKER_TIMEOUT_SECONDS must be between 30 and 3600")?;
        let save_timeout = std::env::var("SAVE_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "900".into())
            .parse::<u64>()?;
        let save_worker = state
            .save_worker(Duration::from_secs(save_timeout))
            .map_err(|_| "SAVE_WORKER_TIMEOUT_SECONDS must be between 30 and 3600")?;
        let comparison_timeout = std::env::var("COMPARISON_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "900".into())
            .parse::<u64>()?;
        let comparison_worker = state
            .comparison_worker(Duration::from_secs(comparison_timeout))
            .map_err(|_| "COMPARISON_WORKER_TIMEOUT_SECONDS must be between 30 and 900")?;
        let review_timeout = std::env::var("REVIEW_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "900".into())
            .parse::<u64>()?;
        let review_worker = state
            .review_worker(Duration::from_secs(review_timeout))
            .map_err(|_| "REVIEW_WORKER_TIMEOUT_SECONDS must be between 30 and 900")?;
        let pr_timeout = std::env::var("PR_SYNC_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        let pr_worker = state
            .pr_sync_worker(Duration::from_secs(pr_timeout))
            .map_err(|_| "PR_SYNC_WORKER_TIMEOUT_SECONDS must be between 30 and 900")?;
        let check_timeout = std::env::var("REVIEW_CHECK_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        let check_worker = state
            .review_check_worker(Duration::from_secs(check_timeout))
            .map_err(|_| "REVIEW_CHECK_WORKER_TIMEOUT_SECONDS must be between 30 and 900")?;
        let bundle_worker = if storage_configured {
            Some(
                state
                    .ai_bundle_worker()
                    .map_err(|_| "AI bundle worker storage is not configured")?,
            )
        } else {
            None
        };
        let merge_timeout = std::env::var("MERGE_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        let merge_worker = state
            .merge_worker(Duration::from_secs(merge_timeout))
            .map_err(|_| "MERGE_WORKER_TIMEOUT_SECONDS must be between 30 and 900")?;
        let base_update_timeout = std::env::var("BASE_UPDATE_WORKER_TIMEOUT_SECONDS")
            .unwrap_or_else(|_| "120".into())
            .parse::<u64>()?;
        let base_update_worker = state
            .base_update_worker(Duration::from_secs(base_update_timeout))
            .map_err(|_| "BASE_UPDATE_WORKER_TIMEOUT_SECONDS must be between 30 and 900")?;
        handles.extend(workers.into_iter().map(|worker| {
            let stopped = stopped.clone();
            tokio::spawn(async move { worker.run(stopped).await })
        }));
        if let Some(dispatcher) = pr_dispatcher {
            let dispatch_stopped = stopped.clone();
            handles.push(tokio::spawn(async move {
                dispatcher.run(dispatch_stopped).await
            }));
        }
        let comparison_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            comparison_worker.run(comparison_stopped).await
        }));
        let review_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            review_worker.run(review_stopped).await
        }));
        let check_dispatcher = ReviewCheckDispatcher::new(state.review_checks.clone());
        let dispatch_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            check_dispatcher.run(dispatch_stopped).await
        }));
        let check_stopped = stopped.clone();
        let ref_sync = state.ref_synchronizer();
        let ref_stopped = stopped.clone();
        handles.push(tokio::spawn(async move { ref_sync.run(ref_stopped).await }));
        let pr_lifecycle = state.pr_lifecycle_observer();
        let lifecycle_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            pr_lifecycle.run(lifecycle_stopped).await
        }));
        let provider_workflow = state.provider_workflow_dispatcher();
        let workflow_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            provider_workflow.run(workflow_stopped).await
        }));
        let discussion_provider_sync = state.discussion_provider_sync();
        let discussion_sync_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            discussion_provider_sync.run(discussion_sync_stopped).await
        }));
        let provider_conversation_sync = state.provider_conversation_sync();
        let provider_conversation_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            provider_conversation_sync
                .run(provider_conversation_stopped)
                .await
        }));
        let revocations = ReviewCheckRevocationDispatcher::new(state.review_checks.clone());
        let revocation_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            revocations.run(revocation_stopped).await
        }));
        handles.push(tokio::spawn(async move {
            check_worker.run(check_stopped).await
        }));
        let pr_stopped = stopped.clone();
        handles.push(tokio::spawn(async move { pr_worker.run(pr_stopped).await }));
        let merge_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            merge_worker.run(merge_stopped).await
        }));
        let base_update_stopped = stopped.clone();
        handles.push(tokio::spawn(async move {
            base_update_worker.run(base_update_stopped).await
        }));
        if let Some(worker) = bundle_worker {
            let bundle_stopped = stopped.clone();
            handles.push(tokio::spawn(
                async move { worker.run(bundle_stopped).await },
            ));
            let cleanup = state
                .ai_import_cleanup_worker()
                .map_err(|_| "AI import cleanup storage is not configured")?;
            let cleanup_stopped = stopped.clone();
            handles.push(tokio::spawn(
                async move { cleanup.run(cleanup_stopped).await },
            ));
        }
        let draft_stopped = stopped.clone();
        let save_stopped = stopped.clone();
        handles.push(tokio::spawn(
            async move { save_worker.run(save_stopped).await },
        ));
        let drafts = state.drafts.clone();
        handles.push(tokio::spawn(async move {
            drafts.run_cleanup(draft_stopped).await
        }));
        handles.push(tokio::spawn(
            async move { proposal_worker.run(stopped).await },
        ));
        let restoration_stopped = stop.subscribe();
        handles.push(tokio::spawn(async move {
            restoration_worker.run(restoration_stopped).await
        }));
    }
    if let Some(listener) = listener {
        tracing::info!(%address, role = ?role, workers = handles.len(), github_webhooks_configured, "API listening");
        axum::serve(listener, router(state))
            .with_graceful_shutdown(async move {
                shutdown_signal().await;
                let _ = shutdown_stop.send(true);
            })
            .await?;
    } else {
        tracing::info!(role = ?role, workers = handles.len(), "Worker process started");
        shutdown_signal().await;
    }
    let _ = stop.send(true);
    for handle in handles {
        handle.await?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum ProcessRole {
    All,
    Api,
    Worker,
}

impl ProcessRole {
    fn serves_api(self) -> bool {
        matches!(self, Self::All | Self::Api)
    }

    fn runs_workers(self) -> bool {
        matches!(self, Self::All | Self::Worker)
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
