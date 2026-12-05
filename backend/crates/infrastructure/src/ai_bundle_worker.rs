//! Lease-fenced Git snapshot assembly and private bundle publication.
use crate::{
    ai_bundles::{BundleExportLease, BundleLeaseError, PgAiBundles},
    bundle_assembly::{self, BundleAssemblyError},
    bundle_storage::BundleStorage,
};
use specspace_application::reader::BookReader;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum BundleWork {
    Idle,
    Ready(Uuid),
    Deferred(Uuid),
    Failed(Uuid),
    LeaseLost(Uuid),
}

pub struct AiBundleWorker {
    journal: Arc<PgAiBundles>,
    source: Arc<BookReader>,
    storage: BundleStorage,
    worker: Uuid,
}
impl AiBundleWorker {
    pub fn new(journal: Arc<PgAiBundles>, source: Arc<BookReader>, storage: BundleStorage) -> Self {
        Self {
            journal,
            source,
            storage,
            worker: Uuid::new_v4(),
        }
    }
    pub async fn run_once(&self) -> Result<BundleWork, BundleLeaseError> {
        let Some(lease) = self.journal.claim(self.worker).await? else {
            return Ok(BundleWork::Idle);
        };
        let result = self.prepare(&lease).await;
        match result {
            Ok(bundle) => match self
                .journal
                .complete(
                    &lease,
                    crate::ai_bundles::BundleExportResult {
                        manifest: bundle.manifest,
                        manifest_hash: bundle.manifest_hash,
                        storage_key: bundle.storage_key,
                        archive_bytes: bundle.archive_bytes,
                        file_count: bundle.file_count,
                        character_count: bundle.character_count,
                    },
                )
                .await
            {
                Ok(()) => Ok(BundleWork::Ready(lease.bundle_id)),
                Err(BundleLeaseError::LeaseLost) => Ok(BundleWork::LeaseLost(lease.bundle_id)),
                Err(error) => Err(error),
            },
            Err((code, retryable)) => match self
                .journal
                .fail(&lease, code, retryable, code == "EXPORT_SNAPSHOT_INVALID")
                .await
            {
                Ok(()) => Ok(if retryable && lease.attempt < 8 {
                    BundleWork::Deferred(lease.bundle_id)
                } else {
                    BundleWork::Failed(lease.bundle_id)
                }),
                Err(BundleLeaseError::LeaseLost) => Ok(BundleWork::LeaseLost(lease.bundle_id)),
                Err(error) => Err(error),
            },
        }
    }
    async fn prepare(
        &self,
        lease: &BundleExportLease,
    ) -> Result<bundle_assembly::AssembledBundle, (&'static str, bool)> {
        if !self
            .journal
            .authorize(lease)
            .await
            .map_err(|_| ("EXPORT_LEASE_LOST", true))?
        {
            return Err(("EXPORT_SNAPSHOT_INVALID", false));
        }
        let provider = self
            .source
            .provider_for_worker(lease.repository_id)
            .await
            .map_err(|_| ("GIT_PROVIDER_UNAVAILABLE", true))?;
        let source: Arc<dyn bundle_assembly::BundleGitSource> =
            Arc::new(bundle_assembly::GitProviderBundleSource(provider));
        let work = bundle_assembly::assemble(source, &self.storage, lease);
        tokio::pin!(work);
        let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        heartbeat.tick().await;
        loop {
            tokio::select! { result=&mut work=>return result.map_err(classify), _=heartbeat.tick()=>self.journal.heartbeat(lease).await.map_err(|_|("EXPORT_LEASE_LOST",true))? }
        }
    }
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let result =
                tokio::select! {result=self.run_once()=>result,_=stop.wait_for(|s|*s)=>break};
            match result {
                Ok(BundleWork::Idle) => {}
                Ok(work) => tracing::info!(?work, "AI bundle worker iteration completed"),
                Err(error) => tracing::warn!(?error, "AI bundle worker iteration failed"),
            };
            tokio::select! {_=tokio::time::sleep(Duration::from_secs(2))=>{},_=stop.wait_for(|s|*s)=>break}
        }
    }
}
fn classify(error: BundleAssemblyError) -> (&'static str, bool) {
    match error {
        BundleAssemblyError::Provider(_) => ("GIT_PROVIDER_UNAVAILABLE", true),
        BundleAssemblyError::Storage(_) => ("OBJECT_STORAGE_UNAVAILABLE", true),
        BundleAssemblyError::Lease => ("EXPORT_LEASE_LOST", true),
        BundleAssemblyError::InvalidSnapshot => ("EXPORT_SNAPSHOT_INVALID", false),
        BundleAssemblyError::TooLarge => ("EXPORT_TOO_LARGE", false),
        BundleAssemblyError::Archive => ("EXPORT_ARCHIVE_FAILED", false),
    }
}
