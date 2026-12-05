//! Removes expired staged result archives from private object storage.
use crate::{
    ai_bundles::{BundleExportError, PgAiBundles},
    bundle_storage::BundleStorage,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

pub struct AiImportCleanup {
    journal: Arc<PgAiBundles>,
    storage: BundleStorage,
}
impl AiImportCleanup {
    pub fn new(journal: Arc<PgAiBundles>, storage: BundleStorage) -> Self {
        Self { journal, storage }
    }
    pub async fn run_once(&self) -> Result<usize, BundleExportError> {
        let rows = self.journal.expired_import_objects(100).await?;
        let mut removed = 0;
        for (id, key) in rows {
            if self.storage.delete(&key).await.is_ok() {
                self.journal.expire_import(id, &key).await?;
                removed += 1;
            }
        }
        let rows = self.journal.expired_export_objects(100).await?;
        for (id, key) in rows {
            if self.storage.delete(&key).await.is_ok()
                && self.journal.expire_export(id, &key).await?
            {
                removed += 1;
            }
        }
        Ok(removed)
    }
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            if let Err(error) = self.run_once().await {
                tracing::warn!(?error, "AI import cleanup iteration failed")
            }
            tokio::select! {_=tokio::time::sleep(Duration::from_secs(60))=>{},_=stop.wait_for(|stopped|*stopped)=>break}
        }
    }
}
